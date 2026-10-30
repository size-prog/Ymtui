use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

pub fn dir() -> PathBuf {
    if cfg!(windows)
        && let Some(p) = std::env::var_os("APPDATA")
    {
        return PathBuf::from(p).join("ymusic-spotatui");
    }
    if let Some(p) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(p).join("ymusic-spotatui");
    }
    directories::BaseDirs::new()
        .map(|d| d.config_dir().join("ymusic-spotatui"))
        .unwrap_or_else(|| PathBuf::from(".ymtui"))
}
pub fn token() -> Option<String> {
    std::env::var("YM_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| fs::read_to_string(dir().join("token")).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}
pub fn save_token(token: &str) -> Result<()> {
    if token.trim().is_empty() || token.contains(['\n', '\r']) {
        bail!("Некорректный токен");
    }
    fs::create_dir_all(dir())?;
    let path = dir().join("token");
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    use std::io::Write;
    opts.open(path)
        .context("Не удалось сохранить токен")?
        .write_all(token.trim().as_bytes())?;
    Ok(())
}
pub fn logout() -> Result<()> {
    let p = dir().join("token");
    if p.exists() {
        fs::remove_file(p)?;
    }
    Ok(())
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    Mint,
    Ocean,
    Violet,
    Amber,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Visual {
    pub accent: u8,
    pub border: u8,
    pub speed: u8,
    pub cover_size: u8,
    pub sidebar_width: u8,
    pub compact: bool,
    pub album_column: bool,
    pub footer: bool,
    pub high_contrast: bool,
    pub bold_selection: bool,
}
impl Default for Visual {
    fn default() -> Self {
        Self {
            accent: 0,
            border: 0,
            speed: 1,
            cover_size: 1,
            sidebar_width: 1,
            compact: false,
            album_column: true,
            footer: true,
            high_contrast: false,
            bold_selection: true,
        }
    }
}
impl Theme {
    pub fn label(self) -> &'static str {
        match self {
            Self::Mint => "Мята",
            Self::Ocean => "Океан",
            Self::Violet => "Фиолетовая",
            Self::Amber => "Янтарь",
        }
    }
    pub fn cycle(self, delta: isize) -> Self {
        let themes = [Self::Mint, Self::Ocean, Self::Violet, Self::Amber];
        themes[(self as isize + delta).rem_euclid(4) as usize]
    }
}
#[derive(Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub volume: f64,
    pub equalizer: crate::equalizer::Equalizer,
    pub discord_rpc: bool,
    pub show_queue: bool,
    pub theme: Theme,
    pub lightning: bool,
    pub show_cover: bool,
    pub visual: Visual,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            volume: 70.0,
            equalizer: crate::equalizer::Equalizer::default(),
            discord_rpc: false,
            show_queue: true,
            theme: Theme::default(),
            lightning: false,
            show_cover: true,
            visual: Visual::default(),
        }
    }
}
impl Preferences {
    pub fn load() -> Self {
        fs::read(dir().join("settings.json"))
            .ok()
            .and_then(|s| serde_json::from_slice(&s).ok())
            .unwrap_or_default()
    }
    pub fn save(&self) -> Result<()> {
        fs::create_dir_all(dir())?;
        fs::write(
            dir().join("settings.json"),
            serde_json::to_vec_pretty(self)?,
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_settings_keep_volume_and_receive_new_defaults() {
        let prefs: Preferences =
            serde_json::from_str(r#"{"volume":40.0,"show_queue":false}"#).unwrap();
        assert_eq!(prefs.volume, 40.0);
        assert!(!prefs.show_queue);
        assert_eq!(prefs.theme, Theme::Mint);
        assert!(!prefs.lightning);
        assert!(prefs.show_cover);
        assert!(!prefs.equalizer.enabled);
        assert!(!prefs.discord_rpc);
    }
    #[test]
    fn audio_preferences_round_trip_above_one_hundred() {
        let mut original = Preferences {
            volume: 175.,
            discord_rpc: true,
            ..Default::default()
        };
        original.equalizer.select_preset(5);
        original.equalizer.gains[20] = -3.5;
        original.equalizer.preset = None;
        let restored: Preferences =
            serde_json::from_str(&serde_json::to_string(&original).unwrap()).unwrap();
        assert_eq!(restored.volume, 175.);
        assert!(restored.discord_rpc);
        assert_eq!(restored.equalizer, original.equalizer);
    }
    #[test]
    fn appearance_round_trips_and_themes_wrap() {
        let original = Preferences {
            theme: Theme::Violet,
            lightning: true,
            show_cover: false,
            ..Preferences::default()
        };
        let restored: Preferences =
            serde_json::from_str(&serde_json::to_string(&original).unwrap()).unwrap();
        assert_eq!(restored.theme, Theme::Violet);
        assert!(restored.lightning);
        assert!(!restored.show_cover);
        assert_eq!(Theme::Mint.cycle(-1), Theme::Amber);
        assert_eq!(Theme::Amber.cycle(1), Theme::Mint);
    }
}
