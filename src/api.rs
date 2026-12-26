//! Direct HTTP adapter. No Python runtime or SDK is used.
use crate::{lyrics::Lyrics, model::*};
use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine, engine::general_purpose};
use hmac::{Hmac, Mac};
use reqwest::{
    blocking::{Client, RequestBuilder, Response},
    header,
};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub struct Backend {
    http: Client,
    direct_http: Client,
    direct_since: Mutex<Option<Instant>>,
    stream_info_http: Client,
    stream_info_direct_http: Client,
    uid: Mutex<Option<String>>,
    demo: bool,
    liked: Mutex<HashSet<String>>,
    responses: Mutex<HashMap<String, (Instant, Value)>>,
    likes_response: Mutex<Option<(Instant, Value)>>,
    likes_fetch: Mutex<()>,
    tracks_fetch: Mutex<()>,
    cache_generation: AtomicU64,
    tracks: Mutex<HashMap<String, (Instant, Track)>>,
}
#[derive(Clone, Debug)]
pub struct Wave {
    pub tracks: Vec<Track>,
    pub session: String,
    pub batch: String,
}

#[derive(Clone)]
pub struct AudioStream {
    pub urls: Vec<String>,
    pub format: &'static str,
}

fn sign(key: &[u8], message: &str, encoding: &general_purpose::GeneralPurpose) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(message.as_bytes());
    encoding.encode(mac.finalize().into_bytes())
}

fn file_info_stream(info: &Value) -> Option<AudioStream> {
    let info = &info["downloadInfo"];
    if info["transport"] != "raw" || info["quality"] == "preview" {
        return None;
    }
    let format = match info["codec"].as_str()? {
        "flac" | "flac-mp4" => "FLAC",
        "mp3" => "MP3",
        _ => return None,
    };
    let mut seen = HashSet::new();
    let urls: Vec<_> = info["url"]
        .as_str()
        .into_iter()
        .chain(list(&info["urls"]).iter().filter_map(Value::as_str))
        .filter_map(https_url)
        .filter(|url| seen.insert(url.clone()))
        .map(String::from)
        .collect();
    if urls.is_empty() {
        return None;
    }
    Some(AudioStream { urls, format })
}

