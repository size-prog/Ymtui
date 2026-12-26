use super::{Pcm, send_pcm, write_pcm};
use anyhow::{Context, Result, bail};
use librespot_core::SpotifyUri;
use librespot_playback::{
    audio_backend::{Sink, SinkError, SinkResult},
    config::{Bitrate, PlayerConfig},
    convert::Converter,
    decoder::AudioPacket,
    mixer::NoOpVolume,
    player::{Player, PlayerEvent},
};
use rodio::{ChannelCount, SampleRate, Source};
use std::{sync::mpsc, time::Duration};
use tokio::sync::mpsc::Sender;
use tokio_util::sync::CancellationToken;

pub(super) async fn play(
    id: String,
    position: f64,
    rate: SampleRate,
    output: Sender<Pcm>,
    cancel: CancellationToken,
) {
    let result = play_track(&id, position, rate, output.clone(), cancel.child_token()).await;
    let _ = send_pcm(&output, Pcm::End(result), &cancel).await;
}

async fn play_track(
    id: &str,
    position: f64,
    rate: SampleRate,
    output: Sender<Pcm>,
    cancel: CancellationToken,
) -> Result<()> {
    let cancellation = cancel.clone().drop_guard();
    let session = tokio::select! {
        () = cancel.cancelled() => return Ok(()),
        result = crate::spotify::session() => result?,
    };
    let uri = SpotifyUri::from_uri(&format!("spotify:track:{id}"))?;
    let (sink, packets) = mpsc::sync_channel(4);
    let player = Player::new(
        PlayerConfig {
            bitrate: Bitrate::Bitrate320,
            ..Default::default()
        },
        session,
        Box::new(NoOpVolume),
        move || Box::new(PcmSink(sink)),
    );
    let mut events = player.get_player_event_channel();
    let timeout = tokio::time::sleep(Duration::from_secs(25));
    tokio::pin!(timeout);
    let mut started = false;
    let converter_cancel = cancel.clone();
    let decoder = tokio::task::spawn_blocking(move || {
        write_pcm(
            PacketSource {
                packets,
                current: Vec::new().into_iter(),
            },
            rate,
            &output,
            &converter_cancel,
        )
    });
    player.load(uri, true, (position * 1000.0) as u32);
    let result = loop {
        tokio::select! {
            () = cancel.cancelled() => break Err(anyhow::anyhow!("Воспроизведение отменено")),
            event = events.recv() => match event {
                Some(PlayerEvent::Playing { .. }) => started = true,
                Some(PlayerEvent::EndOfTrack { .. }) => break Ok(()),
                Some(PlayerEvent::Unavailable { .. }) => break Err(anyhow::anyhow!("librespot не смог запустить трек Spotify")),
                Some(PlayerEvent::Stopped { .. }) | None => break Err(anyhow::anyhow!("Воспроизведение Spotify прервано")),
                _ => (),
            },
            () = &mut timeout, if !started => break Err(anyhow::anyhow!("Spotify не начал воспроизведение вовремя")),
        }
    };
    if result.is_err() {
        drop(cancellation);
    }
    tokio::task::spawn_blocking(move || drop(player)).await?;
    let played = decoder.await.context("Обработка звука Spotify прервана")?;
    result?;
    if played == 0 {
        bail!("Spotify не вернул звук");
    }
    Ok(())
}

struct PcmSink(mpsc::SyncSender<Vec<f32>>);

impl Sink for PcmSink {
    fn write(&mut self, packet: AudioPacket, _: &mut Converter) -> SinkResult<()> {
        let samples = packet
            .samples()
            .map_err(|error| SinkError::OnWrite(error.to_string()))?;
        self.0
            .send(samples.iter().map(|&sample| sample as f32).collect())
            .map_err(|_| SinkError::NotConnected("audio output closed".into()))
    }
}

struct PacketSource {
    packets: mpsc::Receiver<Vec<f32>>,
    current: std::vec::IntoIter<f32>,
}

impl Iterator for PacketSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        loop {
            if let Some(sample) = self.current.next() {
                return Some(sample);
            }
            self.current = self.packets.recv().ok()?.into_iter();
        }
    }
}

impl Source for PacketSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        ChannelCount::new(2).unwrap()
    }
    fn sample_rate(&self) -> SampleRate {
        SampleRate::new(44_100).unwrap()
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}
