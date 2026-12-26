use crate::lyrics::{LyricLine, Lyrics};
use crate::model::{Album, Artist, Item, Mode, Page, Playlist, Route, Track};
use anyhow::{Context, Result, bail};
use hyper_util::client::proxy::matcher::Matcher;
use librespot_core::{
    Session, SessionConfig, SpotifyId, SpotifyUri, authentication::Credentials, cache::Cache,
    error::ErrorKind,
};
use librespot_metadata::Metadata;
use librespot_protocol::playlist4_external::SelectedListContent;
use protobuf::Message;
use std::{
    fs,
    io::{Read, Seek, Write},
    path::PathBuf,
    time::Duration,
};

mod login;

fn dir() -> PathBuf {
    crate::config::dir().join("spotify")
}

pub fn connected() -> bool {
    dir().join("credentials.json").is_file()
}

fn session_config() -> Result<SessionConfig> {
    let dir = dir();
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dir)?;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("device-id"))?;
    file.lock()?;
    let mut device_id = String::new();
    file.read_to_string(&mut device_id)?;
    if device_id.len() != 40 || !device_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        device_id = rand::random::<[u8; 20]>()
            .into_iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        file.rewind()?;
        file.set_len(0)?;
        file.write_all(device_id.as_bytes())?;
    }
    Ok(SessionConfig {
        device_id,
        ..SessionConfig::default()
    })
}

pub fn login(
    cancel: &tokio_util::sync::CancellationToken,
    code_received: impl FnOnce(),
) -> Result<crate::accounts::Session> {
    let config = session_config()?;
    let token = login::access_token(&config.client_id, cancel, code_received)?;
    runtime()?.block_on(async move {
        let temporary = tempfile::tempdir()?;
        let cache = Cache::new(Some(temporary.path()), None, None, None)?;
        tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("Вход отменён"),
            result = connect(config, cache.clone(), Credentials::with_access_token(token), true) => { result?; },
        }
        let credentials = cache
            .credentials()
            .context("Не удалось сохранить сессию Spotify")?;
        Ok(crate::accounts::Session::Spotify(serde_json::to_value(
            credentials,
        )?))
    })
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}

async fn connect(
    mut config: SessionConfig,
    cache: Cache,
    credentials: Credentials,
    store: bool,
) -> Result<Session> {
    let proxy = session_proxy(&Matcher::from_system());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(24);
    // librespot tries port 4070 first. If the network silently drops those packets,
    // its internal retries can use up our deadline before a connection on 443 completes.
    let direct = [(None, Some(443)), (None, config.ap_port)];
    let proxied = proxy.map(|proxy| (Some(proxy), Some(443)));
    for (proxy, port) in proxied.into_iter().chain(direct) {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let attempt_deadline = deadline.min(now + Duration::from_secs(12));
        config.proxy = proxy;
        config.ap_port = port;
        let session = Session::new(config.clone(), Some(cache.clone()));
        match tokio::time::timeout_at(
            attempt_deadline,
            session.connect(credentials.clone(), store),
        )
        .await
        {
            Ok(Ok(())) => return Ok(session),
            Ok(Err(error)) => {
                if let Some(error) = account_rejection(&error, store) {
                    return Err(error);
                }
            }
            Err(_) => (),
        }
    }
    bail!("Не удалось подключиться к серверу Spotify. Проверьте соединение и повторите попытку.")
}

