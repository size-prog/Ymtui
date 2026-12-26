use super::{CHANNELS, Pcm, send_pcm, write_pcm};
use crate::{accounts::LoginRequired, api::AudioStream};
use anyhow::{Context, Result, anyhow, bail};
use rodio::{ChannelCount, SampleRate, Source};
use std::{
    cell::RefCell,
    io::{self, Read, Seek, SeekFrom},
    rc::Rc,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};
use stream_download::{
    Settings, StreamDownload,
    http::{HttpStream, HttpStreamError, reqwest},
    storage::temp::TempStorageProvider,
};
use symphonia::core::{
    codecs::audio::{AudioDecoder, AudioDecoderOptions},
    errors::{Error as DecodeError, SeekErrorKind},
    formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType, probe::Hint},
    io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions},
    meta::MetadataOptions,
    units::{Time, TimeBase, Timestamp},
};
use tokio::{
    sync::{Notify, mpsc::Sender, watch},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const STALL_TIMEOUT: Duration = Duration::from_secs(20);
const READ_BLOCK_BYTES: usize = 4 * 1024;

pub(super) async fn play(
    stream: AudioStream,
    fallback: impl Future<Output = Result<AudioStream>>,
    mut position: f64,
    rate: SampleRate,
    sender: Sender<Pcm>,
    cancel: CancellationToken,
    format: watch::Sender<Option<&'static str>>,
) {
    let result = match play_urls(stream, &mut position, rate, &sender, &cancel, &format).await {
        Ok(()) => Ok(()),
        Err(error) => {
            let fallback = tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                result = fallback => result,
            };
            match fallback {
                Ok(stream) => {
                    play_urls(stream, &mut position, rate, &sender, &cancel, &format).await
                }
                Err(error) if error.is::<LoginRequired>() => Err(error),
                Err(_) => Err(error),
            }
        }
    };
    let _ = send_pcm(&sender, Pcm::End(result), &cancel).await;
}

async fn play_urls(
    stream: AudioStream,
    position: &mut f64,
    rate: SampleRate,
    sender: &Sender<Pcm>,
    cancel: &CancellationToken,
    format: &watch::Sender<Option<&'static str>>,
) -> Result<()> {
    let mut failure = anyhow!("Нет адреса аудиопотока");
    for url in stream.urls {
        let (written, result) =
            play_url(&url, *position, rate, sender, cancel, format, stream.format).await;
        match result {
            Ok(()) => return Ok(()),
            Err(error) => failure = error,
        }
        // Samples already in the output queue will still play before the new stream.
        *position += written as f64 / (f64::from(rate.get()) * f64::from(CHANNELS.get()));
    }
    Err(failure)
}

async fn play_url(
    url: &str,
    position: f64,
    rate: SampleRate,
    sender: &Sender<Pcm>,
    cancel: &CancellationToken,
    format: &watch::Sender<Option<&'static str>>,
    label: &'static str,
) -> (usize, Result<()>) {
    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => return (0, Ok(())),
        result = open(url, cancel.clone()) => result,
    };
    let (media, stalled) = match result {
        Ok(opened) => opened,
        Err(error) => return (0, Err(error)),
    };
    let (packets, cancel, format) = (sender.clone(), cancel.clone(), format.clone());
    tokio::task::spawn_blocking(move || {
        let mut written = 0;
        let result = (|| {
            let Some(decoded) = DecodedStream::open(media, position)? else {
                return Ok(());
            };
            format.send_replace(Some(label));
            let error = decoded.error.clone();
            written = write_pcm(decoded, rate, &packets, &cancel);
            if let Some(error) = error.borrow_mut().take() {
                return Err(error);
            }
            if written == 0 && position == 0.0 && !cancel.is_cancelled() {
                bail!("Аудиопоток не содержит звука");
            }
            Ok(())
        })();
        if stalled.load(Relaxed) {
            return (
                written,
                Err(anyhow!("Загрузка аудио прервана: сервер не отвечает")),
            );
        }
        (written, result)
    })
    .await
    .unwrap_or_else(|_| (0, Err(anyhow!("Декодирование звука прервано"))))
}

