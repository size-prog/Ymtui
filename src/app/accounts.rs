use super::{App, Dialog, InputAction, Reply};
use crate::{
    accounts::{self, Profiles, SERVICES, Session},
    api::{Backend, DeviceCode},
    config,
    model::Mode,
};
use anyhow::{Context, Result};
use crossterm::event::KeyCode;
use std::{collections::HashSet, sync::Arc};
use tokio_util::sync::CancellationToken;

pub(super) struct AccountState {
    profiles: Profiles,
    profile_load_error: bool,
    spotify_load_error: bool,
    confirm_logout: Option<Mode>,
    yandex: Option<Session>,
    spotify: Option<Session>,
    environment: bool,
    reauth: HashSet<Mode>,
    pending: Option<PendingLogin>,
    generation: u64,
}

struct PendingLogin {
    source: Mode,
    cancel: CancellationToken,
    code: Option<DeviceCode>,
    spotify_code_received: bool,
}

enum Action {
    Service(Mode),
    Login,
    Save,
    Logout,
    ConfirmLogout,
    CancelLogout,
    Profile(String),
    Information,
    OpenWebsite,
    Resume(Mode),
}

fn public_player(mode: Mode) -> Option<&'static str> {
    match mode {
        Mode::VkMusic => Some("https://vk.com/audio"),
        Mode::SoundCloud => Some("https://soundcloud.com/"),
        _ => None,
    }
}

impl AccountState {
    pub(super) fn load(demo: bool, token: Option<&str>) -> Self {
        let root = config::dir();
        let profiles = if demo {
            Ok(Profiles::default())
        } else {
            Profiles::load(&root)
        };
        let spotify = if demo {
            Ok(None)
        } else {
            accounts::current(&root, Mode::Spotify)
        };
        Self {
            profile_load_error: profiles.is_err(),
            profiles: profiles.unwrap_or_default(),
            spotify_load_error: spotify.is_err(),
            spotify: spotify.unwrap_or_default(),
            confirm_logout: None,
            yandex: token.map(|token| Session::Yandex(token.to_owned())),
            environment: !demo && config::environment_token().is_some(),
            reauth: HashSet::new(),
            pending: None,
            generation: 0,
        }
    }

    fn current(&self, source: Mode) -> Option<&Session> {
        match source {
            Mode::Yandex => self.yandex.as_ref(),
            Mode::Spotify => self.spotify.as_ref(),
            _ => None,
        }
    }
}

impl App {
    pub(crate) fn account_dialog_open(&self) -> bool {
        matches!(
            self.dialog,
            Some(Dialog::Accounts { .. } | Dialog::AccountLogin(_) | Dialog::ForgetAccount { .. })
        )
    }

    pub(crate) fn account_status(&self, source: Mode) -> String {
        if !accounts::supports_login(source) {
            return "Только ссылки · без входа".into();
        }
        if self.demo {
            return "Демо".into();
        }
        if self
            .accounts
            .pending
            .as_ref()
            .is_some_and(|job| job.source == source)
        {
            return "Вход в процессе".into();
        }
        if self.accounts.reauth.contains(&source) {
            return "Требуется повторный вход".into();
        }
        if source == Mode::Yandex && self.accounts.environment {
            return "Подключён через YM_TOKEN".into();
        }
        if source == Mode::Spotify && self.accounts.spotify_load_error {
            return "Не удалось прочитать сохранённую сессию".into();
        }
        let Some(active) = self.accounts.current(source) else {
            return "Требуется вход".into();
        };
        self.accounts.profiles.matching(active).map_or_else(
            || "Подключён".into(),
            |profile| format!("Активен · {}", profile.name),
        )
    }

    pub(super) fn connected_for_playback(&self, source: Mode) -> bool {
        self.accounts.current(source).is_some() && !self.accounts.reauth.contains(&source)
    }