fn account_rejection(error: &librespot_core::Error, signing_in: bool) -> Option<anyhow::Error> {
    match error.kind {
        ErrorKind::Unauthenticated => (),
        ErrorKind::PermissionDenied if !error.error.is::<std::io::Error>() => (),
        _ => return None,
    }
    // librespot 0.8 keeps the access-point authentication error type private.
    let detail = error.error.to_string();
    let message = match detail.strip_prefix("Login failed with reason: ") {
        Some("Try another access point") => return None,
        Some("Premium account required") => {
            "Spotify сообщил, что для этой сессии требуется Premium. Проверьте тариф аккаунта."
        }
        Some("Travel restriction") => {
            "Spotify отклонил вход из-за ограничения по региону аккаунта."
        }
        Some("Extra verification required") => {
            "Spotify требует дополнительной проверки аккаунта. Откройте настройки аккаунта в браузере."
        }
        Some("Account exists") => "Spotify вернул ошибку «Аккаунт уже существует» при входе.",
        Some("Invalid app key" | "Application banned") => {
            "Spotify отклонил авторизацию клиента ymtui."
        }
        Some("Protocol error" | "Bad connection ID") => {
            "Spotify сообщил об ошибке протокола при входе."
        }
        _ if !signing_in => return Some(crate::accounts::LoginRequired(Mode::Spotify).into()),
        Some("Bad credentials" | "Could not validate credentials") => {
            "Spotify не принял токен входа. Повторите вход в браузере."
        }
        _ => "Spotify отклонил сессию после входа в браузере.",
    };
    Some(anyhow::Error::msg(message))
}

fn session_proxy(matcher: &Matcher) -> Option<reqwest::Url> {
    let resolver = "https://apresolve.spotify.com".parse().ok()?;
    let proxy = matcher.intercept(&resolver)?;
    let url = reqwest::Url::parse(&proxy.uri().to_string()).ok()?;
    // librespot's access-point tunnel supports plain HTTP CONNECT without proxy authentication.
    (url.scheme() == "http" && proxy.basic_auth().is_none() && proxy.raw_auth().is_none())
        .then_some(url)
}

pub async fn session() -> Result<Session> {
    if !connected() {
        return Err(crate::accounts::LoginRequired(Mode::Spotify).into());
    }
    let cache = Cache::new(Some(dir()), None, None, None)?;
    let credentials = cache
        .credentials()
        .ok_or(crate::accounts::LoginRequired(Mode::Spotify))?;
    connect(session_config()?, cache, credentials, false).await
}

async fn load_track(session: &Session, uri: &SpotifyUri) -> Result<Track> {
    let track = librespot_metadata::Track::get(session, uri).await?;
    let cover = track
        .album
        .covers
        .iter()
        .filter(|image| image.id.0 != [0; 20])
        .max_by_key(|image| image.width)
        .and_then(|image| image.id.to_base16().ok())
        .map(|id| format!("https://i.scdn.co/image/{id}"))
        .unwrap_or_default();
    Ok(Track {
        source: Mode::Spotify,
        id: track.id.to_id()?,
        title: track.name,
        artists: track
            .artists
            .iter()
            .map(|artist| Artist {
                id: String::new(),
                name: artist.name.clone(),
            })
            .collect(),
        album: Album {
            id: String::new(),
            title: track.album.name,
            year: 0,
        },
        duration_ms: track.duration.max(0) as u64,
        cover,
    })
}

pub fn track(id: &str) -> Result<Track> {
    runtime()?.block_on(async {
        let uri = SpotifyUri::from_uri(&format!("spotify:track:{id}"))?;
        let session = session().await?;
        tokio::time::timeout(Duration::from_secs(12), load_track(&session, &uri))
            .await
            .context("Данные трека Spotify не получены вовремя")?
    })
}

