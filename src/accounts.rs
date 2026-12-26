use crate::model::Mode;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use unicode_normalization::UnicodeNormalization;

pub const SERVICES: [Mode; 4] = [Mode::Yandex, Mode::Spotify, Mode::VkMusic, Mode::SoundCloud];

pub fn supports_login(mode: Mode) -> bool {
    matches!(mode, Mode::Yandex | Mode::Spotify)
}

#[derive(Debug)]
pub struct LoginRequired(pub Mode);

impl std::fmt::Display for LoginRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} · требуется повторный вход", self.0.label())
    }
}

impl std::error::Error for LoginRequired {}

#[derive(Default, Deserialize, Serialize)]
pub struct Profiles {
    pub entries: Vec<Profile>,
}

#[derive(PartialEq, Deserialize, Serialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    session: Session,
}

#[derive(Clone, PartialEq, Deserialize, Serialize)]
pub enum Session {
    Yandex(String),
    Spotify(serde_json::Value),
}

impl Session {
    fn mode(&self) -> Mode {
        match self {
            Self::Yandex(_) => Mode::Yandex,
            Self::Spotify(_) => Mode::Spotify,
        }
    }
}

impl Profiles {
    pub fn load(root: &Path) -> Result<Self> {
        match fs::read(root.join("account-profiles.json")) {
            Ok(bytes) => {
                let profiles: Self =
                    serde_json::from_slice(&bytes).context("Не удалось прочитать профили")?;
                profiles.check_ids()?;
                Ok(profiles)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn edit(root: &Path, update: impl FnOnce(&mut Self) -> Result<()>) -> Result<Self> {
        let _lock = lock_store(root)?;
        let mut profiles = Self::load(root)?;
        update(&mut profiles)?;
        profiles.check_ids()?;
        write_private(
            &root.join("account-profiles.json"),
            &serde_json::to_vec(&profiles)?,
        )?;
        Ok(profiles)
    }

    pub fn save(&mut self, proposed_name: Option<&str>, session: Session) -> Result<()> {
        let mode = session.mode();
        let existing = self.entries.iter().position(|p| p.matches(&session));
        let requested = proposed_name.map(validate_name).transpose()?;
        if let Some(i) = existing
            && requested.is_none_or(|name| name == self.entries[i].name)
        {
            return Ok(());
        }
        let taken: HashSet<_> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(i, p)| Some(*i) != existing && p.mode() == mode)
            .map(|(_, p)| name_key(&p.name))
            .collect();
        let name = match requested {
            Some(name) => {
                ensure!(
                    !taken.contains(&name_key(name)),
                    "Профиль с таким названием уже есть в этом сервисе"
                );
                name.to_owned()
            }
            None => (1..=taken.len() + 1)
                .map(|i| format!("Профиль {i}"))
                .find(|name| !taken.contains(&name_key(name)))
                .expect("one of N+1 candidate names is available"),
        };
        if let Some(i) = existing {
            self.entries[i].name = name;
            return Ok(());
        }
        self.entries.push(Profile {
            name,
            session,
            id: format!("{:032x}", rand::random::<u128>()),
        });
        Ok(())
    }

    // A row ID is used for selection and deletion across providers. Ambiguous IDs
    // must not silently select the first row or remove multiple profiles.
    fn check_ids(&self) -> Result<()> {
        let mut ids = HashSet::new();
        for p in &self.entries {
            ensure!(
                !p.id.trim().is_empty() && ids.insert(p.id.as_str()),
                "Файл профилей повреждён: пустой или повторяющийся идентификатор"
            );
        }
        Ok(())
    }

    pub fn profile(&self, id: &str) -> Option<&Profile> {
        self.entries.iter().find(|profile| profile.id == id)
    }

    pub fn matching(&self, session: &Session) -> Option<&Profile> {
        self.entries.iter().find(|profile| profile.matches(session))
    }

    pub fn save_active(&self, root: &Path, session: &Session, name: Option<&str>) -> Result<Self> {
        Self::edit(root, |profiles| {
            require_current(root, session.mode(), Some(session))?;
            if name.is_some() {
                ensure!(
                    profiles.matching(session) == self.matching(session),
                    PROFILE_CHANGED
                );
            }
            profiles.save(name, session.clone())
        })
    }

    pub fn logout_active(&self, root: &Path, expected: &Session) -> Result<()> {
        let _lock = lock_store(root)?;
        require_current(root, expected.mode(), Some(expected))?;
        // If the confirmation promises a saved profile, don't remove the
        // last copy of the session when another window has forgotten it.
        if let Some(saved) = self.matching(expected) {
            ensure!(
                Self::load(root)?.profile(&saved.id) == Some(saved),
                PROFILE_CHANGED
            );
        }
        remove_session(root, expected.mode())
    }

    pub fn forget(&self, root: &Path, source: Mode, id: &str) -> Result<Self> {
        let selected = self
            .profile(id)
            .filter(|p| p.mode() == source)
            .context(PROFILE_CHANGED)?;
        Self::edit(root, |profiles| {
            let index = profiles
                .entries
                .iter()
                .position(|p| p == selected)
                .context(PROFILE_CHANGED)?;
            profiles.entries.remove(index);
            Ok(())
        })
    }
}

impl Profile {
    pub fn mode(&self) -> Mode {
        self.session.mode()
    }

    pub fn matches(&self, session: &Session) -> bool {
        self.session == *session
    }

    pub fn activate(&self, root: &Path, expected: Option<&Session>) -> Result<()> {
        let _lock = lock_store(root)?;
        require_current(root, self.mode(), expected)?;
        ensure!(
            Profiles::load(root)?.profile(&self.id) == Some(self),
            PROFILE_CHANGED
        );
        write_session(root, &self.session)
    }
}

// Normalize only the comparison key. Preserve the user's spelling in the UI.
fn name_key(name: &str) -> String {
    name.trim().nfkc().flat_map(char::to_lowercase).collect()
}

pub fn validate_name(name: &str) -> Result<&str> {
    let name = name.trim();
    ensure!(
        !name.is_empty() && name.chars().count() <= 60 && !name.chars().any(char::is_control),
        "Введите название профиля от 1 до 60 символов"
    );
    Ok(name)
}

fn session_path(root: &Path, mode: Mode) -> Result<PathBuf> {
    match mode {
        Mode::Yandex => Ok(root.join("token")),
        Mode::Spotify => Ok(root.join("spotify").join("credentials.json")),
        _ => bail!("Вход в этот сервис пока недоступен"),
    }
}

pub fn current(root: &Path, mode: Mode) -> Result<Option<Session>> {
    let path = session_path(root, mode)?;
    match fs::read(path) {
        Ok(bytes) => {
            if mode == Mode::Yandex {
                let token = std::str::from_utf8(&bytes)?.trim();
                return Ok((!token.is_empty()).then(|| Session::Yandex(token.to_owned())));
            }
            let session: serde_json::Value =
                serde_json::from_slice(&bytes).context("Повреждена сохранённая сессия Spotify")?;
            serde_json::from_value::<librespot_core::authentication::Credentials>(session.clone())
                .context("Повреждена сохранённая сессия Spotify")?;
            Ok(Some(Session::Spotify(session)))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

const PROFILE_CHANGED: &str = "Профиль изменён или удалён в другом окне. Перезапустите ymtui.";

// A menu (or browser login) can outlive a change in another ymtui process.
// Serialize read/compare/write, never the interactive part of the login.
fn lock_store(root: &Path) -> Result<fs::File> {
    fs::create_dir_all(root)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("account-profiles.lock"))?;
    file.try_lock()
        .context("Не удалось заблокировать профили. Повторите попытку.")?;
    Ok(file)
}

// A fresh login may repair unreadable session data. Never confuse a file
// access error with a missing account, or replace a new valid login.
pub fn current_for_login(root: &Path, source: Mode) -> Result<Option<Session>> {
    match current(root, source) {
        Err(err) if err.is::<serde_json::Error>() || err.is::<std::str::Utf8Error>() => Ok(None),
        result => result,
    }
}

fn require_current(root: &Path, source: Mode, expected: Option<&Session>) -> Result<()> {
    let found = current_for_login(root, source)?;
    ensure!(
        found.as_ref() == expected,
        "Аккаунт изменился в другом окне. Перезапустите ymtui."
    );
    Ok(())
}

pub fn login_if_current(root: &Path, session: &Session, expected: Option<&Session>) -> Result<()> {
    let _lock = lock_store(root)?;
    require_current(root, session.mode(), expected)?;
    write_session(root, session)
}

fn write_session(root: &Path, session: &Session) -> Result<()> {
    let bytes = match session {
        Session::Yandex(token) => {
            ensure!(
                !token.trim().is_empty() && !token.contains(['\n', '\r']),
                "Некорректная сессия Яндекс Музыки"
            );
            token.trim().as_bytes().to_vec()
        }
        Session::Spotify(value) => {
            // Validate before the atomic replacement: a damaged saved profile
            // must never displace a usable active session.
            serde_json::from_value::<librespot_core::authentication::Credentials>(value.clone())
                .context("Некорректная сохранённая сессия Spotify")?;
            serde_json::to_vec(value)?
        }
    };
    write_private(&session_path(root, session.mode())?, &bytes)
}

pub fn logout(root: &Path, mode: Mode) -> Result<()> {
    if !root.try_exists()? {
        return Ok(());
    }
    let _lock = lock_store(root)?;
    remove_session(root, mode)
}

fn remove_session(root: &Path, mode: Mode) -> Result<()> {
    match fs::remove_file(session_path(root, mode)?) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .context("Нет каталога для сохранения сессии")?;
    fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_writes_do_not_wait_for_a_busy_store() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let session = Session::Yandex("fixture".into());
        let lock = lock_store(root)?;
        assert!(login_if_current(root, &session, None).is_err());
        assert!(Profiles::edit(root, |_| Ok(())).is_err());
        assert!(current(root, Mode::Yandex)?.is_none());
        drop(lock);
        login_if_current(root, &session, None)?;
        Ok(())
    }

    #[test]
    fn legacy_session_can_be_named_disconnected_and_reactivated() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let first = Session::Yandex("first-test-session".into());
        let second = Session::Yandex("second-test-session".into());
        fs::write(root.join("token"), "first-test-session")?;
        let existing = current(root, Mode::Yandex)?.unwrap();
        Profiles::edit(root, |profiles| profiles.save(Some("Домашний"), existing))?;
        Profiles::edit(root, |profiles| profiles.save(None, second.clone()))?;
        login_if_current(root, &second, Some(&first))?;
        logout(root, Mode::Yandex)?;
        assert!(current(root, Mode::Yandex)?.is_none());
        let profiles = Profiles::load(root)?;
        assert_eq!(profiles.entries.len(), 2);
        assert_eq!(profiles.entries[0].name, "Домашний");
        profiles.entries[0].activate(root, None)?;
        assert!(profiles.entries[0].matches(&current(root, Mode::Yandex)?.unwrap()));
        Ok(())
    }

    #[test]
    fn forgotten_profiles_cannot_be_restored_by_a_stale_menu() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let stale = Profiles::edit(root, |profiles| {
            profiles.save(None, Session::Yandex("old-fixture".into()))
        })?;
        Profiles::edit(root, |profiles| {
            profiles.entries.clear();
            Ok(())
        })?;
        assert!(stale.entries[0].activate(root, None).is_err());
        assert!(current(root, Mode::Yandex)?.is_none());
        Ok(())
    }

    #[test]
    fn stale_logout_login_and_switch_do_not_replace_a_new_account() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let old = Session::Yandex("fixture-old".into());
        let next = Session::Yandex("fixture-next".into());
        let active = Session::Yandex("fixture-active".into());
        login_if_current(root, &old, None)?;
        let profiles = Profiles::default().save_active(root, &old, Some("Дом"))?;
        login_if_current(root, &active, Some(&old))?;
        assert!(profiles.logout_active(root, &old).is_err());
        assert!(profiles.entries[0].activate(root, Some(&old)).is_err());
        assert!(login_if_current(root, &next, None).is_err());
        assert!(login_if_current(root, &next, Some(&old)).is_err());
        assert!(
            profiles
                .save_active(root, &old, Some("Старое имя"))
                .is_err()
        );
        assert!(current(root, Mode::Yandex)?.as_ref() == Some(&active));
        profiles.entries[0].activate(root, Some(&active))?;
        assert!(current(root, Mode::Yandex)?.as_ref() == Some(&old));
        profiles.logout_active(root, &old)?;
        assert!(current(root, Mode::Yandex)?.is_none());
        Ok(())
    }