    pub(super) fn prompt_account(&mut self, source: Mode) {
        if !self.demo
            && accounts::supports_login(source)
            && (self.accounts.current(source).is_none() || self.accounts.reauth.contains(&source))
        {
            self.open_accounts(Some(source));
        } else if !self.demo
            && source == Mode::Mixed
            && self.accounts.yandex.is_none()
            && self.accounts.spotify.is_none()
        {
            self.open_accounts(None);
        }
    }

    pub(super) fn open_accounts(&mut self, source: Option<Mode>) {
        self.accounts.confirm_logout = None;
        self.dialog = Some(Dialog::Accounts { source, choice: 0 });
    }

    pub(super) fn prompt_auth_error(&mut self, error: &anyhow::Error) -> bool {
        let Some(required) = error.downcast_ref::<accounts::LoginRequired>() else {
            return false;
        };
        self.accounts.reauth.insert(required.0);
        if self.dialog.is_none() && self.input.is_none() {
            self.open_accounts(Some(required.0));
        }
        true
    }

    fn actions(&self, source: Option<Mode>) -> Vec<(String, Action)> {
        let Some(source) = source else {
            return SERVICES
                .into_iter()
                .map(|mode| {
                    (
                        format!("{} · {}", mode.label(), self.account_status(mode)),
                        Action::Service(mode),
                    )
                })
                .collect();
        };
        if !accounts::supports_login(source) {
            let mut rows = vec![(
                "Только ссылки · аккаунт к ymtui не подключается".into(),
                Action::Information,
            )];
            if public_player(source).is_some() {
                let label = format!("Открыть {} в браузере", source.label());
                let option = if self.demo {
                    (format!("{label} · вне демо"), Action::Information)
                } else {
                    (label, Action::OpenWebsite)
                };
                rows.insert(0, option);
            }
            return rows;
        }
        if self.demo {
            return vec![(
                "Запустите ymtui без --demo для входа".into(),
                Action::Information,
            )];
        }
        if source == Mode::Yandex && self.accounts.environment {
            return vec![(
                "Для смены аккаунта уберите YM_TOKEN и перезапустите ymtui".into(),
                Action::Information,
            )];
        }
        let current = self.accounts.current(source);
        if self.accounts.confirm_logout == Some(source) && current.is_some() {
            let saved =
                current.is_some_and(|session| self.accounts.profiles.matching(session).is_some());
            return vec![
                ("Отмена · остаться в аккаунте".into(), Action::CancelLogout),
                (
                    if saved {
                        "Выйти с устройства · сохранённый профиль останется"
                    } else {
                        "Выйти с устройства · вход понадобится заново"
                    }
                    .into(),
                    Action::ConfirmLogout,
                ),
            ];
        }
        let pending = self
            .accounts
            .pending
            .as_ref()
            .is_some_and(|pending| pending.source == source);
        if pending {
            return vec![("Вернуться к ожидающему входу".into(), Action::Login)];
        }
        let mut actions = vec![(
            if self.accounts.reauth.contains(&source) {
                "Войти заново через браузер"
            } else if current.is_some() {
                "Войти в другой аккаунт"
            } else {
                "Войти через браузер"
            }
            .into(),
            Action::Login,
        )];
        if let Some(other) = self.accounts.pending.as_ref().map(|job| job.source)
            && other != source
        {
            actions[0] = (
                format!("Вернуться ко входу в {}", other.label()),
                Action::Resume(other),
            );
        }
        if current.is_some() {
            actions.push((
                "Сохранить или переименовать текущий профиль".into(),
                Action::Save,
            ));
            actions.push(("Выйти с устройства…".into(), Action::Logout));
        }
        actions.extend(
            self.accounts
                .profiles
                .entries
                .iter()
                .filter(|profile| profile.mode() == source)
                .map(|profile| {
                    let active = current.is_some_and(|session| profile.matches(session));
                    (
                        format!(
                            "{} · {}",
                            if active && self.accounts.reauth.contains(&source) {
                                "Нужен вход"
                            } else if active {
                                "Активен"
                            } else {
                                "Войти"
                            },
                            profile.name
                        ),
                        Action::Profile(profile.id.clone()),
                    )
                }),
        );
        if self.accounts.profile_load_error {
            actions.push((
                "Не удалось прочитать сохранённые профили. Файл не изменён.".into(),
                Action::Information,
            ));
        }
        actions
    }