async fn open(url: &str, cancel: CancellationToken) -> Result<(Download, Arc<AtomicBool>)> {
    let url = url
        .parse()
        .map_err(|_| anyhow!("Некорректный адрес аудиопотока"))?;
    let source = open_http(url).await?;
    let progress = Arc::new(Notify::new());
    let settings = Settings::default()
        // Let the decoder read each available block. The PCM queue provides buffering.
        .prefetch_bytes(0)
        .cancellation_token(cancel)
        .on_progress({
            let progress = progress.clone();
            move |_, _, _| progress.notify_one()
        });
    let reader = StreamDownload::from_stream(source, TempStorageProvider::default(), settings)
        .await
        .map_err(|_| anyhow!("Не удалось создать временный аудиобуфер"))?;

    let completion = reader.handle().wait_for_completion();
    let download_cancel = reader.cancellation_token();
    let stalled = Arc::new(AtomicBool::new(false));
    tokio::spawn({
        let stalled = stalled.clone();
        async move {
            tokio::pin!(completion);
            loop {
                tokio::select! {
                    biased;
                    () = &mut completion => break,
                    update = timeout(STALL_TIMEOUT, progress.notified()) => {
                        if update.is_err() {
                            stalled.store(true, Relaxed);
                            download_cancel.cancel();
                            break;
                        }
                    }
                }
            }
        }
    });
    let length = reader.content_length();
    Ok((
        Download {
            reader,
            length,
            position: 0,
        },
        stalled,
    ))
}

async fn open_http(url: reqwest::Url) -> Result<HttpStream<reqwest::Client>> {
    // These clients never carry the service's authorization header.
    static SYSTEM: LazyLock<Result<reqwest::Client, reqwest::Error>> =
        LazyLock::new(|| reqwest::Client::builder().https_only(!cfg!(test)).build());
    static DIRECT: LazyLock<Result<reqwest::Client, reqwest::Error>> = LazyLock::new(|| {
        reqwest::Client::builder()
            .https_only(!cfg!(test))
            .no_proxy()
            .build()
    });
    let mut reason = "сбой соединения с сервером";
    for client in [&*SYSTEM, &*DIRECT] {
        let client = client
            .as_ref()
            .map_err(|_| anyhow!("Не удалось настроить подключение к аудиосерверу"))?;
        reason = match timeout(
            CONNECT_TIMEOUT,
            HttpStream::new(client.clone(), url.clone()),
        )
        .await
        {
            Ok(Ok(source)) => return Ok(source),
            Ok(Err(HttpStreamError::ResponseFailure(error))) => {
                bail!(
                    "Не удалось открыть аудиопоток: HTTP {}",
                    error.response().status()
                );
            }
            Ok(Err(HttpStreamError::FetchFailure(error))) if error.is_connect() => {
                "сбой соединения с сервером"
            }
            Ok(Err(HttpStreamError::FetchFailure(error))) if !error.is_timeout() => {
                bail!("Не удалось открыть аудиопоток: сбой при обмене данными с сервером")
            }
            _ => "сервер не ответил вовремя",
        };
    }
    bail!("Не удалось открыть аудиопоток: {reason}");
}

struct Download {
    reader: StreamDownload<TempStorageProvider>,
    length: Option<u64>,
    position: u64,
}

impl Read for Download {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // StreamDownload waits for the entire requested range, while Symphonia
        // grows its read-ahead buffer. Keep each network wait short.
        let mut block_len = buf.len().min(READ_BLOCK_BYTES);
        if let Some(length) = self.length {
            // At the declared end there is no byte range for StreamDownload to fetch.
            let remaining = length.saturating_sub(self.position);
            block_len = (block_len as u64).min(remaining) as usize;
        }
        if block_len == 0 {
            return Ok(0);
        }
        let size = self.reader.read(&mut buf[..block_len])?;
        if size == 0 && self.length.is_some() {
            return Err(io::Error::other("incomplete audio stream"));
        }
        self.position += size as u64;
        Ok(size)
    }
}

impl Seek for Download {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        // The format probe may seek back to the position it is already at.
        if pos != SeekFrom::Current(0) && pos != SeekFrom::Start(self.position) {
            self.position = self.reader.seek(pos)?;
        }
        Ok(self.position)
    }
}

impl MediaSource for Download {
    fn is_seekable(&self) -> bool {
        self.length.is_some()
    }

    fn byte_len(&self) -> Option<u64> {
        self.length
    }
}

struct DecodedStream {
    demuxer: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    samples: Vec<f32>,
    channels: ChannelCount,
    rate: SampleRate,
    track_id: u32,
    offset: usize,
    seek_to: Option<Timestamp>,
    time_base: TimeBase,
    done: bool,
    error: Rc<RefCell<Option<anyhow::Error>>>,
}

