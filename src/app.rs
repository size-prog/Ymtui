use crate::{
    api::{AudioStream, Backend, Wave},
    audio::Audio,
    config::Preferences,
    lyrics::Lyrics,
    media::Media,
    mixed::Library,
    model::*,
};
use anyhow::Result;
use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MediaKeyCode, MouseButton,
        MouseEvent, MouseEventKind,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend, layout::Rect};
use std::{
    collections::{HashMap, HashSet},
    io,
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};
mod accounts;
mod control;
use accounts::AccountState;

// Translate command keys by their position on the standard Russian ЙЦУКЕН
// keyboard. Text input must keep the original characters.
fn shortcut_code(code: KeyCode) -> KeyCode {
    let KeyCode::Char(c) = code else {
        return code;
    };
    const RU: &str = "ёйцукенгшщзхъфывапролджэячсмитьбю.ЁЙЦУКЕНГШЩЗХЪФЫВАПРОЛДЖЭЯЧСМИТЬБЮ,";
    const EN: &str = "`qwertyuiop[]asdfghjkl;'zxcvbnm,./~QWERTYUIOP{}ASDFGHJKL:\"ZXCVBNM<>?";
    KeyCode::Char(
        RU.chars()
            .zip(EN.chars())
            .find_map(|(ru, en)| (c == ru).then_some(en))
            .unwrap_or(c),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Nav,
    Content,
    Queue,
}

pub enum VisibleItems {
    All(usize),
    Filtered(Vec<usize>),
}

impl VisibleItems {
    pub fn len(&self) -> usize {
        match self {
            Self::All(len) => *len,
            Self::Filtered(indices) => indices.len(),
        }
    }

    pub fn get(&self, position: usize) -> Option<usize> {
        match self {
            Self::All(len) => (position < *len).then_some(position),
            Self::Filtered(indices) => indices.get(position).copied(),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.len()).map(|position| self.get(position).unwrap())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hit {
    Panel(Focus),
    Nav(usize),
    Row(usize),
    RowArtist(usize),
    RowAlbum(usize),
    ArtistRadio,
    Queue(usize),
    Seek,
    Previous,
    Pause,
    Next,
    Volume,
    Repeat,
    Shuffle,
    Help,
    Search,
    OpenQueue,
    QueueToggle,
    Back,
    Forward,
    Category(usize),
    Settings,
    Setting(usize),
    Equalizer,
    EqSetting(usize),
    Modes,
    Lyrics,
    LyricsBody,
    LyricsMode,
    LyricLine(u64, u64),
    DialogChoice(usize),
}
pub enum Dialog {
    Modes(usize),
    AddToPlaylist {
        track: Track,
        choice: usize,
    },
    SpotifyGuide,
    Lyrics(LyricsView),
    Accounts {
        source: Option<Mode>,
        choice: usize,
    },
    AccountLogin(Mode),
    ForgetAccount {
        source: Mode,
        id: String,
        choice: usize,
    },
}

pub struct LyricsView {
    pub track: Track,
    pub result: Option<Result<Option<Lyrics>>>,
    pub top: u16,
    pub max_scroll: u16,
    pub page_size: u16,
    pub auto_scroll: bool,
    pub last_active: Option<usize>,
    pub slide_started: Option<Instant>,
    follow_track: bool,
}

impl LyricsView {
    pub fn matches_track(&self, current: Option<&Track>) -> bool {
        current.is_some_and(|track| track.source == self.track.source && track.id == self.track.id)
    }

    fn scroll(&mut self, delta: i16) {
        if self
            .result
            .as_ref()
            .is_some_and(|result| matches!(result, Ok(Some(_))))
        {
            self.auto_scroll = false;
            self.top = self.top.saturating_add_signed(delta).min(self.max_scroll);
        }
    }
}
enum InputAction {
    Filter {
        original: String,
        selected: usize,
        offset: usize,
    },
    NewPlaylist(Option<Track>),
    AddLink(String),
    ProfileName(Mode),
}
enum Reply {
    Page(u64, Result<Page>),
    Stream(u64, Track, Result<AudioStream>),
    Lyrics(u64, Result<Option<Lyrics>>),
    SpotifyTrack(u64, Result<Track>),
    AccountCode(u64, crate::api::DeviceCode),
    AccountLogin(u64, Result<crate::accounts::Session>),
    SpotifyCodeReceived(u64),
    Wave(u64, Station, bool, Result<Wave>),
    Like(u64, String, bool, Result<()>),
    Feedback(u64, Result<()>),
    LikedIds(u64, Result<HashSet<String>>),
    Shared(Result<()>),
    BrowserOpened(std::io::Result<()>),
    Update(Result<Option<crate::update::Release>>),
}
pub const CATEGORIES: [&str; 5] = ["Все", "Жанры", "Настроения", "Занятия", "Другое"];
pub const SETTINGS_COUNT: usize = 17;
const SETTING_EQUALIZER: usize = 14;
const SETTING_ACCOUNTS: usize = 16;

pub(crate) fn setting_is_action(index: usize) -> bool {
    matches!(index, SETTING_EQUALIZER | SETTING_ACCOUNTS)
}

#[derive(Clone)]
struct View {
    page: Page,
    filter: String,
    category: usize,
    nav: usize,
    loading: bool,
}
pub struct App {
    backend: Arc<Backend>,
    yandex_ready: bool,
    accounts: AccountState,
    account_generation: u64,
    pub lyrics_generation: u64,
    pub compact_lyrics: bool,
    api_lyrics: Option<control::LyricsCache>,
    pub mode: Mode,
    pub dialog: Option<Dialog>,
    pub library: Library,
    input_action: Option<InputAction>,
    tx: Sender<Reply>,
    rx: Receiver<Reply>,
    pub demo: bool,
    pub page: Page,
    pub queue: PlaybackQueue,
    pub audio: Audio,
    pub focus: Focus,
    pub nav: usize,
    pub queue_selected: usize,
    pub queue_offset: usize,
    pub show_queue: bool,
    pub queue_visible: bool,
    pub update_available: Option<crate::update::Release>,
    pub update_confirm: bool,
    pub install_update: Option<crate::update::Release>,
    pub help: bool,
    pub help_offset: u16,
    pub help_page_size: u16,
    pub settings_open: bool,
    pub settings_selected: usize,
    pub equalizer_open: bool,
    pub equalizer_selected: usize,
    pub equalizer: crate::equalizer::Equalizer,
    pub discord_rpc: bool,
    pub discord: crate::discord::Discord,
    pub theme: crate::config::Theme,
    pub visual: crate::config::Visual,
    pub lightning: bool,
    pub show_cover: bool,
    pub covers: crate::cover::Covers,
    pub animation_started: Instant,
    pub input: Option<String>,
    pub input_cursor: usize,
    pub filter: String,
    pub category: usize,
    pub loading: bool,
    pub resolving: bool,
    pub status: String,
    pub status_error: bool,
    pub quit: bool,
    pub hits: Vec<(Rect, Hit)>,
    pub liked: HashSet<String>,
    pending_likes: HashSet<String>,
    like_overrides: HashMap<String, bool>,
    likes_ready: bool,
    back: Vec<View>,
    forward: Vec<View>,
    page_generation: u64,
    play_generation: u64,
    playback_error: Option<&'static str>,
    pause_pending: bool,
    radio_generation: u64,
    radio: Option<(Station, String)>,
    radio_pending: bool,
    radio_retry: Instant,
    batches: HashMap<String, String>,
    pub radio_name: Option<String>,
    radio_waiting: bool,
    media: Option<Media>,
    media_track: String,
    last_media: Instant,
    last_click: Option<(u16, u16, Hit, Instant)>,
    status_since: Instant,
}
impl App {
    pub fn new(token: Option<&str>, demo: bool, no_media: bool) -> Result<Self> {
        let backend = Arc::new(Backend::new(token, demo)?);
        let (tx, rx) = mpsc::channel();
        let prefs = if demo {
            Preferences::default()
        } else {
            Preferences::load()
        };
        let accounts = AccountState::load(demo, token);
        let library = if demo {
            Ok(Library::default())
        } else {
            Library::load(&crate::config::dir())
        };
        let library_error = library.as_ref().err().map(ToString::to_string);
        let mut audio = Audio::new(demo, prefs.volume)?;
        let mut equalizer = prefs.equalizer;
        equalizer.sanitize();
        audio.set_equalizer(&equalizer)?;
        let (media, warning) = if no_media || demo {
            (None, None)
        } else {
            match Media::new() {
                Ok(m) => (Some(m), None),
                Err(e) => (None, Some(format!("Медиакнопки недоступны: {e}"))),
            }
        };
        let now = Instant::now();
        let mut app = Self {
            backend,
            yandex_ready: demo || token.is_some(),
            accounts,
            account_generation: 0,
            mode: if demo { Mode::Yandex } else { prefs.mode },
            dialog: None,
            library: library.unwrap_or_default(),
            input_action: None,
            tx,
            rx,
            demo,
            page: Page::empty(Route::Home),
            queue: PlaybackQueue::default(),
            audio,
            focus: Focus::Content,
            nav: 0,
            queue_selected: 0,
            queue_offset: 0,
            show_queue: prefs.show_queue,
            queue_visible: prefs.show_queue,
            update_available: None,
            update_confirm: false,
            install_update: None,
            help: false,
            help_offset: 0,
            help_page_size: 1,
            settings_open: false,
            settings_selected: 0,
            equalizer_open: false,
            equalizer_selected: 0,
            equalizer,
            discord_rpc: prefs.discord_rpc,
            discord: crate::discord::Discord::new(demo),
            theme: prefs.theme,
            visual: prefs.visual,
            lightning: prefs.lightning,
            show_cover: prefs.show_cover,
            covers: crate::cover::Covers::new(),
            animation_started: now,
            input: None,
            input_cursor: 0,
            filter: String::new(),
            category: 0,
            loading: false,
            resolving: false,
            status: String::new(),
            status_error: false,
            quit: false,
            hits: vec![],
            liked: HashSet::new(),
            pending_likes: HashSet::new(),
            like_overrides: HashMap::new(),
            likes_ready: false,
            back: vec![],
            forward: vec![],
            page_generation: 0,
            play_generation: 0,
            playback_error: None,
            lyrics_generation: 0,
            compact_lyrics: false,
            api_lyrics: None,
            pause_pending: false,
            radio_generation: 0,
            radio: None,
            radio_pending: false,
            radio_retry: now,
            batches: HashMap::new(),
            radio_name: None,
            radio_waiting: false,
            media,
            media_track: String::new(),
            last_media: now,
            last_click: None,
            status_since: now,
        };
        app.navigate(Route::Home, false);
        app.load_likes();
        app.prompt_account(app.mode);
        if let Some(w) = warning {
            app.message(w, true);
        }
        if let Some(error) = library_error {
            app.message(error, true);
        }
        Ok(app)
    }
    pub fn check_updates(&self) {
        if !cfg!(all(target_os = "windows", target_arch = "x86_64")) {
            return;
        }
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Reply::Update(crate::update::check()));
        });
    }
    pub fn message(&mut self, s: String, error: bool) {
        self.status = s;
        self.status_error = error;
        self.status_since = Instant::now();
    }
    fn select_mode(&mut self, mode: Mode) {
        if self.mode == mode {
            self.prompt_account(mode);
            return;
        }
        self.mode = mode;
        self.back.clear();
        self.forward.clear();
        if !self.demo
            && let Err(error) = self.save()
        {
            self.message(format!("Не удалось сохранить режим: {error}"), true);
        }
        self.navigate(
            if mode == Mode::Mixed {
                Route::MixedLibrary
            } else {
                Route::Home
            },
            false,
        );
        self.prompt_account(mode);
    }
    fn playlist_input(&mut self, action: InputAction) {
        self.input = Some(String::new());
        self.input_cursor = 0;
        self.input_action = Some(action);
    }
    pub fn input_prompt(&self) -> (&'static str, &'static str, &'static str) {
        match self.input_action {
            Some(InputAction::NewPlaylist(_)) => {
                ("Новый смешанный плейлист", "Название плейлиста", "создать")
            }
            Some(InputAction::AddLink(_)) => (
                "Добавить трек по ссылке",
                "Вставьте прямую HTTPS-ссылку на трек",
                "добавить",
            ),
            Some(InputAction::ProfileName(_)) => (
                "Сохранить профиль",
                "Введите имя для текущей сессии",
                "сохранить",
            ),
            Some(InputAction::Filter { .. }) if self.page.route == Route::Queue => (
                "Фильтр очереди",
                "Название трека или исполнитель",
                "применить",
            ),
            Some(InputAction::Filter { .. }) => ("Фильтр станций", "Название станции", "применить"),
            None if self.mode == Mode::Yandex => (
                "Поиск по Яндекс Музыке",
                "Название трека, имя исполнителя или альбом",
                "найти",
            ),
            None => (
                "Поиск",
                "Название трека, имя исполнителя или альбом",
                "найти",
            ),
        }
    }
    fn edit_library(&mut self, edit: impl FnOnce(&mut Library) -> Result<()>) -> bool {
        let dir = (!self.demo).then(crate::config::dir);
        match self.library.edit(dir.as_deref(), edit) {
            Ok(()) => {
                if matches!(
                    self.page.route,
                    Route::MixedLibrary | Route::MixedPlaylist(_)
                ) {
                    let selection = self.page.selected;
                    self.page = self.library.page(self.page.route.clone());
                    self.page.selected = selection.min(self.page.items.len().saturating_sub(1));
                }
                true
            }
            Err(error) => {
                self.message(format!("Смешанные плейлисты: {error}"), true);
                false
            }
        }
    }
    fn choose_dialog(&mut self, index: usize) {
        match self.dialog.take() {
            Some(Dialog::Modes(_)) => {
                if let Some(mode) = Mode::ALL.get(index) {
                    self.select_mode(*mode);
                }
            }
            Some(Dialog::AddToPlaylist { track, .. }) => {
                if index == 0 {
                    self.playlist_input(InputAction::NewPlaylist(Some(track)));
                } else if let Some(playlist) = self.library.playlists.get(index - 1) {
                    let id = playlist.id.clone();
                    if self.edit_library(|library| library.add(&id, track)) {
                        self.message("Трек сохранён в смешанном плейлисте".into(), false);
                    }
                }
            }
            Some(Dialog::Accounts { source, .. }) => self.choose_account(source, index),
            Some(Dialog::ForgetAccount { source, id, .. }) => {
                self.confirm_forget(source, id, index == 1)
            }
            _ => (),
        }
    }
    fn handle_dialog_key(&mut self, code: KeyCode) -> bool {
        if self.account_key(code) {
            return true;
        }
        let count = match &mut self.dialog {
            Some(Dialog::Lyrics(view)) => {
                let page = view.page_size.min(i16::MAX as u16) as i16;
                match code {
                    KeyCode::Esc | KeyCode::F(6) => self.dialog = None,
                    KeyCode::Down | KeyCode::Char('j') => view.scroll(1),
                    KeyCode::Up | KeyCode::Char('k') => view.scroll(-1),
                    KeyCode::PageDown => view.scroll(page),
                    KeyCode::PageUp => view.scroll(-page),
                    KeyCode::Home => {
                        view.auto_scroll = false;
                        view.top = 0;
                    }
                    KeyCode::End => {
                        view.auto_scroll = false;
                        view.top = view.max_scroll;
                    }
                    KeyCode::Enter => view.auto_scroll = true,
                    KeyCode::Tab
                        if matches!(&view.result, Some(Ok(Some(l))) if l.timed)
                            && self.audio.playing
                            && view.matches_track(self.queue.current()) =>
                    {
                        self.compact_lyrics = !self.compact_lyrics;
                        view.auto_scroll = true;
                    }
                    KeyCode::Char(' ') => self.pause(),
                    KeyCode::Char('n') => self.next(false),
                    KeyCode::Char('p') => self.previous(),
                    KeyCode::Left => self.action(|s| s.audio.seek(s.audio.position() - 5.0)),
                    KeyCode::Right => self.action(|s| s.audio.seek(s.audio.position() + 5.0)),
                    KeyCode::Char('+') | KeyCode::Char('=') => {
                        self.action(|s| s.audio.set_volume(s.audio.volume + 5.0))
                    }
                    KeyCode::Char('-') => self.action(|s| s.audio.set_volume(s.audio.volume - 5.0)),
                    KeyCode::Char('r') => self.queue.repeat.cycle(),
                    KeyCode::Char('s') => self.queue.shuffle = !self.queue.shuffle,
                    KeyCode::F(3) => self.equalizer_open = true,
                    KeyCode::F(1) | KeyCode::Char('?') => self.help = true,
                    KeyCode::Char('6') => {
                        self.dialog = None;
                        self.open_nav(5);
                    }
                    _ => (),
                }
                return true;
            }
            Some(Dialog::Modes(_)) => Mode::ALL.len(),
            Some(Dialog::AddToPlaylist { .. }) => self.library.playlists.len() + 1,
            Some(Dialog::SpotifyGuide) => {
                if code == KeyCode::Char('i') {
                    self.dialog = None;
                    self.login_spotify();
                    return true;
                }
                if code == KeyCode::Char('y') {
                    let tx = self.tx.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(Reply::Shared(crate::clipboard::copy(
                            "https://developer.spotify.com/documentation/web-api/tutorials/getting-started",
                        )));
                    });
                }
                if matches!(code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('g')) {
                    self.dialog = None;
                }
                return true;
            }
            Some(
                Dialog::Accounts { .. } | Dialog::AccountLogin(_) | Dialog::ForgetAccount { .. },
            ) => unreachable!(),
            None => return false,
        };
        let selection = match self.dialog.as_mut().unwrap() {
            Dialog::Modes(selection)
            | Dialog::AddToPlaylist {
                choice: selection, ..
            } => selection,
            _ => unreachable!(),
        };
        match code {
            KeyCode::Esc | KeyCode::F(4) => self.dialog = None,
            KeyCode::Up | KeyCode::BackTab => *selection = (*selection + count - 1) % count,
            KeyCode::Down | KeyCode::Tab => *selection = (*selection + 1) % count,
            KeyCode::Enter => {
                let index = *selection;
                self.choose_dialog(index);
            }
            _ => (),
        }
        true
    }
    pub fn navigate(&mut self, route: Route, remember: bool) {
        if remember {
            self.back.push(self.view());
            self.forward.clear();
        }
        match &route {
            Route::Home => self.nav = 0,
            Route::Radio => self.nav = 1,
            Route::Liked => self.nav = 2,
            Route::Playlists
            | Route::Playlist(_, _)
            | Route::SpotifyPlaylist(_)
            | Route::MixedLibrary
            | Route::MixedPlaylist(_) => self.nav = 3,
            Route::Search(_) => self.nav = 4,
            Route::Queue => self.nav = 5,
            _ => (),
        }
        self.page_generation += 1;
        self.filter.clear();
        self.category = 0;
        self.page = Page::empty(route.clone());
        self.focus = Focus::Content;
        if route == Route::Queue {
            self.sync_queue_page();
            self.loading = false;
            return;
        }
        if matches!(route, Route::MixedLibrary | Route::MixedPlaylist(_)) {
            self.page = self.library.page(route);
            self.loading = false;
            return;
        }
        let spotify = self.mode == Mode::Spotify || matches!(route, Route::SpotifyPlaylist(_));
        let mixed_home = !self.demo
            && self.mode == Mode::Mixed
            && route == Route::Home
            && crate::spotify::connected();
        let mixed_search = !self.demo
            && self.mode == Mode::Mixed
            && matches!(route, Route::Search(_))
            && crate::spotify::connected();
        if !spotify
            && !mixed_home
            && !mixed_search
            && (!matches!(self.mode, Mode::Yandex | Mode::Mixed) || !self.yandex_ready)
        {
            self.page.title = self.mode.label().into();
            self.page.description = match self.mode {
                Mode::Spotify => unreachable!(),
                Mode::VkMusic | Mode::SoundCloud => "Встроенное подключение пока недоступно. В смешанном режиме можно сохранить прямую ссылку на трек.",
                Mode::Mixed => "i — подключить аккаунт · локальные списки в разделе «Плейлисты».",
                Mode::Yandex => "i — открыть аккаунты Яндекс Музыки и войти.",
            }.into();
            self.loading = false;
            return;
        }
        self.loading = true;
        let id = self.page_generation;
        let b = self.backend.clone();
        let tx = self.tx.clone();
        let yandex_ready = self.yandex_ready;
        let demo = self.demo;
        std::thread::spawn(move || {
            let result = if spotify && demo {
                let mut page = Page::empty(route);
                page.title = "Spotify".into();
                page.description = "Деморежим · для входа и воспроизведения запустите ymtui".into();
                Ok(page)
            } else if spotify {
                crate::spotify::page(route)
            } else if mixed_home {
                let mut page = if yandex_ready {
                    b.page(route.clone())
                        .unwrap_or_else(|_| Page::empty(route.clone()))
                } else {
                    Page::empty(route)
                };
                page.title = "Подборки".into();
                match crate::spotify::page(Route::Playlists) {
                    Ok(spotify) => page.items.extend(spotify.items),
                    Err(error) => page.description.push_str(&format!(" · Spotify: {error}")),
                }
                Ok(page)
            } else if mixed_search {
                let mut page = Page::empty(route.clone());
                page.title = "Смешанный поиск".into();
                let mut errors = Vec::new();
                if yandex_ready {
                    match b.page(route.clone()) {
                        Ok(result) => page.items.extend(
                            result
                                .items
                                .into_iter()
                                .filter(|item| matches!(item, Item::Track(_))),
                        ),
                        Err(error) => errors.push(format!("Яндекс Музыка: {error}")),
                    }
                }
                match crate::spotify::page(route) {
                    Ok(result) => page.items.extend(result.items),
                    Err(error) => errors.push(format!("Spotify: {error}")),
                }
                page.description = errors.join(" · ");
                Ok(page)
            } else {
                b.page(route)
            };
            let _ = tx.send(Reply::Page(id, result));
        });
    }
    fn history(&mut self, forward: bool) {
        let page = if forward {
            self.forward.pop()
        } else {
            self.back.pop()
        };
        if let Some(p) = page {
            if forward {
                self.back.push(self.view());
            } else {
                self.forward.push(self.view());
            }
            self.page_generation += 1;
            self.page = p.page;
            if matches!(
                self.page.route,
                Route::MixedLibrary | Route::MixedPlaylist(_)
            ) {
                let selection = self.page.selected;
                self.page = self.library.page(self.page.route.clone());
                self.page.selected = selection.min(self.page.items.len().saturating_sub(1));
            }
            self.nav = p.nav;
            self.filter = p.filter;
            self.category = p.category;
            self.loading = p.loading;
            self.focus = Focus::Content;
            if self.loading {
                self.navigate(self.page.route.clone(), false);
            }
            self.sync_queue_page();
        }
    }
    fn view(&self) -> View {
        View {
            page: self.page.clone(),
            filter: self.filter.clone(),
            category: self.category,
            nav: self.nav,
            loading: self.loading,
        }
    }
    fn open_input(&mut self, global: bool) {
        self.input_action = (!global).then(|| InputAction::Filter {
            original: self.filter.clone(),
            selected: self.page.selected,
            offset: self.page.offset,
        });
        let value = if global {
            if let Route::Search(q) = &self.page.route {
                q.clone()
            } else {
                String::new()
            }
        } else {
            self.filter.clone()
        };
        self.input_cursor = value.len();
        self.input = Some(value);
    }
    fn preview_filter(&mut self) {
        if matches!(self.input_action, Some(InputAction::Filter { .. }))
            && let Some(query) = &self.input
            && *query != self.filter
        {
            self.filter.clone_from(query);
            self.page.selected = 0;
            self.page.offset = 0;
        }
    }
    pub fn paste(&mut self, value: &str) {
        if self.update_available.is_some() {
            return;
        }
        if let Some(input) = self.input.as_mut() {
            let value: String = value
                .chars()
                .map(|c| if c.is_whitespace() { ' ' } else { c })
                .filter(|c| !c.is_control())
                .collect();
            self.input_cursor = self.input_cursor.min(input.len());
            input.insert_str(self.input_cursor, &value);
            self.input_cursor += value.len();
            self.preview_filter();
        }
    }
    pub fn visible(&self) -> VisibleItems {
        let category = CATEGORIES[self.category];
        let query = normalized(&self.filter);
        if category == CATEGORIES[0] && query.is_empty() {
            return VisibleItems::All(self.page.items.len());
        }
        VisibleItems::Filtered(
            self.page
                .items
                .iter()
                .enumerate()
                .filter(|(_, item)| match item {
                    Item::Station(station) => station.matches(category, &query),
                    _ => {
                        query.is_empty()
                            || normalized(&format!("{} {}", item.title(), item.subtitle()))
                                .contains(&query)
                    }
                })
                .map(|(index, _)| index)
                .collect(),
        )
    }
    pub fn selected(&self) -> Option<Item> {
        if self.focus == Focus::Queue {
            return self
                .queue
                .tracks
                .get(self.queue_selected)
                .cloned()
                .map(Item::Track);
        }
        self.visible()
            .get(self.page.selected)
            .and_then(|i| self.page.items.get(i))
            .cloned()
    }
    fn selected_track(&self) -> Option<Track> {
        match self.selected() {
            Some(Item::Track(t)) => Some(t),
            _ => self.queue.current().cloned(),
        }
    }

    fn open_lyrics(&mut self, selected: bool) {
        let current = self.queue.current().cloned();
        let follow_track = !selected && current.is_some();
        let track = if selected {
            self.selected_track()
        } else {
            current.or_else(|| self.selected_track())
        };
        if let Some(track) = track {
            self.load_lyrics(track, follow_track);
        } else {
            self.message("Выберите трек, чтобы открыть его текст".into(), false);
        }
    }

    fn load_lyrics(&mut self, track: Track, follow_track: bool) {
        self.lyrics_generation += 1;
        self.dialog = Some(Dialog::Lyrics(LyricsView {
            track: track.clone(),
            result: None,
            top: 0,
            max_scroll: 0,
            page_size: 1,
            auto_scroll: true,
            last_active: None,
            slide_started: None,
            follow_track,
        }));
        let generation = self.lyrics_generation;
        let tx = self.tx.clone();
        self.fetch_lyrics(track, move |result| {
            let _ = tx.send(Reply::Lyrics(generation, result));
        });
    }

    fn fetch_lyrics(
        &self,
        track: Track,
        done: impl FnOnce(Result<Option<Lyrics>>) + Send + 'static,
    ) {
        let backend = self.backend.clone();
        let demo = self.demo;
        std::thread::spawn(move || {
            let result = if demo {
                Ok(Lyrics::lrc(
                    "[00:00]Пример синхронного текста\n[00:04]Текущая строка выделяется\n[00:08]Прокрутите текст или нажмите Enter для автопрокрутки",
                ))
            } else {
                match track.source {
                    Mode::Yandex => backend.lyrics(&track.id),
                    Mode::Spotify => crate::spotify::lyrics(&track.id),
                    Mode::Mixed | Mode::VkMusic | Mode::SoundCloud => Ok(None),
                }
            };
            done(result);
        });
    }
    fn sync_queue_page(&mut self) {
        if self.page.route == Route::Queue {
            self.page.title = "Очередь воспроизведения".into();
            self.page.description =
                "Enter Слушать · Delete Удалить · J/K Переставить · e Добавить трек".into();
            self.page.items = self.queue.tracks.iter().cloned().map(Item::Track).collect();
            self.page.selected = self
                .page
                .selected
                .min(self.visible().len().saturating_sub(1));
        }
    }
    fn update_current_track(&mut self, track: &Track) {
        if let Some(index) = self.queue.index {
            self.queue.tracks[index].clone_from(track);
            if self.page.route == Route::Queue
                && let Some(Item::Track(row)) = self.page.items.get_mut(index)
            {
                row.clone_from(track);
            }
        }
    }
    fn reset_radio(&mut self) {
        self.radio_generation += 1;
        self.radio = None;
        self.radio_name = None;
        self.radio_pending = false;
        self.radio_waiting = false;
        self.batches.clear();
    }
    fn selected_queue_index(&self) -> Option<usize> {
        match self.focus {
            Focus::Queue => {
                (self.queue_selected < self.queue.tracks.len()).then_some(self.queue_selected)
            }
            Focus::Content if self.page.route == Route::Queue => {
                self.visible().get(self.page.selected)
            }
            _ => None,
        }
    }
    pub fn activate(&mut self) {
        if self.focus == Focus::Nav {
            self.open_nav(self.nav);
            return;
        }
        if self.focus == Focus::Queue || self.page.route == Route::Queue {
            if let Some(i) = self.selected_queue_index() {
                self.feedback("skip");
                self.queue.index = Some(i);
                self.start_current();
            }
            return;
        }
        match self.selected() {
            Some(Item::Track(_)) => {
                self.feedback("skip");
                self.reset_radio();
                let visible = self.visible();
                let mut tracks = Vec::new();
                let mut index = 0;
                for (row, i) in visible.iter().enumerate() {
                    if let Item::Track(track) = &self.page.items[i] {
                        if row == self.page.selected {
                            index = tracks.len();
                        }
                        tracks.push(track.clone());
                    }
                }
                self.queue.replace(tracks, index);
                self.start_current();
            }
            Some(Item::Artist(a)) => self.navigate(Route::Artist(a.id), true),
            Some(Item::ArtistTracks(a)) => self.navigate(Route::ArtistTracks(a.id), true),
            Some(Item::Album(a)) => self.navigate(Route::Album(a.id), true),
            Some(Item::Playlist(p)) if p.source == Mode::Spotify => {
                self.navigate(Route::SpotifyPlaylist(p.kind), true)
            }
            Some(Item::Playlist(p)) => self.navigate(Route::Playlist(p.uid, p.kind), true),
            Some(Item::MixedPlaylist { id, .. }) => self.navigate(Route::MixedPlaylist(id), true),
            Some(Item::Station(s)) => self.open_radio(s),
            None => (),
        }
    }
    pub fn open_nav(&mut self, i: usize) {
        match i {
            0 => self.navigate(Route::Home, true),
            1 => self.navigate(Route::Radio, true),
            2 => self.navigate(Route::Liked, true),
            3 if self.mode == Mode::Mixed => self.navigate(Route::MixedLibrary, true),
            3 => self.navigate(Route::Playlists, true),
            4 => self.open_input(true),
            5 => self.navigate(Route::Queue, true),
            _ => (),
        }
    }
    fn artist_radio(&mut self) {
        let id = if let Route::Artist(id) | Route::ArtistTracks(id) = &self.page.route {
            Some(id.clone())
        } else {
            self.selected_track()
                .and_then(|t| t.artists.first().map(|a| a.id.clone()))
        };
        if let Some(id) = id {
            self.open_radio(Station {
                id: format!("artist:{id}"),
                title: "Радио исполнителя".into(),
                category: "Другое".into(),
            });
        }
    }
    fn open_artist(&mut self) {
        match self.selected() {
            Some(Item::Artist(a)) => self.navigate(Route::Artist(a.id), true),
            _ => {
                if let Some(t) = self.selected_track() {
                    self.track_artist(t);
                }
            }
        }
    }
    fn track_artist(&mut self, t: Track) {
        if t.source != Mode::Yandex {
            return;
        }
        if t.artists.len() == 1 {
            self.navigate(Route::Artist(t.artists[0].id.clone()), true);
        } else if !t.artists.is_empty() {
            self.back.push(self.view());
            self.forward.clear();
            self.page_generation += 1;
            self.loading = false;
            self.filter.clear();
            self.category = 0;
            self.page = Page {
                route: Route::Search(t.title.clone()),
                title: format!("Исполнители · {}", t.title),
                description: "Выберите исполнителя и нажмите Enter".into(),
                items: t.artists.into_iter().map(Item::Artist).collect(),
                selected: 0,
                offset: 0,
            };
        }
    }
    fn open_album(&mut self) {
        if let Some(t) = self.selected_track()
            && !t.album.id.is_empty()
        {
            self.navigate(Route::Album(t.album.id), true);
        }
    }
    fn start_current(&mut self) {
        self.start_current_as(false);
    }
    fn start_current_as(&mut self, paused: bool) {
        let Some(track) = self.queue.current().cloned() else {
            return;
        };
        self.play_generation += 1;
        self.playback_error = None;
        self.resolving = true;
        self.pause_pending = paused;
        self.radio_waiting = false;
        if let Err(e) = self.audio.stop() {
            self.message(e.to_string(), true);
        }
        if track.source == Mode::Spotify && !self.demo {
            if track.duration_ms == 0 {
                let generation = self.play_generation;
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(Reply::SpotifyTrack(
                        generation,
                        crate::spotify::track(&track.id),
                    ));
                });
            } else {
                self.start_spotify(track);
            }
            return;
        }
        if track.source != Mode::Yandex || !self.yandex_ready {
            self.playback_error = Some("unavailable_source");
            self.resolving = false;
            if track.source == Mode::Spotify {
                self.dialog = Some(Dialog::SpotifyGuide);
            }
            self.message(
                format!(
                    "Источник «{}» недоступен для воспроизведения",
                    track.source.label()
                ),
                true,
            );
            return;
        }
        let generation = self.play_generation;
        let tx = self.tx.clone();
        let b = self.backend.clone();
        std::thread::spawn(move || {
            let track = if track.duration_ms == 0 {
                b.resolve_track(&track.id).unwrap_or(track)
            } else {
                track
            };
            let result = b.stream(&track.id);
            let _ = tx.send(Reply::Stream(generation, track, result));
        });
    }
    fn start_spotify(&mut self, track: Track) {
        self.resolving = false;
        self.update_current_track(&track);
        if let Err(error) = self
            .audio
            .play_spotify(&track.id, track.duration(), self.pause_pending)
        {
            self.playback_error = Some("playback_failed");
            self.message(error.to_string(), true);
            self.dialog = Some(Dialog::SpotifyGuide);
        }
    }
    fn login_spotify(&mut self) {
        self.begin_account_login(Mode::Spotify);
    }
    fn cancel_playback(&mut self) {
        // A resolver can finish after the mixer stops but before radio refills.
        self.play_generation += 1;
        self.playback_error = None;
        self.resolving = false;
        self.pause_pending = false;
        self.action(|s| s.audio.stop());
    }
    fn next(&mut self, natural: bool) {
        if self.radio_waiting {
            self.fetch_radio(false);
            return;
        }
        self.feedback(if natural { "trackFinished" } else { "skip" });
        if self.queue.advance(natural) {
            self.start_current();
            return;
        }
        self.cancel_playback();
        if self.radio.is_some() {
            self.radio_waiting = true;
            self.fetch_radio(false);
        } else {
            self.message(
                "Очередь закончилась. Выберите музыку или запустите волну".into(),
                false,
            );
        }
    }
    fn previous(&mut self) {
        if self.audio.playing && self.audio.position() > 3.0 {
            self.action(|s| s.audio.seek(0.0));
        } else {
            self.previous_track();
        }
    }
    fn previous_track(&mut self) {
        self.feedback("skip");
        self.queue.previous();
        self.start_current();
    }
    fn pause(&mut self) {
        if self.resolving || self.radio_waiting {
            self.set_paused(!self.pause_pending);
        } else if self.audio.playing {
            self.set_paused(!self.audio.paused);
        } else if self.queue.current().is_some() {
            self.start_current();
        } else {
            self.activate();
        }
    }
    fn set_paused(&mut self, paused: bool) {
        if self.resolving || self.radio_waiting {
            self.pause_pending = paused;
            self.message(
                if paused {
                    "Трек загрузится на паузе"
                } else {
                    "Трек начнёт играть после загрузки"
                }
                .into(),
                false,
            );
        } else if self.audio.playing {
            if self.audio.paused != paused {
                self.action(|s| s.audio.pause(paused));
            }
        } else if !paused {
            self.start_current();
        }
    }
    fn stop(&mut self) {
        self.feedback("skip");
        self.cancel_playback();
        self.reset_radio();
        self.message(
            "Воспроизведение остановлено · пробел — продолжить".into(),
            false,
        );
    }
    fn action(&mut self, f: impl FnOnce(&mut Self) -> Result<()>) {
        if let Err(e) = f(self) {
            self.message(e.to_string(), true);
        }
    }
    fn open_radio(&mut self, station: Station) {
        self.feedback("skip");
        self.reset_radio();
        self.cancel_playback();
        self.queue.replace(vec![], 0);
        self.radio_name = Some(station.title.clone());
        self.radio = Some((station, String::new()));
        self.radio_waiting = true;
        self.fetch_radio(true);
    }
    fn fetch_radio(&mut self, initial: bool) {
        if self.radio_pending {
            return;
        }
        let Some((station, session)) = self.radio.clone() else {
            return;
        };
        self.radio_pending = true;
        let tx = self.tx.clone();
        let b = self.backend.clone();
        let generation = self.radio_generation;
        let history = self
            .queue
            .tracks
            .iter()
            .rev()
            .take(100)
            .map(|t| t.id.clone())
            .collect::<Vec<_>>();
        std::thread::spawn(move || {
            let r = b.wave(&station.id, &session, &history);
            let _ = tx.send(Reply::Wave(generation, station, initial, r));
        });
    }
    fn feedback(&mut self, event: &str) {
        let Some((_, session)) = &self.radio else {
            return;
        };
        if self
            .queue
            .current()
            .is_some_and(|track| track.source != Mode::Yandex)
        {
            return;
        }
        let track = self
            .queue
            .current()
            .map(|t| t.id.clone())
            .unwrap_or_default();
        let batch = self.batches.get(&track).cloned().unwrap_or_default();
        let b = self.backend.clone();
        let session = session.clone();
        let event = event.to_owned();
        let position = self.audio.position();
        let tx = self.tx.clone();
        let generation = self.account_generation;
        std::thread::spawn(move || {
            let _ = tx.send(Reply::Feedback(
                generation,
                b.feedback(&session, &batch, &event, &track, position),
            ));
        });
    }
    fn public_track_url(track: &Track) -> Result<String> {
        // Rebuild a known public provider URL from its validated track identity;
        // never hand a raw pasted URL or arbitrary stored text to the OS.
        let public = crate::mixed::track_from_link(&track.share_url())?;
        anyhow::ensure!(public.same_track(track), "Invalid public track identity");
        Ok(public.share_url())
    }
    fn open_track_in_browser(&mut self) {
        if self.demo {
            self.message("В деморежиме браузер не открывается".into(), false);
            return;
        }
        let Some(track) = self.selected_track() else {
            self.message("Выберите трек, чтобы открыть его в браузере".into(), false);
            return;
        };
        let Ok(url) = Self::public_track_url(&track) else {
            self.message("Для трека нет публичной ссылки".into(), true);
            return;
        };
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Reply::BrowserOpened(open::that_detached(url)));
        });
    }
    fn share(&mut self) {
        let Some(track) = self.selected_track() else {
            self.message("Выберите трек для копирования ссылки".into(), false);
            return;
        };
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Reply::Shared(crate::clipboard::copy(&track.share_url())));
        });
    }
    pub fn like_status(&self, id: &str) -> Option<bool> {
        self.likes_ready.then(|| self.liked.contains(id))
    }
    fn like(&mut self) {
        if !self.likes_ready {
            self.message(
                "Отметки ещё загружаются. Попробуйте через несколько секунд; F5 — повторить".into(),
                false,
            );
            return;
        }
        let Some(t) = self.selected_track() else {
            return;
        };
        if t.source != Mode::Yandex {
            self.message(
                format!("Поставить отметку в {} пока нельзя", t.source.label()),
                true,
            );
            return;
        }
        if !self.pending_likes.insert(t.id.clone()) {
            return;
        }
        let liked = !self.liked.contains(&t.id);
        let b = self.backend.clone();
        let tx = self.tx.clone();
        let generation = self.account_generation;
        std::thread::spawn(move || {
            let r = b.set_like(&t.id, liked);
            let _ = tx.send(Reply::Like(generation, t.id, liked, r));
        });
    }
    pub fn pump(&mut self) {
        let cover = if self.covers.supported() {
            match &self.dialog {
                Some(Dialog::Lyrics(view)) => Some(view.track.cover.as_str()),
                _ if self.show_cover => self.queue.current().map(|t| t.cover.as_str()),
                _ => None,
            }
        } else {
            None
        };
        self.covers.update(cover);
        while let Ok(reply) = self.rx.try_recv() {
            match reply {
                Reply::Update(Ok(release)) => {
                    self.update_available = release;
                    self.update_confirm = false;
                }
                Reply::Update(Err(_)) => {} // Offline or rate-limited: keep playing.

                Reply::Page(id, result) if id == self.page_generation => {
                    self.loading = false;
                    match result {
                        Ok(p) => {
                            if p.route == Route::Liked {
                                self.liked = p
                                    .items
                                    .iter()
                                    .filter_map(|i| {
                                        if let Item::Track(t) = i {
                                            Some(t.id.clone())
                                        } else {
                                            None
                                        }
                                    })
                                    .collect();
                                self.likes_ready = true;
                                self.apply_like_overrides();
                            }
                            self.page = p;
                        }
                        Err(e) => {
                            self.page.title = "Не удалось загрузить страницу".into();
                            self.page.description = "F5 — повторить · Alt+← — вернуться".into();
                            self.prompt_auth_error(&e);
                            self.message(e.to_string(), true);
                        }
                    }
                }
                Reply::Stream(id, t, result) if id == self.play_generation => {
                    self.resolving = false;
                    self.update_current_track(&t);
                    match result {
                        Ok(stream) => match self.audio.play_yandex(
                            stream,
                            self.backend.clone(),
                            &t.id,
                            t.duration(),
                            self.pause_pending,
                        ) {
                            Ok(()) => {
                                let status = if self.audio.paused {
                                    "На паузе"
                                } else {
                                    "Сейчас играет"
                                };
                                self.message(
                                    format!("{status}: {} — {}", t.artist(), t.title),
                                    false,
                                );
                                self.feedback("trackStarted");
                            }
                            Err(e) => {
                                self.playback_error = Some("playback_failed");
                                self.message(e.to_string(), true);
                            }
                        },
                        Err(e) => {
                            self.playback_error = Some("stream_unavailable");
                            self.prompt_auth_error(&e);
                            self.message(e.to_string(), true);
                        }
                    }
                }
                Reply::Lyrics(id, result) if id == self.lyrics_generation => {
                    if let Some(Dialog::Lyrics(view)) = &mut self.dialog {
                        view.result = Some(result);
                    }
                }
                Reply::SpotifyTrack(id, result) if id == self.play_generation => match result {
                    Ok(track) => self.start_spotify(track),
                    Err(error) => {
                        self.resolving = false;
                        self.playback_error = Some("stream_unavailable");
                        self.message(error.to_string(), true);
                        if !self.prompt_auth_error(&error) && self.dialog.is_none() {
                            self.dialog = Some(Dialog::SpotifyGuide);
                        }
                    }
                },
                Reply::AccountCode(generation, code) => self.account_code(generation, code),
                Reply::SpotifyCodeReceived(generation) => self.spotify_code_received(generation),
                Reply::AccountLogin(generation, result) => {
                    self.account_login_result(generation, result)
                }
                Reply::Wave(id, station, initial, result) if id == self.radio_generation => {
                    self.radio_pending = false;
                    self.radio_retry = Instant::now() + Duration::from_secs(15);
                    match result {
                        Ok(w) => {
                            self.radio = Some((station, w.session));
                            let before = self.queue.tracks.len();
                            let mut seen: HashSet<_> = self
                                .queue
                                .tracks
                                .iter()
                                .filter(|track| track.source == Mode::Yandex)
                                .map(|track| track.id.clone())
                                .collect();
                            for t in w.tracks {
                                if self.demo || seen.insert(t.id.clone()) {
                                    self.batches.insert(t.id.clone(), w.batch.clone());
                                    self.queue.tracks.push(t);
                                }
                            }
                            let ready = self.radio_waiting && self.queue.tracks.len() > before;
                            if ready {
                                self.queue.index = Some(if initial { 0 } else { before });
                            }
                            if initial {
                                self.feedback("radioStarted");
                            }
                            if ready {
                                self.start_current_as(self.pause_pending);
                            }
                            if self.queue.tracks.len() == before {
                                self.message(
                                    "Радио пока не вернуло новых треков. Повторим автоматически"
                                        .into(),
                                    false,
                                );
                            }
                        }
                        Err(e) => self.message(format!("Радио: {e}. Повтор через 15 с"), true),
                    }
                }
                Reply::Like(generation, id, liked, result)
                    if generation == self.account_generation =>
                {
                    self.pending_likes.remove(&id);
                    match result {
                        Ok(()) => {
                            self.like_overrides.insert(id.clone(), liked);
                            if !liked && self.page.route == Route::Liked {
                                self.page
                                    .items
                                    .retain(|i| !matches!(i,Item::Track(t)if t.id==id));
                            }
                            if liked {
                                self.liked.insert(id);
                            } else {
                                self.liked.remove(&id);
                            }
                            self.message(
                                if liked {
                                    "Добавлено в любимое"
                                } else {
                                    "Удалено из любимого"
                                }
                                .into(),
                                false,
                            );
                        }
                        Err(e) => self.message(e.to_string(), true),
                    }
                }
                Reply::BrowserOpened(result) => match result {
                    Ok(()) => self.message("Ссылка передана браузеру".into(), false),
                    Err(e) => self.message(format!("Не удалось открыть браузер: {e}"), true),
                },
                Reply::Shared(result) => match result {
                    Ok(()) => self.message("Ссылка на трек скопирована".into(), false),
                    Err(e) => self.message(format!("Не удалось скопировать ссылку: {e}"), true),
                },
                Reply::LikedIds(generation, result) if generation == self.account_generation => {
                    match result {
                        Ok(ids) => {
                            self.liked = ids;
                            self.likes_ready = true;
                            self.apply_like_overrides();
                        }
                        Err(e) => self.message(format!("Не удалось загрузить отметки: {e}"), true),
                    }
                }
                Reply::Feedback(generation, Err(e)) if generation == self.account_generation => {
                    self.message(format!("Обратная связь радио: {e}"), true);
                }
                _ => (),
            }
        }
        match self.audio.tick() {
            Ok(true) => self.next(true),
            Err(e) => {
                self.playback_error = Some("playback_failed");
                self.message(e.to_string(), true);
                if !self.prompt_auth_error(&e)
                    && self.dialog.is_none()
                    && self
                        .queue
                        .current()
                        .is_some_and(|track| track.source == Mode::Spotify)
                {
                    self.dialog = Some(Dialog::SpotifyGuide);
                }
            }
            _ => (),
        }
        if self.radio.is_some() && !self.radio_pending && Instant::now() >= self.radio_retry {
            let left = self
                .queue
                .tracks
                .len()
                .saturating_sub(self.queue.index.unwrap_or(0) + 1);
            if left <= 3 || self.radio_waiting {
                self.fetch_radio(false);
            }
        }
        // Radio batches can change the length. Manual edits and metadata sync separately.
        if self.page.route == Route::Queue && self.page.items.len() != self.queue.tracks.len() {
            self.sync_queue_page();
        }
        self.queue_selected = self
            .queue_selected
            .min(self.queue.tracks.len().saturating_sub(1));
        if self.status_since.elapsed() > Duration::from_secs(12) && !self.status_error {
            self.status.clear();
        }
        self.pump_media();
        if let Some(Dialog::Lyrics(view)) = &self.dialog
            && view.follow_track
            && let Some(track) = self.queue.current()
            && (track.source != view.track.source || track.id != view.track.id)
        {
            self.load_lyrics(track.clone(), true);
        }
    }
    fn apply_like_overrides(&mut self) {
        for (id, liked) in &self.like_overrides {
            if *liked {
                self.liked.insert(id.clone());
            } else {
                self.liked.remove(id);
            }
        }
    }
    fn pump_media(&mut self) {
        let commands = self
            .media
            .as_ref()
            .map(|m| m.commands())
            .unwrap_or_default();
        for command in commands {
            use souvlaki::{MediaControlEvent as E, SeekDirection};
            match command {
                E::Play => self.set_paused(false),
                E::Pause => self.set_paused(true),
                E::Toggle => self.pause(),
                E::Next => self.next(false),
                E::Previous => self.previous(),
                E::Stop => self.stop(),
                E::SetPosition(p) => self.action(|s| s.audio.seek(p.0.as_secs_f64())),
                E::SeekBy(d, t) => {
                    let sign = if matches!(d, SeekDirection::Forward) {
                        1.0
                    } else {
                        -1.0
                    };
                    self.action(|s| s.audio.seek(s.audio.position() + sign * t.as_secs_f64()));
                }
                E::Seek(d) => {
                    let sign = if matches!(d, SeekDirection::Forward) {
                        1.0
                    } else {
                        -1.0
                    };
                    self.action(|s| s.audio.seek(s.audio.position() + sign * 10.0));
                }
                E::Quit => self.quit = true,
                _ => (),
            }
        }
        self.discord.publish(
            self.discord_rpc,
            self.queue.current(),
            &self.audio,
            self.resolving || self.radio_waiting,
        );
        if self.last_media.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.last_media = Instant::now();
        if let Some(media) = self.media.as_mut() {
            let track = self.queue.current();
            let id = track.map(|t| t.id.as_str()).unwrap_or("");
            let result = media.publish(track, &self.audio, self.media_track != id);
            self.media_track = id.into();
            if let Err(e) = result {
                self.message(format!("Медиасессия: {e}"), true);
            }
        }
    }
    fn move_selection(&mut self, delta: isize) {
        match self.focus {
            Focus::Nav => self.nav = self.nav.saturating_add_signed(delta).min(5),
            Focus::Content => {
                self.page.selected = self
                    .page
                    .selected
                    .saturating_add_signed(delta)
                    .min(self.visible().len().saturating_sub(1))
            }
            Focus::Queue => {
                self.queue_selected = self
                    .queue_selected
                    .saturating_add_signed(delta)
                    .min(self.queue.tracks.len().saturating_sub(1))
            }
        }
    }
    fn move_page(&mut self, forward: bool) {
        // Count actual selectable rows, not artist/album links or section headers.
        let rows = self
            .hits
            .iter()
            .filter(|(_, hit)| {
                matches!(
                    (self.focus, hit),
                    (Focus::Nav, Hit::Nav(_))
                        | (Focus::Content, Hit::Row(_))
                        | (Focus::Queue, Hit::Queue(_))
                )
            })
            .count()
            .max(1) as isize;
        let delta = if forward { rows } else { -rows };
        self.move_selection(delta);
        match self.focus {
            Focus::Nav => (),
            Focus::Content => self.page.offset = self.page.offset.saturating_add_signed(delta),
            Focus::Queue => self.queue_offset = self.queue_offset.saturating_add_signed(delta),
        }
    }
    fn queue_button(&mut self, open_page: bool) {
        if open_page {
            self.dialog = None;
            if self.page.route != Route::Queue {
                self.open_nav(5);
            }
            self.focus = Focus::Content;
        } else {
            self.show_queue = !self.show_queue;
            if !self.show_queue && self.focus == Focus::Queue {
                self.focus = Focus::Content;
            }
        }
    }
    fn queue_edit(&mut self, delta: Option<isize>) {
        let Some(i) = self.selected_queue_index() else {
            return;
        };
        if let Some(d) = delta {
            if self.focus == Focus::Queue {
                self.queue_selected = self.queue.move_item(i, d);
            } else {
                let visible = self.visible();
                let next_row = self.page.selected.saturating_add_signed(d);
                if let Some(target) = visible.get(next_row) {
                    self.queue.move_item(i, target as isize - i as isize);
                    self.page.selected = next_row;
                }
            }
        } else {
            let active = self.resolving || self.audio.playing;
            let paused = if self.resolving {
                self.pause_pending
            } else {
                self.audio.paused
            };
            if self.queue.remove(i) {
                if active && self.queue.current().is_some() {
                    self.start_current_as(paused);
                } else if !self.radio_waiting {
                    self.cancel_playback();
                }
            }
        }
        self.sync_queue_page();
    }
    pub fn key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        self.last_click = None;
        let code = shortcut_code(key.code);
        if key.kind == KeyEventKind::Repeat
            && self.input.is_none()
            && !matches!(
                code,
                KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::PageUp
                    | KeyCode::PageDown
                    | KeyCode::Char('j' | 'k' | '+' | '=' | '-')
            )
        {
            return;
        }
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        let command_modifiers = key.modifiers & !KeyModifiers::SHIFT;
        let altgr = command_modifiers == (KeyModifiers::CONTROL | KeyModifiers::ALT);
        if ctrl && code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        // Only defined chords may reach plain-key handlers, including modal actions.
        if !command_modifiers.is_empty() {
            let overlay = self.update_available.is_some()
                || self.dialog.is_some()
                || self.help
                || self.settings_open
                || self.equalizer_open;
            let handled = if self.input.is_some() {
                (ctrl && code == KeyCode::Char('u'))
                    || (altgr && matches!(key.code, KeyCode::Char(c) if !c.is_control()))
            } else {
                (ctrl
                    && (code == KeyCode::Char('f')
                        || (code == KeyCode::Char('n') && self.mode == Mode::Mixed)
                        || (code == KeyCode::Char('l')
                            && matches!(self.page.route, Route::MixedPlaylist(_)))))
                    || (key.modifiers == KeyModifiers::ALT
                        && matches!(code, KeyCode::Left | KeyCode::Right))
            };
            if overlay || !handled {
                return;
            }
        }
        if self.update_available.is_some() {
            match code {
                KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                    self.update_confirm = !self.update_confirm;
                }
                KeyCode::Esc | KeyCode::Char('n') => {
                    self.update_available = None;
                }
                KeyCode::Enter => {
                    if self.update_confirm {
                        self.install_update = self.update_available.take();
                        self.quit = true;
                    } else {
                        self.update_available = None;
                    }
                }
                _ => {}
            }
            return;
        }
        if let KeyCode::Media(media) = code {
            match media {
                MediaKeyCode::PlayPause => self.pause(),
                MediaKeyCode::Play => self.set_paused(false),
                MediaKeyCode::Pause => self.set_paused(true),
                MediaKeyCode::Stop => self.stop(),
                MediaKeyCode::TrackNext => self.next(false),
                MediaKeyCode::TrackPrevious => self.previous(),
                _ => (),
            }
            return;
        }
        let karaoke_overlay =
            matches!(self.dialog, Some(Dialog::Lyrics(_))) && (self.equalizer_open || self.help);
        if !karaoke_overlay && self.handle_dialog_key(code) {
            return;
        }
        if self.equalizer_open {
            match code {
                KeyCode::Esc | KeyCode::F(3) => self.equalizer_open = false,
                KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => {
                    self.equalizer_selected = (self.equalizer_selected + crate::equalizer::ROWS - 1)
                        % crate::equalizer::ROWS
                }
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                    self.equalizer_selected = (self.equalizer_selected + 1) % crate::equalizer::ROWS
                }
                KeyCode::Home => self.equalizer_selected = 0,
                KeyCode::End => self.equalizer_selected = crate::equalizer::ROWS - 1,
                KeyCode::PageDown => {
                    self.equalizer_selected =
                        (self.equalizer_selected + 8).min(crate::equalizer::ROWS - 1)
                }
                KeyCode::PageUp => {
                    self.equalizer_selected = self.equalizer_selected.saturating_sub(8)
                }
                KeyCode::Left => self.change_equalizer(-1),
                KeyCode::Right | KeyCode::Enter => self.change_equalizer(1),
                KeyCode::Char(' ') => {
                    self.equalizer_selected = 0;
                    self.change_equalizer(1);
                }
                _ => (),
            }
            return;
        }
        if self.settings_open {
            match code {
                KeyCode::Esc | KeyCode::F(2) => self.settings_open = false,
                KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => {
                    self.settings_selected =
                        (self.settings_selected + SETTINGS_COUNT - 1) % SETTINGS_COUNT
                }
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                    self.settings_selected = (self.settings_selected + 1) % SETTINGS_COUNT
                }
                KeyCode::Home => self.settings_selected = 0,
                KeyCode::End => self.settings_selected = SETTINGS_COUNT - 1,
                KeyCode::Left if !setting_is_action(self.settings_selected) => {
                    self.change_setting(-1)
                }
                KeyCode::Right if !setting_is_action(self.settings_selected) => {
                    self.change_setting(1)
                }
                KeyCode::Enter | KeyCode::Char(' ') => self.change_setting(1),
                KeyCode::F(3) => self.equalizer_open = true,
                _ => (),
            }
            return;
        }
        if self.help {
            match code {
                KeyCode::Esc | KeyCode::F(1) | KeyCode::Char('?') | KeyCode::Char('q') => {
                    self.help = false;
                    self.help_offset = 0;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.help_offset = self.help_offset.saturating_add(1)
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.help_offset = self.help_offset.saturating_sub(1)
                }
                KeyCode::PageDown => {
                    self.help_offset = self.help_offset.saturating_add(self.help_page_size)
                }
                KeyCode::PageUp => {
                    self.help_offset = self.help_offset.saturating_sub(self.help_page_size)
                }
                KeyCode::Home => self.help_offset = 0,
                KeyCode::End => self.help_offset = u16::MAX,
                _ => (),
            }
            return;
        }
        if self.input.is_some() {
            match key.code {
                KeyCode::Esc => {
                    self.input = None;
                    match self.input_action.take() {
                        Some(InputAction::ProfileName(source)) => self.open_accounts(Some(source)),
                        Some(InputAction::Filter {
                            original,
                            selected,
                            offset,
                        }) => {
                            self.filter = original;
                            self.page.selected = selected;
                            self.page.offset = offset;
                        }
                        _ => (),
                    }
                }
                KeyCode::Enter => {
                    let q = self.input.take().unwrap();
                    if let Some(action) = self.input_action.take() {
                        match action {
                            InputAction::Filter { .. } => self.focus = Focus::Content,
                            InputAction::NewPlaylist(track) => {
                                let mut id = String::new();
                                if self.edit_library(|library| {
                                    id = library.create(&q, track)?;
                                    Ok(())
                                }) && self.mode == Mode::Mixed
                                {
                                    self.navigate(Route::MixedPlaylist(id), true);
                                }
                            }
                            InputAction::AddLink(id) => match crate::mixed::track_from_link(&q) {
                                Ok(track) => {
                                    self.edit_library(|library| library.add(&id, track));
                                }
                                Err(error) => self.message(error.to_string(), true),
                            },
                            InputAction::ProfileName(source) => {
                                self.name_current_profile(source, &q)
                            }
                        }
                    } else if !q.trim().is_empty() {
                        self.navigate(Route::Search(q), true);
                    }
                }
                KeyCode::Backspace => {
                    let input = self.input.as_mut().unwrap();
                    self.input_cursor = self.input_cursor.min(input.len());
                    if let Some((previous, _)) =
                        input[..self.input_cursor].char_indices().next_back()
                    {
                        input.drain(previous..self.input_cursor);
                        self.input_cursor = previous;
                    }
                }
                KeyCode::Delete => {
                    let input = self.input.as_mut().unwrap();
                    if self.input_cursor < input.len() {
                        input.remove(self.input_cursor);
                    }
                }
                KeyCode::Left => {
                    let input = self.input.as_ref().unwrap();
                    self.input_cursor = input[..self.input_cursor]
                        .char_indices()
                        .next_back()
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                }
                KeyCode::Right => {
                    let input = self.input.as_ref().unwrap();
                    if let Some(c) = input[self.input_cursor..].chars().next() {
                        self.input_cursor += c.len_utf8();
                    }
                }
                KeyCode::Home => self.input_cursor = 0,
                KeyCode::End => self.input_cursor = self.input.as_ref().unwrap().len(),
                KeyCode::Char(_) if ctrl && code == KeyCode::Char('u') => {
                    self.input.as_mut().unwrap().clear();
                    self.input_cursor = 0;
                }
                KeyCode::Char(c) if !c.is_control() && (command_modifiers.is_empty() || altgr) => {
                    self.input.as_mut().unwrap().insert(self.input_cursor, c);
                    self.input_cursor += c.len_utf8();
                }
                _ => (),
            }
            self.preview_filter();
            return;
        }
        if key.modifiers.contains(KeyModifiers::ALT) {
            match code {
                KeyCode::Left => self.history(false),
                KeyCode::Right => self.history(true),
                _ => (),
            }
            return;
        }
        match code {
            KeyCode::F(4) => {
                self.dialog = Some(Dialog::Modes(
                    Mode::ALL
                        .iter()
                        .position(|&mode| mode == self.mode)
                        .unwrap_or(0),
                ))
            }
            KeyCode::Char('g') if matches!(self.mode, Mode::Spotify | Mode::Mixed) => {
                self.dialog = Some(Dialog::SpotifyGuide)
            }
            KeyCode::Char('i') if self.mode == Mode::Spotify => self.login_spotify(),
            KeyCode::Char('i') if self.mode == Mode::Yandex => {
                self.open_accounts(Some(Mode::Yandex))
            }
            KeyCode::Char('i') if self.mode == Mode::Mixed => self.open_accounts(None),
            KeyCode::Char('n') if ctrl && self.mode == Mode::Mixed => {
                self.playlist_input(InputAction::NewPlaylist(None))
            }
            KeyCode::Char('l') if ctrl => {
                if let Route::MixedPlaylist(id) = &self.page.route {
                    self.playlist_input(InputAction::AddLink(id.clone()));
                }
            }
            KeyCode::Char('m') => {
                if let Some(track) = self.selected_track() {
                    self.dialog = Some(Dialog::AddToPlaylist { track, choice: 0 });
                }
            }
            KeyCode::F(2) => self.settings_open = true,
            KeyCode::F(3) => self.equalizer_open = true,
            KeyCode::F(6) => self.open_lyrics(key.modifiers.contains(KeyModifiers::SHIFT)),
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('?') | KeyCode::F(1) => self.help = true,
            KeyCode::Tab | KeyCode::BackTab => {
                let order = if self.queue_visible {
                    vec![Focus::Nav, Focus::Content, Focus::Queue]
                } else {
                    vec![Focus::Nav, Focus::Content]
                };
                let i = order.iter().position(|f| *f == self.focus).unwrap_or(0);
                self.focus = order[(i + if code == KeyCode::BackTab {
                    order.len() - 1
                } else {
                    1
                }) % order.len()];
            }
            KeyCode::Char('j') | KeyCode::Down => self.move_selection(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_selection(-1),
            KeyCode::PageDown => self.move_page(true),
            KeyCode::PageUp => self.move_page(false),
            KeyCode::Char('g') | KeyCode::Home => self.move_selection(isize::MIN),
            KeyCode::Char('G') | KeyCode::End => self.move_selection(isize::MAX),
            KeyCode::Enter => self.activate(),
            KeyCode::Char(' ') => self.pause(),
            KeyCode::Char('/') => {
                self.open_input(!matches!(self.page.route, Route::Radio | Route::Queue));
            }
            KeyCode::Char('f') if ctrl => self.open_input(true),
            KeyCode::Char('a') => self.open_artist(),
            KeyCode::Char('A') => self.open_album(),
            KeyCode::Esc if !self.filter.is_empty() => {
                let selected = self.visible().get(self.page.selected);
                self.filter.clear();
                self.page.selected = selected
                    .and_then(|index| self.visible().iter().position(|i| i == index))
                    .unwrap_or(0);
            }
            KeyCode::Esc | KeyCode::Backspace => self.history(false),
            KeyCode::Char('n') => self.next(false),
            KeyCode::Char('p') => self.previous(),
            KeyCode::Char('x') => self.stop(),
            KeyCode::Left => self.action(|s| s.audio.seek(s.audio.position() - 5.0)),
            KeyCode::Right => self.action(|s| s.audio.seek(s.audio.position() + 5.0)),
            KeyCode::Char('+') | KeyCode::Char('=') => {
                self.action(|s| s.audio.set_volume(s.audio.volume + 5.0))
            }
            KeyCode::Char('-') => self.action(|s| s.audio.set_volume(s.audio.volume - 5.0)),
            KeyCode::Char('r') => self.queue.repeat.cycle(),
            KeyCode::Char('s') => self.queue.shuffle = !self.queue.shuffle,
            KeyCode::Char('l') => self.like(),
            KeyCode::Char('y') => self.share(),
            KeyCode::Char('o') => self.open_track_in_browser(),
            KeyCode::Char('e') => {
                if let Some(t) = self.selected_track() {
                    self.queue.tracks.push(t);
                    self.sync_queue_page();
                    self.message("Добавлено в очередь".into(), false);
                }
            }
            KeyCode::Delete
                if self.focus == Focus::Content
                    && matches!(self.page.route, Route::MixedPlaylist(_)) =>
            {
                if let (Route::MixedPlaylist(id), Some(Item::Track(track))) =
                    (self.page.route.clone(), self.selected())
                {
                    self.edit_library(|library| library.remove(&id, &track));
                }
            }
            KeyCode::Delete => self.queue_edit(None),
            KeyCode::Char('J') => self.queue_edit(Some(1)),
            KeyCode::Char('K') => self.queue_edit(Some(-1)),
            KeyCode::Char('Q') => {
                let open_page = self.hits.iter().any(|(_, hit)| *hit == Hit::OpenQueue);
                self.queue_button(open_page);
            }
            KeyCode::Char('w') => self.artist_radio(),
            KeyCode::Char('[') if self.page.route == Route::Radio => {
                self.category = (self.category + CATEGORIES.len() - 1) % CATEGORIES.len();
                self.page.selected = 0;
            }
            KeyCode::Char(']') if self.page.route == Route::Radio => {
                self.category = (self.category + 1) % CATEGORIES.len();
                self.page.selected = 0;
            }
            KeyCode::F(5) => {
                self.backend.clear_cache();
                self.like_overrides.clear();
                self.load_likes();
                self.navigate(self.page.route.clone(), false);
            }
            KeyCode::Char(c @ '1'..='6') => self.open_nav(c as usize - '1' as usize),
            _ => (),
        }
    }
    pub fn mouse(&mut self, event: MouseEvent) {
        // Mouse-up and plain motion can arrive between clicks. A wheel, drag or
        // another button press ends the pair, even if the pointer did not move.
        let previous = match event.kind {
            MouseEventKind::Up(_) | MouseEventKind::Moved => None,
            _ => self.last_click.take(),
        };
        if self.update_available.is_some() {
            return;
        }
        let karaoke = matches!(self.dialog, Some(Dialog::Lyrics(_)));
        if self.dialog.is_some() && !karaoke {
            if event.kind == MouseEventKind::Down(MouseButton::Left)
                && let Some(index) = self.hits.iter().rev().find_map(|(rect, hit)| match hit {
                    Hit::DialogChoice(index) if rect.contains((event.column, event.row).into()) => {
                        Some(*index)
                    }
                    _ => None,
                })
            {
                self.choose_dialog(index);
            }
            return;
        }
        if self.equalizer_open {
            match event.kind {
                MouseEventKind::ScrollDown => {
                    self.equalizer_selected =
                        (self.equalizer_selected + 1).min(crate::equalizer::ROWS - 1)
                }
                MouseEventKind::ScrollUp => {
                    self.equalizer_selected = self.equalizer_selected.saturating_sub(1)
                }
                MouseEventKind::Down(button @ (MouseButton::Left | MouseButton::Right)) => {
                    if let Some((_, Hit::EqSetting(index))) = self
                        .hits
                        .iter()
                        .rev()
                        .find(|(r, _)| r.contains((event.column, event.row).into()))
                        .cloned()
                    {
                        self.equalizer_selected = index;
                        self.change_equalizer(if button == MouseButton::Right { -1 } else { 1 });
                    }
                }
                _ => (),
            }
            return;
        }
        if self.settings_open {
            if matches!(
                event.kind,
                MouseEventKind::ScrollDown | MouseEventKind::ScrollUp
            ) {
                self.settings_selected = (self.settings_selected
                    + if event.kind == MouseEventKind::ScrollDown {
                        1
                    } else {
                        SETTINGS_COUNT - 1
                    })
                    % SETTINGS_COUNT;
                return;
            }
            if event.kind == MouseEventKind::Down(MouseButton::Left)
                && let Some((_, Hit::Setting(index))) = self
                    .hits
                    .iter()
                    .rev()
                    .find(|(r, _)| r.contains((event.column, event.row).into()))
                    .cloned()
            {
                self.settings_selected = index;
                self.change_setting(1);
            }
            return;
        }
        if self.help {
            match event.kind {
                MouseEventKind::Down(_) => {
                    self.help = false;
                    self.help_offset = 0;
                }
                MouseEventKind::ScrollDown => self.help_offset = self.help_offset.saturating_add(3),
                MouseEventKind::ScrollUp => self.help_offset = self.help_offset.saturating_sub(3),
                _ => (),
            }
            return;
        }
        if self.input.is_some() {
            return;
        }
        let target = self
            .hits
            .iter()
            .rev()
            .find(|(r, _)| r.contains((event.column, event.row).into()))
            .cloned();
        if let Some((rect, hit)) = target {
            if matches!(
                event.kind,
                MouseEventKind::ScrollDown | MouseEventKind::ScrollUp
            ) {
                let delta = if event.kind == MouseEventKind::ScrollDown {
                    -5.0
                } else {
                    5.0
                };
                if matches!(hit, Hit::Volume) {
                    self.action(|s| s.audio.set_volume(s.audio.volume + delta));
                    return;
                }
                if matches!(hit, Hit::Seek) {
                    self.action(|s| s.audio.seek(s.audio.position() - delta));
                    return;
                }
                if karaoke {
                    if matches!(hit, Hit::LyricsBody | Hit::LyricLine(..) | Hit::LyricsMode)
                        && let Some(Dialog::Lyrics(view)) = &mut self.dialog
                    {
                        let step = if self.compact_lyrics { 1 } else { 3 };
                        view.scroll(if event.kind == MouseEventKind::ScrollDown {
                            step
                        } else {
                            -step
                        });
                    }
                    return;
                }
                self.focus = match hit {
                    Hit::Panel(f) => f,
                    Hit::Nav(_) => Focus::Nav,
                    Hit::Queue(_) => Focus::Queue,
                    Hit::Row(_) | Hit::RowArtist(_) | Hit::RowAlbum(_) => Focus::Content,
                    _ => return,
                };
                self.move_selection(if event.kind == MouseEventKind::ScrollDown {
                    3
                } else {
                    -3
                });
                return;
            }
            if event.kind == MouseEventKind::Down(MouseButton::Right) {
                if !karaoke {
                    self.history(false);
                }
                return;
            }
            if !matches!(
                event.kind,
                MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left)
            ) {
                return;
            }
            if matches!(hit, Hit::Volume)
                || (matches!(event.kind, MouseEventKind::Drag(_)) && !matches!(hit, Hit::Seek))
            {
                return;
            }
            let double = previous.is_some_and(|(x, y, target, time)| {
                x == event.column
                    && y == event.row
                    && target == hit
                    && time.elapsed() < Duration::from_millis(400)
            });
            if !double && matches!(hit, Hit::Row(_) | Hit::Queue(_)) {
                self.last_click = Some((event.column, event.row, hit.clone(), Instant::now()));
            }
            match hit {
                Hit::Panel(f) => self.focus = f,
                Hit::Nav(i) => self.open_nav(i),
                Hit::Row(i) => {
                    self.focus = Focus::Content;
                    self.page.selected = i;
                    if double {
                        self.activate();
                    }
                }
                Hit::RowArtist(i) => {
                    self.focus = Focus::Content;
                    self.page.selected = i;
                    self.open_artist();
                }
                Hit::RowAlbum(i) => {
                    self.focus = Focus::Content;
                    self.page.selected = i;
                    self.open_album();
                }
                Hit::ArtistRadio => self.artist_radio(),
                Hit::Queue(i) => {
                    self.focus = Focus::Queue;
                    self.queue_selected = i;
                    if double {
                        self.activate();
                    }
                }
                Hit::Seek => {
                    let fraction = (event.column.saturating_sub(rect.x)) as f64
                        / rect.width.saturating_sub(1).max(1) as f64;
                    let d = self.queue.current().map(Track::duration).unwrap_or(0.0);
                    self.action(|s| s.audio.seek(d * fraction));
                }
                Hit::Previous => self.previous(),
                Hit::Pause => self.pause(),
                Hit::Next => self.next(false),
                Hit::Repeat => self.queue.repeat.cycle(),
                Hit::Shuffle => self.queue.shuffle = !self.queue.shuffle,
                Hit::Help => self.help = true,
                Hit::Search => self.open_input(true),
                Hit::OpenQueue => self.queue_button(true),
                Hit::QueueToggle => self.queue_button(karaoke),
                Hit::Back => self.history(false),
                Hit::Forward => self.history(true),
                Hit::Category(i) => {
                    self.category = i;
                    self.page.selected = 0;
                }
                Hit::Settings => self.settings_open = true,
                Hit::Equalizer => self.equalizer_open = true,
                Hit::Lyrics if karaoke => self.dialog = None,
                Hit::Lyrics => self.open_lyrics(false),
                Hit::LyricsMode if karaoke => {
                    self.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
                }
                Hit::LyricLine(generation, ms) => {
                    if generation == self.lyrics_generation
                        && self.audio.playing
                        && let Some(Dialog::Lyrics(view)) = &mut self.dialog
                        && view.matches_track(self.queue.current())
                    {
                        view.auto_scroll = true;
                        self.action(|s| s.audio.seek(ms as f64 / 1000.0));
                    }
                }
                Hit::Modes => self.key(KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE)),
                Hit::LyricsBody
                | Hit::LyricsMode
                | Hit::Volume
                | Hit::Setting(_)
                | Hit::EqSetting(_)
                | Hit::DialogChoice(_) => (),
            }
        }
    }
    pub fn save(&self) -> Result<()> {
        if self.demo {
            return Ok(());
        }
        Preferences {
            mode: self.mode,
            volume: self.audio.volume,
            equalizer: self.equalizer.clone(),
            discord_rpc: self.discord_rpc,
            show_queue: self.show_queue,
            theme: self.theme,
            lightning: self.lightning,
            show_cover: self.show_cover,
            visual: self.visual,
        }
        .save()
    }
    fn change_equalizer(&mut self, delta: isize) {
        let mut next = self.equalizer.clone();
        match self.equalizer_selected {
            0 => next.enabled = !next.enabled,
            1 => next.select_preset(delta),
            2 => {
                next.preamp += delta as f64 * 0.5;
                next.preset = None;
            }
            3 => next.auto_headroom = !next.auto_headroom,
            4 => {
                next = crate::equalizer::Equalizer {
                    enabled: true,
                    ..Default::default()
                }
            }
            i if i < crate::equalizer::ROWS => {
                next.gains[i - 5] += delta as f64 * 0.5;
                next.preset = None;
            }
            _ => return,
        }
        next.sanitize();
        match self.audio.set_equalizer(&next) {
            Ok(()) => {
                self.equalizer = next;
                if let Err(e) = self.save() {
                    self.message(format!("Не удалось сохранить эквалайзер: {e}"), true);
                }
            }
            Err(e) => self.message(format!("Эквалайзер: {e}"), true),
        }
    }
    fn change_setting(&mut self, delta: isize) {
        let cycle = |value: u8, count: isize| (value as isize + delta).rem_euclid(count) as u8;
        match self.settings_selected {
            0 => self.theme = self.theme.cycle(delta),
            1 => self.visual.accent = cycle(self.visual.accent, 6),
            2 => self.visual.border = cycle(self.visual.border, 4),
            3 => self.lightning = !self.lightning,
            4 => self.visual.speed = cycle(self.visual.speed, 3),
            5 => self.show_cover = !self.show_cover,
            6 => self.visual.cover_size = cycle(self.visual.cover_size, 3),
            7 => {
                self.show_queue = !self.show_queue;
                if !self.show_queue && self.focus == Focus::Queue {
                    self.focus = Focus::Content;
                }
            }
            8 => self.visual.sidebar_width = cycle(self.visual.sidebar_width, 3),
            9 => self.visual.compact = !self.visual.compact,
            10 => self.visual.album_column = !self.visual.album_column,
            11 => self.visual.footer = !self.visual.footer,
            12 => self.visual.high_contrast = !self.visual.high_contrast,
            13 => self.visual.bold_selection = !self.visual.bold_selection,
            SETTING_EQUALIZER => self.equalizer_open = true,
            15 => {
                self.discord_rpc = !self.discord_rpc;
                self.discord.publish(
                    self.discord_rpc,
                    self.queue.current(),
                    &self.audio,
                    self.resolving || self.radio_waiting,
                );
            }
            SETTING_ACCOUNTS => {
                self.open_accounts(None);
                return;
            }
            _ => return,
        }
        if let Err(error) = self.save() {
            self.message(format!("Не удалось сохранить настройки: {error}"), true);
        }
    }
}

