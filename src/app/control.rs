//! Player-side commands. Only the UI thread reads or mutates App.
use super::App;
use crate::{
    control::{Answer, Command, Reply},
    model::{Mode, Track},
};
use hyper::StatusCode as Status;
use serde_json::{Value, json};
use std::{
    sync::mpsc::{self, TryRecvError},
    time::{Duration, Instant},
};

pub(super) struct LyricsCache {
    track: Track,
    state: LyricsState,
}

enum LyricsState {
    Loading(mpsc::Receiver<anyhow::Result<Option<crate::lyrics::Lyrics>>>),
    Ready(Option<crate::lyrics::Lyrics>),
    Failed(Instant),
}

fn public_art(track: &Track) -> Option<&str> {
    // Do not leak signed query parameters, arbitrary URLs or local paths
    // from an imported playlist. No request parameter specifies a cover URL.
    let url = reqwest::Url::parse(&track.cover).ok()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    match (track.source, url.host_str()?) {
        (Mode::Yandex, "avatars.yandex.net" | "avatars.mds.yandex.net" | "avatars.yandex.ru")
        | (Mode::Spotify, "i.scdn.co") => Some(track.cover.as_str()),
        _ => None,
    }
}

fn public_track(t: &Track) -> Value {
    json!({
        "source":t.source,"id":t.id,"title":t.title,"artist":t.artist(),
        "album":t.album.title,"duration_ms":t.duration_ms,
        "cover_url":public_art(t),
    })
}

impl App {
    fn control_lyrics(&mut self) -> Reply {
        let track = self.queue.current().ok_or((Status::CONFLICT, "no_track"))?;
        if let Some(cache) = &mut self.api_lyrics {
            // Only one lookup at a time, even when clients poll during track changes.
            if let LyricsState::Loading(rx) = &cache.state {
                cache.state = match rx.try_recv() {
                    Err(TryRecvError::Empty) => return Ok(Answer::Pending),
                    Ok(Ok(lyrics)) => LyricsState::Ready(lyrics),
                    _ => LyricsState::Failed(Instant::now()),
                };
            }
            if cache.track.same_track(track) {
                match &cache.state {
                    LyricsState::Ready(None) => return Err((Status::NOT_FOUND, "no_lyrics")),
                    LyricsState::Failed(at) if at.elapsed() < Duration::from_secs(5) => {
                        return Err((Status::BAD_GATEWAY, "lyrics_unavailable"));
                    }
                    LyricsState::Ready(Some(lyrics)) => {
                        let position = self.audio.playing.then(|| self.audio.position());
                        let lines: Vec<_> = lyrics
                            .lines
                            .iter()
                            .map(|line| {
                                json!({
                                    "text": line.text,
                                    "start_ms": lyrics.timed.then_some(line.start_ms),
                                })
                            })
                            .collect();
                        return Ok(Answer::Lyrics(json!({
                            "track": public_track(track),
                            "timed": lyrics.timed,
                            "position_ms": position.map_or(0, |p| (p * 1000.0).round() as u64),
                            "active_line": position.and_then(|p| lyrics.active_line(p)),
                            "lines": lines,
                        })));
                    }
                    _ => {}
                }
            }
        }
        let (tx, rx) = mpsc::channel();
        self.fetch_lyrics(track.clone(), move |result| {
            let _ = tx.send(result);
        });
        self.api_lyrics = Some(LyricsCache {
            track: track.clone(),
            state: LyricsState::Loading(rx),
        });
        Ok(Answer::Pending)
    }

    fn control_state(&self) -> Answer {
        let loading = self.resolving || self.radio_waiting;
        let state = if loading {
            "loading"
        } else if !self.audio.playing {
            "stopped"
        } else if self.audio.paused {
            "paused"
        } else if self.audio.buffering() {
            "buffering"
        } else {
            "playing"
        };
        let track = self.queue.current().map(public_track);
        Answer::State(json!({
            "state":state,
            "playback_error":self.playback_error,
            "paused": if loading {self.pause_pending}else{self.audio.playing && self.audio.paused},
            "volume":self.audio.volume,
            "position_ms":if self.audio.playing {(self.audio.position()*1000.0).round() as u64}else{0},
            "queue_index":self.queue.index,"queue_length":self.queue.tracks.len(),
            "track":track,"demo":self.demo,
        }))
    }