impl DecodedStream {
    fn open(media: impl MediaSource + 'static, position: f64) -> Result<Option<Self>> {
        let media = MediaSourceStream::new(Box::new(media), MediaSourceStreamOptions::default());
        let mut demuxer = symphonia::default::get_probe()
            .probe(
                &Hint::new(),
                media,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .context("Не удалось распознать формат аудиопотока")?;
        let track = demuxer
            .default_track(TrackType::Audio)
            .context("В потоке нет звуковой дорожки")?;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|params| params.audio())
            .context("Неизвестный кодек аудиопотока")?;
        let channels = params
            .channels
            .as_ref()
            .and_then(|channels| ChannelCount::new(channels.count() as u16))
            .context("Неизвестное число каналов аудиопотока")?;
        let rate = params
            .sample_rate
            .and_then(SampleRate::new)
            .context("Неизвестная частота дискретизации аудиопотока")?;
        let track_id = track.id;
        let time_base = track
            .time_base
            .unwrap_or_else(|| TimeBase::from_recip(rate));
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .context("Не удалось создать декодер аудиопотока")?;
        let seek_to = if position > 0.0 {
            let seek = demuxer.seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time: Time::try_from_secs_f64(position)
                        .context("Некорректная позиция перемотки")?,
                    track_id: Some(track_id),
                },
            );
            match seek {
                Ok(seek) => Some(seek.required_ts),
                Err(DecodeError::SeekError(SeekErrorKind::OutOfRange)) => return Ok(None),
                Err(DecodeError::IoError(error))
                    if error.kind() == io::ErrorKind::UnexpectedEof =>
                {
                    return Ok(None);
                }
                Err(error) => return Err(error).context("Не удалось перемотать аудиопоток"),
            }
        } else {
            None
        };
        Ok(Some(Self {
            demuxer,
            decoder,
            samples: Vec::new(),
            channels,
            rate,
            track_id,
            offset: 0,
            seek_to,
            time_base,
            done: false,
            error: Rc::default(),
        }))
    }

    fn read_packet(&mut self) -> Result<bool> {
        let packet = match self.demuxer.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => return Ok(false),
            Err(DecodeError::IoError(error)) if error.kind() == io::ErrorKind::UnexpectedEof => {
                return Ok(false);
            }
            Err(error) => return Err(error).context("Не удалось прочитать аудиопоток"),
        };
        if packet.track_id != self.track_id {
            return Ok(true);
        }
        let audio = match self.decoder.decode(&packet) {
            Ok(audio) => audio,
            Err(DecodeError::DecodeError(_)) => return Ok(true),
            Err(_) => bail!("Ошибка декодирования аудиопотока"),
        };
        if audio.spec().rate() != self.rate.get()
            || audio.spec().channels().count() != usize::from(self.channels.get())
        {
            bail!("Формат аудиопотока изменился во время воспроизведения");
        }
        let channels = usize::from(self.channels.get());
        audio.copy_to_vec_interleaved(&mut self.samples);
        let skip_frames = self.seek_to.map_or(0, |target| {
            let ticks = target.saturating_delta(packet.pts).get().max(0);
            let frames = i128::from(ticks)
                * i128::from(self.time_base.numer.get())
                * i128::from(self.rate.get())
                / i128::from(self.time_base.denom.get());
            frames.min((self.samples.len() / channels) as i128) as usize
        });
        self.offset = skip_frames * channels;
        Ok(true)
    }
}

impl Iterator for DecodedStream {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        while !self.done {
            if let Some(sample) = self.samples.get(self.offset) {
                self.offset += 1;
                return Some(*sample);
            }
            match self.read_packet() {
                Ok(true) => continue,
                Ok(false) => self.done = true,
                Err(error) => {
                    *self.error.borrow_mut() = Some(error);
                    self.done = true;
                }
            }
        }
        None
    }
}

impl Source for DecodedStream {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> SampleRate {
        self.rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        sync::mpsc,
        thread,
    };

