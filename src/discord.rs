//! IPC runs off the UI thread; Discord may be closed or restarted at any time.
use crate::{
    audio::Audio,
    model::{Mode, Track},
};
use discord_rich_presence::{DiscordIpc, DiscordIpcClient, activity};
use std::{
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const DEFAULT_CLIENT_ID: &str = "1565826498462753078";
const RETRY_INTERVAL: Duration = Duration::from_secs(5);
const REFRESH_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Playback {
    Playing,
    Paused,
    Buffering,
}

#[derive(Clone, Debug, PartialEq)]
struct Presence {
    title: String,
    artist: String,
    source: Mode,
    url: Option<String>,
    cover: String,
    album: String,
    start: i64,
    end: i64,
    playback: Playback,
}
impl Presence {
    fn activity(&self) -> activity::Activity<'_> {
        let state = match self.playback {
            Playback::Playing => self.artist.clone(),
            Playback::Paused => format!("На паузе · {}", self.artist),
            Playback::Buffering => format!("Загрузка · {}", self.artist),
        };
        let mut a = activity::Activity::new()
            .activity_type(activity::ActivityType::Listening)
            .status_display_type(activity::StatusDisplayType::Details)
            .details(&self.title)
            .state(activity_text(&state, "Музыка"));
        let link = self.url.as_deref().filter(|url| url.len() <= 256);
        if let Some(url) = link {
            let label = match self.source {
                Mode::Spotify => "Открыть в Spotify",
                Mode::VkMusic => "Открыть в VK Music",
                Mode::SoundCloud => "Открыть в SoundCloud",
                Mode::Yandex | Mode::Mixed => "✴️ Открыть в Я. Музыка",
            };
            a = a
                .details_url(url)
                .buttons(vec![activity::Button::new(label, url)]);
        }
        if !self.cover.is_empty() {
            let mut assets = activity::Assets::new()
                .large_image(&self.cover)
                .large_text(activity_text(&self.album, &self.title));
            if let Some(url) = link {
                assets = assets.large_url(url);
            }
            a = a.assets(assets);
        }
        if self.playback == Playback::Playing {
            let mut timestamps = activity::Timestamps::new().start(self.start);
            if self.end > self.start {
                timestamps = timestamps.end(self.end);
            }
            a = a.timestamps(timestamps);
        }
        a
    }
    fn same_playback(&self, other: &Self) -> bool {
        self.title == other.title
            && self.artist == other.artist
            && self.source == other.source
            && self.url == other.url
            && self.cover == other.cover
            && self.album == other.album
            && self.playback == other.playback
            && (self.playback != Playback::Playing
                || (self.start.abs_diff(other.start) <= 2 && self.end.abs_diff(other.end) <= 2))
    }
}
pub struct Discord {
    tx: Option<SyncSender<()>>,
    done: Option<Receiver<()>>,
    desired: Arc<Mutex<Option<Presence>>>,
}
impl Discord {
    pub fn new(demo: bool) -> Self {
        let desired = Arc::new(Mutex::new(None::<Presence>));
        let client_id = std::env::var("YMTUI_DISCORD_CLIENT_ID")
            .ok()
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| DEFAULT_CLIENT_ID.into());
        if demo || !client_id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Self {
                tx: None,
                done: None,
                desired,
            };
        }

        let (tx, rx) = mpsc::sync_channel(1);
        let (done_tx, done) = mpsc::channel();
        let worker_desired = desired.clone();
        std::thread::spawn(move || {
            let mut client = None;
            let mut published: Option<Presence> = None;
            let mut retry_at = Instant::now();
            let mut last_publish = Instant::now();
            loop {
                if rx.recv_timeout(Duration::from_secs(1))
                    == Err(mpsc::RecvTimeoutError::Disconnected)
                {
                    break;
                }
                if client.is_none() {
                    if Instant::now() < retry_at || worker_desired.lock().unwrap().is_none() {
                        continue;
                    }
                    let mut connection = DiscordIpcClient::new(&client_id);
                    if connect(&mut connection).is_err() {
                        retry_at = Instant::now() + RETRY_INTERVAL;
                        continue;
                    }
                    client = Some(connection);
                }

                // The handshake may have taken long enough to change tracks or disable RPC.
                let desired = worker_desired.lock().unwrap().clone();
                let Some(desired) = desired else {
                    if let Some(mut connection) = client.take()
                        && published.take().is_some()
                    {
                        let _ = send_activity(&mut connection, None);
                    }
                    continue;
                };
                if last_publish.elapsed() < REFRESH_INTERVAL
                    && published
                        .as_ref()
                        .is_some_and(|p| p.same_playback(&desired))
                {
                    continue;
                }
                if send_activity(client.as_mut().unwrap(), Some(&desired)).is_ok() {
                    last_publish = Instant::now();
                    published = Some(desired);
                } else {
                    client = None;
                    published = None;
                    retry_at = Instant::now() + RETRY_INTERVAL;
                }
            }
            if let Some(mut connection) = client
                && published.is_some()
            {
                let _ = send_activity(&mut connection, None);
            }
            let _ = done_tx.send(());
        });
        Self {
            tx: Some(tx),
            done: Some(done),
            desired,
        }
    }
    pub fn publish(&self, enabled: bool, track: Option<&Track>, audio: &Audio, buffering: bool) {
        let mut desired = self.desired.lock().unwrap();
        if enabled && !audio.playing && buffering {
            // Keep the previous track visible while its replacement loads, with no running timer.
            if let Some(presence) = desired.as_mut()
                && presence.playback != Playback::Buffering
            {
                presence.playback = Playback::Buffering;
                self.wake();
            }
            return;
        }
        let presence = track.filter(|_| enabled && audio.playing).map(|t| {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;
            let start = now - audio.position().max(0.) as i64;
            Presence {
                title: activity_text(&t.title, "Без названия"),
                artist: activity_text(&t.artist(), "Неизвестный исполнитель"),
                source: t.source,
                url: (!t.id.trim().is_empty()).then(|| t.share_url()),
                cover: t.cover.clone(),
                album: t.album.title.trim().to_owned(),
                start,
                end: start + t.duration() as i64,
                playback: if audio.paused {
                    Playback::Paused
                } else if audio.buffering() {
                    Playback::Buffering
                } else {
                    Playback::Playing
                },
            }
        });
        if desired
            .as_ref()
            .zip(presence.as_ref())
            .is_some_and(|(a, b)| a.same_playback(b))
            || (desired.is_none() && presence.is_none())
        {
            return;
        }
        *desired = presence;
        // The bounded channel only wakes the worker. The state above is always
        // replaced, even if a wake is already pending or Discord is reconnecting.
        self.wake();
    }
    fn wake(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(());
        }
    }
    #[cfg(test)]
    pub(crate) fn pending_activity(&self) -> Option<serde_json::Value> {
        self.desired
            .lock()
            .unwrap()
            .as_ref()
            .map(|presence| serde_json::to_value(presence.activity()).unwrap())
    }
}

