use image::{DynamicImage, ImageReader};
use ratatui_image::{
    errors::Errors,
    picker::{Picker, ProtocolType},
    thread::{ResizeRequest, ResizeResponse, ThreadProtocol},
};
use std::{
    collections::HashMap,
    io::{Cursor, Read},
    sync::{Arc, mpsc},
    time::Duration,
};

type Cover = Arc<DynamicImage>;

// One background worker, a bounded queue and a small cache. Image requests never
// use the API client, so an OAuth header cannot be sent to the image CDN.
pub struct Covers {
    requests: mpsc::SyncSender<String>,
    replies: mpsc::Receiver<(String, Option<Cover>)>,
    cache: HashMap<String, Option<Cover>>,
    pending: Option<String>,
    picker: Option<Picker>,
    pub protocol: ThreadProtocol,
    resized: mpsc::Receiver<Result<ResizeResponse, Errors>>,
    rendered_url: String,
    pub protocol_label: &'static str,
}
impl Covers {
    pub fn new() -> Self {
        let (resize_tx, resize_rx) = mpsc::channel::<ResizeRequest>();
        let (done_tx, resized) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(request) = resize_rx.recv() {
                if done_tx.send(request.resize_encode()).is_err() {
                    break;
                }
            }
        });
        let (requests, rx) = mpsc::sync_channel::<String>(1);
        let (tx, replies) = mpsc::channel();
        std::thread::spawn(move || {
            let client = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(8))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .ok();
            while let Ok(url) = rx.recv() {
                let result = client.as_ref().and_then(|client| load(client, &url));
                if tx.send((url, result)).is_err() {
                    break;
                }
            }
        });
        Self {
            requests,
            replies,
            cache: HashMap::new(),
            pending: None,
            picker: None,
            protocol: ThreadProtocol::new(resize_tx, None),
            resized,
            rendered_url: String::new(),
            protocol_label: "Нет графического протокола",
        }
    }
    pub fn init_terminal(&mut self) {
        self.set_picker(Picker::from_query_stdio().ok());
    }
    fn set_picker(&mut self, picker: Option<Picker>) {
        self.picker = picker.filter(|p| p.protocol_type() != ProtocolType::Halfblocks);
        self.protocol_label = match self.picker.as_ref().map(Picker::protocol_type) {
            Some(ProtocolType::Sixel) => "Sixel",
            Some(ProtocolType::Kitty) => "Kitty",
            Some(ProtocolType::Iterm2) => "iTerm2",
            _ => "Нет графического протокола",
        };
        self.rendered_url.clear();
        self.protocol.empty_protocol();
    }
    pub fn supported(&self) -> bool {
        self.picker.is_some()
    }
    pub fn update(&mut self, url: Option<&str>) {
        while let Ok(result) = self.resized.try_recv() {
            if let Ok(completed) = result {
                self.protocol.update_resized_protocol(completed);
            } else {
                self.set_picker(None);
                self.protocol_label = "Ошибка графического протокола";
            }
        }
        while let Ok((url, pixels)) = self.replies.try_recv() {
            self.pending = None;
            if self.cache.len() >= 24 {
                self.cache.clear();
            }
            self.cache.insert(url, pixels);
        }
        let url = url.unwrap_or("");
        self.request(url);
        if url != self.rendered_url {
            self.protocol.empty_protocol();
            if url.is_empty() {
                self.rendered_url.clear();
            } else if let Some(image) = self.cache.get(url).and_then(Option::as_ref)
                && let Some(picker) = &self.picker
            {
                self.protocol
                    .replace_protocol(picker.new_resize_protocol((**image).clone()));
                self.rendered_url = url.to_string();
            }
        }
    }
    // Queue artwork independently from terminal rendering. A missing cache
    // entry is pending; a cached None means decoding/downloading failed.
    pub fn request(&mut self, url: &str) -> Option<&Option<Cover>> {
        if !url.is_empty()
            && self.pending.is_none()
            && !self.cache.contains_key(url)
            && self.requests.try_send(url.to_string()).is_ok()
        {
            self.pending = Some(url.to_string());
        }
        self.cache.get(url)
    }
    pub fn get(&self, url: &str) -> Option<&Cover> {
        self.cache.get(url).and_then(Option::as_ref)
    }
    pub fn loading(&self, url: &str) -> bool {
        self.pending.as_deref() == Some(url)
    }
    #[cfg(test)]
    pub fn seed(&mut self, url: &str, image: DynamicImage) {
        self.cache.insert(url.to_string(), Some(Arc::new(image)));
    }
    #[cfg(test)]
    pub fn test_sixel(&mut self) {
        let mut picker = Picker::from_fontsize((8, 16));
        picker.set_protocol_type(ProtocolType::Sixel);
        self.set_picker(Some(picker));
    }
}
fn load(client: &reqwest::blocking::Client, url: &str) -> Option<Cover> {
    let url = reqwest::Url::parse(url).ok()?;
    if url.scheme() != "https" {
        return None;
    }
    let response = client.get(url).send().ok()?.error_for_status().ok()?;
    let mut bytes = Vec::new();
    response
        .take(2 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 2 * 1024 * 1024 {
        return None;
    }
    decode(bytes)
}
fn decode(bytes: Vec<u8>) -> Option<Cover> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(32 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    let image = if image.width() > 512 || image.height() > 512 {
        image.thumbnail(512, 512)
    } else {
        image
    };
    Some(Arc::new(image))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cover_decode_is_bounded_and_bad_data_is_ignored() {
        let image = image::RgbImage::from_pixel(8, 8, image::Rgb([17, 34, 51]));
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        let decoded = decode(bytes.into_inner()).unwrap();
        assert_eq!(decoded.width(), 8);
        assert_eq!(decoded.height(), 8);
        assert!(
            decoded
                .to_rgb8()
                .pixels()
                .all(|pixel| pixel.0 == [17, 34, 51])
        );
        assert!(decode(b"not an image".to_vec()).is_none());
    }
    #[test]
    fn disabled_cover_does_not_enqueue_a_download() {
        let mut covers = Covers::new();
        covers.update(None);
        covers.update(Some(""));
        assert!(covers.pending.is_none());
        assert!(covers.cache.is_empty());
    }
}