    pub(crate) fn account_rows(&self, source: Option<Mode>) -> Vec<String> {
        self.actions(source)
            .into_iter()
            .map(|(label, _)| label)
            .collect()
    }

    pub(crate) fn account_can_forget(&self, source: Option<Mode>, index: usize) -> bool {
        matches!(
            self.actions(source).get(index),
            Some((_, Action::Profile(_)))
        )
    }

    pub(crate) fn account_login_lines(&self, source: Mode) -> String {
        let Some(pending) = self
            .accounts
            .pending
            .as_ref()
            .filter(|job| job.source == source)
        else {
            return "Нет ожидающего входа.\n\nEsc — назад".into();
        };
        if let Some(code) = &pending.code {
            return format!(
                "Введите код в браузере\n\n{}\n{}\n\nEnter — открыть браузер · y — копировать код\nEsc — отменить вход",
                code.code, code.url
            );
        }
        match source {
            Mode::Yandex => "Запрашиваем код входа у Яндекса…\n\nEsc — отменить вход".into(),
            Mode::Spotify if pending.spotify_code_received => {
                "Код получен. Подключаем Spotify…\n\nEsc — отменить вход".into()
            }
            _ => "Подтвердите вход Spotify в браузере.\n\nEsc — отменить вход".into(),
        }
    }

    pub(super) fn choose_account(&mut self, source: Option<Mode>, index: usize) {
        let action = self
            .actions(source)
            .into_iter()
            .nth(index)
            .map(|(_, action)| action);
        if let Some(Action::Service(source)) = action {
            self.open_accounts(Some(source));
            return;
        }
        let Some(source) = source else { return };
        match action {
            Some(Action::Login) => self.begin_account_login(source),
            Some(Action::Resume(other)) => self.dialog = Some(Dialog::AccountLogin(other)),
            Some(Action::OpenWebsite) => {
                self.open_accounts(Some(source));
                if let Some(url) = public_player(source) {
                    match open::that_detached(url) {
                        Ok(()) => {
                            self.message("Страница сервиса открыта отдельно от ymtui".into(), false)
                        }
                        Err(_) => self.message(format!("Не удалось открыть браузер: {url}"), true),
                    }
                }
            }
            Some(Action::Save) => {
                self.settings_open = false;
                self.playlist_input(InputAction::ProfileName(source));
                if let Some(profile) = self
                    .accounts
                    .current(source)
                    .and_then(|session| self.accounts.profiles.matching(session))
                {
                    self.input_cursor = profile.name.len();
                    self.input = Some(profile.name.clone());
                }
            }
            Some(Action::Logout) => {
                self.open_accounts(Some(source));
                self.accounts.confirm_logout = Some(source);
            }
            Some(Action::CancelLogout) => self.open_accounts(Some(source)),
            Some(Action::ConfirmLogout) => {
                self.accounts.confirm_logout = None;
                self.cancel_login_for(source);
                if let Err(error) = self
                    .accounts
                    .current(source)
                    .context("Нет активной сессии")
                    .and_then(|session| {
                        self.accounts
                            .profiles
                            .logout_active(&config::dir(), session)
                    })
                    .and_then(|()| self.account_changed(source))
                {
                    self.message(error.to_string(), true);
                } else {
                    self.message(format!("Выполнен выход из {}", source.label()), false);
                }
                self.open_accounts(Some(source));
            }
            Some(Action::Profile(id)) => {
                if self
                    .accounts
                    .current(source)
                    .zip(self.accounts.profiles.profile(&id))
                    .is_some_and(|(session, profile)| profile.matches(session))
                {
                    if self.accounts.reauth.contains(&source) {
                        self.message(
                            "Для этого профиля войдите заново через браузер".into(),
                            true,
                        );
                    }
                    self.open_accounts(Some(source));
                    return;
                }
                self.cancel_login_for(source);
                let result = self
                    .accounts
                    .profiles
                    .profile(&id)
                    .filter(|profile| profile.mode() == source)
                    .context("Профиль этого сервиса не найден")
                    .and_then(|profile| {
                        profile.activate(&config::dir(), self.accounts.current(source))
                    })
                    .and_then(|()| self.account_changed(source));
                match result {
                    Ok(()) => self.message("Профиль подключён".into(), false),
                    Err(error) => self.message(error.to_string(), true),
                }
                self.open_accounts(Some(source));
            }
            _ => self.open_accounts(Some(source)),
        }
    }