    #[test]
    fn concurrent_renames_require_confirmation_but_other_profiles_are_merged() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let session = Session::Yandex("fixture-active".into());
        login_if_current(root, &session, None)?;
        let stale = Profiles::default().save_active(root, &session, Some("Дом"))?;
        let id = &stale.entries[0].id;
        Profiles::edit(root, |profiles| {
            profiles.save(Some("Другой"), Session::Yandex("fixture-other".into()))
        })?;
        let fresh = stale.save_active(root, &session, Some("Работа"))?;
        assert_eq!(fresh.entries.len(), 2);
        assert!(stale.save_active(root, &session, Some("Дом 2")).is_err());
        assert!(stale.forget(root, Mode::Yandex, id).is_err());
        assert!(fresh.forget(root, Mode::Spotify, id).is_err());
        assert_eq!(Profiles::load(root)?.profile(id).unwrap().name, "Работа");
        let updated = fresh.forget(root, Mode::Yandex, id)?;
        assert_eq!(updated.entries.len(), 1);
        assert_eq!(updated.entries[0].name, "Другой");
        assert!(fresh.logout_active(root, &session).is_err());
        assert!(current(root, Mode::Yandex)?.as_ref() == Some(&session));
        Ok(())
    }

    #[test]
    fn spotify_login_can_repair_broken_json_but_not_overwrite_a_fresh_login() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::create_dir(root.join("spotify"))?;
        fs::write(session_path(root, Mode::Spotify)?, "{")?;
        let spotify = Session::Spotify(serde_json::to_value(
            librespot_core::authentication::Credentials::with_access_token("fixture"),
        )?);
        login_if_current(root, &spotify, None)?;
        let saved = Profiles::default().save_active(root, &spotify, None)?;
        let named = saved.save_active(root, &spotify, Some("Мой Spotify"))?;
        assert_eq!(named.entries[0].name, "Мой Spotify");
        assert_eq!(named.entries[0].id, saved.entries[0].id);
        assert!(login_if_current(root, &spotify, None).is_err());
        assert!(current(root, Mode::Spotify)?.as_ref() == Some(&spotify));
        Ok(())
    }

    #[test]
    fn a_damaged_profiles_file_is_not_overwritten() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::write(root.join("account-profiles.json"), "{")?;
        assert!(Profiles::edit(root, |_| Ok(())).is_err());
        assert_eq!(fs::read_to_string(root.join("account-profiles.json"))?, "{");
        Ok(())
    }

    #[test]
    fn collisions_are_local_to_a_provider_and_failed_edits_are_atomic() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let one = Session::Yandex("fixture-one".into());
        let two = Session::Yandex("fixture-two".into());
        let other_provider = Session::Spotify(serde_json::to_value(
            librespot_core::authentication::Credentials::with_access_token("fixture"),
        )?);
        Profiles::edit(root, |p| {
            p.save(Some("Дом"), one.clone())?;
            p.save(Some("дОМ"), other_provider)?;
            p.save(Some("На работе"), two.clone())
        })?;
        let original = fs::read(root.join("account-profiles.json"))?;
        assert!(Profiles::edit(root, |p| p.save(Some(" дом "), two)).is_err());
        assert_eq!(fs::read(root.join("account-profiles.json"))?, original);
        let id = Profiles::load(root)?.entries[0].id.clone();
        let renamed = Profiles::edit(root, |p| p.save(Some("До́м"), one.clone()))?;
        assert_eq!(renamed.profile(&id).unwrap().name, "До́м");
        assert_eq!(renamed.entries.len(), 3);
        assert!(renamed.profile(&id).unwrap().matches(&one));
        Ok(())
    }

    #[test]
    fn automatic_names_skip_equivalent_labels_and_legacy_duplicates_remain_readable() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let p = Profiles::edit(root, |p| {
            p.save(Some("пРОФиль １"), Session::Yandex("fixture-a".into()))?;
            p.save(None, Session::Yandex("fixture-b".into()))
        })?;
        assert_eq!(p.entries[1].name, "Профиль 2");
        // Older versions permitted duplicate display names. They can still be renamed by ID.
        let mut legacy = p;
        legacy.entries[0].name = legacy.entries[1].name.clone();
        fs::write(
            root.join("account-profiles.json"),
            serde_json::to_vec(&legacy)?,
        )?;
        let p = Profiles::edit(root, |p| {
            p.save(Some("Дом"), Session::Yandex("fixture-a".into()))
        })?;
        assert_eq!(p.entries[0].name, "Дом");
        assert_eq!(p.entries[1].name, "Профиль 2");
        Ok(())
    }

    #[test]
    fn ambiguous_profile_ids_never_overwrite_an_existing_store() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut p = Profiles::edit(root, |p| {
            p.save(None, Session::Yandex("fixture-a".into()))?;
            p.save(None, Session::Yandex("fixture-b".into()))
        })?;
        for id in [p.entries[0].id.clone(), String::new()] {
            p.entries[1].id = id;
            let stored = serde_json::to_vec(&p)?;
            fs::write(root.join("account-profiles.json"), &stored)?;
            assert!(Profiles::load(root).is_err());
            assert!(Profiles::edit(root, |_| Ok(())).is_err());
            assert_eq!(fs::read(root.join("account-profiles.json"))?, stored);
        }
        Ok(())
    }

    #[test]
    fn activating_a_damaged_spotify_profile_keeps_the_previous_session() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let original = Session::Spotify(serde_json::to_value(
            librespot_core::authentication::Credentials::with_access_token("fixture"),
        )?);
        login_if_current(root, &original, None)?;
        assert!(
            login_if_current(
                root,
                &Session::Spotify(serde_json::Value::Null),
                Some(&original)
            )
            .is_err()
        );
        assert!(current(root, Mode::Spotify)?.is_some_and(|v| v == original));
        Ok(())
    }

    #[test]
    fn spotify_and_yandex_sessions_are_independent() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let spotify = Session::Spotify(serde_json::to_value(
            librespot_core::authentication::Credentials::with_access_token("test"),
        )?);
        login_if_current(root, &Session::Yandex("test".into()), None)?;
        login_if_current(root, &spotify, None)?;
        logout(root, Mode::Yandex)?;
        assert!(current(root, Mode::Spotify)?.is_some_and(|active| active == spotify));
        assert!(current(root, Mode::Yandex)?.is_none());
        Ok(())
    }
}