pub fn lyrics(id: &str) -> Result<Option<Lyrics>> {
    runtime()?.block_on(async {
        let id = SpotifyId::from_base62(id)?;
        let session = session().await?;
        let response =
            tokio::time::timeout(Duration::from_secs(12), session.spclient().get_lyrics(&id))
                .await
                .context("Текст Spotify не получен вовремя")?;
        let body = match response {
            Ok(body) => body,
            Err(error) if error.kind == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let json: serde_json::Value = serde_json::from_slice(&body)?;
        Ok(parse_lyrics(&json["lyrics"]))
    })
}

fn parse_lyrics(value: &serde_json::Value) -> Option<Lyrics> {
    let timed = matches!(
        value["syncType"].as_str(),
        Some("LINE_SYNCED" | "SYLLABLE_SYNCED")
    );
    let lines = value["lines"]
        .as_array()?
        .iter()
        .filter_map(|line| {
            let text = line["words"].as_str()?.to_owned();
            let timestamp = &line["startTimeMs"];
            let start_ms = timestamp
                .as_u64()
                .or_else(|| timestamp.as_str()?.parse().ok());
            Some((text, start_ms))
        })
        .collect::<Vec<_>>();
    let timed = timed && lines.iter().all(|(_, start_ms)| start_ms.is_some());
    Lyrics::new(
        lines
            .into_iter()
            .map(|(text, start_ms)| LyricLine {
                text,
                start_ms: start_ms.unwrap_or_default(),
            })
            .collect(),
        timed,
    )
}

pub fn page(route: Route) -> Result<Page> {
    let mut page = Page::empty(route.clone());
    page.title = "Spotify".into();
    page.description = if connected() {
        "librespot · / — поиск или прямая ссылка на трек · i — вход · g — гайд".into()
    } else {
        "i — войти в Spotify через браузер · g — гайд".into()
    };
    let query = match &route {
        Route::Search(query) => query,
        Route::Playlists | Route::SpotifyPlaylist(_) => return playlist_page(page),
        Route::Home => return Ok(page),
        _ => {
            page.description =
                "Этот раздел Spotify пока недоступен. / — поиск или ссылка на трек.".into();
            return Ok(page);
        }
    };
    let items = runtime()?.block_on(async {
        tokio::time::timeout(Duration::from_secs(30), async {
            let session = session().await?;
            let mut ids = Vec::new();
            if let Ok(track) = crate::mixed::track_from_link(query)
                && track.source == Mode::Spotify
            {
                ids.push(SpotifyUri::from_uri(&format!(
                    "spotify:track:{}",
                    track.id
                ))?);
            } else if let Ok(uri @ SpotifyUri::Track { .. }) = SpotifyUri::from_uri(query.trim()) {
                ids.push(uri);
            } else {
                let query = query.split_whitespace().collect::<Vec<_>>().join(" ");
                let query =
                    reqwest::Url::parse_with_params("https://open.spotify.com", [("q", &query)])?;
                let query = query.query().unwrap_or("q=").trim_start_matches("q=");
                let context = session
                    .spclient()
                    .get_context(&format!("spotify:search:{query}"))
                    .await
                    .context(
                        "Поиск Spotify недоступен. Попробуйте вставить прямую ссылку на трек",
                    )?;
                ids.extend(
                    context
                        .pages
                        .iter()
                        .flat_map(|page| &page.tracks)
                        .filter_map(|track| match SpotifyUri::from_uri(track.uri()).ok()? {
                            uri @ SpotifyUri::Track { .. } => Some(uri),
                            _ => None,
                        })
                        .take(20),
                );
            }
            let mut items = Vec::new();
            for id in &ids {
                items.push(Item::Track(load_track(&session, id).await?));
            }
            Ok::<_, anyhow::Error>(items)
        })
        .await
        .context("Spotify не ответил вовремя")?
    })?;
    page.items = items;
    page.title = format!("Spotify · {query}");
    if page.items.is_empty() {
        page.description =
            "librespot не вернул треки. Попробуйте вставить прямую ссылку Spotify.".into();
    }
    Ok(page)
}

fn playlist_page(mut page: Page) -> Result<Page> {
    runtime()?.block_on(async {
        tokio::time::timeout(Duration::from_secs(30), async {
            let session = session().await?;
            if let Route::SpotifyPlaylist(uri) = &page.route {
                let SpotifyUri::Playlist { id, .. } = SpotifyUri::from_uri(uri)? else {
                    bail!("Неверный адрес плейлиста Spotify");
                };
                let data = session.spclient().get_playlist(&id).await?;
                let playlist = SelectedListContent::parse_from_bytes(&data)?;
                page.title = playlist.attributes.name().to_owned();
                page.description = "Spotify · m — сохранить трек в смешанном плейлисте".into();
                let ids = playlist.contents.items.iter().filter_map(|item| {
                    match SpotifyUri::from_uri(item.uri()).ok()? {
                        uri @ SpotifyUri::Track { .. } => Some(uri),
                        _ => None,
                    }
                });
                page.items = load_items(&session, ids.take(50)).await;
            } else {
                let data = session.spclient().get_rootlist(0, Some(100)).await?;
                let root = SelectedListContent::parse_from_bytes(&data)?;
                page.title = "Плейлисты Spotify".into();
                page.description = "Spotify · Enter — открыть плейлист".into();
                page.items = root
                    .contents
                    .items
                    .iter()
                    .enumerate()
                    .filter_map(|(index, item)| {
                        let uri @ SpotifyUri::Playlist { .. } =
                            SpotifyUri::from_uri(item.uri()).ok()?
                        else {
                            return None;
                        };
                        let meta = root.contents.meta_items.get(index);
                        let title = meta
                            .map(|meta| meta.attributes.name())
                            .filter(|name| !name.is_empty())
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("Плейлист {}", index + 1));
                        Some(Item::Playlist(Playlist {
                            source: Mode::Spotify,
                            uid: String::new(),
                            kind: uri.to_uri().ok()?,
                            title,
                            count: meta.map_or(0, |meta| meta.length().max(0) as u64),
                        }))
                    })
                    .collect();
            }
            Ok(page)
        })
        .await
        .context("Не удалось загрузить плейлисты Spotify вовремя")?
    })
}