    pub(super) fn account_key(&mut self, code: KeyCode) -> bool {
        let (selection, count) = match &self.dialog {
            Some(Dialog::Accounts { source, choice }) => {
                if code == KeyCode::Esc {
                    if self.accounts.confirm_logout.is_some() {
                        self.open_accounts(*source);
                        return true;
                    }
                    let back_to_list = source.is_some() && self.settings_open;
                    self.dialog = back_to_list.then_some(Dialog::Accounts {
                        source: None,
                        choice: 0,
                    });
                    return true;
                }
                if code == KeyCode::Delete
                    && let Some(source) = source
                    && let Some((_, Action::Profile(id))) =
                        self.actions(Some(*source)).into_iter().nth(*choice)
                {
                    self.dialog = Some(Dialog::ForgetAccount {
                        source: *source,
                        id,
                        choice: 0,
                    });
                    return true;
                }
                (*choice, self.actions(*source).len())
            }
            Some(Dialog::ForgetAccount { source, choice, .. }) => {
                if code == KeyCode::Esc {
                    self.open_accounts(Some(*source));
                    return true;
                }
                (*choice, 2)
            }
            Some(Dialog::AccountLogin(source)) => {
                let source = *source;
                match code {
                    KeyCode::Esc => {
                        self.cancel_login_for(source);
                        self.open_accounts(Some(source));
                    }
                    KeyCode::Enter => self.open_device_browser(),
                    KeyCode::Char('y') => {
                        if let Some(code) = self
                            .accounts
                            .pending
                            .as_ref()
                            .and_then(|pending| pending.code.as_ref())
                        {
                            if let Err(error) = crate::clipboard::copy(&code.code) {
                                self.message(error.to_string(), true);
                            } else {
                                self.message("Код входа скопирован".into(), false);
                            }
                        }
                    }
                    _ => (),
                }
                return true;
            }
            _ => return false,
        };
        let next = match code {
            KeyCode::Up | KeyCode::BackTab => (selection + count - 1) % count,
            KeyCode::Down | KeyCode::Tab => (selection + 1) % count,
            KeyCode::Home => 0,
            KeyCode::End => count.saturating_sub(1),
            KeyCode::Enter => {
                self.choose_dialog(selection);
                return true;
            }
            _ => return true,
        };
        if let Some(Dialog::Accounts { choice, .. } | Dialog::ForgetAccount { choice, .. }) =
            &mut self.dialog
        {
            *choice = next;
        }
        true
    }

    pub(super) fn name_current_profile(&mut self, source: Mode, name: &str) {
        let result = self
            .accounts
            .current(source)
            .context("Сначала войдите в аккаунт")
            .and_then(|session| {
                self.accounts
                    .profiles
                    .save_active(&config::dir(), session, Some(name))
            });
        match result {
            Ok(profiles) => {
                self.accounts.profiles = profiles;
                self.accounts.profile_load_error = false;
                self.message("Профиль сохранён".into(), false);
            }
            Err(error) => self.message(error.to_string(), true),
        }
        self.open_accounts(Some(source));
    }