fn https_url(value: &str) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(value).ok()?;
    (url.scheme() == "https" && url.username().is_empty() && url.password().is_none())
        .then_some(url)
}
fn string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}
fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn artist(v: &Value) -> Artist {
    Artist {
        id: string(&v["id"]),
        name: string(&v["name"]),
    }
}
fn album(v: &Value) -> Album {
    Album {
        id: string(&v["id"]),
        title: string(&v["title"]),
        year: v["year"].as_u64().unwrap_or(0),
    }
}
pub fn track(v: &Value) -> Track {
    let a = &v["albums"][0];
    let cover = v["coverUri"]
        .as_str()
        .or(a["coverUri"].as_str())
        .unwrap_or("");
    Track {
        source: crate::model::Mode::Yandex,
        id: string(&v["id"]),
        title: v["title"].as_str().unwrap_or("Без названия").into(),
        artists: list(&v["artists"]).iter().map(artist).collect(),
        album: album(a),
        duration_ms: v["durationMs"].as_u64().unwrap_or(0),
        cover: if cover.is_empty() {
            String::new()
        } else {
            format!(
                "https://{}",
                cover
                    .trim_start_matches("https://")
                    .trim_start_matches("//")
                    .replace("%%", "400x400")
            )
        },
    }
}
fn track_items(v: &Value) -> Vec<Item> {
    list(v)
        .iter()
        .filter(|v| !string(&v["id"]).is_empty())
        .map(|v| Item::Track(track(v)))
        .collect()
}
fn yandex_request_error(error: reqwest::Error) -> anyhow::Error {
    let message = if error.is_timeout() {
        "Яндекс Музыка не ответила вовремя. F5 — повторить"
    } else if error.is_connect() {
        "Не удалось подключиться к Яндекс Музыке. Проверьте сеть и прокси. F5 — повторить"
    } else if error.is_decode() {
        "Не удалось прочитать ответ API Яндекс Музыки"
    } else if error.is_builder() {
        "Не удалось создать запрос к Яндекс Музыке"
    } else {
        "Сбой при обмене данными с Яндекс Музыкой. F5 — повторить"
    };
    anyhow::Error::new(error.without_url()).context(message)
}
impl Backend {
    pub fn new(token: Option<&str>, demo: bool) -> Result<Self> {
        let mut headers = header::HeaderMap::new();
        if let Some(t) = token {
            let mut h = header::HeaderValue::from_str(&format!("OAuth {t}"))
                .context("Некорректный токен")?;
            h.set_sensitive(true);
            headers.insert(header::AUTHORIZATION, h);
        }
        let api_client = || {
            Client::builder()
                .default_headers(headers.clone())
                .user_agent("ymtui/1.0")
                .timeout(Duration::from_secs(20))
                .connect_timeout(Duration::from_secs(8))
        };
        let stream_info_client = || {
            Client::builder()
                .https_only(true)
                .timeout(Duration::from_secs(5))
                .connect_timeout(Duration::from_secs(4))
        };
        Ok(Self {
            http: api_client().build()?,
            direct_http: api_client().no_proxy().build()?,
            direct_since: Mutex::new(None),
            stream_info_http: stream_info_client().build()?,
            stream_info_direct_http: stream_info_client().no_proxy().build()?,
            uid: Mutex::new(None),
            demo,
            liked: Mutex::new(["1".into(), "3".into()].into()),
            responses: Mutex::new(HashMap::new()),
            likes_response: Mutex::new(None),
            likes_fetch: Mutex::new(()),
            tracks_fetch: Mutex::new(()),
            cache_generation: AtomicU64::new(0),
            tracks: Mutex::new(HashMap::new()),
        })
    }
    fn url(path: &str) -> String {
        format!("https://api.music.yandex.net{path}")
    }
    fn prefers_direct(&self) -> bool {
        self.direct_since
            .lock()
            .unwrap()
            .is_some_and(|since| since.elapsed() < Duration::from_secs(30))
    }
    fn api_http(&self) -> &Client {
        if self.prefers_direct() {
            &self.direct_http
        } else {
            &self.http
        }
    }
    fn read_response(&self, request: RequestBuilder) -> Result<Value> {
        Self::response(Ok(self.send_read(request)?))
    }
    fn send_read(&self, request: RequestBuilder) -> Result<Response> {
        let request = request.build().map_err(yandex_request_error)?;
        let retry = request.try_clone();
        let direct = self.prefers_direct();
        let (first, fallback) = if direct {
            (&self.direct_http, &self.http)
        } else {
            (&self.http, &self.direct_http)
        };
        let response = match (first.execute(request), retry) {
            (Err(error), Some(request)) if error.is_connect() => {
                let response = fallback.execute(request);
                if response.is_ok() {
                    // A page may need several requests. Give the failed route time to recover.
                    *self.direct_since.lock().unwrap() = (!direct).then(Instant::now);
                }
                response
            }
            (result, _) => result,
        };
        response.map_err(yandex_request_error)
    }
    fn response(response: reqwest::Result<Response>) -> Result<Value> {
        let response = response.map_err(yandex_request_error)?;
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(crate::accounts::LoginRequired(Mode::Yandex).into());
        }
        if !status.is_success() {
            bail!(match status.as_u16() {
                403 => "Доступ запрещён: проверьте подписку и регион".into(),
                429 => "Слишком много запросов. Повторите позже".into(),
                _ => format!("Ошибка API: HTTP {status}"),
            });
        }
        let v: Value = response.json().map_err(yandex_request_error)?;
        if !v["error"].is_null() {
            bail!("Яндекс Музыка отклонила запрос");
        }
        Ok(v.get("result").cloned().unwrap_or(v))
    }
    fn get(&self, path: &str) -> Result<Value> {
        if path.ends_with("/likes/tracks") {
            // Startup requests the home page and liked IDs concurrently. Share
            // their result instead of downloading the whole library twice.
            let _fetch = self.likes_fetch.lock().unwrap();
            if let Some((_, value)) = &*self.likes_response.lock().unwrap() {
                return Ok(value.clone());
            }
            let generation = self.cache_generation.load(Ordering::Relaxed);
            let value = self.read_response(self.http.get(Self::url(path)))?;
            let mut cached = self.likes_response.lock().unwrap();
            if generation == self.cache_generation.load(Ordering::Relaxed) {
                *cached = Some((Instant::now(), value.clone()));
            }
            return Ok(value);
        }
        if let Some((time, value)) = self.responses.lock().unwrap().get(path)
            && time.elapsed() < Duration::from_secs(60)
        {
            return Ok(value.clone());
        }
        let value = self.read_response(self.http.get(Self::url(path)))?;
        let mut cache = self.responses.lock().unwrap();
        if cache.len() >= 48 {
            cache.clear();
        }
        cache.insert(path.to_string(), (Instant::now(), value.clone()));
        Ok(value)
    }
    pub fn clear_cache(&self) {
        self.cache_generation.fetch_add(1, Ordering::Relaxed);
        *self.likes_response.lock().unwrap() = None;
        self.responses.lock().unwrap().clear();
        self.tracks.lock().unwrap().clear();
    }
    fn post(&self, path: &str, value: Value) -> Result<Value> {
        let result = Self::response(self.api_http().post(Self::url(path)).json(&value).send());
        if path.contains("/likes/") {
            self.clear_cache();
        }
        result
    }
    fn uid(&self) -> Result<String> {
        let mut guard = self.uid.lock().unwrap();
        if let Some(uid) = &*guard {
            return Ok(uid.clone());
        }
        let status = self.get("/account/status")?;
        let uid = string(&status["account"]["uid"]);
        if uid.is_empty() {
            bail!("Не удалось определить аккаунт");
        }
        *guard = Some(uid.clone());
        Ok(uid)
    }
    pub fn resolve_track(&self, id: &str) -> Result<Track> {
        if self.demo {
            return demo_tracks()
                .into_iter()
                .find(|track| track.id == id)
                .context("Трек не найден");
        }
        match self.resolve(vec![id.into()])?.pop() {
            Some(Item::Track(track)) => Ok(track),
            _ => bail!("Трек Яндекс Музыки не найден"),
        }
    }
    fn resolve(&self, ids: Vec<String>) -> Result<Vec<Item>> {
        let _fetch = self.tracks_fetch.lock().unwrap();
        let generation = self.cache_generation.load(Ordering::Relaxed);
        let mut available: HashMap<String, Track> = {
            let cache = self.tracks.lock().unwrap();
            ids.iter()
                .filter_map(|id| cache.get(id).map(|(_, track)| (id.clone(), track.clone())))
                .collect()
        };
        let missing: Vec<_> = ids
            .iter()
            .filter(|id| !available.contains_key(*id))
            .cloned()
            .collect();
        for chunk in missing.chunks(100) {
            let v = self.read_response(
                self.http
                    .post(Self::url("/tracks"))
                    .form(&[("track-ids", chunk.join(","))]),
            )?;
            let mut cache = self.tracks.lock().unwrap();
            for item in track_items(&v) {
                if let Item::Track(track) = item {
                    if generation == self.cache_generation.load(Ordering::Relaxed) {
                        cache.insert(track.id.clone(), (Instant::now(), track.clone()));
                    }
                    available.insert(track.id.clone(), track);
                }
            }
        }
        Ok(ids
            .iter()
            .filter_map(|id| available.get(id).cloned().map(Item::Track))
            .collect())
    }
    pub fn liked_ids(&self) -> Result<HashSet<String>> {
        if self.demo {
            return Ok(self.liked.lock().unwrap().clone());
        }
        let v = self.get(&format!("/users/{}/likes/tracks", self.uid()?))?;
        Ok(list(&v["library"]["tracks"])
            .iter()
            .map(|v| string(&v["id"]))
            .filter(|id| !id.is_empty())
            .collect())
    }
    pub fn page(&self, route: Route) -> Result<Page> {
        if self.demo {
            return self.demo_page(route);
        }
        let mut page = Page::empty(route.clone());
        match route {
            Route::Home => {
                self.uid()?;
                page.title = "Хорошая музыка рядом".into();
                page.description =
                    "Выберите настроение. Откройте любимых исполнителей. Слушайте своё.".into();
                page.items = vec![Item::Station(Station::my_wave())];
                let likes = self.get(&format!("/users/{}/likes/tracks", self.uid()?))?;
                let ids = list(&likes["library"]["tracks"])
                    .iter()
                    .take(24)
                    .map(|v| string(&v["id"]))
                    .filter(|id| !id.is_empty())
                    .collect();
                page.items.extend(self.resolve(ids)?);
            }
            Route::Radio => {
                page.title = "Моя волна и радио".into();
                page.description = "/ Фильтр   [ / ] (х / ъ) Категории   Enter Слушать".into();
                page.items = self.stations()?.into_iter().map(Item::Station).collect();
            }
            Route::Liked => {
                page.title = "Мне нравится".into();
                let v = self.get(&format!("/users/{}/likes/tracks", self.uid()?))?;
                let ids: Vec<_> = list(&v["library"]["tracks"])
                    .iter()
                    .map(|v| string(&v["id"]))
                    .filter(|s| !s.is_empty())
                    .collect();
                page.description = format!("{} любимых треков", ids.len());
                page.items = self.resolve(ids)?;
            }
            Route::Playlists => {
                page.title = "Ваши плейлисты".into();
                let v = self.get(&format!("/users/{}/playlists/list", self.uid()?))?;
                page.items = list(&v)
                    .iter()
                    .map(|v| {
                        Item::Playlist(Playlist {
                            source: crate::model::Mode::Yandex,
                            uid: string(&v["owner"]["uid"]),
                            kind: string(&v["kind"]),
                            title: string(&v["title"]),
                            count: v["trackCount"].as_u64().unwrap_or(0),
                        })
                    })
                    .collect();
            }
            Route::Search(q) => {
                page.title = format!("Поиск: {q}");
                page.description =
                    "Треки, исполнители и альбомы · Enter — открыть · a — исполнитель трека".into();
                let v = self.read_response(self.http.get(Self::url("/search")).query(&[
                    ("text", q.as_str()),
                    ("type", "all"),
                    ("page", "0"),
                ]))?;
                page.items.extend(
                    list(&v["artists"]["results"])
                        .iter()
                        .map(|v| Item::Artist(artist(v))),
                );
                page.items.extend(
                    list(&v["albums"]["results"])
                        .iter()
                        .map(|v| Item::Album(album(v))),
                );
                page.items.extend(track_items(&v["tracks"]["results"]));
            }
            Route::Artist(id) => {
                let v = self.get(&format!("/artists/{id}/brief-info"))?;
                page.title = string(&v["artist"]["name"]);
                let genres = list(&v["artist"]["genres"])
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" · ");
                let about = v["artist"]["description"]["text"].as_str().unwrap_or("");
                page.description = format!(
                    "ИСПОЛНИТЕЛЬ · {genres}\n{about}\nПопулярные треки / альбомы / похожие исполнители · w — радио артиста"
                );
                page.items.extend(track_items(&v["popularTracks"]));
                if page.items.is_empty() {
                    page.items.extend(track_items(&v["topTracks"]));
                }
                if page.items.is_empty() {
                    page.items.extend(track_items(
                        &self.get(&format!("/artists/{id}/tracks?page-size=100"))?["tracks"],
                    ));
                }
                page.items
                    .extend(list(&v["albums"]).iter().map(|v| Item::Album(album(v))));
                page.items.extend(
                    list(&v["similarArtists"])
                        .iter()
                        .map(|v| Item::Artist(artist(v))),
                );
                page.items.insert(
                    0,
                    Item::ArtistTracks(Artist {
                        id,
                        name: page.title.clone(),
                    }),
                );
            }
            Route::ArtistTracks(id) => {
                let v = self.get(&format!("/artists/{id}/brief-info"))?;
                page.title = format!("Все треки · {}", string(&v["artist"]["name"]));
                page.items = self.artist_tracks(&id)?;
                page.description = format!(
                    "{} треков · Enter — слушать · Esc — к артисту",
                    page.items.len()
                );
            }
            Route::Album(id) => {
                let v = self.get(&format!("/albums/{id}/with-tracks"))?;
                page.title = string(&v["title"]);
                page.description = format!("АЛЬБОМ · {} · {} треков", v["year"], v["trackCount"]);
                for volume in list(&v["volumes"]) {
                    for raw in list(volume) {
                        let mut t = track(raw);
                        if t.album.id.is_empty() {
                            t.album = album(&v);
                        }
                        page.items.push(Item::Track(t));
                    }
                }
            }
            Route::Playlist(uid, kind) => {
                let v = self.get(&format!("/users/{uid}/playlists/{kind}"))?;
                page.title = string(&v["title"]);
                page.items = self.resolve(
                    list(&v["tracks"])
                        .iter()
                        .map(|v| string(&v["id"]))
                        .filter(|s| !s.is_empty())
                        .collect(),
                )?;
            }
            Route::MixedLibrary | Route::MixedPlaylist(_) | Route::SpotifyPlaylist(_) => {
                unreachable!("non-Yandex library route")
            }
            Route::Queue => {
                page.title = "Очередь воспроизведения".into();
            }
        }
        Ok(page)
    }
    fn artist_tracks(&self, id: &str) -> Result<Vec<Item>> {
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        let mut page = 0u64;
        loop {
            let v = self.get(&format!("/artists/{id}/tracks?page={page}&page-size=100"))?;
            let tracks = track_items(&v["tracks"]);
            if tracks.is_empty() {
                break;
            }
            let before = items.len();
            items.extend(
                tracks
                    .into_iter()
                    .filter(|item| matches!(item, Item::Track(t) if seen.insert(t.id.clone()))),
            );
            if items.len() == before {
                bail!("Не удалось загрузить все треки: сервер повторил страницу");
            }
            let pager = &v["pager"];
            page += 1;
            if let (Some(total), Some(per_page)) =
                (pager["total"].as_u64(), pager["perPage"].as_u64())
                && per_page > 0
                && page.saturating_mul(per_page) >= total
            {
                break;
            }
        }
        Ok(items)
    }
    fn stations(&self) -> Result<Vec<Station>> {
        let v = self.get("/rotor/stations/list?language=ru")?;
        let mut stations = vec![Station::my_wave()];
        let mut seen: HashSet<String> = [stations[0].id.clone()].into();
        let mut entries = list(&v).to_vec();
        if let Ok(w) = self.get("/rotor/wave/settings") {
            for b in list(&w["blocks"]) {
                entries.extend(list(&b["items"]).iter().cloned());
            }
        }
        for entry in entries {
            let v = entry.get("station").unwrap_or(&entry);
            let kind = string(&v["id"]["type"]);
            let tag = string(&v["id"]["tag"]);
            let id = v["id"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{kind}:{tag}"));
            if id == ":" || id.starts_with("generative:") || !seen.insert(id.clone()) {
                continue;
            }
            let source = format!("{id} {}", string(&v["idForFrom"])).to_lowercase();
            let category = if source.contains("genre") {
                "Жанры"
            } else if source.contains("mood") {
                "Настроения"
            } else if source.contains("activity") || source.contains("occupation") {
                "Занятия"
            } else {
                "Другое"
            };
            stations.push(Station {
                id,
                title: string(&v["name"]),
                category: category.into(),
            });
        }
        Ok(stations)
    }
    pub fn wave(&self, station: &str, session: &str, history: &[String]) -> Result<Wave> {
        if self.demo {
            return Ok(Wave {
                tracks: demo_tracks(),
                session: "demo".into(),
                batch: "demo".into(),
            });
        }
        let v = if session.is_empty() {
            self.post(
                "/rotor/session/new",
                json!({"seeds":[station], "includeTracksInResponse":true}),
            )?
        } else {
            self.post(
                &format!("/rotor/session/{session}/tracks"),
                json!({"queue": history}),
            )?
        };
        if v["unknownSession"].as_bool() == Some(true) {
            bail!("Сессия радио истекла. Откройте станцию заново");
        }
        let tracks = list(&v["sequence"])
            .iter()
            .filter_map(|v| v.get("track"))
            .map(track)
            .collect();
        Ok(Wave {
            tracks,
            session: v["radioSessionId"].as_str().unwrap_or(session).into(),
            batch: string(&v["batchId"]),
        })
    }
    pub fn feedback(
        &self,
        session: &str,
        batch: &str,
        event: &str,
        track_id: &str,
        played: f64,
    ) -> Result<()> {
        if self.demo || session.is_empty() {
            return Ok(());
        }
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis() as u64;
        let mut e = json!({"type":event, "timestamp":timestamp});
        if !track_id.is_empty() {
            e["trackId"] = json!(track_id);
        }
        if event == "skip" || event == "trackFinished" {
            e["totalPlayedSeconds"] = json!(played.max(0.0));
        }
        self.post(
            &format!("/rotor/session/{session}/feedback"),
            json!({"event":e, "batchId":batch, "from":"ymtui"}),
        )?;
        Ok(())
    }
    pub fn set_like(&self, id: &str, liked: bool) -> Result<()> {
        if self.demo {
            let mut set = self.liked.lock().unwrap();
            if liked {
                set.insert(id.into());
            } else {
                set.remove(id);
            }
            return Ok(());
        }
        let _fetch = self.likes_fetch.lock().unwrap();
        Self::response(
            self.api_http()
                .post(Self::url(&format!(
                    "/users/{}/likes/tracks/{}",
                    self.uid()?,
                    if liked { "add-multiple" } else { "remove" }
                )))
                .form(&[("track-ids", id)])
                .send(),
        )?;
        self.update_cached_like(id, liked);
        Ok(())
    }
    fn update_cached_like(&self, id: &str, liked: bool) {
        let mut cache = self.likes_response.lock().unwrap();
        if let Some((_, value)) = cache.as_mut() {
            if let Some(tracks) = value["library"]["tracks"].as_array_mut() {
                tracks.retain(|track| string(&track["id"]) != id);
                if liked {
                    tracks.insert(0, json!({"id": id}));
                }
            } else {
                *cache = None;
            }
        }
    }
    pub fn stream(&self, id: &str) -> Result<AudioStream> {
        if self.demo {
            return Ok(AudioStream {
                urls: vec![format!("demo://{id}")],
                format: "MP3",
            });
        }
        if let Some(stream) = self.file_info(id, "lossless", "flac,flac-mp4,mp3") {
            return Ok(stream);
        }
        self.mp3_stream(id)
    }

    fn file_info(&self, id: &str, quality: &str, codecs: &str) -> Option<AudioStream> {
        // Matches the signed file-info request in MarshalX/yandex-music-api.
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_secs()
            .to_string();
        let signature = sign(
            b"kzqU4XhfCaY6B6JTHODeq5",
            &format!("{timestamp}{id}{quality}{}raw", codecs.replace(',', "")),
            &general_purpose::STANDARD_NO_PAD,
        );
        let request = self
            .http
            .get(Self::url("/get-file-info"))
            .timeout(Duration::from_secs(5))
            .header(
                "X-Yandex-Music-Client",
                "YandexMusicDesktopAppWindows/5.95.0",
            )
            .query(&[
                ("ts", timestamp.as_str()),
                ("trackId", id),
                ("quality", quality),
                ("codecs", codecs),
                ("transports", "raw"),
                ("sign", &signature),
            ]);
        file_info_stream(&self.read_response(request).ok()?)
    }

    pub(crate) fn mp3_stream(&self, id: &str) -> Result<AudioStream> {
        if let Some(stream) = self.file_info(id, "nq", "mp3") {
            return Ok(stream);
        }
        // Download descriptors contain short-lived URLs. Always request fresh ones.
        let v = self.read_response(
            self.http
                .get(Self::url(&format!("/tracks/{id}/download-info")))
                .timeout(Duration::from_secs(5)),
        )?;
        let mut variants: Vec<_> = list(&v)
            .iter()
            .filter(|v| v["codec"] == "mp3" && v["preview"].as_bool() != Some(true))
            .filter_map(|v| {
                let url = https_url(v["downloadInfoUrl"].as_str()?)?;
                Some((v["bitrateInKbps"].as_u64().unwrap_or(0), url))
            })
            .collect();
        variants.sort_by_key(|(bitrate, _)| std::cmp::Reverse(*bitrate));
        let mut error = anyhow!("Нет доступного MP3-потока. Проверьте подписку и регион");
        for (_, url) in variants {
            match self.mp3_url(url) {
                Ok(url) => {
                    return Ok(AudioStream {
                        urls: vec![url],
                        format: "MP3",
                    });
                }
                Err(failure) => error = failure,
            }
        }
        Err(error)
    }

    fn mp3_url(&self, url: reqwest::Url) -> Result<String> {
        // A separate client prevents OAuth credentials from reaching the CDN.
        let (first, fallback) = if self.prefers_direct() {
            (&self.stream_info_direct_http, &self.stream_info_http)
        } else {
            (&self.stream_info_http, &self.stream_info_direct_http)
        };
        let response = match first.get(url.clone()).send() {
            Err(error) if error.is_connect() || error.is_timeout() => fallback.get(url).send(),
            result => result,
        };
        let xml = response
            .and_then(Response::error_for_status)
            .and_then(Response::text)
            .map_err(|error| {
                let reason = if let Some(status) = error.status() {
                    format!("HTTP {status}")
                } else if error.is_timeout() {
                    "сервер не ответил вовремя".into()
                } else {
                    "сбой соединения с сервером".into()
                };
                anyhow!("Не удалось получить ссылку на MP3: {reason}")
            })?;
        direct_link(&xml).context("Не удалось прочитать адрес MP3 в ответе аудиосервера")
    }

    pub fn lyrics(&self, id: &str) -> Result<Option<Lyrics>> {
        let lrc = self.lyrics_body(id, "LRC");
        if let Ok(Some(body)) = &lrc
            && let Some(lyrics) = Lyrics::lrc(body)
        {
            return Ok(Some(lyrics));
        }
        match self.lyrics_body(id, "TEXT") {
            Ok(Some(body)) => Ok(Lyrics::plain(&body)),
            Ok(None) => lrc.map(|_| None),
            Err(error) => Err(error),
        }
    }

    fn lyrics_body(&self, id: &str, format: &str) -> Result<Option<String>> {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_secs()
            .to_string();
        let track_id = id.split(':').next().unwrap_or(id);
        let signature = sign(
            b"p93jhgh689SBReK6ghtw62",
            &format!("{track_id}{timestamp}"),
            &general_purpose::STANDARD,
        );
        let path = format!("/tracks/{id}/lyrics");
        let response = self.send_read(
            self.http
                .get(Self::url(&path))
                .header("X-Yandex-Music-Client", "YandexMusicAndroid/24023621")
                .query(&[
                    ("format", format),
                    ("timeStamp", timestamp.as_str()),
                    ("sign", &signature),
                ]),
        )?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let json = Self::response(Ok(response))?;
        let Some(url) = json["downloadUrl"].as_str().and_then(https_url) else {
            return Ok(None);
        };
        let mut text = String::new();
        const LIMIT: u64 = 512 * 1024;
        self.stream_info_http
            .get(url)
            .send()
            .and_then(Response::error_for_status)
            .map_err(yandex_request_error)?
            .take(LIMIT + 1)
            .read_to_string(&mut text)
            .context("Не удалось прочитать текст песни")?;
        if text.len() as u64 > LIMIT {
            bail!("Текст песни слишком большой");
        }
        Ok(Some(text))
    }
    fn demo_page(&self, route: Route) -> Result<Page> {
        let tracks = demo_tracks();
        let mut p = Page::empty(route.clone());
        match route {
            Route::Home => {
                p.title = "Ваша музыка. Ваш ритм.".into();
                p.description = "Добро пожаловать домой\nНовые открытия, знакомые голоса и музыка для этого момента.".into();
                p.items.push(Item::Station(Station::my_wave()));
                p.items.extend(tracks.into_iter().map(Item::Track));
            }
            Route::Radio => {
                p.title = "Моя волна и радио".into();
                p.description = "Музыка под ваше настроение · / фильтр · [ ] категория".into();
                p.items.push(Item::Station(Station::my_wave()));
                for (id, name, category) in [
                    ("genre:rock", "Рок", "Жанры"),
                    ("genre:jazz", "Джаз", "Жанры"),
                    ("genre:electronic", "Электроника", "Жанры"),
                    ("mood:calm", "Спокойное", "Настроения"),
                    ("mood:fun", "Весёлое", "Настроения"),
                    ("activity:focus", "Концентрация", "Занятия"),
                    ("activity:workout", "Тренировка", "Занятия"),
                ] {
                    p.items.push(Item::Station(Station {
                        id: id.into(),
                        title: name.into(),
                        category: category.into(),
                    }));
                }
            }
            Route::Liked => {
                p.title = "Мне нравится".into();
                p.items = tracks
                    .into_iter()
                    .filter(|t| self.liked.lock().unwrap().contains(&t.id))
                    .map(Item::Track)
                    .collect();
            }
            Route::Playlists => {
                p.title = "Ваши плейлисты".into();
                for (kind, title) in [("1", "Night Drive"), ("2", "Chill & Focus")] {
                    p.items.push(Item::Playlist(Playlist {
                        source: crate::model::Mode::Yandex,
                        uid: "demo".into(),
                        kind: kind.into(),
                        title: title.into(),
                        count: 6,
                    }));
                }
            }
            Route::Search(q) => {
                p.title = format!("Поиск: {q}");
                let needle = normalized(&q);
                let mut seen = HashSet::new();
                for t in &tracks {
                    for a in &t.artists {
                        if normalized(&a.name).contains(&needle) && seen.insert(a.id.clone()) {
                            p.items.push(Item::Artist(a.clone()));
                        }
                    }
                }
                p.items.extend(
                    tracks
                        .into_iter()
                        .filter(|t| {
                            normalized(&format!("{} {} {}", t.title, t.artist(), t.album.title))
                                .contains(&needle)
                        })
                        .map(Item::Track),
                );
            }
            Route::Artist(id) | Route::ArtistTracks(id) => {
                let a = tracks
                    .iter()
                    .flat_map(|t| &t.artists)
                    .find(|a| a.id == id)
                    .cloned()
                    .context("Исполнитель не найден")?;
                if matches!(p.route, Route::ArtistTracks(_)) {
                    p.title = format!("Все треки · {}", a.name);
                    p.items = tracks
                        .into_iter()
                        .filter(|t| t.artists.iter().any(|a| a.id == id))
                        .map(Item::Track)
                        .collect();
                    p.description = format!(
                        "{} треков · Enter — слушать · Esc — к артисту",
                        p.items.len()
                    );
                    return Ok(p);
                }
                p.title = a.name.clone();
                p.items.push(Item::ArtistTracks(a));
                p.description = "ИСПОЛНИТЕЛЬ · Electronic · Indie\nНочные маршруты и тёплый аналоговый звук.\nПопулярные треки / дискография / похожие исполнители · w — радио".into();
                let own: Vec<_> = tracks
                    .iter()
                    .filter(|t| t.artists.iter().any(|a| a.id == id))
                    .cloned()
                    .collect();
                p.items.extend(own.iter().cloned().map(Item::Track));
                let mut seen = HashSet::new();
                for t in own {
                    if seen.insert(t.album.id.clone()) {
                        p.items.push(Item::Album(t.album));
                    }
                }
                let mut seen = HashSet::new();
                for t in tracks {
                    for a in t.artists {
                        if a.id != id && seen.insert(a.id.clone()) {
                            p.items.push(Item::Artist(a));
                        }
                    }
                }
            }
            Route::Album(id) => {
                let a = tracks
                    .iter()
                    .find(|t| t.album.id == id)
                    .context("Альбом не найден")?
                    .album
                    .clone();
                p.title = a.title;
                p.description = format!("АЛЬБОМ · {}", a.year);
                p.items = tracks
                    .into_iter()
                    .filter(|t| t.album.id == id)
                    .map(Item::Track)
                    .collect();
            }
            Route::Playlist(_, kind) => {
                p.title = if kind == "1" {
                    "Night Drive"
                } else {
                    "Chill & Focus"
                }
                .into();
                p.items = tracks
                    .into_iter()
                    .skip(if kind == "1" { 0 } else { 6 })
                    .take(6)
                    .map(Item::Track)
                    .collect();
            }
            Route::MixedLibrary | Route::MixedPlaylist(_) | Route::SpotifyPlaylist(_) => {
                unreachable!("non-Yandex library route")
            }
            Route::Queue => {
                p.title = "Очередь воспроизведения".into();
            }
        }
        Ok(p)
    }
}
fn direct_link(xml: &str) -> Result<String> {
    let doc = roxmltree::Document::parse(xml)?;
    let field = |name| {
        doc.descendants()
            .find(|n| n.has_tag_name(name))
            .and_then(|n| n.text())
            .context("Неполный ответ аудиосервера")
    };
    let host = field("host")?;
    let path = field("path")?;
    let ts = field("ts")?;
    let salt = field("s")?;
    if !path.starts_with('/') || host.contains(['/', '@', ':']) {
        bail!("Некорректный адрес аудиосервера");
    }
    let sign = md5::compute(format!("XGRlBW9FXlekgbPrRHuSiA{}{salt}", &path[1..]));
    https_url(&format!("https://{host}/get-mp3/{sign:x}/{ts}{path}"))
        .map(String::from)
        .context("Некорректный адрес аудиосервера")
}
pub fn demo_tracks() -> Vec<Track> {
    [
        ("Midnight Transit", "Aster City", "Night Signals", 223),
        ("Your Frequency", "Northern Light", "Afterhours", 198),
        ("Signal From Home", "Memory Arcade", "Blue Hour", 251),
        ("Glass Skyline", "Parallel Echo", "Neon Air", 185),
        ("Ocean in Binary", "Null Sunset", "Late Broadcast", 244),
        ("Slow Motion", "Sunday Radio", "Blue Hour", 201),
        ("Over the Rooftops", "Northern Light", "Afterhours", 179),
        ("Paper Planets", "Memory Arcade", "Orbit", 238),
        ("Echoes of Dawn", "Aster City", "Night Signals", 256),
        ("Low Orbit", "Parallel Echo", "Neon Air", 211),
        ("Sleepless", "Sunday Radio", "Late Broadcast", 193),
        ("First Train", "Null Sunset", "Orbit", 218),
    ]
    .iter()
    .enumerate()
    .map(|(i, (title, name, record, secs))| Track {
        source: crate::model::Mode::Yandex,
        id: (i + 1).to_string(),
        title: (*title).into(),
        artists: vec![Artist {
            id: name.replace(' ', "-").to_lowercase(),
            name: (*name).into(),
        }],
        album: Album {
            id: record.replace(' ', "-").to_lowercase(),
            title: (*record).into(),
            year: 2026,
        },
        duration_ms: secs * 1000,
        cover: String::new(),
    })
    .collect()
}