struct TerminalGuard;
impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(
            io::stdout(),
            DisableMouseCapture,
            DisableBracketedPaste,
            LeaveAlternateScreen,
            crossterm::cursor::Show
        );
    }
}
pub fn run(app: &mut App, mut server: Option<&mut crate::control::Server>) -> Result<()> {
    enable_raw_mode()?;
    let _guard = TerminalGuard;
    execute!(
        io::stdout(),
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    app.covers.init_terminal();
    terminal.clear()?;
    let mut previous_layout = None;
    while !app.quit {
        app.pump();
        if let Some(api) = server.as_deref_mut() {
            api.pump(app);
        }
        let layout = (
            terminal.size()?,
            app.account_dialog_open() && app.update_available.is_none(),
            app.show_cover,
            app.show_queue,
            app.visual,
            app.theme,
            app.queue.current().map(|track| track.id.clone()),
        );
        if previous_layout.as_ref() != Some(&layout) {
            // Native terminal images live outside the text buffer. Explicitly
            // clear them when moving panels, hiding artwork or replacing the main screen.
            terminal.clear()?;
            previous_layout = Some(layout);
        }
        execute!(io::stdout(), crossterm::terminal::BeginSynchronizedUpdate)?;
        let drawn = terminal.draw(|f| crate::ui::draw(f, app));
        execute!(io::stdout(), crossterm::terminal::EndSynchronizedUpdate)?;
        drawn?;
        let interval = if matches!(&app.dialog, Some(Dialog::Lyrics(view)) if view.slide_started.is_some())
        {
            25
        } else if app.lightning {
            match app.visual.speed {
                0 => 140,
                2 => 50,
                _ => 80,
            }
        } else {
            160
        };
        if event::poll(Duration::from_millis(interval))? {
            match event::read()? {
                Event::Key(k) => app.key(k),
                Event::Mouse(m) => app.mouse(m),
                Event::Paste(value) => app.paste(&value),
                _ => (),
            }
        }
    }
    app.save()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn update_requires_explicit_selection_and_captures_input() {
        let release = || {
            serde_json::from_str::<crate::update::Release>(
                r#"{"tag_name":"v9.0.0","draft":false,"prerelease":false,"assets":[]}"#,
            )
            .unwrap()
        };
        let mut a = app();
        a.input = Some("query".into());
        a.update_available = Some(release());
        a.paste("ignored");
        key(&mut a, KeyCode::Char('q'));
        assert!(!a.quit);
        assert_eq!(a.input.as_deref(), Some("query"));
        key(&mut a, KeyCode::Enter);
        assert!(a.update_available.is_none());
        assert!(a.install_update.is_none());
        a.update_available = Some(release());
        key(&mut a, KeyCode::Esc);
        assert!(a.update_available.is_none());
        a.update_available = Some(release());
        key(&mut a, KeyCode::Tab);
        key(&mut a, KeyCode::Enter);
        assert!(a.quit);
        assert_eq!(a.install_update.as_ref().unwrap().tag_name, "v9.0.0");
    }
    fn settle(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            app.pump();
            if !app.loading && !app.resolving && !app.radio_pending && app.pending_likes.is_empty()
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("background operation timed out");
    }
    fn app() -> App {
        let mut a = App::new(None, true, true).unwrap();
        settle(&mut a);
        a
    }
    fn key(a: &mut App, c: KeyCode) {
        a.key(KeyEvent::new(c, KeyModifiers::NONE));
    }

    #[test]
    fn accounts_open_from_settings_and_missing_service_session_prompts_login() {
        let mut a = app();
        key(&mut a, KeyCode::F(2));
        key(&mut a, KeyCode::Up);
        key(&mut a, KeyCode::Left);
        key(&mut a, KeyCode::Right);
        assert!(a.dialog.is_none());
        key(&mut a, KeyCode::Enter);
        assert!(matches!(
            a.dialog,
            Some(Dialog::Accounts { source: None, .. })
        ));
        key(&mut a, KeyCode::Down);
        key(&mut a, KeyCode::Enter);
        assert!(matches!(
            a.dialog,
            Some(Dialog::Accounts {
                source: Some(Mode::Spotify),
                ..
            })
        ));
        key(&mut a, KeyCode::Esc);
        assert!(matches!(
            a.dialog,
            Some(Dialog::Accounts { source: None, .. })
        ));
        a.dialog = None;
        a.settings_open = false;
        a.demo = false;
        a.mode = Mode::Spotify;
        key(&mut a, KeyCode::F(4));
        key(&mut a, KeyCode::Enter);
        assert!(matches!(
            a.dialog,
            Some(Dialog::Accounts {
                source: Some(Mode::Spotify),
                ..
            })
        ));
        assert_eq!(
            a.account_rows(Some(Mode::Spotify))[0],
            "Войти через браузер"
        );
    }

    #[test]
    fn expired_session_prompts_for_reauthentication() {
        let mut a = app();
        a.demo = false;
        assert!(a.prompt_auth_error(&crate::accounts::LoginRequired(Mode::Spotify).into()));
        assert_eq!(a.account_status(Mode::Spotify), "Требуется повторный вход");
        assert_eq!(
            a.account_rows(Some(Mode::Spotify))[0],
            "Войти заново через браузер"
        );
    }
    #[test]
    fn mixed_mode_saves_links_and_retains_playing_track() {
        let mut app = app();
        app.page.selected = 1;
        app.activate();
        settle(&mut app);
        let current = app.queue.current().unwrap().clone();
        key(&mut app, KeyCode::F(4));
        key(&mut app, KeyCode::Up);
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.mode, Mode::Mixed);
        assert!(app.audio.playing);
        assert!(app.queue.current().unwrap().same_track(&current));

        app.key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
        app.paste("Мой сборник");
        key(&mut app, KeyCode::Enter);
        assert!(matches!(app.page.route, Route::MixedPlaylist(_)));
        app.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
        app.paste("https://soundcloud.com/artist/some-track");
        key(&mut app, KeyCode::Enter);
        assert!(
            matches!(&app.page.items[0], Item::Track(track) if track.source == Mode::SoundCloud)
        );
        key(&mut app, KeyCode::Delete);
        assert!(app.page.items.is_empty());
    }

    #[test]
    fn spotify_failure_opens_the_guide_in_the_current_mode() {
        let mut app = app();
        app.select_mode(Mode::Mixed);
        app.resolving = true;
        app.tx
            .send(Reply::SpotifyTrack(
                app.play_generation,
                Err(anyhow::anyhow!("Spotify отклонил трек")),
            ))
            .unwrap();
        app.pump();
        assert_eq!(app.mode, Mode::Mixed);
        assert!(!app.resolving);
        assert!(matches!(app.dialog, Some(Dialog::SpotifyGuide)));
        key(&mut app, KeyCode::Esc);
        assert!(app.dialog.is_none());
        assert_eq!(app.page.route, Route::MixedLibrary);
    }
    #[test]
    fn settings_capture_keys_and_preserve_search_text() {
        let mut a = app();
        a.show_queue = true;
        key(&mut a, KeyCode::F(2));
        assert!(a.settings_open);
        key(&mut a, KeyCode::Char('й'));
        assert!(!a.quit);
        key(&mut a, KeyCode::Down);
        assert_eq!(a.settings_selected, 1);
        key(&mut a, KeyCode::Up);
        assert_eq!(a.settings_selected, 0);
        key(&mut a, KeyCode::Esc);
        assert!(!a.settings_open);
        a.open_input(true);
        key(&mut a, KeyCode::F(2));
        assert!(!a.settings_open);
        assert!(a.input.is_some());
    }
    #[test]
    fn russian_shortcuts_match_english_command_keys() {
        for (ru, en) in "йЙолпПфФтзчкыдуОЛцхъ.,саг"
            .chars()
            .zip("qQjkgGaAnpxrsleJKw[]/?cfu".chars())
        {
            assert_eq!(shortcut_code(KeyCode::Char(ru)), KeyCode::Char(en));
        }
        for code in [KeyCode::Left, KeyCode::F(1), KeyCode::Char('?')] {
            assert_eq!(shortcut_code(code), code);
        }
    }
    #[test]
    fn unsupported_modifiers_never_fall_through_to_plain_keys_or_dialogs() {
        let mut a = app();
        let count = a.queue.tracks.len();
        for c in ['q', 'e', 'n'] {
            a.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
        }
        assert!(!a.quit);
        assert_eq!(a.queue.tracks.len(), count);
        assert!(!a.resolving);
        key(&mut a, KeyCode::F(4));
        a.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL));
        assert!(matches!(a.dialog, Some(Dialog::Modes(_))));
        key(&mut a, KeyCode::Esc);
        assert!(a.dialog.is_none());
        a.mode = Mode::Mixed;
        a.key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
        assert!(matches!(
            a.input_action,
            Some(InputAction::NewPlaylist(None))
        ));
    }
    #[test]
    fn altgr_is_literal_text_only_in_the_input_field() {
        let mut a = app();
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        a.key(KeyEvent::new(KeyCode::Char('c'), altgr));
        assert!(!a.quit);
        a.open_input(true);
        for c in ['@', '€', 'c', 'с'] {
            a.key(KeyEvent::new(KeyCode::Char(c), altgr));
        }
        a.key(KeyEvent::new(
            KeyCode::Char('U'),
            altgr | KeyModifiers::SHIFT,
        ));
        assert_eq!(a.input.as_deref(), Some("@€cсU"));
        assert!(!a.quit);
        a.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(a.input.as_deref(), Some(""));
    }
    #[test]
    fn browser_shortcut_uses_public_track_links_and_never_opens_demo() {
        let link = "https://soundcloud.com/artist/track";
        let track = crate::mixed::track_from_link(link).unwrap();
        assert_eq!(App::public_track_url(&track).unwrap(), link);
        let invalid = Track {
            source: Mode::Spotify,
            id: "not-an-id".into(),
            ..Default::default()
        };
        assert!(App::public_track_url(&invalid).is_err());
        let mut a = app();
        key(&mut a, KeyCode::Char('щ'));
        assert!(a.status.contains("деморежиме"));
    }
    #[test]
    fn russian_categories_cycle_in_both_directions() {
        let mut a = app();
        a.navigate(Route::Radio, true);
        settle(&mut a);
        for expected in [1, 2, 3, 4, 0] {
            a.page.selected = 2;
            key(&mut a, KeyCode::Char('ъ'));
            assert_eq!(a.category, expected);
            assert_eq!(a.page.selected, 0);
        }
        key(&mut a, KeyCode::Char('х'));
        assert_eq!(a.category, 4);
    }
    #[test]
    fn russian_commands_preserve_text_and_support_control_and_shift() {
        let mut a = app();
        let visible = a.show_queue;
        a.key(KeyEvent::new(KeyCode::Char('Й'), KeyModifiers::SHIFT));
        assert_eq!(a.show_queue, !visible);
        key(&mut a, KeyCode::Char(','));
        assert!(a.help);
        key(&mut a, KeyCode::Char('й'));
        assert!(!a.help);
        assert!(!a.quit);
        a.key(KeyEvent::new(KeyCode::Char('а'), KeyModifiers::CONTROL));
        assert!(a.input_action.is_none());
        let text = "йЙхъ.,ёжмузыка";
        for c in text.chars() {
            key(&mut a, KeyCode::Char(c));
        }
        assert_eq!(a.input.as_deref(), Some(text));
        assert!(!a.quit);
        a.key(KeyEvent::new(KeyCode::Char('г'), KeyModifiers::CONTROL));
        assert_eq!(a.input.as_deref(), Some(""));
        a.key(KeyEvent::new(KeyCode::Char('с'), KeyModifiers::CONTROL));
        assert!(a.quit);
    }
    #[test]
    fn russian_filter_and_repeated_navigation_work() {
        let mut a = app();
        a.navigate(Route::Radio, true);
        settle(&mut a);
        key(&mut a, KeyCode::Char('.'));
        assert!(matches!(a.input_action, Some(InputAction::Filter { .. })));
        for c in "Рок".chars() {
            key(&mut a, KeyCode::Char(c));
        }
        assert_eq!(a.filter, "Рок");
        key(&mut a, KeyCode::Esc);
        assert!(a.filter.is_empty());
        a.focus = Focus::Content;
        a.page.selected = 0;
        let mut repeated = KeyEvent::new(KeyCode::Char('о'), KeyModifiers::NONE);
        repeated.kind = KeyEventKind::Repeat;
        a.key(repeated);
        assert_eq!(a.page.selected, 1);
        key(&mut a, KeyCode::Char('л'));
        assert_eq!(a.page.selected, 0);
    }
    #[test]
    fn artist_all_tracks_tile_opens_catalog_and_returns_to_artist() {
        let mut a = app();
        a.navigate(Route::Artist("aster-city".into()), true);
        settle(&mut a);
        a.focus = Focus::Content;
        assert!(matches!(a.selected(), Some(Item::ArtistTracks(_))));
        key(&mut a, KeyCode::Enter);
        settle(&mut a);
        assert_eq!(a.page.route, Route::ArtistTracks("aster-city".into()));
        assert!(!a.page.items.is_empty());
        assert!(a.page.items.iter().all(
            |item| matches!(item, Item::Track(t) if t.artists.iter().any(|a| a.id == "aster-city"))
        ));
        key(&mut a, KeyCode::Enter);
        assert_eq!(a.queue.tracks.len(), a.page.items.len());
        key(&mut a, KeyCode::Esc);
        assert_eq!(a.page.route, Route::Artist("aster-city".into()));
        assert!(matches!(a.selected(), Some(Item::ArtistTracks(_))));
    }
    #[test]
    fn artist_and_album_open_from_track_and_history_restores_selection() {
        let mut a = app();
        a.page.selected = 1;
        key(&mut a, KeyCode::Char('a'));
        settle(&mut a);
        assert_eq!(a.page.route, Route::Artist("aster-city".into()));
        a.history(false);
        assert_eq!(a.page.route, Route::Home);
        assert_eq!(a.page.selected, 1);
        key(&mut a, KeyCode::Char('A'));
        settle(&mut a);
        assert_eq!(a.page.route, Route::Album("night-signals".into()));
    }
    #[test]
    fn stale_page_result_cannot_overwrite_new_route() {
        let mut a = app();
        let old = a.page_generation;
        a.navigate(Route::Liked, true);
        a.tx.send(Reply::Page(old, Ok(Page::empty(Route::Radio))))
            .unwrap();
        settle(&mut a);
        assert_eq!(a.page.route, Route::Liked);
    }
    #[test]
    fn stale_stream_cannot_restart_old_track() {
        let mut a = app();
        a.page.selected = 1;
        a.activate();
        let old = a.play_generation;
        a.page.selected = 2;
        a.activate();
        a.tx.send(Reply::Stream(
            old,
            crate::api::demo_tracks()[0].clone(),
            Ok(AudioStream {
                urls: vec!["demo://1".into()],
                format: "MP3",
            }),
        ))
        .unwrap();
        settle(&mut a);
        assert_eq!(a.queue.current().unwrap().id, "2");
        assert!(a.audio.playing);
    }
    #[test]
    fn discord_tracks_wave_and_artist_radio_without_waiting_for_media_timer() {
        let mut a = app();
        a.discord_rpc = true;
        for station in [
            Station::my_wave(),
            Station {
                id: "artist:42".into(),
                title: "Радио исполнителя".into(),
                category: "Другое".into(),
            },
        ] {
            a.last_media = Instant::now();
            a.open_radio(station);
            settle(&mut a);
            let track = a.queue.current().unwrap();
            let activity = a
                .discord
                .pending_activity()
                .expect("radio must publish to Discord");
            assert_eq!(activity["details"], track.title);
            a.next(false);
            settle(&mut a);
            assert_eq!(
                a.discord.pending_activity().unwrap()["buttons"][0]["url"],
                a.queue.current().unwrap().share_url()
            );
            a.audio.pause(true).unwrap();
            a.pump();
            assert!(
                a.discord.pending_activity().unwrap()["state"]
                    .as_str()
                    .unwrap()
                    .starts_with("На паузе")
            );
        }
        a.stop();
        a.pump();
        assert!(a.discord.pending_activity().is_none());
    }
    #[test]
    fn radio_refills_and_switch_ignores_stale_batches() {
        let mut a = app();
        a.open_radio(Station::my_wave());
        settle(&mut a);
        assert_eq!(a.queue.tracks.len(), 12);
        a.queue.index = Some(11);
        a.next(false);
        settle(&mut a);
        assert_eq!(a.queue.index, Some(12));
        assert!(a.audio.playing);
        let old = a.radio_generation;
        a.reset_radio();
        a.tx.send(Reply::Wave(
            old,
            Station::my_wave(),
            false,
            Ok(Wave {
                tracks: crate::api::demo_tracks(),
                session: "stale".into(),
                batch: "stale".into(),
            }),
        ))
        .unwrap();
        let len = a.queue.tracks.len();
        a.pump();
        assert_eq!(a.queue.tracks.len(), len);
        assert!(a.radio.is_none());
    }
    #[test]
    fn transport_radio_skip_rejects_late_stream_while_waiting_for_more_tracks() {
        let mut a = app();
        a.open_radio(Station::my_wave());
        settle(&mut a);
        a.queue.index = Some(a.queue.tracks.len() - 1);
        a.start_current();
        let skipped = a.play_generation;
        let old_track = a.queue.current().unwrap().clone();
        // Keep the refill pending until the old resolver has replied.
        a.radio_pending = true;
        key(&mut a, KeyCode::Media(MediaKeyCode::TrackNext));
        a.tx.send(Reply::Stream(
            skipped,
            old_track,
            Ok(AudioStream {
                urls: vec!["demo://skipped".into()],
                format: "MP3",
            }),
        ))
        .unwrap();
        a.pump();
        assert!(a.radio_waiting && !a.resolving && !a.audio.playing);
        key(&mut a, KeyCode::Char(' '));
        let before = a.queue.tracks.len();
        a.tx.send(Reply::Wave(
            a.radio_generation,
            Station::my_wave(),
            false,
            Ok(Wave {
                tracks: crate::api::demo_tracks(),
                session: "demo".into(),
                batch: "new".into(),
            }),
        ))
        .unwrap();
        settle(&mut a);
        assert_eq!(a.queue.index, Some(before));
        assert!(a.audio.playing && a.audio.paused);
    }

    #[test]
    fn transport_media_keys_control_pending_radio_without_replaying_the_tail() {
        let mut a = app();
        a.open_radio(Station::my_wave());
        key(&mut a, KeyCode::Media(MediaKeyCode::Pause));
        settle(&mut a);
        assert!(a.audio.playing && a.audio.paused);
        assert_eq!(a.audio.position(), 0.0);

        let before = a.queue.tracks.len();
        a.queue.index = Some(before - 1);
        a.next(false);
        key(&mut a, KeyCode::Media(MediaKeyCode::Pause));
        key(&mut a, KeyCode::Media(MediaKeyCode::Play));
        settle(&mut a);
        assert_eq!(a.queue.index, Some(before));
        assert!(a.audio.playing && !a.audio.paused);
    }

    #[test]
    fn transport_previous_after_end_plays_previous_instead_of_seeking_a_stopped_track() {
        let mut a = app();
        let tracks = crate::api::demo_tracks();
        let last = tracks.len() - 1;
        a.queue.replace(tracks, last);
        a.start_current();
        settle(&mut a);
        a.audio.seek(a.queue.current().unwrap().duration()).unwrap();
        a.pump();
        assert!(!a.audio.playing);
        key(&mut a, KeyCode::Media(MediaKeyCode::TrackPrevious));
        settle(&mut a);
        assert_eq!(a.queue.index, Some(last - 1));
        assert!(a.audio.playing);
    }

    #[test]
    fn natural_eof_advances_exactly_once() {
        let mut a = app();
        a.page.selected = 1;
        a.activate();
        settle(&mut a);
        a.audio.seek(a.queue.current().unwrap().duration()).unwrap();
        a.pump();
        settle(&mut a);
        assert_eq!(a.queue.index, Some(1));
        assert!(a.audio.playing);
        a.pump();
        assert_eq!(a.queue.index, Some(1));
    }
    #[test]
    fn search_input_does_not_trigger_playback_shortcuts() {
        let mut a = app();
        key(&mut a, KeyCode::Char('/'));
        for c in "Northern Light".chars() {
            key(&mut a, KeyCode::Char(c));
        }
        assert!(!a.audio.playing);
        key(&mut a, KeyCode::Enter);
        settle(&mut a);
        assert!(a.page.items.iter().any(|i| matches!(i, Item::Artist(_))));
        assert_eq!(a.page.route, Route::Search("Northern Light".into()));
    }
    #[test]
    fn station_filter_and_category_intersect() {
        let mut a = app();
        a.navigate(Route::Radio, true);
        settle(&mut a);
        a.category = 2;
        key(&mut a, KeyCode::Char('/'));
        for c in "веселое".chars() {
            key(&mut a, KeyCode::Char(c));
        }
        assert_eq!(a.visible().len(), 1);
        key(&mut a, KeyCode::Enter);
        a.activate();
        settle(&mut a);
        assert_eq!(a.radio.as_ref().unwrap().0.id, "mood:fun");
    }
    #[test]
    fn single_click_selects_double_click_plays() {
        let mut a = app();
        a.hits = vec![(Rect::new(10, 10, 20, 1), Hit::Row(1))];
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 12,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        a.mouse(click);
        assert_eq!(a.page.selected, 1);
        assert!(!a.audio.playing);
        a.mouse(click);
        settle(&mut a);
        assert!(a.audio.playing);
        assert_eq!(a.queue.current().unwrap().id, "1");
    }
    #[test]
    fn removing_current_cancels_pending_playback() {
        let mut a = app();
        a.page.selected = 1;
        a.activate();
        settle(&mut a);
        a.navigate(Route::Queue, true);
        a.page.selected = 0;
        a.queue_edit(None);
        settle(&mut a);
        assert_eq!(a.queue.current().unwrap().id, "2");
    }
    #[test]
    fn queue_controls_do_not_edit_from_navigation_focus() {
        let mut a = app();
        let tracks = crate::api::demo_tracks();
        a.queue.replace(tracks, 0);
        a.navigate(Route::Queue, true);
        let before: Vec<_> = a.queue.tracks.iter().map(|t| t.id.clone()).collect();
        a.focus = Focus::Nav;
        for code in [KeyCode::Delete, KeyCode::Char('J'), KeyCode::Char('K')] {
            key(&mut a, code);
        }
        assert_eq!(
            a.queue.tracks.iter().map(|t| &t.id).collect::<Vec<_>>(),
            before.iter().collect::<Vec<_>>()
        );
    }
    #[test]
    fn queue_filter_cancel_and_reset_preserve_the_selected_occurrence() {
        let mut a = app();
        let mut tracks = crate::api::demo_tracks();
        tracks[1].title = "Ёлка".into();
        tracks[3] = tracks[1].clone();
        a.queue.replace(tracks, 0);
        a.navigate(Route::Queue, true);
        a.focus = Focus::Nav;
        key(&mut a, KeyCode::Char('/'));
        a.paste("елка");
        assert_eq!(a.visible().iter().collect::<Vec<_>>(), vec![1, 3]);
        key(&mut a, KeyCode::Enter);
        assert_eq!(a.focus, Focus::Content);
        key(&mut a, KeyCode::Down);
        a.page.offset = 1;
        key(&mut a, KeyCode::Char('/'));
        key(&mut a, KeyCode::Left);
        assert_eq!(a.page.selected, 1);
        a.paste("zzz");
        assert_eq!(a.visible().len(), 0);
        key(&mut a, KeyCode::Esc);
        assert_eq!(a.filter, "елка");
        assert_eq!((a.page.selected, a.page.offset), (1, 1));
        a.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
        assert_eq!(a.input.as_deref(), Some(""));
        a.paste("общий поиск");
        key(&mut a, KeyCode::Esc);
        assert_eq!(a.filter, "елка");
        key(&mut a, KeyCode::Esc);
        assert!(a.filter.is_empty());
        assert_eq!(a.page.selected, 3);
        assert_eq!(a.page.route, Route::Queue);
        key(&mut a, KeyCode::Esc);
        assert_eq!(a.page.route, Route::Home);
    }

    #[test]
    fn queue_page_tracks_additions_and_resolved_metadata() {
        let mut a = app();
        a.queue.replace(crate::api::demo_tracks(), 1);
        a.navigate(Route::Queue, true);
        let count = a.page.items.len();
        key(&mut a, KeyCode::Char('e'));
        assert_eq!(a.page.items.len(), count + 1);
        let mut resolved = a.queue.current().unwrap().clone();
        resolved.title = "Новое название".into();
        a.update_current_track(&resolved);
        assert_eq!(a.page.items[1].title(), resolved.title);
        a.queue.tracks.push(resolved);
        a.pump();
        assert_eq!(a.page.items.len(), count + 2);
    }

    #[test]
    fn queue_controls_target_the_filtered_row() {
        let mut a = app();
        let mut tracks = crate::api::demo_tracks();
        assert!(tracks.len() >= 3);
        tracks[0].title = "first".into();
        tracks[1].title = "filterneedle 1".into();
        tracks[2].title = "filterneedle 2".into();
        let first = tracks[1].id.clone();
        let second = tracks[2].id.clone();
        a.queue.replace(tracks, 0);
        a.navigate(Route::Queue, true);
        key(&mut a, KeyCode::Char('/'));
        a.paste("filterneedle");
        key(&mut a, KeyCode::Enter);
        key(&mut a, KeyCode::Char('J'));
        assert_eq!(a.queue.tracks[2].id, first);
        assert_eq!(a.page.selected, 1);
        key(&mut a, KeyCode::Enter);
        assert_eq!(a.queue.index, Some(2));
        key(&mut a, KeyCode::Delete);
        assert_eq!(a.page.selected, 0);
        assert!(!a.queue.tracks.iter().any(|t| t.id == first));
        assert_eq!(a.selected_track().unwrap().id, second);
    }
    #[test]
    fn removing_current_keeps_transport_paused_or_stopped() {
        let mut a = app();
        a.queue.replace(crate::api::demo_tracks(), 0);
        a.navigate(Route::Queue, true);
        a.activate();
        key(&mut a, KeyCode::Media(MediaKeyCode::Pause));
        key(&mut a, KeyCode::Delete);
        settle(&mut a);
        assert!(a.audio.playing && a.audio.paused);
        key(&mut a, KeyCode::Media(MediaKeyCode::Stop));
        key(&mut a, KeyCode::Delete);
        settle(&mut a);
        assert!(a.queue.current().is_some());
        assert!(!a.audio.playing && !a.resolving);
    }
    #[test]
    fn play_during_resolution_clears_a_pending_pause() {
        let mut a = app();
        a.queue.replace(crate::api::demo_tracks(), 0);
        a.start_current();
        let generation = a.play_generation;
        key(&mut a, KeyCode::Media(MediaKeyCode::Pause));
        key(&mut a, KeyCode::Media(MediaKeyCode::Play));
        settle(&mut a);
        assert_eq!(a.play_generation, generation);
        assert!(a.audio.playing && !a.audio.paused);
    }
    #[test]
    fn starting_a_duplicate_uses_its_selected_occurrence() {
        let mut a = app();
        let tracks = crate::api::demo_tracks();
        a.page.items = vec![
            Item::Track(tracks[0].clone()),
            Item::Track(tracks[1].clone()),
            Item::Track(tracks[0].clone()),
        ];
        a.page.selected = 2;
        a.activate();
        assert_eq!(a.queue.index, Some(2));
    }
    #[test]
    fn collaborators_get_a_picker() {
        let mut a = app();
        let mut t = crate::api::demo_tracks()[0].clone();
        t.artists.push(Artist {
            id: "guest".into(),
            name: "Guest".into(),
        });
        a.track_artist(t);
        assert_eq!(a.page.items.len(), 2);
        assert!(matches!(a.page.items[1], Item::Artist(_)));
    }
    #[test]
    fn global_search_from_radio_is_not_a_station_filter() {
        let mut a = app();
        a.navigate(Route::Radio, true);
        settle(&mut a);
        a.open_nav(4);
        a.paste("Northern Light");
        key(&mut a, KeyCode::Enter);
        settle(&mut a);
        assert_eq!(a.page.route, Route::Search("Northern Light".into()));
        assert!(a.filter.is_empty());
    }
    #[test]
    fn history_restores_category_filter_selection_and_nav() {
        let mut a = app();
        a.navigate(Route::Radio, true);
        settle(&mut a);
        a.category = 2;
        a.filter = "веселое".into();
        a.page.selected = 0;
        a.navigate(Route::Liked, true);
        settle(&mut a);
        a.history(false);
        assert_eq!(a.nav, 1);
        assert_eq!(a.category, 2);
        assert_eq!(a.filter, "веселое");
        assert_eq!(a.visible().len(), 1);
        a.history(true);
        assert_eq!(a.page.route, Route::Liked);
        assert_eq!(a.nav, 2);
        assert!(a.filter.is_empty());
    }
    #[test]
    fn unicode_input_can_be_edited_and_pasted_at_cursor() {
        let mut a = app();
        a.open_input(true);
        a.paste("Рок🎵");
        key(&mut a, KeyCode::Left);
        key(&mut a, KeyCode::Backspace);
        a.paste("ка");
        assert_eq!(a.input.as_deref(), Some("Рока🎵"));
        key(&mut a, KeyCode::Delete);
        assert_eq!(a.input.as_deref(), Some("Рока"));
        key(&mut a, KeyCode::Home);
        a.paste("Я\n\u{1b}");
        assert_eq!(a.input.as_deref(), Some("Я Рока"));
    }
    #[test]
    fn pause_during_resolution_does_not_start_another_request() {
        let mut a = app();
        a.page.selected = 1;
        a.activate();
        let generation = a.play_generation;
        key(&mut a, KeyCode::Char(' '));
        assert_eq!(a.play_generation, generation);
        settle(&mut a);
        assert!(a.audio.playing);
        assert!(a.audio.paused);
    }
    #[test]
    fn stop_cancels_inflight_radio_and_stream() {
        let mut a = app();
        a.open_radio(Station::my_wave());
        key(&mut a, KeyCode::Char('x'));
        settle(&mut a);
        assert!(!a.audio.playing);
        assert!(a.radio.is_none());
        a.page.selected = 1;
        a.activate();
        key(&mut a, KeyCode::Char('x'));
        settle(&mut a);
        assert!(!a.audio.playing);
        assert!(!a.resolving);
    }
    #[test]
    fn autorepeat_does_not_toggle_pause_again() {
        let mut a = app();
        a.page.selected = 1;
        a.activate();
        settle(&mut a);
        key(&mut a, KeyCode::Char(' '));
        let mut repeated = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE);
        repeated.kind = KeyEventKind::Repeat;
        a.key(repeated);
        assert!(a.audio.paused);
    }
    #[test]
    fn media_keys_control_the_same_playback_and_queue() {
        let mut a = app();
        a.page.selected = 1;
        a.activate();
        settle(&mut a);
        assert!(a.audio.playing);
        let first = a.queue.current().unwrap().id.clone();

        key(&mut a, KeyCode::Media(MediaKeyCode::PlayPause));
        assert!(a.audio.paused);
        key(&mut a, KeyCode::Media(MediaKeyCode::Play));
        assert!(!a.audio.paused);
        key(&mut a, KeyCode::Media(MediaKeyCode::TrackNext));
        settle(&mut a);
        assert_ne!(a.queue.current().unwrap().id, first);
        assert!(a.audio.playing);
        key(&mut a, KeyCode::Media(MediaKeyCode::Stop));
        assert!(!a.audio.playing);
    }
    #[test]
    fn stale_like_snapshot_preserves_acknowledged_mutation() {
        let mut a = app();
        a.like_overrides.insert("1".into(), false);
        a.tx.send(Reply::LikedIds(
            a.account_generation,
            Ok(["1".into(), "3".into()].into()),
        ))
        .unwrap();
        a.pump();
        assert!(!a.liked.contains("1"));
        assert!(a.liked.contains("3"));
    }
    #[test]
    fn unlike_removes_row_from_liked_page() {
        let mut a = app();
        a.navigate(Route::Liked, true);
        settle(&mut a);
        let id = match a.selected().unwrap() {
            Item::Track(t) => t.id,
            _ => panic!("track expected"),
        };
        a.like();
        settle(&mut a);
        assert!(
            !a.page
                .items
                .iter()
                .any(|i| matches!(i,Item::Track(t)if t.id==id))
        );
    }
}