    pub(super) fn confirm_forget(&mut self, source: Mode, id: String, confirmed: bool) {
        if confirmed {
            match self.accounts.profiles.forget(&config::dir(), source, &id) {
                Ok(profiles) => {
                    self.accounts.profiles = profiles;
                    self.accounts.profile_load_error = false;
                    self.message("Сохранённый профиль удалён".into(), false);
                }
                Err(error) => self.message(error.to_string(), true),
            }
        }
        self.open_accounts(Some(source));
    }

    pub(super) fn begin_account_login(&mut self, source: Mode) {
        if self.demo || !accounts::supports_login(source) {
            self.open_accounts(Some(source));
            return;
        }
        if let Some(pending) = &self.accounts.pending {
            let active = pending.source;
            self.dialog = Some(Dialog::AccountLogin(active));
            if active != source {
                self.message(
                    format!("Сначала завершите или отмените вход в {}", active.label()),
                    true,
                );
            }
            return;
        }
        let cancel = CancellationToken::new();
        self.accounts.generation += 1;
        let generation = self.accounts.generation;
        self.accounts.pending = Some(PendingLogin {
            source,
            cancel: cancel.clone(),
            code: None,
            spotify_code_received: false,
        });
        self.dialog = Some(Dialog::AccountLogin(source));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = match source {
                Mode::Yandex => crate::api::login_device(&cancel, |code| {
                    let _ = tx.send(Reply::AccountCode(generation, code));
                })
                .map(Session::Yandex),
                Mode::Spotify => crate::spotify::login(&cancel, || {
                    let _ = tx.send(Reply::SpotifyCodeReceived(generation));
                }),
                _ => unreachable!(),
            };
            let _ = tx.send(Reply::AccountLogin(generation, result));
        });
    }

    pub(super) fn spotify_code_received(&mut self, generation: u64) {
        if generation == self.accounts.generation
            && let Some(pending) = &mut self.accounts.pending
            && pending.source == Mode::Spotify
        {
            pending.spotify_code_received = true;
        }
    }

    fn cancel_login_for(&mut self, source: Mode) {
        if self
            .accounts
            .pending
            .as_ref()
            .is_some_and(|pending| pending.source == source)
        {
            self.accounts.pending.take().unwrap().cancel.cancel();
            self.accounts.generation += 1;
        }
    }

    pub(super) fn account_code(&mut self, generation: u64, code: DeviceCode) {
        if generation != self.accounts.generation {
            return;
        }
        if let Some(pending) = &mut self.accounts.pending
            && pending.source == Mode::Yandex
        {
            pending.code = Some(code);
            self.open_device_browser();
        }
    }

    fn open_device_browser(&mut self) {
        let Some(code) = self
            .accounts
            .pending
            .as_ref()
            .and_then(|pending| pending.code.as_ref())
        else {
            return;
        };
        let result = reqwest::Url::parse(&code.url).ok().filter(|url| {
            url.scheme() == "https"
                && url.username().is_empty()
                && url.password().is_none()
                && url.host_str().is_some_and(|host| {
                    host == "ya.ru" || host == "yandex.ru" || host.ends_with(".yandex.ru")
                })
        });
        match result {
            Some(url) => {
                if let Err(error) = open::that_detached(url.as_str()) {
                    self.message(format!("Не удалось открыть браузер: {error}"), true);
                }
            }
            None => self.message("Не удалось проверить адрес входа Яндекса".into(), true),
        }
    }

    pub(super) fn account_login_result(&mut self, generation: u64, result: Result<Session>) {
        if generation != self.accounts.generation {
            return;
        }
        let Some(pending) = self.accounts.pending.take() else {
            return;
        };
        let source = pending.source;
        let root = config::dir();
        let result = result.and_then(|session| {
            anyhow::ensure!(
                matches!(
                    (source, &session),
                    (Mode::Yandex, Session::Yandex(_)) | (Mode::Spotify, Session::Spotify(_))
                ),
                "Ответ входа не соответствует выбранному сервису"
            );
            accounts::login_if_current(&root, &session, self.accounts.current(source))?;
            self.account_changed(source)?;
            self.accounts.profiles = self
                .accounts
                .profiles
                .save_active(&root, &session, None)
                .context("Вход выполнен, но не удалось сохранить профиль")?;
            self.accounts.profile_load_error = false;
            Ok(())
        });
        match result {
            Ok(()) => self.message(format!("{} · вход выполнен", source.label()), false),
            Err(error) => self.message(format!("Вход в {}: {error}", source.label()), true),
        }
        if matches!(self.dialog, Some(Dialog::AccountLogin(current)) if current == source) {
            self.open_accounts(Some(source));
        }
    }

    fn account_changed(&mut self, source: Mode) -> Result<()> {
        let session = accounts::current(&config::dir(), source)?;
        self.accounts.reauth.remove(&source);
        self.api_lyrics = None;
        if self
            .queue
            .current()
            .is_some_and(|track| track.source == source)
            && (self.audio.playing || self.resolving)
        {
            self.stop();
        }
        if source == Mode::Yandex {
            let token = match &session {
                Some(Session::Yandex(token)) => Some(token.as_str()),
                _ => None,
            };
            self.backend = Arc::new(Backend::new(token, self.demo)?);
            self.yandex_ready = self.demo || token.is_some();
            self.accounts.yandex = session;
            self.account_generation += 1;
            self.liked.clear();
            self.pending_likes.clear();
            self.like_overrides.clear();
            self.likes_ready = false;
            self.reset_radio();
            self.load_likes();
        } else if source == Mode::Spotify {
            self.accounts.spotify = session;
            self.accounts.spotify_load_error = false;
        }
        if self.mode == source || self.mode == Mode::Mixed {
            self.back.clear();
            self.forward.clear();
            self.navigate(self.page.route.clone(), false);
        }
        Ok(())
    }

    pub(super) fn load_likes(&self) {
        if !self.yandex_ready {
            return;
        }
        let generation = self.account_generation;
        let backend = self.backend.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Reply::LikedIds(generation, backend.liked_ids()));
        });
    }
}