    pub(crate) fn control(&mut self, command: Command) -> Reply {
        use Command::*;
        let empty = (Status::CONFLICT, "no_track");
        // Don't let an HTTP burst spawn a thread per provider lookup.
        // Pause/resume, metadata and volume are still live during resolution.
        if self.resolving && matches!(&command, Play(_) | Next | Previous) {
            return Err((Status::CONFLICT, "resolving"));
        }
        match command {
            State => {}
            Lyrics => return self.control_lyrics(),
            Queue => {
                let tracks: Vec<_> = self.queue.tracks.iter().map(public_track).collect();
                return Ok(Answer::Queue(json!({
                    "queue_index": self.queue.index,
                    "queue_length": tracks.len(),
                    "tracks": tracks,
                })));
            }
            Cover => {
                let current = self.queue.current().ok_or(empty)?;
                let url = public_art(current).ok_or((Status::NOT_FOUND, "no_cover"))?;
                return match self.covers.request(url) {
                    Some(Some(pixels)) => Ok(Answer::Cover(pixels.clone())),
                    Some(None) => Err((Status::BAD_GATEWAY, "cover_unavailable")),
                    None => Ok(Answer::Pending),
                };
            }
            Play(mut track) => {
                if self.demo {
                    track = crate::api::demo_tracks()
                        .into_iter()
                        .find(|t| t.same_track(&track))
                        .ok_or((Status::NOT_FOUND, "unknown_demo_track"))?;
                } else if !self.connected_for_playback(track.source) {
                    return Err((Status::CONFLICT, "login_required"));
                }
                let existing = self
                    .queue
                    .index
                    .filter(|_| self.queue.current().is_some_and(|t| t.same_track(&track)))
                    .or_else(|| self.queue.tracks.iter().position(|t| t.same_track(&track)));
                if existing.is_none() && self.queue.tracks.len() >= 10_000 {
                    return Err((Status::CONFLICT, "queue_full"));
                }
                self.feedback("skip");
                self.reset_radio();
                // Preserve both history and upcoming tracks, selecting a known
                // occurrence or inserting a new track just after the current one.
                let index = existing.unwrap_or_else(|| {
                    let pos = self.queue.index.map_or(0, |i| i + 1);
                    self.queue.tracks.insert(pos, track);
                    self.sync_queue_page();
                    pos
                });
                self.queue.index = Some(index);
                self.queue_selected = index;
                self.start_current();
            }
            Volume(v) => self
                .audio
                .set_volume(v)
                .map_err(|_| (Status::INTERNAL_SERVER_ERROR, "volume_failed"))?,
            Seek(position_ms) => {
                if self.resolving || self.radio_waiting {
                    return Err((Status::CONFLICT, "resolving"));
                }
                self.queue.current().ok_or(empty)?;
                if !self.audio.playing {
                    return Err((Status::CONFLICT, "not_playing"));
                }
                self.audio
                    .seek(position_ms as f64 / 1000.0)
                    .map_err(|_| (Status::INTERNAL_SERVER_ERROR, "seek_failed"))?;
            }
            Pause | Resume => {
                if !self.radio_waiting && self.queue.current().is_none() {
                    return Err(empty);
                }
                self.set_paused(matches!(command, Pause));
            }
            Next => {
                if !self.radio_waiting && self.queue.current().is_none() {
                    return Err(empty);
                }
                self.next(false);
            }
            Previous => {
                self.queue.current().ok_or(empty)?;
                // Explicit track navigation, unlike the physical key which
                // seeks to zero after the first three seconds.
                self.previous_track();
            }
        }
        Ok(self.control_state())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Reply as PlayerEvent;

    #[test]
    fn lyrics_handles_plain_text_errors_and_track_changes() {
        let mut app = App::new(None, true, true).unwrap();
        assert!(matches!(
            app.control(Command::Lyrics),
            Err((Status::CONFLICT, "no_track"))
        ));
        app.queue.replace(crate::api::demo_tracks(), 0);
        app.api_lyrics = Some(LyricsCache {
            track: app.queue.current().unwrap().clone(),
            state: LyricsState::Ready(crate::lyrics::Lyrics::plain("A\nB")),
        });
        let Answer::Lyrics(data) = app.control(Command::Lyrics).unwrap() else {
            panic!()
        };
        assert_eq!(data["timed"], false);
        assert!(data["active_line"].is_null());
        assert_eq!(
            data["lines"],
            json!([{"text":"A","start_ms":null},{"text":"B","start_ms":null}])
        );
        app.api_lyrics.as_mut().unwrap().state = LyricsState::Ready(None);
        assert!(matches!(
            app.control(Command::Lyrics),
            Err((Status::NOT_FOUND, "no_lyrics"))
        ));
        app.api_lyrics.as_mut().unwrap().state = LyricsState::Failed(Instant::now());
        assert!(matches!(
            app.control(Command::Lyrics),
            Err((Status::BAD_GATEWAY, "lyrics_unavailable"))
        ));
        app.queue.index = Some(1);
        assert!(matches!(app.control(Command::Lyrics), Ok(Answer::Pending)));
        assert!(
            app.api_lyrics
                .as_ref()
                .unwrap()
                .track
                .same_track(app.queue.current().unwrap())
        );
        assert!(app.dialog.is_none());
    }

    #[test]
    fn pending_pause_and_failed_stream_are_observable_without_private_errors() {
        let mut app = App::new(None, true, true).unwrap();
        let Answer::Queue(queue) = app.control(Command::Queue).unwrap() else {
            panic!()
        };
        assert_eq!(
            queue,
            json!({"queue_index": null, "queue_length": 0, "tracks": []})
        );
        assert!(matches!(
            app.control(Command::Seek(0)),
            Err((Status::CONFLICT, "no_track"))
        ));
        let mut track = crate::api::demo_tracks().remove(0);
        track.cover = "https://avatars.yandex.net/test?token=private".to_string();
        app.queue.replace(vec![track.clone()], 0);
        app.resolving = true;
        assert!(matches!(
            app.control(Command::Next),
            Err((Status::CONFLICT, "resolving"))
        ));
        assert!(matches!(
            app.control(Command::Seek(0)),
            Err((Status::CONFLICT, "resolving"))
        ));
        let Answer::State(s) = app.control(Command::Pause).unwrap() else {
            panic!()
        };
        assert_eq!(s["state"], "loading");
        assert_eq!(s["paused"], true);
        assert_eq!(s["track"]["cover_url"], serde_json::Value::Null);
        app.tx
            .send(PlayerEvent::Stream(
                app.play_generation,
                track,
                Err(anyhow::anyhow!("sensitive provider message")),
            ))
            .unwrap();
        app.pump();
        let Answer::State(s) = app.control(Command::State).unwrap() else {
            panic!()
        };
        assert_eq!(s["playback_error"], "stream_unavailable");
        assert!(!s.to_string().contains("sensitive"));
    }

    #[test]
    fn previous_skips_instead_of_seeking_and_duplicate_play_keeps_index() {
        let mut app = App::new(None, true, true).unwrap();
        let tracks = crate::api::demo_tracks();
        app.queue.replace(
            vec![tracks[0].clone(), tracks[1].clone(), tracks[0].clone()],
            2,
        );
        app.control(Command::Play(tracks[0].clone())).unwrap();
        assert_eq!(app.queue.index, Some(2));
        let start = std::time::Instant::now();
        while app.resolving {
            app.pump();
            assert!(start.elapsed() < std::time::Duration::from_secs(3));
        }
        app.audio.seek(10.0).unwrap();
        assert!(app.audio.position() > 3.0);
        app.control(Command::Previous).unwrap();
        assert_eq!(app.queue.index, Some(1));
    }
}
