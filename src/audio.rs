mod spotify;
mod stream;

use crate::{
    api::{AudioStream, Backend},
    equalizer::{Equalizer, Processing},
};
use anyhow::{Context, Result};
use rodio::{
    ChannelCount, DeviceSinkBuilder, MixerDeviceSink, SampleRate, Source,
    source::UniformSourceIterator,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};
use tokio::runtime::{Builder, Handle, Runtime};
use tokio::sync::{mpsc as pcm_queue, watch};
use tokio_util::sync::CancellationToken;

pub const MAX_VOLUME: f64 = 200.0;
const CHANNELS: ChannelCount = ChannelCount::new(2).unwrap();
const QUEUED_CHUNKS: usize = 32;

pub struct Audio {
    output: Option<Output>,
    pub paused: bool,
    pub playing: bool,
    pub volume: f64,
    demo_position: f64,
    tick: Instant,
    duration: f64,
}

struct Output {
    device: Option<MixerDeviceSink>,
    rate: SampleRate,
    device_errors: Receiver<String>,
    controls: Sender<Control>,
    runtime: Option<Runtime>,
    active: Option<Playback>,
    source: Option<PlaybackSource>,
}

#[derive(Clone)]
enum PlaybackSource {
    Yandex {
        stream: AudioStream,
        backend: Arc<Backend>,
        track_id: String,
    },
    Spotify(String),
}

struct Playback {
    cancel: CancellationToken,
    position: Arc<Position>,
    end: Receiver<Result<()>>,
    format: watch::Receiver<Option<&'static str>>,
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct Position {
    start: f64,
    samples: AtomicU64,
    paused: AtomicBool,
    buffering: AtomicBool,
}

enum Pcm {
    Samples(Box<[f32]>),
    End(Result<()>),
}

struct Input {
    position: Arc<Position>,
    packets: pcm_queue::Receiver<Pcm>,
    end: Sender<Result<()>>,
    chunk: Option<Box<[f32]>>,
    offset: usize,
    finished: bool,
    pending_eof: bool,
}

enum Control {
    Replace(Option<Input>),
    Gain(f32),
    Equalizer(Box<Processing>),
}

// One source stays attached to the mixer. Only its PCM receiver changes.
struct OutputSource {
    controls: Receiver<Control>,
    input: Option<Input>,
    processing: Processing,
    rate: SampleRate,
    gain: f32,
    limiter_gain: f32,
    limiter_release: f32,
    right: Option<f32>,
}

type Stereo = [f32; 2];

impl Input {
    fn frame(&mut self) -> Option<Stereo> {
        if self.finished {
            return None;
        }
        let paused = self.position.paused.load(Relaxed);
        if self.pending_eof {
            if !paused {
                self.finished = true;
                let _ = self.end.send(Ok(()));
            }
            return None;
        }
        if self
            .chunk
            .as_ref()
            .is_none_or(|chunk| self.offset == chunk.len())
        {
            match self.packets.try_recv() {
                Ok(Pcm::Samples(chunk)) => {
                    self.chunk = Some(chunk);
                    self.offset = 0;
                    self.position.buffering.store(false, Relaxed);
                }
                Ok(Pcm::End(result)) => {
                    if result.is_ok() && paused {
                        self.pending_eof = true;
                        return None;
                    }
                    self.finished = true;
                    let _ = self.end.send(result);
                    return None;
                }
                Err(pcm_queue::error::TryRecvError::Disconnected) => {
                    self.finished = true;
                    let _ = self
                        .end
                        .send(Err(anyhow::anyhow!("Декодирование звука прервано")));
                    return None;
                }
                Err(pcm_queue::error::TryRecvError::Empty) => {
                    self.position.buffering.store(true, Relaxed);
                    return None;
                }
            }
        }
        if paused {
            return None;
        }
        let chunk = self.chunk.as_ref().unwrap();
        let frame = [chunk[self.offset], chunk[self.offset + 1]];
        self.offset += 2;
        self.position.samples.fetch_add(2, Relaxed);
        Some(frame)
    }
}

impl OutputSource {
    fn new(controls: Receiver<Control>, rate: SampleRate) -> Self {
        Self {
            controls,
            input: None,
            processing: Processing::new(&Equalizer::default(), rate.get()),
            rate,
            gain: 1.0,
            limiter_gain: 1.0,
            limiter_release: 1.0 - (-1.0 / (0.05 * rate.get() as f32)).exp(),
            right: None,
        }
    }