async fn load_items(session: &Session, ids: impl Iterator<Item = SpotifyUri>) -> Vec<Item> {
    let mut tasks = tokio::task::JoinSet::new();
    for (index, uri) in ids.enumerate() {
        let session = session.clone();
        tasks.spawn(async move { load_track(&session, &uri).await.map(|track| (index, track)) });
    }
    let mut results = Vec::new();
    while let Some(result) = tasks.join_next().await {
        if let Ok(Ok(value)) = result {
            results.push(value);
        }
    }
    results.sort_by_key(|(index, _)| *index);
    results
        .into_iter()
        .map(|(_, track)| Item::Track(track))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spotify_account_rejections_distinguish_policy_credentials_and_retry() {
        let rejection = |reason: &str| {
            librespot_core::Error::permission_denied(format!("Login failed with reason: {reason}"))
        };
        for signing_in in [true, false] {
            assert!(
                account_rejection(&rejection("Premium account required"), signing_in)
                    .unwrap()
                    .to_string()
                    .contains("Premium")
            );
            assert!(
                account_rejection(&rejection("Travel restriction"), signing_in)
                    .unwrap()
                    .to_string()
                    .contains("регион")
            );
            assert!(
                account_rejection(&rejection("Try another access point"), signing_in).is_none()
            );
        }
        assert!(
            account_rejection(&rejection("Bad credentials"), false)
                .unwrap()
                .is::<crate::accounts::LoginRequired>()
        );
        let socket_error = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert!(account_rejection(&socket_error.into(), true).is_none());
    }

    #[test]
    fn session_proxy_matches_spotify_and_requires_plain_http_connect() {
        let proxy = "http://127.0.0.1:2081";
        let matcher = Matcher::builder().https(proxy).build();
        assert_eq!(
            session_proxy(&matcher),
            Some(reqwest::Url::parse(proxy).unwrap())
        );

        let bypass = Matcher::builder().https(proxy).no(".spotify.com").build();
        assert!(session_proxy(&bypass).is_none());

        for unsupported in [
            "https://127.0.0.1:2081",
            "socks5://127.0.0.1:2081",
            "http://user:password@127.0.0.1:2081",
        ] {
            let matcher = Matcher::builder().https(unsupported).build();
            assert!(session_proxy(&matcher).is_none());
        }
    }
}