#[cfg(test)]
mod controller_tests {
    use super::*;

    fn offline() -> App {
        // Initialize only the demo backend; no real sessions or browser login.
        let mut app = App::new(None, true, true).unwrap();
        app.demo = false;
        app.dialog = None;
        app
    }

    fn pending(source: Mode) -> PendingLogin {
        PendingLogin {
            source,
            cancel: CancellationToken::new(),
            code: None,
            spotify_code_received: false,
        }
    }

    #[test]
    fn link_only_modes_do_not_block_browsing_with_a_login_prompt() {
        let mut app = offline();
        for mode in [Mode::VkMusic, Mode::SoundCloud] {
            app.prompt_account(mode);
            assert!(app.dialog.is_none());
            assert!(app.account_status(mode).contains("без входа"));
            assert!(matches!(app.actions(Some(mode))[0].1, Action::OpenWebsite));
            assert!(public_player(mode).is_some());
            assert!(!app.account_can_forget(Some(mode), 0));
        }
    }

    #[test]
    fn demo_account_menu_cannot_open_an_external_player() {
        let app = App::new(None, true, true).unwrap();
        for mode in [Mode::VkMusic, Mode::SoundCloud] {
            let actions = app.actions(Some(mode));
            assert!(
                actions
                    .iter()
                    .all(|(_, action)| matches!(action, Action::Information))
            );
            assert!(actions.iter().any(|(label, _)| label.contains("демо")));
        }
    }

