use crate::model::{Item, Mode, Page, Route, Track};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Library {
    pub playlists: Vec<MixedPlaylist>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct MixedPlaylist {
    pub id: String,
    pub title: String,
    tracks: Vec<Track>,
}

impl Library {
    pub fn load(dir: &Path) -> Result<Self> {
        match fs::read(dir.join("mixed-playlists.json")) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).context("Не удалось прочитать смешанные плейлисты")
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn edit(
        &mut self,
        dir: Option<&Path>,
        edit: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        let Some(dir) = dir else { return edit(self) };
        fs::create_dir_all(dir)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("mixed-playlists.lock"))?;
        lock.lock()?;
        let mut library = Self::load(dir)?;
        edit(&mut library)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(file.as_file_mut(), &library)?;
        file.as_file().sync_all()?;
        file.persist(dir.join("mixed-playlists.json"))?;
        *self = library;
        Ok(())
    }

    pub fn create(&mut self, title: &str, initial: Option<Track>) -> Result<String> {
        let title = title.trim();
        ensure!(
            !title.is_empty() && title.chars().count() <= 120,
            "Название должно содержать от 1 до 120 символов"
        );
        let id = format!("{:032x}", rand::random::<u128>());
        self.playlists.push(MixedPlaylist {
            id: id.clone(),
            title: title.into(),
            tracks: initial.into_iter().collect(),
        });
        Ok(id)
    }

    pub fn add(&mut self, id: &str, track: Track) -> Result<()> {
        let playlist = self
            .playlists
            .iter_mut()
            .find(|playlist| playlist.id == id)
            .context("Плейлист не найден")?;
        if let Some(saved) = playlist
            .tracks
            .iter_mut()
            .find(|saved| saved.same_track(&track))
        {
            if track.duration_ms > 0 {
                *saved = track;
            }
        } else {
            playlist.tracks.push(track);
        }
        Ok(())
    }

    pub fn remove(&mut self, id: &str, track: &Track) -> Result<()> {
        let playlist = self
            .playlists
            .iter_mut()
            .find(|playlist| playlist.id == id)
            .context("Плейлист не найден")?;
        playlist.tracks.retain(|saved| !saved.same_track(track));
        Ok(())
    }

    pub fn page(&self, route: Route) -> Page {
        let mut page = Page::empty(route.clone());
        match route {
            Route::MixedLibrary => {
                page.title = "Смешанные плейлисты".into();
                page.description =
                    "Ctrl+N — создать плейлист · m — сохранить выбранный трек".into();
                page.items = self
                    .playlists
                    .iter()
                    .map(|playlist| Item::MixedPlaylist {
                        id: playlist.id.clone(),
                        title: playlist.title.clone(),
                        count: playlist.tracks.len(),
                    })
                    .collect();
            }
            Route::MixedPlaylist(id) => {
                page.description = "Ctrl+L — добавить ссылку · Delete — удалить трек".into();
                if let Some(playlist) = self.playlists.iter().find(|playlist| playlist.id == id) {
                    page.title = playlist.title.clone();
                    page.items = playlist.tracks.iter().cloned().map(Item::Track).collect();
                } else {
                    page.title = "Плейлист не найден".into();
                }
            }
            _ => unreachable!("mixed library routes are handled by App"),
        }
        page
    }
}

pub fn track_from_link(value: &str) -> Result<Track> {
    let url = reqwest::Url::parse(value.trim()).context("Введите полную ссылку на трек")?;
    ensure!(
        url.scheme() == "https" && url.username().is_empty() && url.password().is_none(),
        "Нужна публичная HTTPS-ссылка на трек"
    );
    let segments: Vec<_> = url
        .path_segments()
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect();
    let (source, id, title) = match (url.host_str(), segments.as_slice()) {
        (Some("music.yandex.ru"), ["track", id] | ["album", _, "track", id])
            if id.bytes().all(|c| c.is_ascii_digit()) =>
        {
            (Mode::Yandex, id.to_string(), format!("Трек {id}"))
        }
        (Some("open.spotify.com"), ["track", id] | [_, "track", id])
            if id.len() == 22 && id.bytes().all(|c| c.is_ascii_alphanumeric()) =>
        {
            (Mode::Spotify, id.to_string(), format!("Трек {id}"))
        }
        (Some("vk.com" | "www.vk.com"), [path]) if path.starts_with("audio") => {
            let id = &path["audio".len()..];
            let valid = id.split_once('_').is_some_and(|(owner, track)| {
                owner.parse::<i64>().is_ok() && track.parse::<u64>().is_ok()
            });
            ensure!(valid, "Нужна прямая ссылка VK Music на аудиозапись");
            (Mode::VkMusic, id.into(), format!("Трек {id}"))
        }
        (Some("soundcloud.com" | "www.soundcloud.com"), [artist, slug])
            if !matches!(*slug, "sets" | "tracks" | "albums" | "likes" | "reposts") =>
        {
            (
                Mode::SoundCloud,
                format!("{artist}/{slug}"),
                slug.replace('-', " "),
            )
        }
        _ => anyhow::bail!(
            "Ожидается прямая ссылка на трек Яндекс Музыки, Spotify, VK Music или SoundCloud"
        ),
    };
    Ok(Track {
        source,
        id,
        title,
        ..Track::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_playlist_preserves_order_and_namespaces_ids() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut first = Library::default();
        let mut second = Library::default();
        let mut id = String::new();
        first.edit(Some(dir.path()), |library| {
            id = library.create("Разное", None)?;
            Ok(())
        })?;

        let yandex = track_from_link("https://music.yandex.ru/album/7/track/42")?;
        let spotify =
            track_from_link("https://open.spotify.com/track/0VjIjW4GlUZAMYd2vXMi3b?si=1")?;
        let same_id = Track {
            source: Mode::SoundCloud,
            ..yandex.clone()
        };
        second.edit(Some(dir.path()), |library| library.add(&id, yandex.clone()))?;
        first.edit(Some(dir.path()), |library| {
            library.add(&id, spotify.clone())?;
            library.add(&id, same_id.clone())?;
            library.add(&id, yandex.clone())
        })?;
        let loaded = Library::load(dir.path())?;
        assert_eq!(loaded.playlists[0].tracks, [yandex, spotify, same_id]);
        Ok(())
    }

    #[test]
    fn accepts_public_track_links_only() {
        let vk = track_from_link("https://vk.com/audio-12_34").unwrap();
        assert_eq!(vk.source, Mode::VkMusic);
        let soundcloud = track_from_link("https://soundcloud.com/artist/some-track?utm=x").unwrap();
        assert_eq!(
            soundcloud.share_url(),
            "https://soundcloud.com/artist/some-track"
        );
        assert!(track_from_link("https://soundcloud.com/artist/sets/album").is_err());
        assert!(track_from_link("http://vk.com/audio-12_34").is_err());
        assert!(track_from_link("https://vk.com@other.example/audio-12_34").is_err());
    }
}
