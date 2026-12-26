//! Opt-in loopback HTTP adapter. The player and all queue mutation stay on
//! the terminal thread; HTTP handlers never touch account/session objects.
use crate::{
    app::App,
    audio::MAX_VOLUME,
    model::{Mode, Track},
};
use anyhow::{Context, Result, ensure};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode as Status,
    body::{Bytes, Incoming},
    header,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use image::DynamicImage;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    fs,
    io::{Cursor, Write},
    net::{Ipv4Addr, TcpListener},
    path::Path,
    sync::Arc,
    thread,
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex, Semaphore, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

const CONNECTIONS: usize = 8;
const BODY_LIMIT: usize = 4096;
const DISPATCH_TIMEOUT: Duration = Duration::from_secs(2);
pub const PORT: u16 = 17867;
const TOKEN_FILE: &str = "control.token";

#[derive(Debug)]
pub(crate) enum Command {
    State,
    Queue,
    Lyrics,
    Cover,
    Play(Track),
    Pause,
    Resume,
    Previous,
    Next,
    Seek(u64),
    Volume(f64),
}

pub(crate) enum Answer {
    State(Value),
    Queue(Value),
    Lyrics(Value),
    Cover(Arc<DynamicImage>),
    Pending,
}
pub(crate) type Reply = std::result::Result<Answer, (Status, &'static str)>;

struct Call {
    command: Command,
    reply: oneshot::Sender<Reply>,
}
type ResponseBody = Response<Full<Bytes>>;
type ArtCache = Mutex<Option<(Arc<DynamicImage>, Bytes)>>;

struct Bridge {
    host: String,
    authorization: String,
    tx: mpsc::Sender<Call>,
    artwork: ArtCache,
}
pub struct Server {
    rx: mpsc::Receiver<Call>,
    shutdown: CancellationToken,
    worker: Option<thread::JoinHandle<()>>,
    #[cfg(test)]
    pub(crate) port: u16,
}

// Never reuse a provider credential. Publish a complete new key atomically
// (NamedTempFile creates a private file), with no overwrite on a startup race.
fn token(dir: &Path) -> Result<String> {
    let path = dir.join(TOKEN_FILE);
    if !path.try_exists()? {
        fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        let secret = rand::random::<[u8; 32]>();
        for byte in secret {
            write!(file, "{byte:02x}")?;
        }
        file.as_file().sync_all()?;
        if let Err(e) = file.persist_noclobber(&path)
            && e.error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(e.error.into());
        }
    }
    let metadata = fs::symlink_metadata(&path)?;
    ensure!(
        metadata.is_file() && metadata.len() == 64,
        "Некорректный control.token"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "Ограничьте доступ: chmod 600 control.token"
        );
    }
    let key = fs::read_to_string(path)?;
    ensure!(
        key.len() == 64 && key.bytes().all(|c| c.is_ascii_hexdigit()),
        "Некорректный control.token"
    );
    Ok(key)
}

impl Server {
    pub fn bind(port: u16, dir: &Path) -> Result<Self> {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .with_context(|| format!("Не удалось открыть API на 127.0.0.1:{port}"))?;
        let addr = socket.local_addr()?;
        socket.set_nonblocking(true)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let listener = {
            let _guard = runtime.enter();
            tokio::net::TcpListener::from_std(socket)?
        };
        let (tx, rx) = mpsc::channel(CONNECTIONS);
        let bridge = Arc::new(Bridge {
            authorization: format!(
                "Bearer {}",
                token(dir).context("Не удалось открыть ключ API")?
            ),
            host: addr.to_string(),
            tx,
            artwork: Mutex::new(None),
        });
        let shutdown = CancellationToken::new();
        let stop = shutdown.clone();
        let worker = thread::Builder::new()
            .name("ymtui-api".into())
            .spawn(move || {
                runtime.block_on(async {
                    tokio::select! {
                        _ = stop.cancelled()=>{},
                        _ = serve(listener, bridge)=>{},
                    }
                });
            })?;
        Ok(Self {
            rx,
            shutdown,
            worker: Some(worker),
            #[cfg(test)]
            port: addr.port(),
        })
    }