pub fn login() -> Result<()> {
    crate::config::login_yandex(&crate::config::dir(), || {
        login_device(&tokio_util::sync::CancellationToken::new(), |code| {
            println!(
                "Откройте {}\nКод: {}\nОжидание входа… Ctrl+C — отмена",
                code.url, code.code
            );
        })
    })?;
    println!("Вход выполнен. Запустите ymtui.");
    Ok(())
}

pub struct DeviceCode {
    pub url: String,
    pub code: String,
}

pub fn login_device(
    cancel: &tokio_util::sync::CancellationToken,
    show_code: impl FnOnce(DeviceCode),
) -> Result<String> {
    let http = Client::builder().timeout(Duration::from_secs(20)).build()?;
    let client_id = "23cabbbdc6cd418abb4b39c32c41195d";
    let code: Value = http
        .post("https://oauth.yandex.ru/device/code")
        .form(&[
            ("client_id", client_id),
            ("device_name", "YaMusic TUI Rust"),
        ])
        .send()?
        .error_for_status()?
        .json()?;
    let device = code["device_code"]
        .as_str()
        .context("Не удалось получить код устройства")?;
    let url = code["verification_uri"]
        .as_str()
        .or(code["verification_url"].as_str())
        .unwrap_or("https://oauth.yandex.ru/device");
    show_code(DeviceCode {
        url: url.to_owned(),
        code: code["user_code"]
            .as_str()
            .context("Яндекс не выдал код входа")?
            .to_owned(),
    });
    let deadline =
        Instant::now() + Duration::from_secs(code["expires_in"].as_u64().unwrap_or(300).min(1800));
    let mut interval = code["interval"].as_u64().unwrap_or(5).clamp(1, 60);
    while Instant::now() < deadline {
        let next = (Instant::now() + Duration::from_secs(interval)).min(deadline);
        while Instant::now() < next && !cancel.is_cancelled() {
            std::thread::sleep(
                next.saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(100)),
            );
        }
        if cancel.is_cancelled() {
            bail!("Вход отменён");
        }
        if Instant::now() >= deadline {
            break;
        }
        let v: Value = http
            .post("https://oauth.yandex.ru/token")
            .form(&[
                ("grant_type", "device_code"),
                ("code", device),
                ("client_id", client_id),
                ("client_secret", "53bc75238f0c4d08a118e51fe9203300"),
            ])
            .send()?
            .json()?;
        if let Some(token) = v["access_token"].as_str() {
            return Ok(token.to_owned());
        }
        match v["error"].as_str() {
            Some("authorization_pending") => (),
            Some("slow_down") => interval = (interval + 5).min(60),
            _ => bail!("Вход отклонён или код истёк. Запросите новый код"),
        }
    }
    bail!("Время ожидания входа истекло")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_read_falls_back_when_proxy_connection_fails() {
        use std::{
            io::{BufRead, BufReader, Write},
            net::TcpListener,
        };

        let closed_proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_address = closed_proxy.local_addr().unwrap();
        drop(closed_proxy);

        let mut backend = Backend::new(Some("test-token"), false).unwrap();
        backend.http = Client::builder()
            .proxy(reqwest::Proxy::all(format!("http://{proxy_address}")).unwrap())
            .connect_timeout(Duration::from_secs(2))
            .build()
            .unwrap();

        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/tracks", server.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = BufReader::new(&stream).lines();
            assert_eq!(request.next().unwrap().unwrap(), "GET /tracks HTTP/1.1");
            assert!(
                request
                    .map(Result::unwrap)
                    .take_while(|line| !line.is_empty())
                    .any(|line| line.eq_ignore_ascii_case("authorization: OAuth test-token"))
            );
            let body = r#"{"result":["track"]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let result = backend.read_response(backend.http.get(url)).unwrap();
        assert_eq!(result, json!(["track"]));
        assert!(backend.prefers_direct());
        handle.join().unwrap();
    }
    #[test]
    fn track_cache_preserves_requested_order_without_network() {
        let backend = Backend::new(None, false).unwrap();
        let tracks = demo_tracks();
        for track in &tracks {
            backend
                .tracks
                .lock()
                .unwrap()
                .insert(track.id.clone(), (Instant::now(), track.clone()));
        }
        let ids = vec![
            tracks[1].id.clone(),
            tracks[0].id.clone(),
            tracks[1].id.clone(),
        ];
        let result = backend.resolve(ids.clone()).unwrap();
        let resolved: Vec<_> = result
            .into_iter()
            .filter_map(|item| {
                if let Item::Track(t) = item {
                    Some(t.id)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(resolved, ids);
    }
    #[test]
    fn liked_library_survives_old_ttl_and_updates_without_network() {
        let backend = Backend::new(None, false).unwrap();
        *backend.uid.lock().unwrap() = Some("test".into());
        let old = Instant::now() - Duration::from_secs(3600);
        let tracks = demo_tracks();
        *backend.likes_response.lock().unwrap() = Some((
            old,
            json!({
                "library": {"tracks": [{"id": tracks[0].id}, {"id": tracks[1].id}]}
            }),
        ));
        for track in &tracks {
            backend
                .tracks
                .lock()
                .unwrap()
                .insert(track.id.clone(), (old, track.clone()));
        }
        for _ in 0..2 {
            let page = backend.page(Route::Liked).unwrap();
            assert_eq!(page.items.len(), 2);
            assert_eq!(page.items[0].title(), tracks[0].title);
        }
        backend.update_cached_like(&tracks[0].id, false);
        backend.update_cached_like(&tracks[2].id, true);
        backend.update_cached_like(&tracks[2].id, true);
        let page = backend.page(Route::Liked).unwrap();
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].title(), tracks[2].title);
        let ids = backend.liked_ids().unwrap();
        assert!(!ids.contains(&tracks[0].id));
        assert!(ids.contains(&tracks[2].id));
    }
    #[test]
    fn refresh_clears_all_caches_without_waiting_for_network_lock() {
        let backend = Backend::new(None, false).unwrap();
        *backend.likes_response.lock().unwrap() =
            Some((Instant::now(), json!({"library":{"tracks":[]}})));
        assert!(backend.get("/users/test/likes/tracks").is_ok());
        let _network = backend.likes_fetch.lock().unwrap();
        backend.clear_cache();
        assert!(backend.likes_response.lock().unwrap().is_none());
        assert_eq!(backend.cache_generation.load(Ordering::Relaxed), 1);
    }
    #[test]
    fn numeric_ids_and_collaborators_survive() {
        let t = track(
            &json!({"id":42,"title":"X","artists":[{"id":1,"name":"A"},{"id":"2","name":"B"}],"albums":[{"id":3,"title":"LP"}],"durationMs":120000}),
        );
        assert_eq!(t.id, "42");
        assert_eq!(t.artist(), "A, B");
        assert_eq!(t.album.id, "3");
    }
    #[test]
    fn demo_artist_album_navigation() {
        let b = Backend::new(None, true).unwrap();
        let p = b.page(Route::Artist("aster-city".into())).unwrap();
        assert_eq!(p.title, "Aster City");
        assert!(p.items.iter().any(|i| matches!(i, Item::Album(_))));
        let p = b.page(Route::Album("night-signals".into())).unwrap();
        assert_eq!(p.items.len(), 2);
    }
    #[test]
    fn stream_signature() {
        let url=direct_link("<download-info><host>cdn.yandex.net</host><path>/abc</path><ts>123</ts><s>salt</s></download-info>").unwrap();
        let sig = md5::compute("XGRlBW9FXlekgbPrRHuSiAabcsalt");
        assert_eq!(
            url,
            format!("https://cdn.yandex.net/get-mp3/{sig:x}/123/abc")
        );
        assert!(direct_link("<x/>").is_err());
    }

    #[test]
    fn file_info_distinguishes_flac_mp3_and_unsupported_streams() {
        let mut response = json!({"downloadInfo": {
            "codec": "flac",
            "quality": "lossless",
            "transport": "raw",
            "url": "https://example.com/audio.flac",
            "urls": [
                "http://example.com/insecure.flac",
                "https://example.com/audio.flac",
                "https://user@example.com/audio.flac",
                "https://mirror.example.com/audio.flac"
            ]
        }});
        let stream = file_info_stream(&response).unwrap();
        assert_eq!(stream.format, "FLAC");
        assert_eq!(
            stream.urls,
            [
                "https://example.com/audio.flac",
                "https://mirror.example.com/audio.flac"
            ]
        );

        response["downloadInfo"]["codec"] = json!("flac-mp4");
        assert_eq!(file_info_stream(&response).unwrap().format, "FLAC");
        response["downloadInfo"]["codec"] = json!("mp3");
        response["downloadInfo"]["quality"] = json!("hq");
        response["downloadInfo"]["url"] = json!("https://example.com/audio.mp3");
        response["downloadInfo"]["urls"] = json!([]);
        assert_eq!(file_info_stream(&response).unwrap().format, "MP3");
        response["downloadInfo"]["transport"] = json!("encraw");
        assert!(file_info_stream(&response).is_none());
        assert!(file_info_stream(&json!({})).is_none());
    }
}