    #[test]
    fn only_a_rejected_session_loses_the_active_label() -> Result<()> {
        let mut app = offline();
        let mode = Mode::Yandex;
        let session = Session::Yandex("fixture-old".into());
        app.accounts.profiles.save(Some("Дом"), session.clone())?;
        app.accounts
            .profiles
            .save(Some("Работа"), Session::Yandex("fixture-other".into()))?;
        app.accounts.yandex = Some(session);
        assert!(!app.prompt_auth_error(&anyhow::anyhow!("timeout")));
        assert!(
            app.account_rows(Some(mode))
                .iter()
                .any(|row| row == "Активен · Дом")
        );
        assert!(app.prompt_auth_error(&accounts::LoginRequired(mode).into()));
        let rows = app.account_rows(Some(mode));
        assert!(rows.iter().all(|row| !row.contains("Активен")));
        assert!(rows.iter().any(|row| row == "Нужен вход · Дом"));
        assert!(rows.iter().any(|row| row == "Войти · Работа"));
        Ok(())
    }

    #[test]
    fn renaming_prefills_the_current_profile_at_a_utf8_boundary() -> Result<()> {
        let mut app = offline();
        let name = "Музыка 🎧";
        let mode = Mode::Yandex;
        let session = Session::Yandex("fixture-rename".into());
        app.accounts.profiles.save(Some(name), session.clone())?;
        app.accounts.yandex = Some(session);
        app.open_accounts(Some(mode));
        let index = app
            .actions(Some(mode))
            .iter()
            .position(|(_, a)| matches!(a, Action::Save))
            .unwrap();
        app.choose_dialog(index);
        assert_eq!(app.input.as_deref(), Some(name));
        assert_eq!(app.input_cursor, name.len());
        Ok(())
    }

    #[test]
    fn pending_replies_are_isolated_by_generation_and_service() {
        let mut app = offline();
        app.accounts.pending = Some(pending(Mode::Spotify));
        app.accounts.generation = 8;
        app.spotify_code_received(7);
        assert!(app.account_login_lines(Mode::Spotify).contains("браузере"));
        app.spotify_code_received(8);
        assert!(
            app.account_login_lines(Mode::Spotify)
                .contains("Код получен")
        );
        assert!(
            app.account_login_lines(Mode::Yandex)
                .contains("Нет ожидающего")
        );
        app.cancel_login_for(Mode::Spotify);
        app.account_login_result(8, Err(anyhow::anyhow!("obsolete")));
        assert!(!app.status.contains("obsolete"));
        app.accounts.pending = Some(pending(Mode::Yandex));
        app.spotify_code_received(app.accounts.generation);
        assert!(!app.accounts.pending.as_ref().unwrap().spotify_code_received);
        let generation = app.accounts.generation;
        app.account_login_result(generation, Ok(Session::Spotify(serde_json::Value::Null)));
        assert!(app.status.contains("не соответствует"));
        assert!(app.accounts.spotify.is_none() && app.accounts.yandex.is_none());
    }

    #[test]
    fn logout_defaults_to_cancel_and_escape_keeps_the_session() {
        let mut app = offline();
        let mode = Mode::Yandex;
        app.accounts.yandex = Some(Session::Yandex("offline-fixture".into()));
        let index = app
            .actions(Some(mode))
            .iter()
            .position(|(_, a)| matches!(a, Action::Logout))
            .unwrap();
        app.choose_account(Some(mode), index);
        assert!(matches!(app.actions(Some(mode))[0].1, Action::CancelLogout));
        app.account_key(KeyCode::Enter);
        assert_eq!(app.accounts.confirm_logout, None);
        app.choose_account(Some(mode), index);
        app.account_key(KeyCode::Esc);
        assert_eq!(app.accounts.confirm_logout, None);
        assert!(app.accounts.current(mode).is_some());
    }

    #[test]
    fn stored_session_failure_and_expired_environment_session_are_not_reported_as_connected() {
        let mut app = offline();
        app.accounts.spotify_load_error = true;
        assert!(app.account_status(Mode::Spotify).contains("прочитать"));
        app.accounts.environment = true;
        app.accounts.reauth.insert(Mode::Yandex);
        assert!(app.account_status(Mode::Yandex).contains("повторный вход"));
        app.accounts.profile_load_error = true;
        assert!(
            app.account_rows(Some(Mode::Spotify))
                .iter()
                .any(|r| r.contains("Файл не изменён"))
        );
    }
}