impl Drop for Discord {
    fn drop(&mut self) {
        *self.desired.lock().unwrap() = None;
        drop(self.tx.take());
        if let Some(done) = &self.done {
            // Give a responsive Discord time to clear the card without delaying exit indefinitely.
            let _ = done.recv_timeout(Duration::from_millis(250));
        }
    }
}

fn activity_text(value: &str, fallback: &str) -> String {
    let value = value.trim();
    let value = if value.is_empty() { fallback } else { value };
    let mut end = value.len().min(128);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    let mut text = value[..end].to_string();
    if text.chars().count() < 2 {
        text.push(' ');
    }
    text
}

fn connect(client: &mut impl DiscordIpc) -> anyhow::Result<()> {
    client.connect_ipc()?;
    client.send(
        serde_json::json!({"v": 1, "client_id": client.get_client_id()}),
        0,
    )?;
    wait_for_reply(client, |reply| {
        reply["cmd"] == "DISPATCH" && reply["evt"] == "READY"
    })
}

fn send_activity(client: &mut impl DiscordIpc, presence: Option<&Presence>) -> anyhow::Result<()> {
    if let Some(presence) = presence {
        client.set_activity(presence.activity())?;
    } else {
        client.clear_activity()?;
    }
    wait_for_reply(client, |reply| reply["cmd"] == "SET_ACTIVITY")
}