    fn silent_mp3() -> Vec<u8> {
        // MPEG-1 Layer III, 128 kbps, 44.1 kHz stereo. Zero side information
        // and spectral data produce silence without needing a test encoder.
        let mut frame = [0; 417];
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x64]);
        frame.repeat(24)
    }

    #[test]
    fn decodes_and_seeks_an_mp3() {
        let input = silent_mp3();
        let start = DecodedStream::open(io::Cursor::new(input.clone()), 0.0)
            .unwrap()
            .unwrap();
        assert_eq!(start.sample_rate().get(), 44_100);
        assert_eq!(start.channels().get(), 2);
        let full = start.count();
        let seeked = DecodedStream::open(io::Cursor::new(input), 0.25)
            .unwrap()
            .unwrap();
        assert_eq!(full, 24 * 1152 * 2);
        assert_eq!(full - seeked.count(), 11_025 * 2);
    }

    #[test]
    fn decodes_and_seeks_24_bit_flac_without_losing_low_bits() {
        for input in [
            include_bytes!("../../tests/fixtures/pcm24.flac").as_slice(),
            include_bytes!("../../tests/fixtures/pcm24.mp4").as_slice(),
        ] {
            let open = |position| {
                DecodedStream::open(io::Cursor::new(input), position)
                    .unwrap()
                    .unwrap()
            };
            let mut source = open(0.0);
            assert_eq!(source.sample_rate().get(), 48_000);
            assert_eq!(source.channels().get(), 2);
            let scale = 8_388_608.0;
            let first = 524_289.0 / scale;
            assert_eq!(source.by_ref().take(2).collect::<Vec<_>>(), [first, -first]);
            assert_eq!(source.count(), 23_998);
            // Seek into the middle of a FLAC block.
            let mut source = open(0.14);
            let value = 1_572_865.0 / scale;
            assert_eq!(source.by_ref().take(2).collect::<Vec<_>>(), [value, -value]);
            assert_eq!(source.count(), 10_558);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn decodes_http_audio_before_the_download_finishes() {
        check_http_audio(true, false).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn broken_http_audio_is_reported_as_an_error() {
        check_http_audio(false, false).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn expired_url_and_broken_mirror_fall_back_without_replaying_audio() {
        check_http_audio(false, true).await;
    }

    fn accept_request(listener: &TcpListener, path: &str) -> std::net::TcpStream {
        let (connection, _) = listener.accept().unwrap();
        connection
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut lines = BufReader::new(&connection).lines();
        assert_eq!(
            lines.next().unwrap().unwrap(),
            format!("GET {path} HTTP/1.1")
        );
        assert!(
            lines
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .all(|line| !line.to_ascii_lowercase().starts_with("authorization:"))
        );
        connection
    }

    fn expired_request(listener: &TcpListener, path: &str) {
        accept_request(listener, path)
            .write_all(b"HTTP/1.1 410 Gone\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
    }

    async fn check_http_audio(complete: bool, recover: bool) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (continue_download, wait_for_pcm) = mpsc::channel();
        let server = thread::spawn(move || {
            if recover {
                expired_request(&listener, "/expired.mp3");
            }
            let input = silent_mp3().repeat(4);
            let headers = |connection: &mut std::net::TcpStream| {
                write!(
                    connection,
                    "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    input.len()
                ).unwrap();
            };
            {
                let mut connection = accept_request(&listener, "/test.mp3");
                headers(&mut connection);
                connection.write_all(&input[..8_192]).unwrap();
                wait_for_pcm.recv_timeout(Duration::from_secs(5)).unwrap();
                if complete {
                    connection.write_all(&input[8_192..]).unwrap();
                }
            }
            if recover {
                expired_request(&listener, "/test.mp3");
                let mut connection = accept_request(&listener, "/fallback.mp3");
                headers(&mut connection);
                connection.write_all(&input).unwrap();
            }
        });

        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let cancel = CancellationToken::new();
        let rate = SampleRate::new(44_100).unwrap();
        let mut urls = vec![format!("{base}/test.mp3")];
        if recover {
            urls.insert(0, format!("{base}/expired.mp3"));
        }
        let fallback = async move {
            assert!(!complete, "complete stream must not request a fallback");
            if !recover {
                bail!("no fallback configured");
            }
            Ok(AudioStream {
                urls: vec![format!("{base}/fallback.mp3")],
                format: "MP3",
            })
        };
        let (format, playing_format) = watch::channel(None);
        let stream = AudioStream {
            urls,
            format: if recover { "FLAC" } else { "MP3" },
        };
        let task = tokio::spawn(play(
            stream,
            fallback,
            0.0,
            rate,
            sender,
            cancel.clone(),
            format,
        ));
        let _cancel = cancel.drop_guard();
        timeout(Duration::from_secs(10), async {
            let mut started = false;
            let mut played: usize = 0;
            while let Some(packet) = receiver.recv().await {
                match packet {
                    Pcm::Samples(samples) => {
                        assert!(samples.iter().all(|&sample| sample == 0.0));
                        played += samples.len();
                        if !started {
                            started = true;
                            continue_download.send(()).unwrap();
                        }
                    }
                    Pcm::End(result) => {
                        assert!(started, "stream ended before producing audio: {result:?}");
                        if complete || recover {
                            result.unwrap();
                            assert_eq!(*playing_format.borrow(), Some("MP3"));
                            assert!(
                                played.abs_diff(4 * 24 * 1152 * 2) <= 2,
                                "played {played} samples"
                            );
                        } else {
                            assert!(
                                result.is_err(),
                                "truncated HTTP response was treated as EOF"
                            );
                        }
                        return;
                    }
                }
            }
            panic!("audio worker closed without EOF");
        })
        .await
        .unwrap();
        task.await.unwrap();
        server.join().unwrap();
    }
}