    fn process(&mut self, frame: Stereo) -> Stereo {
        let frame = self
            .processing
            .frame(frame)
            .map(|sample| sample * self.gain);
        let peak = frame[0].abs().max(frame[1].abs());
        self.limiter_gain += (1.0 - self.limiter_gain) * self.limiter_release;
        if peak > 1.0 {
            self.limiter_gain = self.limiter_gain.min(1.0 / peak);
        }
        // Share the gain across both channels to preserve the stereo image.
        frame.map(|sample| sample * self.limiter_gain)
    }
}

impl Iterator for OutputSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if let Some(right) = self.right.take() {
            return Some(right);
        }
        while let Ok(command) = self.controls.try_recv() {
            match command {
                Control::Replace(input) => {
                    self.input = input;
                    self.processing.reset();
                    self.limiter_gain = 1.0;
                }
                Control::Gain(gain) => self.gain = gain,
                Control::Equalizer(processing) => self.processing = *processing,
            }
        }
        let [left, right] = self
            .input
            .as_mut()
            .and_then(Input::frame)
            .map(|frame| self.process(frame))
            .unwrap_or([0.0; 2]);
        self.right = Some(right);
        Some(left)
    }
}

impl Source for OutputSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> ChannelCount {
        CHANNELS
    }

    fn sample_rate(&self) -> SampleRate {
        self.rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

impl Output {
    fn open() -> Result<Self> {
        let (errors, device_errors) = mpsc::channel();
        let callback = move |error: rodio::cpal::StreamError| {
            let _ = errors.send(error.to_string());
        };
        let mut device = DeviceSinkBuilder::from_default_device()
            .context("Устройство вывода звука недоступно")?
            .with_error_callback(callback)
            .open_sink_or_fallback()
            .context("Не удалось открыть аудиовыход")?;
        device.log_on_drop(false);
        let rate = device.config().sample_rate();
        let (controls, commands) = mpsc::channel();
        device.mixer().add(OutputSource::new(commands, rate));
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        Ok(Self {
            device: Some(device),
            rate,
            device_errors,
            controls,
            runtime: Some(runtime),
            active: None,
            source: None,
        })
    }

    fn start(&mut self, position: f64, paused: bool) -> Result<()> {
        let source = self
            .source
            .as_ref()
            .context("Нет адреса аудиопотока")?
            .clone();
        self.active = None;
        let (playback, input, packets, format) = pcm_input(position, paused);
        self.controls
            .send(Control::Replace(Some(input)))
            .map_err(|_| anyhow::anyhow!("Аудиовыход недоступен"))?;
        let cancel = playback.cancel.clone();
        let rate = self.rate;
        self.runtime.as_ref().unwrap().spawn(async move {
            match source {
                PlaybackSource::Yandex {
                    stream,
                    backend,
                    track_id,
                } => {
                    let fallback = async move {
                        tokio::task::spawn_blocking(move || backend.mp3_stream(&track_id)).await?
                    };
                    stream::play(stream, fallback, position, rate, packets, cancel, format).await
                }
                PlaybackSource::Spotify(id) => {
                    spotify::play(id, position, rate, packets, cancel).await
                }
            }
        });
        self.active = Some(playback);
        Ok(())
    }

    fn stop(&mut self) {
        self.active = None;
        self.source = None;
        let _ = self.controls.send(Control::Replace(None));
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        self.stop();
        drop(self.device.take());
        self.runtime.take().unwrap().shutdown_background();
    }
}

fn pcm_input(
    start: f64,
    paused: bool,
) -> (
    Playback,
    Input,
    pcm_queue::Sender<Pcm>,
    watch::Sender<Option<&'static str>>,
) {
    let position = Arc::new(Position {
        start,
        samples: AtomicU64::new(0),
        paused: AtomicBool::new(paused),
        buffering: AtomicBool::new(true),
    });
    let (sender, packets) = pcm_queue::channel(QUEUED_CHUNKS);
    let (end, result) = mpsc::channel();
    let (format, current_format) = watch::channel(None);
    let input = Input {
        position: position.clone(),
        packets,
        end,
        chunk: None,
        offset: 0,
        finished: false,
        pending_eof: false,
    };
    (
        Playback {
            position,
            cancel: CancellationToken::new(),
            end: result,
            format: current_format,
        },
        input,
        sender,
        format,
    )
}

// Run on a producer thread. The output callback always reads ready stereo PCM.
fn write_pcm(
    source: impl Source,
    rate: SampleRate,
    sender: &pcm_queue::Sender<Pcm>,
    cancel: &CancellationToken,
) -> usize {
    let mut pcm = UniformSourceIterator::new(source, CHANNELS, rate);
    let chunk_len = (rate.get() as usize / 100).max(1) * usize::from(CHANNELS.get());
    let runtime = Handle::current();
    let mut written = 0;
    while !cancel.is_cancelled() {
        let mut chunk = Vec::with_capacity(chunk_len);
        chunk.extend(pcm.by_ref().take(chunk_len));
        chunk.truncate(chunk.len() / 2 * 2);
        if chunk.is_empty() {
            break;
        }
        let len = chunk.len();
        if !runtime.block_on(send_pcm(
            sender,
            Pcm::Samples(chunk.into_boxed_slice()),
            cancel,
        )) {
            break;
        }
        written += len;
    }
    written
}

async fn send_pcm(
    sender: &pcm_queue::Sender<Pcm>,
    packet: Pcm,
    cancel: &CancellationToken,
) -> bool {
    tokio::select! {
        biased;
        () = cancel.cancelled() => false,
        result = sender.send(packet) => result.is_ok(),
    }
}

impl Audio {
    pub fn new(demo: bool, volume: f64) -> Result<Self> {
        let mut audio = Self {
            output: if demo { None } else { Some(Output::open()?) },
            paused: false,
            playing: false,
            volume: 70.0,
            demo_position: 0.0,
            tick: Instant::now(),
            duration: 0.0,
        };
        audio.set_volume(volume)?;
        Ok(audio)
    }

    pub fn play_yandex(
        &mut self,
        stream: AudioStream,
        backend: Arc<Backend>,
        id: &str,
        duration: f64,
        paused: bool,
    ) -> Result<()> {
        self.play_source(
            PlaybackSource::Yandex {
                stream,
                backend,
                track_id: id.to_owned(),
            },
            duration,
            paused,
        )
    }

    pub fn stream_format(&self) -> Option<&'static str> {
        *self.output.as_ref()?.active.as_ref()?.format.borrow()
    }

    pub fn play_spotify(&mut self, id: &str, duration: f64, paused: bool) -> Result<()> {
        self.play_source(PlaybackSource::Spotify(id.to_owned()), duration, paused)
    }

    fn play_source(&mut self, source: PlaybackSource, duration: f64, paused: bool) -> Result<()> {
        if let Some(output) = &mut self.output {
            output.source = Some(source);
            // The mixer can consume samples as soon as the input is attached.
            output.start(0.0, paused)?;
        }
        self.playing = true;
        self.paused = paused;
        self.demo_position = 0.0;
        self.duration = duration;
        self.tick = Instant::now();
        Ok(())
    }

    pub fn stop(&mut self) -> Result<()> {
        if let Some(output) = &mut self.output {
            output.stop();
        }
        self.playing = false;
        self.paused = false;
        Ok(())
    }

    pub fn pause(&mut self, value: bool) -> Result<()> {
        if let Some(active) = self
            .output
            .as_ref()
            .and_then(|output| output.active.as_ref())
        {
            active.position.paused.store(value, Relaxed);
        }
        self.paused = value;
        self.tick = Instant::now();
        Ok(())
    }

    pub fn position(&self) -> f64 {
        self.output
            .as_ref()
            .and_then(|output| Some((output.active.as_ref()?, output.rate)))
            .map_or(self.demo_position, |(active, rate)| {
                let position = &active.position;
                let seconds = position.start
                    + position.samples.load(Relaxed) as f64
                        / (f64::from(rate.get()) * f64::from(CHANNELS.get()));
                if self.duration > 0.0 {
                    seconds.min(self.duration)
                } else {
                    seconds
                }
            })
    }

    pub fn buffering(&self) -> bool {
        self.playing
            && !self.paused
            && self
                .output
                .as_ref()
                .and_then(|output| output.active.as_ref())
                .is_some_and(|active| active.position.buffering.load(Relaxed))
    }

    pub fn seek(&mut self, value: f64) -> Result<()> {
        if !self.playing || !value.is_finite() {
            return Ok(());
        }
        // Zero duration means metadata is missing, not that the track is empty.
        let value = if self.duration > 0.0 {
            value.clamp(0.0, self.duration)
        } else {
            value.max(0.0)
        };
        if let Some(output) = &mut self.output {
            output.start(value, self.paused)?;
        }
        self.demo_position = value;
        self.tick = Instant::now();
        Ok(())
    }

    pub fn set_volume(&mut self, volume: f64) -> Result<()> {
        let volume = if volume.is_finite() {
            volume.clamp(0.0, MAX_VOLUME)
        } else {
            70.0
        };
        if let Some(output) = &self.output {
            let normalized = (volume / 100.0) as f32;
            // Preserve the volume curve below unity and linear amplification above it.
            let gain = if normalized <= 1.0 {
                normalized.powi(3)
            } else {
                normalized
            };
            let _ = output.controls.send(Control::Gain(gain));
        }
        self.volume = volume;
        Ok(())
    }

    pub fn set_equalizer(&mut self, eq: &Equalizer) -> Result<()> {
        if let Some(output) = &self.output {
            let _ = output
                .controls
                .send(Control::Equalizer(Box::new(Processing::new(
                    eq,
                    output.rate.get(),
                ))));
        }
        Ok(())
    }

    /// Returns true once on natural EOF. Playback errors are reported separately.
    pub fn tick(&mut self) -> Result<bool> {
        let elapsed = self.tick.elapsed().as_secs_f64();
        self.tick = Instant::now();
        if let Some(output) = &mut self.output {
            if let Ok(error) = output.device_errors.try_recv() {
                while output.device_errors.try_recv().is_ok() {}
                self.stop()?;
                anyhow::bail!("Ошибка аудиоустройства: {error}");
            }
            if let Some(active) = &output.active
                && let Ok(result) = active.end.try_recv()
            {
                self.demo_position = self.position();
                self.stop()?;
                result?;
                return Ok(true);
            }
        } else if self.playing && !self.paused {
            self.demo_position += elapsed;
            if self.duration > 0.0 && self.demo_position >= self.duration {
                self.demo_position = self.duration;
                self.playing = false;
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: SampleRate = SampleRate::new(48_000).unwrap();

    fn frame(source: &mut OutputSource) -> Stereo {
        [source.next().unwrap(), source.next().unwrap()]
    }

    #[test]
    fn switching_pcm_sources_keeps_output_gain_and_equalizer() {
        let (controls, commands) = mpsc::channel();
        let mut source = OutputSource::new(commands, RATE);
        let settings = Equalizer {
            enabled: true,
            preamp: -6.0,
            ..Default::default()
        };
        controls
            .send(Control::Equalizer(Box::new(Processing::new(
                &settings,
                RATE.get(),
            ))))
            .unwrap();
        controls.send(Control::Gain(2.0)).unwrap();

        let (first, input, samples, _) = pcm_input(0.0, false);
        controls.send(Control::Replace(Some(input))).unwrap();
        samples
            .try_send(Pcm::Samples(Box::new([0.25, -0.25, 0.89, 0.89])))
            .unwrap();
        let [left, right] = frame(&mut source);
        assert!((left - 0.25).abs() < 0.002);
        assert_eq!(left, -right);

        let (second, input, second_samples, _) = pcm_input(15.0, true);
        controls.send(Control::Replace(Some(input))).unwrap();
        assert_eq!(frame(&mut source), [0.0; 2]);
        assert!(samples.is_closed());
        assert_eq!(first.position.samples.load(Relaxed), 2);
        second_samples
            .try_send(Pcm::Samples(Box::new([-0.125, 0.125])))
            .unwrap();
        second_samples.try_send(Pcm::End(Ok(()))).unwrap();
        assert_eq!(frame(&mut source), [0.0; 2]);
        assert_eq!(second.position.samples.load(Relaxed), 0);
        second.position.paused.store(false, Relaxed);
        assert_eq!(frame(&mut source), [-left / 2.0, left / 2.0]);
        assert_eq!(second.position.samples.load(Relaxed), 2);
        second.position.paused.store(true, Relaxed);
        assert_eq!(frame(&mut source), [0.0; 2]);
        assert!(second.end.try_recv().is_err());
        second.position.paused.store(false, Relaxed);
        assert_eq!(frame(&mut source), [0.0; 2]);
        assert!(second.end.try_recv().unwrap().is_ok());
        assert_eq!(frame(&mut source), [0.0; 2]);
        assert!(second.end.try_recv().is_err());
    }

    #[test]
    fn output_limits_peaks_after_volume_with_equalizer_disabled() {
        let (controls, commands) = mpsc::channel();
        let rate = SampleRate::new(44_100).unwrap();
        let mut source = OutputSource::new(commands, rate);
        assert_eq!(source.sample_rate(), rate);
        controls.send(Control::Gain(2.0)).unwrap();
        let (_playback, input, samples, _) = pcm_input(0.0, false);
        controls.send(Control::Replace(Some(input))).unwrap();
        samples
            .try_send(Pcm::Samples(Box::new([
                0.25, -0.125, -1.0, 0.5, 0.25, -0.125,
            ])))
            .unwrap();
        assert_eq!(frame(&mut source), [0.5, -0.25]);
        assert_eq!(frame(&mut source), [-1.0, 0.5]);
        let [left, right] = frame(&mut source);
        assert!((0.25..0.251).contains(&left));
        assert_eq!(left, -2.0 * right);

        let (_playback, input, samples, _) = pcm_input(5.0, false);
        controls.send(Control::Replace(Some(input))).unwrap();
        samples
            .try_send(Pcm::Samples(Box::new([0.25, -0.125])))
            .unwrap();
        assert_eq!(frame(&mut source), [0.5, -0.25]);
    }

    #[test]
    fn empty_queue_buffers_and_network_errors_are_not_eof() {
        let (controls, commands) = mpsc::channel();
        let mut source = OutputSource::new(commands, RATE);
        let (playback, input, samples, _) = pcm_input(0.0, false);
        controls.send(Control::Replace(Some(input))).unwrap();
        assert_eq!(frame(&mut source), [0.0; 2]);
        assert!(playback.position.buffering.load(Relaxed));
        assert_eq!(playback.position.samples.load(Relaxed), 0);
        samples
            .try_send(Pcm::Samples(Box::new([0.1, 0.2])))
            .unwrap();
        assert_eq!(frame(&mut source), [0.1, 0.2]);
        assert!(!playback.position.buffering.load(Relaxed));
        samples
            .try_send(Pcm::End(Err(anyhow::anyhow!("network failed"))))
            .unwrap();
        assert_eq!(frame(&mut source), [0.0; 2]);
        assert_eq!(
            playback.end.try_recv().unwrap().unwrap_err().to_string(),
            "network failed"
        );
        assert_eq!(frame(&mut source), [0.0; 2]);
        assert!(playback.end.try_recv().is_err());
    }

    #[test]
    fn transport_unknown_duration_does_not_turn_forward_seek_into_restart() {
        let mut audio = Audio::new(true, 70.).unwrap();
        audio.play_spotify("demo", 0., true).unwrap();
        audio.seek(12.5).unwrap();
        assert_eq!(audio.position(), 12.5);
        assert!(audio.paused && audio.playing);
        audio.seek(-2.0).unwrap();
        assert_eq!(audio.position(), 0.0);
    }

    #[test]
    fn transport_demo_seek_does_not_include_time_before_the_seek() {
        let mut audio = Audio::new(true, 70.).unwrap();
        audio.play_spotify("demo", 30., false).unwrap();
        audio.tick = Instant::now() - Duration::from_secs(10);
        audio.seek(25.0).unwrap();
        assert!(!audio.tick().unwrap());
        assert!((25.0..26.0).contains(&audio.position()));
        audio.seek(30.0).unwrap();
        assert!(audio.tick().unwrap());
        assert_eq!(audio.position(), 30.0);
        assert!(!audio.tick().unwrap());
    }

    #[test]
    fn volume_boost_is_bounded_and_invalid_numbers_are_rejected() {
        let mut audio = Audio::new(true, 150.).unwrap();
        assert_eq!(audio.volume, 150.);
        audio.set_volume(999.).unwrap();
        assert_eq!(audio.volume, MAX_VOLUME);
        audio.set_volume(-5.).unwrap();
        assert_eq!(audio.volume, 0.);
        audio.set_volume(f64::NAN).unwrap();
        assert!(audio.volume.is_finite());
    }

    #[test]
    #[ignore = "requires a signed-in Yandex Music account and an output device"]
    fn live_yandex_output_pauses_and_seeks() -> Result<()> {
        use crate::api::Backend;

        let token = crate::config::token().context("Сначала выполните ymtui --login")?;
        let backend = Arc::new(Backend::new(Some(&token), false)?);
        let track = backend.resolve_track("38633712")?;
        let url = backend.stream(&track.id)?;
        eprintln!("Яндекс Музыка, формат потока: {}", url.format);
        match backend.lyrics(&track.id) {
            Ok(Some(lyrics)) if lyrics.timed => {
                eprintln!("Яндекс Музыка: синхронный текст получен")
            }
            Ok(Some(_)) => eprintln!("Яндекс Музыка: обычный текст получен"),
            Ok(None) => eprintln!("Яндекс Музыка: текст трека недоступен"),
            Err(error) => eprintln!("Яндекс Музыка: запрос текста не прошёл: {error}"),
        }
        let mut audio = Audio::new(false, 0.0)?;
        let wait_for_position = |audio: &mut Audio, target| -> Result<()> {
            let deadline = Instant::now() + Duration::from_secs(25);
            while audio.position() < target {
                anyhow::ensure!(!audio.tick()?, "Трек завершился до контрольной позиции");
                anyhow::ensure!(Instant::now() < deadline, "Аудиовыход не получил PCM");
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(())
        };
        audio.play_yandex(url, backend.clone(), &track.id, track.duration(), false)?;
        wait_for_position(&mut audio, 0.25)?;
        audio.pause(true)?;
        std::thread::sleep(Duration::from_millis(100));
        let paused = audio.position();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(audio.position(), paused);
        audio.seek(5.0)?;
        audio.pause(false)?;
        wait_for_position(&mut audio, 5.25)?;
        audio.stop()?;
        let mp3 = backend.mp3_stream(&track.id)?;
        anyhow::ensure!(mp3.format == "MP3", "Ожидался резервный MP3-поток");
        audio.play_yandex(mp3, backend, &track.id, track.duration(), false)?;
        wait_for_position(&mut audio, 0.25)?;
        assert_eq!(audio.stream_format(), Some("MP3"));
        eprintln!("Яндекс Музыка: резервный MP3-поток воспроизводится");
        audio.stop()
    }
}