    pub fn pump(&mut self, app: &mut App) {
        for _ in 0..CONNECTIONS {
            let Ok(call) = self.rx.try_recv() else { break };
            if !call.reply.is_closed() {
                let _ = call.reply.send(app.control(call.command));
            }
        }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.shutdown.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

async fn serve(listener: tokio::net::TcpListener, bridge: Arc<Bridge>) {
    let slots = Arc::new(Semaphore::new(CONNECTIONS));
    loop {
        let Ok((socket, peer)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        if !peer.ip().is_loopback() {
            continue;
        }
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let bridge = bridge.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let service = service_fn(move |request| handle(request, bridge.clone()));
            let conn = http1::Builder::new()
                .keep_alive(false)
                .max_headers(40)
                .max_buf_size(16384)
                .serve_connection(TokioIo::new(socket), service);
            // Bound the entire request, not just idle reads. No keep-alive or pipelining.
            let _ = tokio::time::timeout(Duration::from_secs(6), conn).await;
        });
    }
}
fn response(status: Status, mime: &'static str, bytes: Bytes) -> ResponseBody {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-Content-Type-Options", "nosniff")
        .body(Full::new(bytes))
        .unwrap()
}
fn json_response(status: Status, value: Value) -> ResponseBody {
    response(
        status,
        "application/json; charset=utf-8",
        value.to_string().into(),
    )
}
async fn handle(req: Request<Incoming>, bridge: Arc<Bridge>) -> Result<ResponseBody, Infallible> {
    let out = match dispatch(req, &bridge).await {
        Ok(response) => response,
        Err((code, error)) => json_response(code, json!({"error":error})),
    };
    Ok(out)
}

type Failure = (Status, &'static str);
async fn dispatch(req: Request<Incoming>, bridge: &Bridge) -> Result<ResponseBody, Failure> {
    let (parts, body) = req.into_parts();
    let headers = &parts.headers;
    if parts.uri.authority().is_some()
        || parts.uri.query().is_some()
        || headers.contains_key(header::ORIGIN)
        || headers.contains_key("sec-fetch-site")
        || headers.get_all(header::HOST).iter().count() != 1
        || headers
            .get(header::HOST)
            .is_none_or(|v| v.as_bytes() != bridge.host.as_bytes())
    {
        return Err((Status::FORBIDDEN, "local_clients_only"));
    }
    if headers.get_all(header::AUTHORIZATION).iter().count() != 1
        || !headers
            .get(header::AUTHORIZATION)
            .is_some_and(|v| bool::from(v.as_bytes().ct_eq(bridge.authorization.as_bytes())))
    {
        return Err((Status::UNAUTHORIZED, "unauthorized"));
    }
    let bytes = Limited::new(body, BODY_LIMIT)
        .collect()
        .await
        .map_err(|_| (Status::PAYLOAD_TOO_LARGE, "body_too_large"))?
        .to_bytes();
    if !bytes.is_empty()
        && !headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|mime| {
                mime.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("application/json")
            })
    {
        return Err((Status::UNSUPPORTED_MEDIA_TYPE, "expected_json"));
    }
    let command = parse(&parts.method, parts.uri.path(), &bytes)?;
    let (reply, rx) = oneshot::channel();
    bridge
        .tx
        .try_send(Call { command, reply })
        .map_err(|_| (Status::SERVICE_UNAVAILABLE, "busy"))?;
    let result = tokio::time::timeout(DISPATCH_TIMEOUT, rx)
        .await
        .map_err(|_| (Status::GATEWAY_TIMEOUT, "player_timeout"))?
        .map_err(|_| (Status::SERVICE_UNAVAILABLE, "player_closed"))??;
    match result {
        Answer::State(value) => {
            let status = if value["state"] == "loading" && parts.method != Method::GET {
                Status::ACCEPTED
            } else {
                Status::OK
            };
            Ok(json_response(status, value))
        }
        Answer::Queue(value) | Answer::Lyrics(value) => Ok(json_response(Status::OK, value)),
        Answer::Pending => Ok(json_response(Status::ACCEPTED, json!({"state":"loading"}))),
        Answer::Cover(image) => {
            // Encode the bounded (max 512px) thumbnail once, off the UI thread.
            let mut cache = bridge.artwork.lock().await;
            if let Some((old, bytes)) = cache.as_ref()
                && Arc::ptr_eq(&image, old)
            {
                return Ok(response(Status::OK, "image/png", bytes.clone()));
            }
            let pixels = image.clone();
            let bytes = tokio::task::spawn_blocking(move || {
                let mut out = Cursor::new(Vec::new());
                pixels.write_to(&mut out, image::ImageFormat::Png).ok()?;
                Some(Bytes::from(out.into_inner()))
            })
            .await
            .ok()
            .flatten()
            .ok_or((Status::INTERNAL_SERVER_ERROR, "png_encode_failed"))?;
            *cache = Some((image, bytes.clone()));
            Ok(response(Status::OK, "image/png", bytes))
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Play {
    Link { url: String },
    Id { source: Mode, id: String },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Volume {
    volume: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Seek {
    position_ms: u64,
}

fn parse(method: &Method, path: &str, bytes: &[u8]) -> Result<Command, Failure> {
    let invalid = (Status::BAD_REQUEST, "invalid_request");
    let expected = match path {
        "/v1/state" | "/v1/queue" | "/v1/cover" | "/v1/lyrics" => Method::GET,
        "/v1/volume" => Method::PUT,
        "/v1/play" | "/v1/pause" | "/v1/resume" | "/v1/next" | "/v1/previous" | "/v1/seek" => {
            Method::POST
        }
        _ => return Err((Status::NOT_FOUND, "unknown_endpoint")),
    };
    if *method != expected {
        return Err((Status::METHOD_NOT_ALLOWED, "method_not_allowed"));
    }
    if !bytes.is_empty() && !matches!(path, "/v1/play" | "/v1/volume" | "/v1/seek") {
        return Err(invalid);
    }
    Ok(match path {
        "/v1/state" => Command::State,
        "/v1/queue" => Command::Queue,
        "/v1/lyrics" => Command::Lyrics,
        "/v1/cover" => Command::Cover,
        "/v1/next" => Command::Next,
        "/v1/previous" => Command::Previous,
        "/v1/resume" => Command::Resume,
        "/v1/pause" => Command::Pause,
        "/v1/seek" => {
            let Seek { position_ms } = serde_json::from_slice(bytes).map_err(|_| invalid)?;
            Command::Seek(position_ms)
        }
        "/v1/volume" => {
            let Volume { volume } = serde_json::from_slice(bytes).map_err(|_| invalid)?;
            if !(0.0..=MAX_VOLUME).contains(&volume) {
                return Err((Status::BAD_REQUEST, "invalid_volume"));
            }
            Command::Volume(volume)
        }
        "/v1/play" => {
            let track = match serde_json::from_slice::<Play>(bytes).map_err(|_| invalid)? {
                Play::Link { url } => crate::mixed::track_from_link(&url).map_err(|_| invalid)?,
                Play::Id { source, id } => Track {
                    source,
                    title: format!("Трек {id}"),
                    id,
                    ..Track::default()
                },
            };
            // Only a validated provider id reaches the resolver. Never fetch the input URL.
            match track.source {
                Mode::Yandex
                    if !track.id.is_empty()
                        && track.id.len() <= 20
                        && track.id.bytes().all(|b| b.is_ascii_digit())
                        && track.id.parse::<u64>().is_ok_and(|id| id > 0) => {}
                Mode::Spotify
                    if track.id.len() == 22
                        && track.id.bytes().all(|b| b.is_ascii_alphanumeric()) => {}
                Mode::Yandex | Mode::Spotify => return Err(invalid),
                _ => return Err((Status::UNPROCESSABLE_ENTITY, "unsupported_source")),
            }
            Command::Play(track)
        }
        _ => unreachable!(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::blocking::Client;
    use std::time::Instant;

    #[test]
    fn only_typed_track_ids_or_known_links_are_accepted() {
        for value in [
            json!({"id":"1","source":"yandex"}),
            json!({"url":"https://music.yandex.ru/album/2/track/1?share=copy"}),
            json!({"url":"https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT"}),
            json!({"source":"spotify","id":"4cOdK2wGLETKBW3PvgPWqT"}),
        ] {
            assert!(matches!(
                parse(&Method::POST, "/v1/play", value.to_string().as_bytes()),
                Ok(Command::Play(_))
            ));
        }
        for value in [
            json!({"url":"http://127.0.0.1/track/1"}),
            json!({"url":"https://soundcloud.com/test/track"}),
            json!({"url":"https://music.yandex.ru.other/track/3"}),
            json!({"url":"https://u:p@music.yandex.ru/track/1"}),
            json!({"url":"https://music.yandex.ru/track/1","id":"2","source":"spotify"}),
            json!({"source":"yandex","id":"../other"}),
            json!({"source":"spotify","id":"4cOdK2wGLETKBW3PvgPWq/"}),
            json!({"source":"yandex","id":"0"}),
            json!({"source":"vk_music","id":"1234"}),
        ] {
            assert!(parse(&Method::POST, "/v1/play", value.to_string().as_bytes()).is_err());
        }
        for value in [
            json!({"volume":-1}),
            json!({"volume":201}),
            json!({"volume":null}),
            json!({"volume":"100"}),
        ] {
            assert!(parse(&Method::PUT, "/v1/volume", value.to_string().as_bytes()).is_err());
        }
    }

    #[test]
    fn local_key_persists_independent_of_accounts_and_is_not_silently_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("token"), "provider-token").unwrap();
        let key = token(dir.path()).unwrap();
        assert_eq!(key.len(), 64);
        assert!(key == token(dir.path()).unwrap());
        assert!(key != token(other.path()).unwrap());
        let path = dir.path().join(TOKEN_FILE);
        fs::write(&path, "invalid").unwrap();
        assert!(token(dir.path()).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "invalid");
        assert_eq!(
            fs::read_to_string(dir.path().join("token")).unwrap(),
            "provider-token"
        );
    }

    #[test]
    fn real_http_bridge_controls_the_same_app_and_serves_current_cover() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::new(None, true, true).unwrap();
        app.show_cover = false;
        let mut tracks = crate::api::demo_tracks();
        tracks.truncate(2);
        let art = "https://avatars.yandex.net/get-music-content/test/400x400";
        tracks[0].cover = art.to_owned();
        app.covers.seed(art, DynamicImage::new_rgb8(5, 3));
        app.queue.replace(tracks, 0);
        let mut server = Server::bind(0, dir.path()).unwrap();
        let port = server.port;
        assert!(Server::bind(port, dir.path()).is_err());
        let key = token(dir.path()).unwrap();
        let client = thread::spawn(move || {
            let client = Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap();
            let url = format!("http://127.0.0.1:{port}/v1");
            let get = |path: &str| client.get(format!("{url}/{path}")).bearer_auth(&key);
            let post = |path: &str| client.post(format!("{url}/{path}")).bearer_auth(&key);
            let state = || get("state").send().unwrap().json::<Value>().unwrap();
            let until = |id: &str| {
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    let data = state();
                    if data["state"] == "playing" {
                        assert_eq!(data["track"]["id"], id);
                        break;
                    }
                    assert!(Instant::now() < deadline, "no playback");
                }
            };
            assert_eq!(
                client.get(format!("{url}/state")).send().unwrap().status(),
                401
            );
            assert_eq!(
                client
                    .post(format!("{url}/next"))
                    .bearer_auth("wrong")
                    .send()
                    .unwrap()
                    .status(),
                401
            );
            assert_eq!(
                get("state")
                    .header("origin", "https://example.org")
                    .send()
                    .unwrap()
                    .status(),
                403
            );
            assert_eq!(
                get("state")
                    .header("host", "example.org")
                    .send()
                    .unwrap()
                    .status(),
                403
            );
            assert_eq!(get("state?token=test").send().unwrap().status(), 403);
            assert_eq!(get("pause").send().unwrap().status(), 405);
            assert_eq!(post("play").body("text").send().unwrap().status(), 415);
            assert_eq!(
                post("play")
                    .header("content-type", "application/json")
                    .body("a".repeat(BODY_LIMIT + 1))
                    .send()
                    .unwrap()
                    .status(),
                413
            );
            let first = state();
            assert_eq!(first["track"]["cover_url"], art);
            assert!(!first.to_string().contains(&key));
            let seek = |position_ms: i64| post("seek").json(&json!({"position_ms":position_ms}));
            assert_eq!(seek(-1).send().unwrap().status(), 400);
            let stopped = seek(0).send().unwrap();
            assert_eq!(stopped.status(), 409);
            assert_eq!(stopped.json::<Value>().unwrap()["error"], "not_playing");
            for _ in 0..2 {
                let png = get("cover").send().unwrap();
                assert_eq!(png.headers()["content-type"], "image/png");
                assert_eq!(png.headers()["cache-control"], "no-store");
                assert!(!png.headers().contains_key("access-control-allow-origin"));
                let decoded = image::load_from_memory(&png.bytes().unwrap()).unwrap();
                assert_eq!((decoded.width(), decoded.height()), (5, 3));
            }
            assert_eq!(
                post("play")
                    .json(&json!({"url":"https://music.yandex.ru/track/3"}))
                    .send()
                    .unwrap()
                    .status(),
                202
            );
            until("3");
            let response = get("queue").send().unwrap();
            assert_eq!(response.status(), 200);
            let queue = response.json::<Value>().unwrap();
            assert_eq!(queue["queue_index"], 1);
            assert_eq!(queue["queue_length"], 3);
            let tracks = queue["tracks"].as_array().unwrap();
            let ids: Vec<_> = tracks.iter().map(|t| t["id"].as_str().unwrap()).collect();
            assert_eq!(ids, ["1", "3", "2"]);
            assert_eq!(tracks[1], state()["track"]);
            assert_eq!(get("cover").send().unwrap().status(), 404);
            assert_eq!(
                post("play")
                    .json(&json!({"source":"yandex","id":"999"}))
                    .send()
                    .unwrap()
                    .status(),
                404
            );
            assert_eq!(state()["track"]["id"], "3");
            assert_eq!(post("previous").send().unwrap().status(), 202);
            until("1");
            assert_eq!(post("next").send().unwrap().status(), 202);
            until("3");
            assert_eq!(post("next").send().unwrap().status(), 202);
            until("2");
            for (path, paused) in [("pause", true), ("pause", true), ("resume", false)] {
                let result = post(path).send().unwrap().json::<Value>().unwrap();
                assert_eq!(result["paused"], paused);
            }
            for v in [0, 200, 34] {
                let response = client
                    .put(format!("{url}/volume"))
                    .bearer_auth(&key)
                    .json(&json!({"volume":v}))
                    .send()
                    .unwrap();
                assert_eq!(response.status(), 200);
                assert_eq!(state()["volume"].as_f64(), Some(f64::from(v)));
            }
            assert_eq!(post("pause").send().unwrap().status(), 200);
            assert_eq!(post("lyrics").send().unwrap().status(), 405);
            let lyrics = || get("lyrics").send().unwrap();
            assert_eq!(lyrics().status(), 202);
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let response = lyrics();
                if response.status() == 200 {
                    let data = response.json::<Value>().unwrap();
                    assert_eq!(data["track"], state()["track"]);
                    assert_eq!(data["timed"], true);
                    assert_eq!(data["lines"][1]["start_ms"], 4000);
                    assert_eq!(data["lines"][1]["text"], "Текущая строка выделяется");
                    break;
                }
                assert_eq!(response.status(), 202);
                assert!(Instant::now() < deadline);
            }
            for position in [30_000, 1_001, 0] {
                let response = seek(position).send().unwrap();
                assert_eq!(response.status(), 200);
                let data = response.json::<Value>().unwrap();
                assert_eq!(data["position_ms"], position);
                assert_eq!(data["state"], "paused");
                assert_eq!(data["queue_index"], 2);
                assert_eq!(state()["position_ms"], position);
                let data = lyrics().json::<Value>().unwrap();
                assert_eq!(data["position_ms"], position);
                assert_eq!(data["active_line"], if position == 30_000 { 2 } else { 0 });
            }
        });
        let start = Instant::now();
        while !client.is_finished() {
            assert!(start.elapsed() < Duration::from_secs(15));
            app.pump();
            server.pump(&mut app);
            thread::sleep(Duration::from_millis(2));
        }
        client.join().unwrap();
        assert!(app.audio.playing && app.audio.paused);
        assert_eq!(app.audio.volume, 34.0);
        assert_eq!(app.queue.index, Some(2));
        assert_eq!(
            app.queue
                .tracks
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>(),
            ["1", "3", "2"]
        );
        drop(server);
        assert!(std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err());
    }
}