// Consume Discord's replies and handle pings while waiting for the requested response.
fn wait_for_reply(
    client: &mut impl DiscordIpc,
    accepts: impl Fn(&serde_json::Value) -> bool,
) -> anyhow::Result<()> {
    for _ in 0..16 {
        let (opcode, response) = client.recv()?;
        match opcode {
            2 => anyhow::bail!("Discord closed IPC"),
            3 => {
                client.send(response, 4)?;
            }
            1 if response["evt"] == "ERROR" => {
                anyhow::bail!("Discord rejected the request: {}", response["data"])
            }
            1 if accepts(&response) => return Ok(()),
            _ => (),
        }
    }
    anyhow::bail!("No matching reply from Discord")
}

#[cfg(test)]
mod tests {
    use super::*;
    use discord_rich_presence::error::Error;
    use serde_json::{Value, json};

    #[derive(Default)]
    struct FakeIpc {
        incoming: std::collections::VecDeque<u8>,
        outgoing: Vec<u8>,
    }
    impl FakeIpc {
        fn reply(&mut self, opcode: u32, value: Value) {
            let data = serde_json::to_vec(&value).unwrap();
            self.incoming.extend(opcode.to_le_bytes());
            self.incoming.extend((data.len() as u32).to_le_bytes());
            self.incoming.extend(data);
        }
    }
    impl DiscordIpc for FakeIpc {
        fn connect_ipc(&mut self) -> Result<(), Error> {
            Ok(())
        }
        fn close(&mut self) -> Result<(), Error> {
            Ok(())
        }
        fn get_client_id(&self) -> &str {
            DEFAULT_CLIENT_ID
        }
        fn write(&mut self, data: &[u8]) -> Result<(), Error> {
            self.outgoing.extend(data);
            Ok(())
        }
        fn read(&mut self, data: &mut [u8]) -> Result<(), Error> {
            for byte in data {
                *byte = self
                    .incoming
                    .pop_front()
                    .expect("reply consumed more than once");
            }
            Ok(())
        }
    }
    #[test]
    fn sparse_radio_metadata_and_long_unicode_fit_discord_payload() {
        assert_eq!(activity_text("", "Без названия"), "Без названия");
        let long_title = activity_text(&"Я🎵".repeat(100), "Без названия");
        assert!(long_title.len() <= 128);
        let (tx, _rx) = mpsc::sync_channel(1);
        let rpc = Discord {
            tx: Some(tx),
            done: None,
            desired: Arc::new(Mutex::new(None)),
        };
        let mut audio = Audio::new(true, 70.).unwrap();
        audio.play_spotify("radio", 0., false).unwrap();
        rpc.publish(
            true,
            Some(&Track {
                ..Default::default()
            }),
            &audio,
            false,
        );
        let payload = rpc.pending_activity().unwrap();
        assert_eq!(payload["details"], "Без названия");
        assert_eq!(payload["state"], "Неизвестный исполнитель");
        assert!(payload["buttons"].is_null());
        assert!(
            payload["timestamps"]
                .get("end")
                .is_none_or(|value| value.is_null())
        );
    }
    #[test]
    fn ipc_waits_for_ready_before_publishing() {
        let mut ipc = FakeIpc::default();
        ipc.reply(1, json!({"cmd":"DISPATCH", "evt":"OTHER_EVENT"}));
        ipc.reply(3, json!({"ping": 123}));
        ipc.reply(1, json!({"cmd":"DISPATCH", "evt":"READY"}));
        connect(&mut ipc).unwrap();
        assert!(ipc.incoming.is_empty());

        ipc.reply(2, json!({"message":"Invalid client ID"}));
        assert!(connect(&mut ipc).is_err());
    }
    #[test]
    fn ipc_consumes_acknowledgements_answers_ping_and_reports_rejections() {
        let mut ipc = FakeIpc::default();
        ipc.reply(3, json!({"ping": 123}));
        ipc.reply(1, json!({"cmd":"SET_ACTIVITY", "evt":null}));
        send_activity(&mut ipc, None).unwrap();
        assert!(ipc.incoming.is_empty());
        ipc.reply(
            1,
            json!({"cmd":"SET_ACTIVITY", "evt":"ERROR", "data":{"message":"bad activity"}}),
        );
        assert!(
            send_activity(&mut ipc, None)
                .unwrap_err()
                .to_string()
                .contains("bad activity")
        );
        assert!(ipc.incoming.is_empty());
        ipc.reply(1, json!({"cmd":"SET_ACTIVITY", "evt":null}));
        send_activity(&mut ipc, None).unwrap();
    }
    #[test]
    fn latest_track_replaces_pending_wake_and_buffering_preserves_activity() {
        // Keep the receiver unread to simulate a worker busy connecting to Discord.
        let (tx, _rx) = mpsc::sync_channel(1);
        let rpc = Discord {
            tx: Some(tx),
            done: None,
            desired: Arc::new(Mutex::new(None)),
        };
        let mut audio = Audio::new(true, 70.).unwrap();
        let mut track = Track {
            id: "1".into(),
            title: "First".into(),
            duration_ms: 100000,
            ..Default::default()
        };
        audio.play_spotify("1", track.duration(), false).unwrap();
        rpc.publish(true, Some(&track), &audio, false);
        audio.stop().unwrap();
        rpc.publish(true, None, &audio, true);
        let payload = rpc.pending_activity().unwrap();
        assert_eq!(payload["details"], "First");
        assert_eq!(payload["state"], "Загрузка · Неизвестный исполнитель");
        assert!(payload["timestamps"].is_null());
        track.id = "2".into();
        track.title = "Radio track".into();
        audio.play_spotify("2", track.duration(), false).unwrap();
        rpc.publish(true, Some(&track), &audio, false);
        let payload = rpc.pending_activity().unwrap();
        assert_eq!(payload["details"], "Radio track");
        assert!(!payload["timestamps"].is_null());
        rpc.publish(false, Some(&track), &audio, true);
        assert!(rpc.pending_activity().is_none());
    }
    #[test]
    fn presence_detects_seek_pause_and_track_changes_but_ignores_clock_jitter() {
        let p = Presence {
            title: "Трек".into(),
            artist: "Артист".into(),
            source: Mode::Spotify,
            url: Some("https://open.spotify.com/track/1".into()),
            cover: "https://avatars.yandex.net/get-music-content/test/400x400".into(),
            album: "Альбом".into(),
            start: 100,
            end: 300,
            playback: Playback::Playing,
        };
        let payload = serde_json::to_value(p.activity()).unwrap();
        assert_eq!(payload["status_display_type"], 2);
        assert_eq!(payload["buttons"][0]["label"], "Открыть в Spotify");
        assert_eq!(
            payload["buttons"][0]["url"],
            "https://open.spotify.com/track/1"
        );
        assert_eq!(payload["details_url"], payload["buttons"][0]["url"]);
        assert_eq!(payload["assets"]["large_url"], payload["details_url"]);
        assert_eq!(payload["assets"]["large_image"], p.cover);
        assert_eq!(payload["assets"]["large_text"], p.album);
        let mut without_cover = p.clone();
        without_cover.cover.clear();
        assert!(!p.same_playback(&without_cover));
        let payload = serde_json::to_value(without_cover.activity()).unwrap();
        assert!(payload.get("assets").is_none_or(|assets| assets.is_null()));
        let mut next = p.clone();
        next.start += 1;
        next.end += 1;
        assert!(p.same_playback(&next));
        next.start += 10;
        assert!(!p.same_playback(&next));
        next = p.clone();
        next.playback = Playback::Paused;
        assert!(!p.same_playback(&next));
        let payload = serde_json::to_value(next.activity()).unwrap();
        assert_eq!(payload["state"], "На паузе · Артист");
        assert!(payload["timestamps"].is_null());
        let mut paused = next.clone();
        paused.start += 100;
        assert!(paused.same_playback(&next));
        next.url = None;
        assert!(!paused.same_playback(&next));
    }
}
