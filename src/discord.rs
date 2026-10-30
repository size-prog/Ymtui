//! IPC runs off the UI thread; Discord may be closed or restarted at any time.
use crate::{audio::Audio, model::Track};
use discord_rich_presence::{DiscordIpc, DiscordIpcClient, activity};
use std::{
    sync::{
        Arc, Mutex,
        mpsc::{self, SyncSender},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const DEFAULT_CLIENT_ID: &str = "1565826498462753078";

#[derive(Clone, Debug, PartialEq)]
struct Presence {
    title: String,
    artist: String,
    url: String,
    cover: String,
    start: i64,
    end: i64,
    paused: bool,
}
impl Presence {
    fn activity(&self) -> activity::Activity<'_> {
        let state = if self.paused {
            format!("На паузе · {}", self.artist)
        } else {
            self.artist.clone()
        };
        let mut a = activity::Activity::new()
            .activity_type(activity::ActivityType::Listening)
            .details(&self.title)
            .state(state)
            .buttons(vec![activity::Button::new(
                "Открыть в Яндекс Музыке",
                &self.url,
            )]);
        if !self.cover.is_empty() {
            a = a.assets(
                activity::Assets::new()
                    .large_image(&self.cover)
                    .large_text(&self.title),
            );
        }
        if !self.paused {
            a = a.timestamps(activity::Timestamps::new().start(self.start).end(self.end));
        }
        a
    }
    fn same_playback(&self, other: &Self) -> bool {
        self.title == other.title
            && self.artist == other.artist
            && self.url == other.url
            && self.cover == other.cover
            && self.paused == other.paused
            && (self.paused
                || (self.start.abs_diff(other.start) <= 2 && self.end.abs_diff(other.end) <= 2))
    }
}
pub struct Discord {
    tx: SyncSender<Option<Presence>>,
    status: Arc<Mutex<String>>,
}
impl Discord {
    pub fn new(demo: bool) -> Self {
        let (tx, rx) = mpsc::sync_channel(1);
        let status = Arc::new(Mutex::new(String::from("Выкл")));
        let worker_status = status.clone();
        let client_id = std::env::var("YMTUI_DISCORD_CLIENT_ID")
            .ok()
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_CLIENT_ID.into());
        std::thread::spawn(move || {
            let mut client = DiscordIpcClient::new(&client_id);
            let valid = !client_id.is_empty() && client_id.bytes().all(|b| b.is_ascii_digit());
            let mut connected = false;
            let mut desired: Option<Presence> = None;
            let mut published: Option<Presence> = None;
            let mut retry = Instant::now() - Duration::from_secs(20);
            let mut last_publish = Instant::now() - Duration::from_secs(20);
            loop {
                match rx.recv_timeout(Duration::from_secs(1)) {
                    Ok(value) => desired = value,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => (),
                }
                if desired.is_none() {
                    if connected {
                        let _ = client.clear_activity();
                        let _ = client.close();
                        connected = false;
                    }
                    published = None;
                    *worker_status.lock().unwrap() = "Выкл / нет трека".into();
                    continue;
                }
                if demo || !valid {
                    *worker_status.lock().unwrap() = if demo {
                        "Деморежим"
                    } else {
                        "Нужен Application ID"
                    }
                    .into();
                    continue;
                }
                if !connected {
                    if retry.elapsed() < Duration::from_secs(15) {
                        continue;
                    }
                    retry = Instant::now();
                    connected = client.connect().is_ok();
                    if !connected {
                        let _ = client.close();
                        *worker_status.lock().unwrap() = "Ожидание Discord".into();
                        continue;
                    }
                    published = None;
                }
                if last_publish.elapsed() < Duration::from_secs(15)
                    && desired
                        .as_ref()
                        .zip(published.as_ref())
                        .is_some_and(|(a, b)| a.same_playback(b))
                {
                    continue;
                }
                let p = desired.as_ref().unwrap();
                let a = p.activity();
                if client.set_activity(a).is_ok() {
                    last_publish = Instant::now();
                    published = desired.clone();
                    *worker_status.lock().unwrap() = "Подключён".into();
                } else {
                    let _ = client.close();
                    connected = false;
                    published = None;
                    *worker_status.lock().unwrap() = "Ожидание Discord".into();
                }
            }
            if connected {
                let _ = client.clear_activity();
                let _ = client.close();
            }
        });
        Self { tx, status }
    }
    pub fn status(&self) -> String {
        self.status.lock().unwrap().clone()
    }
    pub fn publish(&self, enabled: bool, track: Option<&Track>, audio: &Audio) {
        let presence = track.filter(|_| enabled && audio.playing).map(|t| {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;
            let start = now - audio.position().max(0.) as i64;
            Presence {
                title: t.title.chars().take(128).collect(),
                artist: t.artist().chars().take(110).collect(),
                url: t.share_url(),
                cover: t.cover.clone(),
                start,
                end: start + t.duration() as i64,
                paused: audio.paused,
            }
        });
        let _ = self.tx.try_send(presence);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn presence_detects_seek_pause_and_track_changes_but_ignores_clock_jitter() {
        let p = Presence {
            title: "Трек".into(),
            artist: "Артист".into(),
            url: "https://music.yandex.ru/track/1".into(),
            cover: "https://avatars.yandex.net/get-music-content/test/400x400".into(),
            start: 100,
            end: 300,
            paused: false,
        };
        let payload = serde_json::to_value(p.activity()).unwrap();
        assert_eq!(payload["assets"]["large_image"], p.cover);
        assert_eq!(payload["assets"]["large_text"], p.title);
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
        next.paused = true;
        assert!(!p.same_playback(&next));
        let mut paused = next.clone();
        paused.start += 100;
        assert!(paused.same_playback(&next));
        next.url.push('2');
        assert!(!paused.same_playback(&next));
    }
}
