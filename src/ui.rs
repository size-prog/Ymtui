use crate::{
    app::{App, CATEGORIES, Dialog, Focus, Hit, SETTINGS_COUNT, VisibleItems, setting_is_action},
    model::*,
};
use anyhow::Result;
use ratatui::{
    Frame, Terminal,
    backend::TestBackend,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Gauge, Paragraph, Wrap},
};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use unicode_width::UnicodeWidthStr;

const BG: Color = Color::Rgb(14, 17, 22);
const PANEL: Color = Color::Rgb(19, 23, 29);
const BORDER: Color = Color::Rgb(44, 53, 64);
const GREEN: Color = Color::Rgb(102, 226, 155);
const TEXT: Color = Color::Rgb(222, 229, 237);
const MUTED: Color = Color::Rgb(129, 143, 159);
const SELECTED: Color = Color::Rgb(33, 55, 48);
thread_local! {
    static THEME: std::cell::Cell<crate::config::Theme> = const { std::cell::Cell::new(crate::config::Theme::Mint) };
    static VISUAL: std::cell::Cell<crate::config::Visual> = std::cell::Cell::new(crate::config::Visual::default());
}
fn theme_color(color: Color) -> Color {
    use crate::config::Theme;
    let theme = THEME.with(|theme| theme.get());
    let visual = VISUAL.with(|v| v.get());
    if color == GREEN && visual.accent != 0 {
        return match visual.accent {
            1 => Color::Rgb(90, 210, 255),
            2 => Color::Rgb(255, 140, 200),
            3 => Color::Rgb(185, 235, 100),
            4 => Color::Rgb(255, 180, 90),
            _ => Color::White,
        };
    }
    if visual.high_contrast {
        if color == TEXT {
            return Color::White;
        }
        if color == MUTED {
            return Color::Rgb(190, 200, 215);
        }
        if color == BORDER {
            return Color::Rgb(100, 115, 135);
        }
    }
    match (theme, color) {
        (Theme::Ocean, GREEN) => Color::Rgb(92, 191, 255),
        (Theme::Ocean, SELECTED) => Color::Rgb(27, 45, 65),
        (Theme::Ocean, BG) => Color::Rgb(10, 16, 26),
        (Theme::Ocean, PANEL) => Color::Rgb(16, 24, 36),
        (Theme::Violet, GREEN) => Color::Rgb(191, 153, 255),
        (Theme::Violet, SELECTED) => Color::Rgb(48, 35, 68),
        (Theme::Violet, BG) => Color::Rgb(17, 13, 24),
        (Theme::Violet, PANEL) => Color::Rgb(25, 20, 34),
        (Theme::Amber, GREEN) => Color::Rgb(245, 192, 100),
        (Theme::Amber, SELECTED) => Color::Rgb(62, 46, 28),
        (Theme::Amber, BG) => Color::Rgb(21, 17, 13),
        (Theme::Amber, PANEL) => Color::Rgb(30, 25, 20),
        _ => color,
    }
}
fn style(color: Color) -> Style {
    Style::default().fg(theme_color(color))
}
fn bold(color: Color) -> Style {
    style(color).add_modifier(Modifier::BOLD)
}
fn block(title: &str, active: bool) -> Block<'_> {
    let b = Block::default()
        .title(format!(" {title} "))
        .borders(Borders::ALL)
        .border_type(VISUAL.with(|v| match v.get().border {
            1 | 3 => BorderType::Plain,
            2 => BorderType::Double,
            _ => BorderType::Rounded,
        }))
        .border_style(style(if active { GREEN } else { BORDER }))
        .style(style(TEXT).bg(theme_color(PANEL)));
    if VISUAL.with(|v| v.get().border == 3) {
        b.border_set(ratatui::symbols::border::Set {
            top_left: "+",
            top_right: "+",
            bottom_left: "+",
            bottom_right: "+",
            vertical_left: "|",
            vertical_right: "|",
            horizontal_top: "-",
            horizontal_bottom: "-",
        })
    } else {
        b
    }
}
fn text(f: &mut Frame, rect: Rect, s: impl Into<String>, color: Color) {
    f.render_widget(Paragraph::new(s.into()).style(style(color)), rect);
}
fn line_rect(r: Rect, y: u16) -> Rect {
    Rect::new(
        r.x,
        r.y.saturating_add(y),
        r.width,
        if y < r.height { 1 } else { 0 },
    )
}
fn hit(app: &mut App, r: Rect, h: Hit) {
    if r.width > 0 && r.height > 0 {
        app.hits.push((r, h));
    }
}
pub fn draw(f: &mut Frame, app: &mut App) {
    THEME.with(|theme| theme.set(app.theme));
    VISUAL.with(|v| v.set(app.visual));
    let area = f.area();
    app.hits.clear();
    f.render_widget(
        Block::default().style(style(TEXT).bg(theme_color(BG))),
        area,
    );
    if area.width < 48 || area.height < 14 {
        app.queue_visible = false;
        if app.focus == Focus::Queue {
            app.focus = Focus::Content;
        }
        f.render_widget(
            Paragraph::new(
                "YaMusic\n\nУвеличьте терминал до 48 × 14\nДля трёх панелей: 110 × 28\n\nq — выход",
            )
            .alignment(Alignment::Center)
            .style(style(GREEN)),
            area,
        );
        return;
    }
    if app.account_dialog_open() && app.update_available.is_none() {
        source_dialog(f, app, area);
        return;
    }
    if matches!(app.dialog, Some(Dialog::Lyrics(_))) && app.update_available.is_none() {
        let rows = Layout::vertical([Constraint::Min(1), Constraint::Length(6)]).split(area);
        let columns =
            Layout::horizontal([Constraint::Percentage(38), Constraint::Min(1)]).split(rows[0]);
        karaoke(f, app, columns[0], columns[1]);
        player(f, app, rows[1]);
        if app.equalizer_open {
            equalizer(f, app, columns[1]);
        } else if app.help {
            let help_area = if columns[1].width < 50 || columns[1].height < 14 {
                area
            } else {
                columns[1]
            };
            help(f, app, help_area);
            app.hits.clear();
        }
        return;
    }
    let vertical = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(4),
        Constraint::Length(6),
        Constraint::Length(if app.visual.footer { 1 } else { 0 }),
    ])
    .split(area);
    header(f, app, vertical[0]);
    let artist_page = matches!(app.page.route, Route::Artist(_) | Route::ArtistTracks(_));
    let side = if artist_page {
        0
    } else if area.width >= 90 {
        24
    } else {
        18
    };
    let show_right = !artist_page && app.show_queue && area.width >= 110;
    app.queue_visible = show_right;
    if (artist_page && app.focus == Focus::Nav) || (!show_right && app.focus == Focus::Queue) {
        app.focus = Focus::Content;
    }
    let columns = if show_right {
        Layout::horizontal([
            Constraint::Length(side),
            Constraint::Min(34),
            Constraint::Length(match app.visual.sidebar_width {
                0 => 26,
                2 => 38,
                _ => 30,
            }),
        ])
        .split(vertical[1])
    } else {
        Layout::horizontal([Constraint::Length(side), Constraint::Min(28)]).split(vertical[1])
    };
    // Reserve a gutter for the electric contour, keeping it away from text.
    let outer_columns = columns;
    let columns: Vec<Rect> = outer_columns
        .iter()
        .map(|r| {
            if app.lightning {
                lightning_inner(*r)
            } else {
                *r
            }
        })
        .collect();
    if !artist_page {
        navigation(f, app, columns[0]);
    }
    content(f, app, columns[1]);
    let sidebar_free_area = if show_right {
        Rect {
            width: outer_columns[2].x - area.x,
            ..area
        }
    } else {
        area
    };
    let mut modal_area = area;
    if show_right {
        let sidebar = if app.show_cover && app.queue.current().is_some() && columns[2].height >= 23
        {
            modal_area = sidebar_free_area;
            let wanted = match app.visual.cover_size {
                0 => 13,
                2 => 22,
                _ => 17,
            };
            let parts = Layout::vertical([
                Constraint::Length(wanted.min(columns[2].height.saturating_sub(6))),
                Constraint::Min(5),
            ])
            .split(columns[2]);
            cover_card(f, app, parts[0]);
            parts[1]
        } else {
            columns[2]
        };
        right(f, app, sidebar);
    }
    if app.lightning {
        let active = match app.focus {
            Focus::Nav => outer_columns[0],
            Focus::Content => outer_columns[1],
            Focus::Queue if show_right => outer_columns[2],
            _ => outer_columns[1],
        };
        lightning(
            f,
            active,
            app.animation_started.elapsed().as_millis() as usize
                / match app.visual.speed {
                    0 => 140,
                    2 => 50,
                    _ => 80,
                },
        );
    }
    player(f, app, vertical[2]);
    let status = if !app.status.is_empty() {
        app.status.clone()
    } else {
        let focus = match app.focus {
            Focus::Nav => "Меню",
            Focus::Content => "Список",
            Focus::Queue => "Очередь",
        };
        let demo = if app.demo { "DEMO · " } else { "" };
        if vertical[3].width < 80 {
            format!("{demo}{focus} · Tab панель · F1 помощь")
        } else {
            let action = match app.focus {
                Focus::Nav => "Enter открыть раздел",
                Focus::Content if matches!(app.page.route, Route::Queue | Route::Radio) => {
                    "Enter слушать · / фильтр"
                }
                Focus::Content => "Enter открыть · / поиск",
                Focus::Queue => "Enter играть · J/K порядок",
            };
            format!("{demo}{focus} · {action} · Tab панель · F4 сервисы · F1 помощь")
        }
    };
    text(
        f,
        vertical[3],
        format!(" {status}"),
        if app.status_error {
            Color::Rgb(255, 137, 137)
        } else {
            MUTED
        },
    );
    if app.help {
        help(f, app, modal_area);
    }
    if let Some(input) = &app.input {
        input_modal(f, app, sidebar_free_area, input);
    }
    if app.settings_open && !app.account_dialog_open() {
        settings(f, app, modal_area);
    }
    if app.equalizer_open {
        equalizer(f, app, modal_area);
    }
    if app.dialog.is_some()
        && !app.account_dialog_open()
        && !matches!(app.dialog, Some(Dialog::Lyrics(_)))
    {
        source_dialog(f, app, modal_area);
    }
    if let Some(release) = &app.update_available {
        let r = modal(modal_area, 64, 10);
        f.render_widget(Clear, r);
        let buttons = if app.update_confirm {
            "[ Обновить ]    Позже"
        } else {
            "  Обновить    [ Позже ]"
        };
        let message = format!(
            "Установлена: {} · Доступна: {}\n\nОбновить сейчас? Плеер закроется.\n\n{}\n←/→ или Tab — выбор · Enter — подтвердить · Esc — позже",
            env!("CARGO_PKG_VERSION"),
            release.tag_name,
            buttons
        );
        f.render_widget(
            Paragraph::new(message)
                .block(block("Обновление ymtui", true))
                .style(style(TEXT))
                .wrap(Wrap { trim: true }),
            r,
        );
        app.hits.clear();
    }
}
fn source_dialog(f: &mut Frame, app: &mut App, area: Rect) {
    let (title, options, selected) = match app.dialog.as_ref().unwrap() {
        Dialog::Lyrics(_) => unreachable!(),
        Dialog::Modes(selected) => (
            "Режимы".to_string(),
            Mode::ALL
                .into_iter()
                .map(|mode| {
                    if mode == Mode::Mixed {
                        mode.label().into()
                    } else {
                        format!("{} · {}", mode.label(), app.account_status(mode))
                    }
                })
                .collect::<Vec<_>>(),
            *selected,
        ),
        Dialog::AddToPlaylist { choice, .. } => (
            "Сохранить трек".to_string(),
            std::iter::once("Создать смешанный плейлист".into())
                .chain(
                    app.library
                        .playlists
                        .iter()
                        .map(|playlist| playlist.title.clone()),
                )
                .collect(),
            *choice,
        ),
        Dialog::SpotifyGuide => {
            let r = modal(area, 76, 17);
            f.render_widget(Clear, r);
            f.render_widget(Paragraph::new(
                "Встроенный режим · i — войти через браузер. Требуется Spotify Premium.\n\nЕсли Spotify отказал в ключе трека, librespot может не воспроизвести его даже после повторного входа.\n\nSpotify Web API требует приложение в Dashboard и активное устройство Spotify Connect. Аудио идёт на это устройство. Резервный звук в ymtui пока недоступен.\n\ny — скопировать официальный гайд · Esc — вернуться",
            ).wrap(Wrap { trim: true }).block(block("Подключение Spotify", true)), r);
            app.hits.clear();
            return;
        }
        Dialog::Accounts { source, choice } => (
            source.map_or_else(
                || "Менеджер аккаунтов".to_string(),
                |mode| format!("{} · {}", mode.label(), app.account_status(mode)),
            ),
            app.account_rows(*source),
            *choice,
        ),
        Dialog::ForgetAccount { choice, .. } => (
            "Удалить сохранённый профиль?".to_string(),
            vec!["Назад".into(), "Удалить профиль".into()],
            *choice,
        ),
        Dialog::AccountLogin(source) => {
            let r = modal(area, 64, 12);
            f.render_widget(Clear, r);
            f.render_widget(
                Paragraph::new(app.account_login_lines(*source))
                    .wrap(Wrap { trim: true })
                    .block(block(&format!("Вход · {}", source.label()), true)),
                r,
            );
            app.hits.clear();
            return;
        }
    };
    let status_rows =
        if matches!(app.dialog, Some(Dialog::Accounts { .. })) && !app.status.is_empty() {
            3
        } else {
            0
        };
    let r = modal(area, 62, (options.len() as u16).min(8) + 3 + status_rows);
    f.render_widget(Clear, r);
    let frame = block(&title, true);
    let inner = frame.inner(r);
    f.render_widget(frame, r);
    app.hits.clear();
    let rows = inner.height.saturating_sub(1 + status_rows) as usize;
    let first = selected.saturating_sub(rows.saturating_sub(1));
    for (index, label) in options.iter().enumerate().skip(first).take(rows) {
        let rect = line_rect(inner, (index - first) as u16);
        let marker = if index == selected { " › " } else { "   " };
        let style = if index == selected {
            bold(GREEN).bg(theme_color(SELECTED))
        } else {
            style(TEXT)
        };
        f.render_widget(
            Paragraph::new(format!("{marker}{label}")).style(style),
            rect,
        );
        hit(app, rect, Hit::DialogChoice(index));
    }
    if status_rows > 0 {
        f.render_widget(
            Paragraph::new(app.status.as_str())
                .style(style(if app.status_error {
                    Color::Rgb(255, 137, 137)
                } else {
                    MUTED
                }))
                .wrap(Wrap { trim: true }),
            Rect {
                y: inner.bottom().saturating_sub(1 + status_rows),
                height: status_rows,
                ..inner
            },
        );
    }
    text(
        f,
        line_rect(inner, inner.height.saturating_sub(1)),
        if matches!(
            &app.dialog,
            Some(Dialog::Accounts { source, choice }) if app.account_can_forget(*source, *choice)
        ) {
            " ↑/↓ · Enter · Del удалить · Esc назад"
        } else {
            " ↑/↓ строка · Enter выбор · Esc назад"
        },
        MUTED,
    );
}

fn lyric_color(from: Color, to: Color, t: f32) -> Color {
    let rgb = |color| match theme_color(color) {
        Color::Rgb(r, g, b) => [r, g, b],
        _ => [255; 3], // White accent
    };
    let [r, g, b] = rgb(from);
    let [x, y, z] = rgb(to);
    let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
    Color::Rgb(mix(r, x), mix(g, y), mix(b, z))
}

fn karaoke(f: &mut Frame, app: &mut App, cover: Rect, lyrics_area: Rect) {
    hit(app, lyrics_area, Hit::LyricsBody);
    if let Some(Dialog::Lyrics(view)) = &app.dialog {
        let track = view.track.clone();
        render_cover(f, app, cover, &track);
    }
    let Some(Dialog::Lyrics(view)) = &mut app.dialog else {
        return;
    };
    let playing = app.audio.playing && view.matches_track(app.queue.current());
    let frame = block("Караоке", true);
    let inner = frame.inner(lyrics_area);
    f.render_widget(frame, lyrics_area);
    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(inner);
    text(f, rows[2], "↑↓ Листать · Enter Авто · Esc Закрыть", MUTED);
    text(f, rows[0], view.track.artist(), MUTED);
    let body = rows[1];
    view.page_size = body.height.max(1);
    let lyrics = match &view.result {
        None => {
            text(f, body, "Загружаем текст…", MUTED);
            return;
        }
        Some(Ok(None)) => {
            text(f, body, "Для этого трека текст недоступен", MUTED);
            return;
        }
        Some(Err(error)) => {
            f.render_widget(
                Paragraph::new(format!("Не удалось загрузить текст\n{error}"))
                    .style(style(TEXT))
                    .wrap(Wrap { trim: true }),
                body,
            );
            return;
        }
        Some(Ok(Some(lyrics))) => lyrics,
    };

    let active = if playing {
        lyrics.active_line(app.audio.position())
    } else {
        None
    };
    let title = match (lyrics.timed, playing, view.auto_scroll) {
        (false, _, _) => "Текст без тайминга",
        (true, false, _) => "Синхронный текст · ожидание воспроизведения",
        (true, true, false) => "Синхронный текст · ручная прокрутка",
        (true, true, true) => "Синхронный текст · автопрокрутка",
    };
    text(f, rows[0], title, MUTED);
    let seekable = playing && lyrics.timed;
    let compact = seekable && app.compact_lyrics;
    if seekable {
        let label = if compact {
            "Tab Весь текст"
        } else {
            "Tab 3 строки"
        };
        let mut button = rows[2];
        button.width = button.width.min(label.width() as u16);
        text(
            f,
            rows[2],
            format!("{label} · Клик Перемотка · ↑↓ Листать · Enter Авто · Esc Закрыть"),
            MUTED,
        );
        text(f, button, label, GREEN);
        app.hits.push((button, Hit::LyricsMode));
    }
    let following = active.filter(|_| compact && view.auto_scroll && !app.audio.paused);
    if following != view.last_active {
        view.slide_started = match (view.last_active, following) {
            (Some(old), Some(new)) if new == old + 1 => Some(Instant::now()),
            _ => None,
        };
        view.last_active = following;
    }
    let progress = view.slide_started.map_or(1.0, |start| {
        let t = (start.elapsed().as_secs_f32() / 0.26).min(1.0);
        t * t * (3.0 - 2.0 * t)
    });
    if progress >= 1.0 {
        view.slide_started = None;
    }
    if body.is_empty() {
        return;
    }
    let wrap = Wrap { trim: false };
    let paragraph_for = |index: usize| {
        let line = &lyrics.lines[index];
        let current = active == Some(index);
        let mut paragraph = Paragraph::new(Line::from(vec![
            Span::raw(if current { "› " } else { "  " }),
            Span::raw(line.text.as_str()),
        ]))
        .wrap(wrap)
        .style(if let Some(target) = following.filter(|_| progress < 1.0) {
            let (from, to) = match index as isize - target as isize {
                -2 => (MUTED, PANEL),
                -1 => (GREEN, MUTED),
                0 => (MUTED, GREEN),
                _ => (PANEL, MUTED),
            };
            let base = if current { bold(GREEN) } else { style(MUTED) };
            base.fg(lyric_color(from, to, progress))
        } else if current {
            bold(GREEN)
        } else if compact {
            style(MUTED)
        } else {
            style(TEXT)
        });
        if compact {
            paragraph = paragraph.alignment(Alignment::Center);
        }
        paragraph
    };
    let mut render_line = |index: usize, rect: Rect, skip: u16| {
        if rect.is_empty() {
            return;
        }
        let line = &lyrics.lines[index];
        let paragraph = paragraph_for(index);
        f.render_widget(paragraph.scroll((skip, 0)), rect);
        if seekable && !line.text.trim().is_empty() {
            app.hits
                .push((rect, Hit::LyricLine(app.lyrics_generation, line.start_ms)));
        }
    };
    if compact {
        view.page_size = 3;
        view.max_scroll = (lyrics.lines.len() - 1).min(u16::MAX as usize) as u16;
        if view.auto_scroll {
            view.top = active.unwrap_or(0).min(view.max_scroll as usize) as u16;
        }
        let center = usize::from(view.top);
        let height = i32::from(body.height);
        let limit = (height / 3).max(1);
        // Keep the outgoing row until the previous line reaches its new position.
        let indices = [-2, -1, 0, 1].map(|delta| {
            center
                .checked_add_signed(delta)
                .filter(|&i| i < lyrics.lines.len())
        });
        let heights = indices.map(|index| {
            index.map_or(0, |i| {
                (paragraph_for(i).line_count(body.width) as i32).clamp(1, limit)
            })
        });
        let gap = i32::from(heights.iter().all(|&h| 3 * h + 2 <= height));
        let centered = |h| (height - h) / 2;
        let travel = centered(heights[1]) + heights[1] + gap - centered(heights[2]);
        let mut y = centered(heights[2]) + (travel as f32 * (1.0 - progress)).round() as i32
            - heights[0]
            - heights[1]
            - 2 * gap;
        for (slot, (index, h)) in indices.into_iter().zip(heights).enumerate() {
            let top = y.max(0);
            let bottom = (y + h).min(height);
            if let Some(index) = index
                && bottom > top
                && (slot != 0 || progress < 1.0)
            {
                let area = Rect::new(
                    body.x,
                    body.y + top as u16,
                    body.width,
                    (bottom - top) as u16,
                );
                render_line(index, area, (top - y) as u16);
            }
            y += h + gap;
        }
        return;
    }

    // Scroll offsets count terminal rows, including continuations of wrapped lyrics.
    let mut offsets = Vec::with_capacity(lyrics.lines.len() + 1);
    let mut total = 0usize;
    for index in 0..lyrics.lines.len() {
        offsets.push(total);
        total += paragraph_for(index).line_count(body.width).max(1);
    }
    offsets.push(total);
    view.max_scroll = total
        .saturating_sub(body.height as usize)
        .min(u16::MAX as usize) as u16;
    if view.auto_scroll && playing {
        view.top = active
            .map_or(0, |i| offsets[i])
            .saturating_sub(usize::from(body.height / 2))
            .min(usize::from(view.max_scroll)) as u16;
    } else {
        view.top = view.top.min(view.max_scroll);
    }
    let top = usize::from(view.top);
    let first = offsets
        .partition_point(|&offset| offset <= top)
        .saturating_sub(1);
    for (index, bounds) in offsets.windows(2).enumerate().skip(first) {
        let offset = bounds[0];
        let row = offset.saturating_sub(top);
        if row >= usize::from(body.height) {
            break;
        }
        let area = Rect::new(
            body.x,
            body.y + row as u16,
            body.width,
            (bounds[1] - top).min(body.height as usize) as u16 - row as u16,
        );
        render_line(index, area, top.saturating_sub(offset) as u16);
    }
}
fn settings(f: &mut Frame, app: &mut App, area: Rect) {
    let two_columns = area.width >= 80;
    let rows_per_column = if two_columns {
        SETTINGS_COUNT.div_ceil(2)
    } else {
        SETTINGS_COUNT
    };
    let width = if two_columns { 86 } else { 70 };
    let r = modal(area, width, rows_per_column as u16 + 6);
    f.render_widget(Clear, r);
    let b = block("Настройки", true);
    let inner = b.inner(r);
    f.render_widget(b, r);
    app.hits.clear();
    let enabled = |value| if value { "Вкл" } else { "Выкл" };
    let visual = app.visual;
    let rows: [(&str, String); SETTINGS_COUNT] = [
        ("Тема", app.theme.label().to_string()),
        (
            "Акцент",
            [
                "Из темы",
                "Голубой",
                "Розовый",
                "Лайм",
                "Оранжевый",
                "Белый",
            ][visual.accent.min(5) as usize]
                .into(),
        ),
        (
            "Обводка",
            ["Скруглённая", "Прямая", "Двойная", "ASCII"][visual.border.min(3) as usize].into(),
        ),
        ("Молния на рамке", enabled(app.lightning).into()),
        (
            "Скорость молнии",
            ["Медленно", "Обычно", "Быстро"][visual.speed.min(2) as usize].into(),
        ),
        ("Обложка", enabled(app.show_cover).into()),
        (
            "Размер обложки",
            ["Маленькая", "Средняя", "Большая"][visual.cover_size.min(2) as usize].into(),
        ),
        ("Панель очереди", enabled(app.show_queue).into()),
        (
            "Ширина очереди",
            ["Узкая", "Обычная", "Широкая"][visual.sidebar_width.min(2) as usize].into(),
        ),
        ("Компактный интерфейс", enabled(visual.compact).into()),
        ("Колонка альбома", enabled(visual.album_column).into()),
        ("Подсказки снизу", enabled(visual.footer).into()),
        ("Повышенный контраст", enabled(visual.high_contrast).into()),
        ("Жирное выделение", enabled(visual.bold_selection).into()),
        ("Эквалайзер", "Открыть · F3".into()),
        ("Discord RPC", enabled(app.discord_rpc).into()),
        ("Менеджер аккаунтов", "Открыть".into()),
    ];
    let available = inner.height.saturating_sub(4) as usize;
    let selected_row = app.settings_selected % rows_per_column;
    let offset = (selected_row + 1).saturating_sub(available);
    let left_width = if two_columns {
        // Leave room for the longer labels and the F3 shortcut on the right.
        ((inner.width - 2) / 2).min(inner.width - 2 - 38)
    } else {
        inner.width
    };
    for (column_index, rows) in rows.chunks(rows_per_column).enumerate() {
        let column = if column_index == 0 {
            Rect::new(inner.x, inner.y, left_width, inner.height)
        } else {
            Rect::new(
                inner.x + left_width + 2,
                inner.y,
                inner.width - left_width - 2,
                inner.height,
            )
        };
        let label_width = rows
            .iter()
            .map(|(label, _)| label.chars().count())
            .max()
            .unwrap_or_default();
        for (row_index, (label, value)) in rows.iter().enumerate().skip(offset).take(available) {
            let index = column_index * rows_per_column + row_index;
            let rect = line_rect(column, (row_index - offset) as u16);
            let selected = app.settings_selected == index;
            let marker = if selected { "›" } else { " " };
            let line = if setting_is_action(index) {
                format!(" {marker} {label:label_width$}   {value}")
            } else {
                format!(" {marker} {label:label_width$} ‹ {value} ›")
            };
            f.render_widget(
                Paragraph::new(line).style(if selected {
                    bold(GREEN).bg(theme_color(SELECTED))
                } else {
                    style(TEXT)
                }),
                rect,
            );
            hit(app, rect, Hit::Setting(index));
        }
    }
    text(
        f,
        line_rect(inner, inner.height.saturating_sub(3)),
        format!(" Обложки: {}", app.covers.protocol_label),
        MUTED,
    );
    text(
        f,
        line_rect(inner, inner.height.saturating_sub(2)),
        if setting_is_action(app.settings_selected) {
            " ↑/↓ Выбрать · Enter Открыть · Esc Закрыть"
        } else {
            " ↑/↓ Выбрать · ←/→ Изменить · Esc Закрыть"
        },
        MUTED,
    );
    text(
        f,
        line_rect(inner, inner.height.saturating_sub(1)),
        format!(
            " {}/{} · Сохраняется автоматически",
            app.settings_selected + 1,
            rows.len()
        ),
        MUTED,
    );
}
fn equalizer(f: &mut Frame, app: &mut App, area: Rect) {
    let r = modal(area, 84, 43);
    f.render_widget(Clear, r);
    let b = block("Эквалайзер · 31 полоса · 20 Гц – 20 кГц", true);
    let inner = b.inner(r);
    f.render_widget(b, r);
    app.hits.clear();
    let eq = &app.equalizer;
    let mut rows = vec![
        (
            "Обработка".to_string(),
            if eq.enabled { "Вкл" } else { "Выкл" }.to_string(),
        ),
        ("Пресет".into(), eq.preset_label().to_string()),
        ("Предусиление".into(), format!("{:+.1} дБ", eq.preamp)),
        (
            "Запас до перегруза".into(),
            format!(
                "{} · −{:.1} дБ",
                if eq.auto_headroom {
                    "Авто"
                } else {
                    "Выкл"
                },
                eq.headroom()
            ),
        ),
        ("Сбросить всё".into(), "Ровный · 0 дБ".into()),
    ];
    for (frequency, gain) in crate::equalizer::FREQUENCIES.iter().zip(eq.gains) {
        let label = if *frequency >= 1000. {
            format!("{:.2} кГц", frequency / 1000.)
        } else {
            format!("{frequency} Гц")
        };
        // A centered scale makes positive and negative gains easy to compare.
        let position = ((gain + 24.) / 2.).round() as usize;
        let bar: String = (0..25)
            .map(|i| {
                if i == position {
                    '●'
                } else if i == 12 {
                    '│'
                } else {
                    '─'
                }
            })
            .collect();
        rows.push((label, format!("{bar} {gain:+5.1} дБ")));
    }
    let footer = if inner.height >= 7 { 3 } else { 1 };
    let available = inner.height.saturating_sub(footer) as usize;
    let offset = app
        .equalizer_selected
        .saturating_sub(available.saturating_sub(1));
    for (i, (label, value)) in rows.iter().enumerate().skip(offset).take(available) {
        let rect = line_rect(inner, (i - offset) as u16);
        f.render_widget(
            Paragraph::new(format!(
                " {} {:20} ‹ {} ›",
                if i == app.equalizer_selected {
                    "›"
                } else {
                    " "
                },
                label,
                value
            ))
            .style(if i == app.equalizer_selected {
                bold(GREEN).bg(theme_color(SELECTED))
            } else {
                style(TEXT)
            }),
            rect,
        );
        hit(app, rect, Hit::EqSetting(i));
    }
    if footer == 3 {
        text(
            f,
            line_rect(inner, inner.height.saturating_sub(3)),
            " ↑/↓ Выбор · ←/→ ±0,5 дБ · PgUp/PgDn · Пробел Вкл/Выкл",
            MUTED,
        );
        text(
            f,
            line_rect(inner, inner.height.saturating_sub(2)),
            " ЛКМ + / ПКМ − · ±24 дБ · Лимитер · Сохраняется сразу",
            MUTED,
        );
    }
    text(
        f,
        line_rect(inner, inner.height.saturating_sub(1)),
        format!(
            " {}/{} · Esc/F3 Закрыть",
            app.equalizer_selected + 1,
            rows.len()
        ),
        MUTED,
    );
}
fn lightning_inner(r: Rect) -> Rect {
    if r.width < 8 || r.height < 6 {
        return r;
    }
    r.inner(ratatui::layout::Margin::new(2, 1))
}
fn lightning(f: &mut Frame, r: Rect, tick: usize) {
    if r.width < 8 || r.height < 6 {
        return;
    }
    let inner = lightning_inner(r);
    // A continuous, animated line in Braille subpixels (2 x 4 per cell).
    // Each side has its own waves; the displacement vanishes at the corners.
    let mut dots = std::collections::BTreeMap::<(u16, u16), u32>::new();
    let phase = tick as f64 * 0.13;
    let w = r.width as f64 * 2.0 - 1.0;
    let h = r.height as f64 * 4.0 - 1.0;
    for side in 0..4 {
        let length = if side % 2 == 0 { w - 2.0 } else { h - 2.0 };
        let steps = (length * 4.0) as usize;
        for step in 0..=steps {
            let t = step as f64 / steps as f64;
            let along = t * length;
            let wave = ((along * 0.22 + phase + side as f64).sin()
                + 0.45 * (along * 0.51 - phase * 1.7).sin())
                * (std::f64::consts::PI * t).sin();
            let (x, y) = match side {
                0 => (1.0 + along, 1.5 + wave),
                1 => (w - 1.5 + wave, 1.0 + along),
                2 => (w - 1.0 - along, h - 1.5 + wave),
                _ => (1.5 + wave, h - 1.0 - along),
            };
            let px = x.round().clamp(0.0, w) as u16;
            let py = y.round().clamp(0.0, h) as u16;
            let cell = (r.x + px / 2, r.y + py / 4);
            if inner.contains(cell.into()) || !f.area().contains(cell.into()) {
                continue;
            }
            let bit = [[0, 1, 2, 6], [3, 4, 5, 7]][(px % 2) as usize][(py % 4) as usize];
            *dots.entry(cell).or_default() |= 1 << bit;
        }
    }
    for (pos, mask) in dots {
        let glyph = char::from_u32(0x2800 + mask).unwrap();
        f.buffer_mut()[pos]
            .set_char(glyph)
            .set_fg(theme_color(GREEN));
    }
}
fn like_indicator(app: &App, track: &Track, compact: bool) -> Span<'static> {
    if track.source != Mode::Yandex {
        return Span::raw("");
    }
    let (symbol, label, color) = match app.like_status(&track.id) {
        Some(true) => ("♥", "♥ В лайках", GREEN),
        Some(false) => ("♡", "♡ Не в лайках", MUTED),
        None => ("…", "… Лайки загружаются", MUTED),
    };
    Span::styled(if compact { symbol } else { label }, style(color))
}
fn cover_card(f: &mut Frame, app: &mut App, r: Rect) {
    if let Some(track) = app.queue.current().cloned() {
        render_cover(f, app, r, &track);
    } else {
        f.render_widget(block("Обложка", false), r);
    }
}
fn render_cover(f: &mut Frame, app: &mut App, r: Rect, track: &Track) {
    let b = block("Обложка", false);
    let inner = b.inner(r);
    f.render_widget(b, r);
    let image_area = Rect::new(
        inner.x + 1,
        inner.y,
        inner.width.saturating_sub(2),
        inner.height.saturating_sub(3),
    );
    if app.covers.get(&track.cover).is_some() && app.covers.supported() {
        let fitted = app
            .covers
            .protocol
            .size_for(ratatui_image::Resize::Fit(None), image_area)
            .map(|size| {
                Rect::new(
                    image_area.x + image_area.width.saturating_sub(size.width) / 2,
                    image_area.y + image_area.height.saturating_sub(size.height) / 2,
                    size.width.min(image_area.width),
                    size.height.min(image_area.height),
                )
            })
            .unwrap_or(image_area);
        f.render_stateful_widget(
            ratatui_image::StatefulImage::default().resize(ratatui_image::Resize::Fit(None)),
            fitted,
            &mut app.covers.protocol,
        );
    } else {
        f.render_widget(
            Paragraph::new(if !app.covers.supported() {
                "Нет поддержки графики\nНужен Sixel / Kitty\nили iTerm2"
            } else if track.cover.is_empty() {
                "♫\nНет обложки"
            } else if app.covers.loading(&track.cover) {
                "♫\nЗагружаем обложку…"
            } else {
                "♫\nОбложка недоступна"
            })
            .alignment(Alignment::Center)
            .style(style(MUTED)),
            Rect::new(
                inner.x,
                inner.y + 2,
                inner.width,
                inner.height.saturating_sub(3).min(4),
            ),
        );
    }
    f.render_widget(
        Paragraph::new(Line::from(vec![
            like_indicator(app, track, true),
            Span::styled(format!(" {}", track.title), style(TEXT)),
        ])),
        line_rect(inner, inner.height.saturating_sub(2)),
    );
    text(
        f,
        line_rect(inner, inner.height.saturating_sub(1)),
        track.artist(),
        GREEN,
    );
}
fn header(f: &mut Frame, app: &mut App, r: Rect) {
    let cols = Layout::horizontal([
        Constraint::Length(if r.width >= 90 { 24 } else { 18 }),
        Constraint::Min(12),
        Constraint::Length(16),
    ])
    .split(r);
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" ◉ ", bold(GREEN)),
            Span::styled(format!("F4 · {}", app.mode.label()), bold(TEXT)),
        ]))
        .block(Block::default().padding(ratatui::widgets::Padding::top(1))),
        cols[0],
    );
    hit(app, cols[0], Hit::Modes);
    let search = block("", false);
    f.render_widget(
        Paragraph::new(if matches!(app.page.route, Route::Queue | Route::Radio) {
            " Ctrl+F Поиск музыки · / Фильтр списка"
        } else {
            "  /  Поиск музыки, исполнителей, альбомов"
        })
        .style(style(MUTED))
        .block(search),
        cols[1],
    );
    hit(app, cols[1], Hit::Search);
    f.render_widget(
        Paragraph::new("F2 Настройки")
            .alignment(Alignment::Center)
            .block(block("", app.settings_open))
            .style(style(GREEN)),
        cols[2],
    );
    hit(app, cols[2], Hit::Settings);
}
fn navigation(f: &mut Frame, app: &mut App, r: Rect) {
    hit(app, r, Hit::Panel(Focus::Nav));
    let b = block("Библиотека", app.focus == Focus::Nav);
    let inner = b.inner(r);
    f.render_widget(b, r);
    let names = [
        "⌂  Главная",
        "◉  Моя волна",
        "♥  Мне нравится",
        "≡  Плейлисты",
        "⌕  Поиск",
        // U+2637 changed from narrow to wide in Unicode 16. Ratatui 0.29
        // uses Unicode 15.1 widths, so that icon can shift the entire row.
        "#  Очередь",
    ];
    let step = if app.visual.compact || inner.height < 12 {
        1
    } else {
        2
    };
    let top = u16::from(inner.height > names.len() as u16);
    let first = (app.nav + 1).saturating_sub(inner.height as usize);
    for (i, name) in names.iter().enumerate().skip(first) {
        let row = line_rect(inner, top + (i - first) as u16 * step);
        let active = app.nav == i;
        f.render_widget(
            Paragraph::new(format!(" {} {name}", i + 1)).style(if active {
                bold(GREEN).bg(theme_color(SELECTED))
            } else {
                style(TEXT)
            }),
            row,
        );
        hit(app, row, Hit::Nav(i));
    }
    if inner.height >= 21 && matches!(app.mode, Mode::Yandex | Mode::Mixed) {
        text(f, line_rect(inner, 15), " ───────────────────", BORDER);
        text(f, line_rect(inner, 17), " СОЗДАНО ДЛЯ ВАС", MUTED);
        text(f, line_rect(inner, 19), " Откройте свою волну", TEXT);
        text(f, line_rect(inner, 20), " и найдите новый звук", MUTED);
    }
    if inner.height > 25 {
        text(
            f,
            line_rect(inner, inner.height - 3),
            " ?  Горячие клавиши",
            MUTED,
        );
        hit(app, line_rect(inner, inner.height - 3), Hit::Help);
    }
}
fn content_header(f: &mut Frame, app: &mut App, inner: Rect, count: usize) -> u16 {
    let nav = Rect::new(inner.x + 1, inner.y, 3, 1);
    text(f, nav, " ‹ ", TEXT);
    hit(app, nav, Hit::Back);
    let nav = Rect::new(inner.x + 5, inner.y, 3, 1);
    text(f, nav, " › ", TEXT);
    hit(app, nav, Hit::Forward);
    let artist_page = matches!(app.page.route, Route::Artist(_));
    text(
        f,
        Rect::new(inner.x + 10, inner.y, inner.width.saturating_sub(11), 1),
        format!(
            "{}  /  {count}",
            content_label(&app.page.route).to_uppercase()
        ),
        MUTED,
    );
    f.render_widget(
        Paragraph::new(app.page.title.clone()).style(bold(GREEN)),
        Rect::new(inner.x + 1, inner.y + 2, inner.width.saturating_sub(2), 1),
    );
    let description_h = if artist_page {
        let width = usize::from(inner.width.saturating_sub(2).max(1));
        let lines: usize = app
            .page
            .description
            .lines()
            .map(|line| {
                unicode_width::UnicodeWidthStr::width(line)
                    .max(1)
                    .div_ceil(width)
            })
            .sum();
        (lines.min(u16::MAX as usize) as u16).min(inner.height.saturating_sub(10))
    } else if inner.height < 14 || app.visual.compact {
        0
    } else {
        1
    };
    f.render_widget(
        Paragraph::new(if app.page.description.is_empty() {
            match app.page.route {
                Route::Playlists => {
                    "Ваша коллекция · выберите плейлист, чтобы открыть треки".into()
                }
                Route::Playlist(_, _) => format!("{count} треков · ваша подборка"),
                Route::Liked => format!("{count} любимых треков"),
                Route::Queue => format!("{count} треков · порядок воспроизведения"),
                _ => String::new(),
            }
        } else {
            app.page.description.clone()
        })
        .style(style(MUTED))
        .wrap(Wrap { trim: true }),
        Rect::new(
            inner.x + 1,
            inner.y + 3,
            inner.width.saturating_sub(2),
            description_h.min(inner.height.saturating_sub(3)),
        ),
    );
    let mut y = inner.y + 3 + description_h + 1;
    if artist_page && inner.height >= 12 {
        let radio = Rect::new(inner.x + 1, y, 23.min(inner.width.saturating_sub(2)), 1);
        f.render_widget(
            Paragraph::new(" w  Радио исполнителя ").style(bold(BG).bg(theme_color(GREEN))),
            radio,
        );
        hit(app, radio, Hit::ArtistRadio);
        if inner.width >= 66 {
            let totals = app.page.items.iter().fold([0usize; 3], |mut totals, item| {
                match item {
                    Item::Track(_) => totals[0] += 1,
                    Item::Album(_) => totals[1] += 1,
                    Item::Artist(_) => totals[2] += 1,
                    _ => {}
                }
                totals
            });
            text(
                f,
                Rect::new(inner.x + 26, y, inner.width.saturating_sub(27), 1),
                format!(
                    "Треки: {} · Альбомы: {} · Похожие: {}",
                    totals[0], totals[1], totals[2]
                ),
                MUTED,
            );
        }
        y += 2;
    }
    y
}
fn content(f: &mut Frame, app: &mut App, r: Rect) {
    hit(app, r, Hit::Panel(Focus::Content));
    let title = if app.filter.is_empty() {
        content_label(&app.page.route).to_owned()
    } else {
        format!("Esc сброс · / {}", app.filter)
    };
    let b = block(&title, app.focus == Focus::Content);
    let inner = b.inner(r);
    f.render_widget(b, r);
    if inner.is_empty() {
        return;
    }
    let visible = app.visible();
    let count = visible.len();
    let artist_page = matches!(app.page.route, Route::Artist(_));
    let radio = app.page.route == Route::Radio;
    let short = inner.height < if radio { 9 } else { 7 };
    let mut y = if short {
        inner.y
    } else {
        content_header(f, app, inner, count)
    };
    if radio && inner.height >= 2 {
        let mut x = inner.x;
        let mut first = 0;
        let mut used = 0;
        for category in CATEGORIES.iter().take(app.category + 1) {
            used += category.width() + 3;
            while used > inner.width as usize + 1 {
                used -= CATEGORIES[first].width() + 3;
                first += 1;
            }
        }
        for (i, c) in CATEGORIES.iter().enumerate().skip(first) {
            let width = (c.chars().count() + 2) as u16;
            if x + width > inner.right() {
                break;
            }
            let rect = Rect::new(x, y, width, 1);
            f.render_widget(
                Paragraph::new(format!(" {c} ")).style(if app.category == i {
                    bold(BG).bg(theme_color(GREEN))
                } else {
                    style(MUTED)
                }),
                rect,
            );
            hit(app, rect, Hit::Category(i));
            x += width + 1;
        }
        y += if short { 1 } else { 2 };
    }
    let show_footer = inner.height >= 4;
    let bottom = inner.bottom().saturating_sub(u16::from(show_footer));
    if y >= bottom {
        return;
    }
    if app.loading {
        text(
            f,
            Rect::new(inner.x + 2, y, inner.width.saturating_sub(4), 1),
            "◌  Загружаем вашу музыку…",
            GREEN,
        );
        return;
    }
    if count == 0 {
        f.render_widget(
            Paragraph::new(if !app.filter.is_empty() {
                "Ничего не найдено\n/ — изменить фильтр"
            } else {
                match app.page.route {
                    Route::Playlists => "Пока нет плейлистов\nВаша коллекция появится здесь",
                    Route::Queue => "Очередь пуста\ne — добавить выбранный трек",
                    Route::Liked => "Пока нет любимых треков\nl — добавить трек в любимое",
                    Route::Artist(_) => "Музыка исполнителя пока недоступна\nEsc — вернуться назад",
                    Route::Radio => "Нет доступных станций\nF5 — обновить",
                    Route::Search(_) => "Ничего не найдено\n/ — изменить запрос",
                    _ => "Здесь пока тихо\n/ — найти музыку · 2 — запустить волну",
                }
            })
            .style(style(MUTED)),
            Rect::new(
                inner.x + 2,
                y,
                inner.width.saturating_sub(4),
                (inner.bottom() - y).min(3),
            ),
        );
        return;
    }
    let columns = Layout::horizontal(content_columns(&app.page.route, inner.width))
        .split(Rect::new(inner.x, 0, inner.width, 1));
    if !artist_page && y + 1 < bottom {
        draw_cells(
            f,
            y,
            &columns,
            &[
                "#".into(),
                match app.page.route {
                    Route::Playlists => "ПЛЕЙЛИСТ",
                    Route::Radio => "СТАНЦИЯ",
                    _ => "НАЗВАНИЕ",
                }
                .into(),
                match app.page.route {
                    Route::Radio => "КАТЕГОРИЯ",
                    Route::Playlists => "КОЛ-ВО ТРЕКОВ",
                    Route::Home | Route::Search(_) => "ТИП / ИСПОЛНИТЕЛЬ",
                    _ => "ИСПОЛНИТЕЛЬ",
                }
                .into(),
                if matches!(
                    app.page.route,
                    Route::Radio | Route::Playlists | Route::Album(_)
                ) {
                    ""
                } else {
                    "АЛЬБОМ"
                }
                .into(),
                if matches!(app.page.route, Route::Radio | Route::Playlists) {
                    ""
                } else {
                    "ВРЕМЯ"
                }
                .into(),
            ],
            style(MUTED),
        );
        y += 1;
    }
    let height = bottom.saturating_sub(y) as usize;
    if height == 0 {
        return;
    }
    app.page.selected = app.page.selected.min(visible.len() - 1);
    app.page.offset = app.page.offset.min(count.saturating_sub(height));
    if app.page.selected < app.page.offset {
        app.page.offset = app.page.selected;
    }
    if app.page.selected >= app.page.offset + height {
        app.page.offset = app.page.selected.saturating_sub(height.saturating_sub(1));
    }
    let sections = artist_page && height >= 2;
    if sections {
        while artist_rows(
            &app.page.items,
            &visible,
            app.page.offset,
            app.page.selected,
        ) > height
        {
            app.page.offset += 1;
        }
    }
    for (position, index) in visible
        .iter()
        .enumerate()
        .skip(app.page.offset)
        .take(height)
    {
        if y >= bottom {
            break;
        }
        let item = &app.page.items[index];
        if sections
            && (position == app.page.offset
                || artist_section(item)
                    != artist_section(&app.page.items[visible.get(position - 1).unwrap()]))
        {
            if y + 1 >= bottom {
                break;
            }
            let section = artist_section(item);
            let total = visible
                .iter()
                .filter(|&i| artist_section(&app.page.items[i]) == section)
                .count();
            let rect = Rect::new(inner.x, y, inner.width, 1);
            f.render_widget(Block::default().style(style(PANEL)), rect);
            draw_cells(
                f,
                y,
                &columns,
                &[
                    String::new(),
                    format!("{section} · {total}"),
                    String::new(),
                    if matches!(item, Item::Track(_)) {
                        "АЛЬБОМ"
                    } else if matches!(item, Item::Album(_)) {
                        "ГОД"
                    } else {
                        ""
                    }
                    .into(),
                    if matches!(item, Item::Track(_)) {
                        "ВРЕМЯ"
                    } else {
                        ""
                    }
                    .into(),
                ],
                bold(GREEN),
            );
            y += 1;
        }
        let chosen = position == app.page.selected;
        let current = if app.page.route == Route::Queue {
            app.queue.index == Some(index)
        } else {
            matches!(item,Item::Track(t)if app.queue.current().is_some_and(|c|c.same_track(t)))
        };
        let number = if current && app.audio.playing {
            if app.audio.paused {
                "Ⅱ".into()
            } else {
                "▶".into()
            }
        } else {
            format!("{}", position + 1)
        };
        let cells = match item {
            Item::Track(t) => vec![
                number,
                format!(
                    "{}{}",
                    if t.source == Mode::Yandex && app.liked.contains(&t.id) {
                        "♥ "
                    } else {
                        ""
                    },
                    t.title
                ),
                if app.mode == Mode::Mixed {
                    if t.artists.is_empty() {
                        t.source.label().into()
                    } else {
                        format!("{} · {}", t.artist(), t.source.label())
                    }
                } else {
                    t.artist()
                },
                t.album.title.clone(),
                time(t.duration()),
            ],
            Item::Playlist(p) if app.page.route == Route::Playlists => vec![
                number,
                p.title.clone(),
                p.count.to_string(),
                String::new(),
                String::new(),
            ],
            Item::Playlist(p) if app.mode == Mode::Mixed => vec![
                number,
                p.title.clone(),
                p.source.label().into(),
                String::new(),
                String::new(),
            ],
            Item::Station(s) if app.page.route == Route::Radio => vec![
                number,
                s.title.clone(),
                s.category.clone(),
                String::new(),
                String::new(),
            ],
            Item::Album(a) => vec![
                number,
                a.title.clone(),
                if artist_page {
                    String::new()
                } else {
                    "Альбом".into()
                },
                if a.year > 0 {
                    a.year.to_string()
                } else {
                    String::new()
                },
                String::new(),
            ],
            Item::Artist(a) if artist_page => vec![
                number,
                a.name.clone(),
                String::new(),
                String::new(),
                String::new(),
            ],
            Item::ArtistTracks(_) => vec![
                "›".into(),
                "Все треки".into(),
                String::new(),
                "Enter — открыть".into(),
                String::new(),
            ],
            _ => vec![
                number,
                item.title().into(),
                item.subtitle(),
                String::new(),
                String::new(),
            ],
        };
        let rect = Rect::new(inner.x, y, inner.width, 1);
        y += 1;
        let s = if chosen {
            (if app.visual.bold_selection {
                bold(TEXT)
            } else {
                style(TEXT)
            })
            .bg(theme_color(SELECTED))
        } else if current {
            style(GREEN)
        } else if matches!(item, Item::ArtistTracks(_)) {
            bold(GREEN).bg(theme_color(PANEL))
        } else {
            style(TEXT)
        };
        f.render_widget(Block::default().style(s), rect);
        draw_cells(f, rect.y, &columns, &cells, s);
        let has_yandex_metadata = matches!(item, Item::Track(track) if track.source == Mode::Yandex && !track.artists.is_empty());
        hit(app, rect, Hit::Row(position));
        if has_yandex_metadata {
            if columns[2].width > 0 {
                hit(
                    app,
                    Rect {
                        y: rect.y,
                        ..columns[2]
                    },
                    Hit::RowArtist(position),
                );
            }
            if columns[3].width > 0 {
                hit(
                    app,
                    Rect {
                        y: rect.y,
                        ..columns[3]
                    },
                    Hit::RowAlbum(position),
                );
            }
        }
    }
    if !show_footer {
        return;
    }
    let actions = match &app.page.items[visible.get(app.page.selected).unwrap()] {
        Item::Track(_) if app.page.route == Route::Queue => {
            "/ Фильтр · Enter Слушать · Del Убрать · J/K Порядок"
        }
        Item::Track(_) if matches!(app.page.route, Route::MixedPlaylist(_)) => {
            "Enter Слушать · Ctrl+L Добавить ссылку · Del Убрать"
        }
        Item::Track(_) => "Enter Слушать · a Артист · e В очередь",
        Item::Station(_) if app.page.route == Route::Radio => {
            "/ Фильтр · Enter Слушать · [ ] Категории"
        }
        Item::Station(_) => "Enter Слушать свою волну",
        Item::Playlist(_) | Item::MixedPlaylist { .. } => "Enter Открыть плейлист · Esc Назад",
        Item::Album(_) => "Enter Открыть альбом · Esc Назад",
        Item::Artist(_) => "Enter Открыть артиста · Esc Назад",
        Item::ArtistTracks(_) => "Enter Открыть все треки артиста",
    };
    let footer = format!(
        " {} / {}   {actions}{}",
        app.page.selected + 1,
        visible.len(),
        if artist_page { " · w Радио" } else { "" }
    );
    text(f, Rect::new(inner.x, bottom, inner.width, 1), footer, MUTED);
}
fn content_label(route: &Route) -> &'static str {
    match route {
        Route::Home => "Главная",
        Route::Radio => "Моя волна",
        Route::Liked => "Любимые треки",
        Route::Playlists => "Плейлисты",
        Route::Search(_) => "Результаты поиска",
        Route::Artist(_) => "Исполнитель",
        Route::ArtistTracks(_) => "Все треки артиста",
        Route::Album(_) => "Альбом",
        Route::Playlist(_, _) | Route::SpotifyPlaylist(_) => "Плейлист",
        Route::MixedLibrary => "Смешанные плейлисты",
        Route::MixedPlaylist(_) => "Смешанный плейлист",
        Route::Queue => "Очередь",
    }
}

// Keep the same cell indices so track artist/album mouse targets stay aligned.
fn content_columns(route: &Route, width: u16) -> Vec<Constraint> {
    match route {
        Route::Playlists | Route::MixedLibrary | Route::Radio => vec![
            Constraint::Length(4),
            Constraint::Min(8),
            Constraint::Length(if width >= 48 { 18 } else { 13 }),
            Constraint::Length(0),
            Constraint::Length(0),
        ],
        Route::Artist(_) | Route::ArtistTracks(_) if width >= 48 => vec![
            Constraint::Length(4),
            Constraint::Min(18),
            Constraint::Length(0),
            Constraint::Percentage(30),
            Constraint::Length(6),
        ],
        Route::Album(_) if width >= 48 => vec![
            Constraint::Length(4),
            Constraint::Min(18),
            Constraint::Percentage(30),
            Constraint::Length(0),
            Constraint::Length(6),
        ],
        _ => track_columns(width),
    }
}
fn artist_section(item: &Item) -> &'static str {
    match item {
        Item::Track(_) => "Популярные треки",
        Item::Album(_) => "Альбомы",
        Item::Artist(_) => "Похожие исполнители",
        Item::ArtistTracks(_) => "Дискография",
        _ => "Другое",
    }
}

// Include section headings when keeping the selected item inside the viewport.
fn artist_rows(items: &[Item], visible: &VisibleItems, start: usize, end: usize) -> usize {
    (start..=end)
        .map(|i| {
            1 + usize::from(
                i == start
                    || artist_section(&items[visible.get(i).unwrap()])
                        != artist_section(&items[visible.get(i - 1).unwrap()]),
            )
        })
        .sum()
}
fn track_columns(width: u16) -> Vec<Constraint> {
    if !VISUAL.with(|v| v.get().album_column) && width >= 48 {
        return vec![
            Constraint::Length(4),
            Constraint::Percentage(56),
            Constraint::Min(10),
            Constraint::Length(0),
            Constraint::Length(6),
        ];
    }
    if width >= 76 {
        vec![
            Constraint::Length(4),
            Constraint::Percentage(32),
            Constraint::Percentage(24),
            Constraint::Min(12),
            Constraint::Length(6),
        ]
    } else if width >= 48 {
        vec![
            Constraint::Length(3),
            Constraint::Percentage(46),
            Constraint::Min(10),
            Constraint::Length(0),
            Constraint::Length(6),
        ]
    } else {
        vec![
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(0),
            Constraint::Length(0),
            Constraint::Length(5),
        ]
    }
}
fn draw_cells(f: &mut Frame, y: u16, columns: &[Rect], cells: &[String], s: Style) {
    for (column, cell) in columns.iter().zip(cells) {
        f.render_widget(
            Paragraph::new(
                cell.chars()
                    .filter(|c| !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}'))
                    .collect::<String>(),
            )
            .style(s),
            Rect { y, ..*column },
        );
    }
}
fn right(f: &mut Frame, app: &mut App, r: Rect) {
    let b = block("Далее в очереди", app.focus == Focus::Queue);
    hit(app, r, Hit::Panel(Focus::Queue));
    let inner = b.inner(r);
    f.render_widget(b, r);
    if inner.height == 0 {
        return;
    }
    let height = inner.height.saturating_sub(2).max(1) as usize;
    app.queue_offset = app
        .queue_offset
        .min(app.queue.tracks.len().saturating_sub(height));
    if app.queue_selected < app.queue_offset {
        app.queue_offset = app.queue_selected;
    }
    if app.queue_selected >= app.queue_offset + height {
        app.queue_offset = app.queue_selected.saturating_sub(height.saturating_sub(1));
    }
    for (row, (i, t)) in app
        .queue
        .tracks
        .iter()
        .enumerate()
        .skip(app.queue_offset)
        .take(height)
        .enumerate()
    {
        let current = app.queue.index == Some(i);
        let rect = Rect::new(inner.x, inner.y + row as u16, inner.width, 1);
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::raw(format!(" {} ", if current { "▶" } else { "·" })),
                like_indicator(app, t, true),
                Span::raw(format!(" {}", t.title)),
            ]))
            .style(if i == app.queue_selected && app.focus == Focus::Queue {
                bold(TEXT).bg(theme_color(SELECTED))
            } else {
                style(if current { GREEN } else { TEXT })
            }),
            rect,
        );
        app.hits.push((rect, Hit::Queue(i)));
    }
    if app.queue.tracks.is_empty() {
        text(f, line_rect(inner, 0), " e — добавить трек", MUTED);
    }
    if inner.height >= 2 {
        text(
            f,
            line_rect(inner, inner.height - 1),
            format!(" {} треков · J/K порядок", app.queue.tracks.len()),
            MUTED,
        );
    }
}
fn player(f: &mut Frame, app: &mut App, r: Rect) {
    let b = block(app.radio_name.as_deref().unwrap_or("Плеер"), false);
    let inner = b.inner(r);
    f.render_widget(b, r);
    let t = app.queue.current();
    let title = t
        .map(|t| format!("{} — {}", t.title, t.artist()))
        .unwrap_or_else(|| "Начните с любимой музыки".into());
    let status = t.map(|track| like_indicator(app, track, inner.width < 60));
    let status_width = status.as_ref().map(|s| s.width() as u16 + 1).unwrap_or(0);
    let title_row = Layout::horizontal([Constraint::Min(0), Constraint::Length(status_width)])
        .split(line_rect(inner, 0));
    text(
        f,
        title_row[0],
        format!(
            " {}{}",
            if app.resolving || app.audio.buffering() {
                "◌ "
            } else {
                ""
            },
            title
        ),
        TEXT,
    );
    if let Some(status) = status {
        f.render_widget(
            Paragraph::new(Line::from(status)).alignment(Alignment::Right),
            title_row[1],
        );
    }
    let duration = t.map(Track::duration).unwrap_or(0.0);
    let position = app.audio.position();
    let ratio = if duration > 0.0 {
        (position / duration).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let progress = Layout::horizontal([
        Constraint::Length(6),
        Constraint::Min(4),
        Constraint::Length(7),
    ])
    .split(line_rect(inner, 1));
    text(f, progress[0], format!(" {}", time(position)), MUTED);
    f.render_widget(
        Gauge::default()
            .ratio(ratio)
            .label("")
            .gauge_style(style(GREEN).bg(theme_color(BORDER)))
            .use_unicode(true),
        progress[1],
    );
    hit(app, progress[1], Hit::Seek);
    text(f, progress[2], format!(" {}", time(duration)), MUTED);
    let volume = format!(" Громкость: {:3.0}% ", app.audio.volume);
    let volume_row = line_rect(inner, 2);
    let volume_rect = Rect {
        width: volume_row.width.min(volume.chars().count() as u16),
        ..volume_row
    };
    text(f, volume_rect, volume, MUTED);
    hit(app, volume_rect, Hit::Volume);
    let lyrics_button = " Текст ";
    let lyrics_rect = Rect::new(
        volume_rect.right(),
        volume_row.y,
        lyrics_button.width() as u16,
        1,
    );
    if lyrics_rect.right() <= volume_row.right() {
        text(f, lyrics_rect, lyrics_button, GREEN);
        hit(app, lyrics_rect, Hit::Lyrics);
    }
    if let Some(format) = app.audio.stream_format() {
        let format_rect = Rect::new(
            lyrics_rect.right(),
            volume_row.y,
            format.width() as u16 + 2,
            1,
        );
        if format_rect.right() <= volume_row.right() {
            text(f, format_rect, format!(" {format} "), MUTED);
        }
    }

    let (prev, pause, play, next, repeat, shuffle) = if inner.width < 60 {
        (" |◀ ", " Ⅱ ", " ▶ ", " ▶| ", "Повт", "Сл")
    } else {
        ("  |◀  ", "  Ⅱ  ", "  ▶  ", "  ▶|  ", "Повтор", "Случайно")
    };
    let controls = [
        (prev.into(), Hit::Previous),
        (
            if app.audio.playing && !app.audio.paused {
                pause
            } else {
                play
            }
            .into(),
            Hit::Pause,
        ),
        (next.into(), Hit::Next),
        (
            format!(" {repeat}:{} ", app.queue.repeat.label()),
            Hit::Repeat,
        ),
        (
            format!(
                " {shuffle}:{} ",
                if app.queue.shuffle { "да" } else { "нет" }
            ),
            Hit::Shuffle,
        ),
        (" EQ ".into(), Hit::Equalizer),
        (
            " Очередь ".into(),
            if r.width < 110 || matches!(app.page.route, Route::Artist(_) | Route::ArtistTracks(_))
            {
                Hit::OpenQueue
            } else {
                Hit::QueueToggle
            },
        ),
        (" ? ".into(), Hit::Help),
    ];
    let mut x = inner.x;
    for (label, h) in controls {
        let width = label.width() as u16;
        if x + width > inner.right() {
            break;
        }
        let rect = Rect::new(x, inner.y + 3, width, 1);
        f.render_widget(
            Paragraph::new(label).style(if matches!(h, Hit::Pause) {
                bold(GREEN)
            } else {
                style(MUTED)
            }),
            rect,
        );
        hit(app, rect, h);
        x += width;
    }
}
fn modal(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width.saturating_sub(4));
    let h = height.min(area.height.saturating_sub(2));
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}
fn help(f: &mut Frame, app: &mut App, area: Rect) {
    let r = modal(area, 80, 32);
    f.render_widget(Clear, r);
    let frame = block("Горячие клавиши", true);
    let inner = frame.inner(r);
    f.render_widget(frame, r);
    if inner.is_empty() {
        return;
    }
    let body = Rect {
        height: inner.height.saturating_sub(1),
        ..inner
    };
    let lines = if inner.width < 68 {
        vec![
            Line::from("↑/↓ выбор · Enter открыть или играть"),
            Line::from("Tab / Shift+Tab · сменить панель"),
            Line::from("/ поиск или фильтр · Пробел пауза"),
            Line::from("n / p трек · ←/→ ±5 с · + / - громкость"),
            Line::from("F4 сервисы · F2 настройки и аккаунты"),
            Line::from("1–6 разделы · Esc назад"),
            Line::from("e в очередь · Del убрать из очереди"),
            Line::from("F3 эквалайзер · F6 текст"),
            Line::from("q выход из плеера вне справки"),
            Line::from("a / A исполнитель / альбом"),
            Line::from("Alt+← / Alt+→ назад / вперёд"),
            Line::from("Ctrl+F общий поиск · F5 обновить"),
            Line::from("m сохранить в смешанный плейлист"),
            Line::from("l избранное · y ссылка · x стоп"),
            Line::from("o / щ открыть трек в браузере"),
            Line::from("J / K переместить в очереди"),
            Line::from("r / s повтор / случайный порядок"),
            Line::from("Q панель очереди или весь список"),
            Line::from("/ фильтр радио и очереди · Esc сброс"),
            Line::from("[ / ] категория радио · w радио артиста"),
            Line::from("Shift+F6 текст выбранного трека"),
        ]
    } else {
        vec![
            Line::from("1 Главная   2 Волна   3 Любимое   4 Плейлисты   5 Поиск   6 Очередь"),
            Line::from("Tab / Shift+Tab   Переключить панель"),
            Line::from("j/k или ↑/↓       Выбрать строку · PgUp/PgDn — страница"),
            Line::from("Enter             Открыть / воспроизвести · двойной клик мышью"),
            Line::from("/                 Поиск · в радио и очереди фильтр · Esc сброс"),
            Line::from("Ctrl+F            Глобальный поиск с любого экрана"),
            Line::from("a / A             Исполнитель / альбом выбранного трека"),
            Line::from("w                 Радио исполнителя"),
            Line::from("Alt+← / Alt+→      Назад / вперёд · Esc — назад"),
            Line::from("Пробел            Пауза / продолжить"),
            Line::from("x                 Остановить, отменить загрузку потока и радио"),
            Line::from("n / p             Следующий / предыдущий трек"),
            Line::from("← / →             Перемотать на 5 секунд · клик по шкале — перейти"),
            Line::from("+ / -             Громкость 0–200% · колесо над процентами"),
            Line::from("l                 Добавить / удалить из любимого"),
            Line::from("e                 Добавить в очередь"),
            Line::from("y / н             Скопировать ссылку на выбранный трек"),
            Line::from("o / щ             Открыть трек на сайте сервиса"),
            Line::from("Delete / J / K    Удалить / переместить в очереди"),
            Line::from("r / s / Q         Повтор / случайный порядок / очередь"),
            Line::from("[ / ] (х / ъ)     Категория радио"),
            Line::from("F3                Эквалайзер: 31 полоса и пресеты"),
            Line::from("F4 / m            Режимы / сохранить трек в смешанном плейлисте"),
            Line::from("F5                Обновить страницу"),
            Line::from("F6 / Shift+F6     Текст текущего / выбранного трека"),
            Line::from("F2                Настройки и менеджер аккаунтов"),
            Line::from("q                 Выйти из плеера (вне справки)"),
        ]
    };
    app.help_page_size = body.height;
    let max_offset = (lines.len() as u16).saturating_sub(body.height);
    app.help_offset = app.help_offset.min(max_offset);
    f.render_widget(
        Paragraph::new(lines)
            .scroll((app.help_offset, 0))
            .style(style(TEXT)),
        body,
    );
    let footer = if max_offset > 0 {
        "↑↓ PgUp/PgDn листать · Esc / F1 — закрыть"
    } else {
        "Esc / F1 — закрыть"
    };
    text(f, line_rect(inner, inner.height - 1), footer, MUTED);
}
fn input_modal(f: &mut Frame, app: &App, area: Rect, query: &str) {
    let r = modal(area, 76, 7);
    f.render_widget(Clear, r);
    let (title, prompt, action) = app.input_prompt();
    let b = block(title, true);
    let inner = b.inner(r);
    f.render_widget(b, r);
    text(f, line_rect(inner, 0), format!(" {prompt}"), MUTED);
    let cursor = app.input_cursor.min(query.len());
    let cursor = if query.is_char_boundary(cursor) {
        cursor
    } else {
        query.len()
    };
    let column = unicode_width::UnicodeWidthStr::width(&query[..cursor]) + 3;
    let scroll = column
        .saturating_sub(inner.width.saturating_sub(2) as usize)
        .min(u16::MAX as usize) as u16;
    f.render_widget(
        Paragraph::new(format!(" › {}▏{}", &query[..cursor], &query[cursor..]))
            .scroll((0, scroll))
            .style(bold(TEXT)),
        line_rect(inner, 2),
    );
    text(
        f,
        line_rect(inner, 4),
        if inner.width >= 50 {
            format!(" Enter — {action} · Esc отмена · Ctrl+U очистить")
        } else {
            format!("Enter — {action} · Esc отмена")
        },
        MUTED,
    );
}
pub fn snapshot(app: &mut App, path: &Path) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.loading && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
        app.pump();
    }
    let backend = TestBackend::new(132, 38);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|f| draw(f, app))?;
    let buf = terminal.backend().buffer();
    let mut result = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            result.push_str(buf[(x, y)].symbol());
        }
        result.push('\n');
    }
    std::fs::write(path, result)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn content_layout_matches_page_and_keeps_track_links_aligned() {
        let backend = crate::api::Backend::new(None, true).unwrap();
        let mut app = fixture();
        for route in [
            Route::Home,
            Route::Radio,
            Route::Playlists,
            Route::Liked,
            Route::Search("Aster".into()),
            Route::Artist("aster-city".into()),
            Route::ArtistTracks("aster-city".into()),
            Route::Album("neon".into()),
            Route::Playlist("demo".into(), "1".into()),
            Route::Queue,
        ] {
            // The demo album ID is taken from the fixture's track data.
            let route = if matches!(route, Route::Album(_)) {
                Route::Album(app.queue.current().unwrap().album.id.clone())
            } else {
                route
            };
            app.page = backend.page(route.clone()).unwrap();
            if route == Route::Queue {
                app.page.items = app.queue.tracks.iter().cloned().map(Item::Track).collect();
            }
            app.loading = false;
            for (width, height) in [(132, 38), (80, 24), (48, 14), (30, 10)] {
                app.hits.clear();
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal.draw(|f| content(f, &mut app, f.area())).unwrap();
                let buffer = terminal.backend().buffer();
                let rendered: String = (0..height)
                    .map(|y| {
                        let mut row: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
                        row.push('\n');
                        row
                    })
                    .collect();
                if matches!(route, Route::Playlists | Route::Radio) {
                    for label in ["АЛЬБОМ", "ВРЕМЯ", "ИСПОЛНИТЕЛЬ", "→"] {
                        assert!(!rendered.contains(label), "{route:?} at {width}: {label}");
                    }
                    assert!(rendered.contains(if route == Route::Playlists {
                        "КОЛ-ВО ТРЕКОВ"
                    } else {
                        "КАТЕГОРИЯ"
                    }));
                    assert!(
                        !app.hits
                            .iter()
                            .any(|(_, hit)| matches!(hit, Hit::RowArtist(_) | Hit::RowAlbum(_)))
                    );
                }
                for (rect, hit) in &app.hits {
                    if matches!(hit, Hit::RowArtist(_) | Hit::RowAlbum(_)) {
                        assert!(rect.width > 0);
                        assert!(rect.right() <= width && rect.bottom() <= height);
                        if matches!(route, Route::Artist(_)) && width >= 48 {
                            assert!(!matches!(hit, Hit::RowArtist(_)));
                        }
                        if matches!(route, Route::Album(_)) {
                            assert!(!matches!(hit, Hit::RowAlbum(_)));
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn update_dialog_renders_and_blocks_background_mouse_targets() {
        let mut app = fixture();
        app.update_available = Some(
            serde_json::from_str(
                r#"{"tag_name":"v9.0.0","draft":false,"prerelease":false,"assets":[]}"#,
            )
            .unwrap(),
        );
        for (width, height) in [(80, 24), (132, 38)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|f| draw(f, &mut app)).unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|c| c.symbol())
                .collect();
            assert!(text.contains("v9.0.0"));
            assert!(text.contains("[ Позже ]"));
            assert!(app.hits.is_empty());
        }
    }
    fn fixture() -> App {
        let mut app = App::new(None, true, true).unwrap();
        app.page = crate::api::Backend::new(None, true)
            .unwrap()
            .page(Route::Home)
            .unwrap();
        let track = app
            .page
            .items
            .iter()
            .find_map(|item| {
                if let Item::Track(t) = item {
                    Some(t.clone())
                } else {
                    None
                }
            })
            .unwrap();
        app.queue.tracks = vec![Track {
            cover: "https://example.invalid/cover".into(),
            ..track
        }];
        app.queue.index = Some(0);
        app.show_cover = true;
        app.show_queue = true;
        app.loading = false;
        app
    }
    #[test]
    fn cover_stays_visible_with_popups_and_settings_capture_mouse_targets() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut app = fixture();
        app.mode = Mode::Yandex;
        app.visual.sidebar_width = 2;
        app.covers.seed(
            "https://example.invalid/cover",
            image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
                240,
                240,
                image::Rgb([220, 60, 90]),
            )),
        );
        app.covers.test_sixel();
        app.covers.update(Some("https://example.invalid/cover"));
        let mut terminal = Terminal::new(TestBackend::new(110, 38)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            app.covers.update(Some("https://example.invalid/cover"));
            terminal.draw(|f| draw(f, &mut app)).unwrap();
            if terminal
                .backend()
                .buffer()
                .content
                .iter()
                .any(|cell| cell.symbol().contains('\u{1b}'))
            {
                break;
            }
            assert!(Instant::now() < deadline, "Native cover encoding timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
        for (route, title, prompt, enter_hint) in [
            (
                Route::Home,
                "Поиск по Яндекс Музыке",
                "Название трека, имя исполнителя или альбом",
                "Enter — найти",
            ),
            (
                Route::Radio,
                "Фильтр станций",
                "Название станции",
                "Enter — применить",
            ),
        ] {
            app.page.route = route;
            app.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
            let frame = terminal.draw(|f| draw(f, &mut app)).unwrap();
            assert!(
                frame
                    .buffer
                    .content
                    .iter()
                    .any(|cell| cell.symbol().contains('\u{1b}')),
                "Cover missing with {title} open"
            );
            let screen: String = frame
                .buffer
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            for label in [title, prompt, enter_hint] {
                assert!(screen.contains(label), "Missing label: {label}");
            }
            app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        }
        for (key, title) in [
            (KeyCode::F(1), "Горячие клавиши"),
            (KeyCode::F(2), "Настройки"),
            (KeyCode::F(3), "Эквалайзер"),
            (KeyCode::F(4), "Режимы"),
        ] {
            app.key(KeyEvent::new(key, KeyModifiers::NONE));
            let frame = terminal.draw(|f| draw(f, &mut app)).unwrap();
            assert!(
                frame
                    .buffer
                    .content
                    .iter()
                    .any(|cell| cell.symbol().contains('\u{1b}')),
                "Cover missing with {title} open"
            );
            let screen: String = frame
                .buffer
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(screen.contains(title), "Missing popup: {title}");
            app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        }
        app.show_cover = false;
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert!(
            !terminal
                .backend()
                .buffer()
                .content
                .iter()
                .any(|cell| cell.symbol().contains('\u{1b}') || cell.symbol() == "▀")
        );
        app.settings_open = true;
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert_eq!(app.hits.len(), crate::app::SETTINGS_COUNT);
        assert!(
            app.hits
                .iter()
                .all(|(_, hit)| matches!(hit, Hit::Setting(_)))
        );
    }
    #[test]
    fn themes_and_effects_render_on_compact_and_large_screens() {
        let mut app = fixture();
        for theme in [
            crate::config::Theme::Mint,
            crate::config::Theme::Ocean,
            crate::config::Theme::Violet,
            crate::config::Theme::Amber,
        ] {
            app.theme = theme;
            for (width, height) in [(48, 14), (80, 24), (110, 24), (132, 38)] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                for settings_open in [false, true] {
                    app.settings_open = settings_open;
                    app.lightning = true;
                    terminal.draw(|f| draw(f, &mut app)).unwrap();
                    assert!(
                        app.hits
                            .iter()
                            .all(|(r, _)| r.right() <= width && r.bottom() <= height)
                    );
                }
            }
        }
    }
    #[test]
    fn advanced_layouts_and_scrolled_settings_stay_inside_screen() {
        let mut app = fixture();
        for border in 0..4 {
            app.visual = crate::config::Visual {
                border,
                accent: border + 1,
                compact: true,
                album_column: false,
                footer: false,
                high_contrast: true,
                bold_selection: false,
                sidebar_width: 2,
                cover_size: 2,
                speed: 2,
            };
            for (width, height) in [(48, 14), (110, 24), (132, 38)] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                app.settings_open = false;
                app.lightning = true;
                terminal.draw(|f| draw(f, &mut app)).unwrap();
                assert!(
                    app.hits
                        .iter()
                        .all(|(r, _)| r.right() <= width && r.bottom() <= height)
                );
                app.settings_open = true;
                app.settings_selected = crate::app::SETTINGS_COUNT - 1;
                terminal.draw(|f| draw(f, &mut app)).unwrap();
                assert!(app.hits.iter().any(|(_, h)| matches!(h, Hit::Setting(14))));
                assert!(
                    app.hits
                        .iter()
                        .all(|(r, _)| r.right() <= width && r.bottom() <= height)
                );
            }
        }
    }
    #[test]
    fn short_windows_keep_selected_rows_and_category_visible() {
        let mut app = fixture();
        let backend = crate::api::Backend::new(None, true).unwrap();
        app.visual.footer = true;
        app.nav = 5;
        for route in [Route::Home, Route::Radio] {
            app.page = backend.page(route.clone()).unwrap();
            app.category = if route == Route::Radio { 2 } else { 0 };
            app.page.selected = app.visible().len() - 1;
            for lightning in [false, true] {
                app.lightning = lightning;
                for (width, height) in (14..=24).map(|height| (48, height)).chain([(110, 14)]) {
                    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
                    term.draw(|f| draw(f, &mut app)).unwrap();
                    let visible = |hit: Hit| {
                        app.hits
                            .iter()
                            .any(|(rect, target)| *target == hit && rect.bottom() <= height - 7)
                    };
                    assert!(
                        visible(Hit::Row(app.page.selected)),
                        "{route:?} {width}x{height}"
                    );
                    assert!(visible(Hit::Nav(5)));
                    if route == Route::Radio {
                        assert!(visible(Hit::Category(2)));
                    }
                    if app.queue_visible {
                        assert!(visible(Hit::Queue(0)));
                    }
                }
            }
        }
    }

    #[test]
    fn viewport_paging_uses_the_rendered_rows_of_the_focused_panel() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut app = fixture();
        app.queue.tracks = vec![app.queue.tracks[0].clone(); 80];
        app.open_nav(5);
        app.nav = 0;
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        for (width, height) in [(48, 14), (80, 24), (132, 38)] {
            let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
            for focus in [Focus::Content, Focus::Nav, Focus::Queue] {
                if focus == Focus::Queue && width < 110 {
                    continue;
                }
                app.focus = focus;
                app.key(key(KeyCode::Home));
                term.draw(|f| draw(f, &mut app)).unwrap();
                let rows = app
                    .hits
                    .iter()
                    .filter(|(_, h)| {
                        matches!(
                            (focus, h),
                            (Focus::Content, Hit::Row(_))
                                | (Focus::Nav, Hit::Nav(_))
                                | (Focus::Queue, Hit::Queue(_))
                        )
                    })
                    .count();
                assert!(rows > 0);
                app.key(key(KeyCode::PageDown));
                term.draw(|f| draw(f, &mut app)).unwrap();
                match focus {
                    Focus::Content => {
                        assert_eq!((app.page.selected, app.page.offset), (rows, rows))
                    }
                    Focus::Queue => {
                        assert_eq!((app.queue_selected, app.queue_offset), (rows, rows))
                    }
                    Focus::Nav => assert_eq!(app.nav, rows.min(5)),
                }
                app.key(key(KeyCode::PageUp));
                assert_eq!((app.page.selected, app.queue_selected, app.nav), (0, 0, 0));
            }
        }
    }

    #[test]
    fn viewport_queue_shortcut_opens_the_page_only_without_sidebar_space() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut app = fixture();
        let queue = KeyEvent::new(KeyCode::Char('Й'), KeyModifiers::SHIFT);
        for width in [48, 61, 80, 109, 110, 132] {
            let mut term = Terminal::new(TestBackend::new(width, 14)).unwrap();
            app.page.route = Route::Home;
            app.show_queue = true;
            let controls = [
                Hit::Previous,
                Hit::Pause,
                Hit::Next,
                Hit::Repeat,
                Hit::Shuffle,
                Hit::Equalizer,
                if width < 110 {
                    Hit::OpenQueue
                } else {
                    Hit::QueueToggle
                },
                Hit::Help,
            ];
            term.draw(|f| draw(f, &mut app)).unwrap();
            for action in controls {
                assert!(
                    app.hits.iter().any(|(_, h)| *h == action),
                    "{width}: {action:?}"
                );
            }
            app.key(queue);
            if width < 110 {
                assert_eq!(app.page.route, Route::Queue);
                assert!(app.show_queue);
                app.key(queue);
                app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                assert_eq!(app.page.route, Route::Home);
            } else {
                assert_eq!(app.page.route, Route::Home);
                assert!(!app.show_queue);
                term.draw(|f| draw(f, &mut app)).unwrap();
                app.key(queue);
                assert!(app.show_queue);
            }
        }
    }

    #[test]
    fn viewport_scroll_between_clicks_does_not_play_a_different_row() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut app = fixture();
        app.queue.tracks = vec![app.queue.tracks[0].clone(); 12];
        app.open_nav(5);
        let mut term = Terminal::new(TestBackend::new(48, 14)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let row = app.hits.iter().find(|(_, h)| *h == Hit::Row(0)).unwrap().0;
        let mouse = |kind| MouseEvent {
            kind,
            column: row.x,
            row: row.y,
            modifiers: KeyModifiers::NONE,
        };
        let click = mouse(MouseEventKind::Down(MouseButton::Left));
        app.mouse(click);
        app.mouse(mouse(MouseEventKind::ScrollDown));
        term.draw(|f| draw(f, &mut app)).unwrap();
        app.mouse(click);
        assert!(app.page.selected > 0);
        assert_eq!(app.queue.index, Some(0));
        app.mouse(click);
        assert_eq!(app.queue.index, Some(app.page.selected));
    }

    #[test]
    fn narrow_player_opens_queue_and_marks_only_the_playing_copy() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut app = fixture();
        app.queue.tracks.push(app.queue.tracks[0].clone());
        app.queue.index = Some(1);
        app.audio.playing = true;
        app.audio.paused = false;
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let button = app
            .hits
            .iter()
            .find(|(_, hit)| *hit == Hit::OpenQueue)
            .unwrap()
            .0;
        let mouse = |kind| MouseEvent {
            kind,
            column: button.x,
            row: button.y,
            modifiers: KeyModifiers::NONE,
        };
        app.mouse(mouse(MouseEventKind::ScrollDown));
        assert_eq!(app.page.selected, 0);
        app.mouse(mouse(MouseEventKind::Down(MouseButton::Left)));
        assert_eq!(app.page.route, Route::Queue);
        assert!(app.show_queue);
        let frame = term.draw(|f| draw(f, &mut app)).unwrap();
        for i in 0..2 {
            let rect = app
                .hits
                .iter()
                .find(|(_, hit)| *hit == Hit::Row(i))
                .unwrap()
                .0;
            let playing = (rect.x..rect.right()).any(|x| frame.buffer[(x, rect.y)].symbol() == "▶");
            assert_eq!(playing, i == 1);
        }
    }

    #[test]
    fn compact_help_scrolls_without_moving_the_list() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
        let mut app = fixture();
        let mut term = Terminal::new(TestBackend::new(48, 14)).unwrap();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        app.key(key(KeyCode::F(1)));
        term.draw(|f| draw(f, &mut app)).unwrap();
        app.key(key(KeyCode::PageDown));
        assert_eq!(app.help_offset, app.help_page_size);
        app.key(key(KeyCode::End));
        let frame = term.draw(|f| draw(f, &mut app)).unwrap();
        let screen: String = frame
            .buffer
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("Shift+F6 текст выбранного трека"));
        let end = app.help_offset;
        app.mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 20,
            row: 6,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.help_offset, end - 3);
        app.key(key(KeyCode::Esc));
        assert_eq!(app.help_offset, 0);
        assert_eq!(app.page.selected, 0);
    }

    #[test]
    fn help_and_focus_shortcuts_fit_minimum_screen() {
        let mut app = fixture();
        app.focus = Focus::Content;
        app.status.clear();
        app.visual.footer = true;
        let mut term = Terminal::new(TestBackend::new(48, 14)).unwrap();
        let rendered = |buf: &ratatui::buffer::Buffer| {
            buf.content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        let frame = term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(rendered(frame.buffer).contains("Список · Tab панель · F1 помощь"));
        app.help = true;
        let frame = term.draw(|f| draw(f, &mut app)).unwrap();
        let small = rendered(frame.buffer);
        for label in [
            "Горячие клавиши",
            "F2 настройки и аккаунты",
            "Esc / F1 — закрыть",
        ] {
            assert!(small.contains(label), "missing compact help: {label}");
        }
        let mut big = Terminal::new(TestBackend::new(132, 38)).unwrap();
        app.show_cover = false;
        let frame = big.draw(|f| draw(f, &mut app)).unwrap();
        let full = rendered(frame.buffer);
        for label in ["PgUp/PgDn", "менеджер аккаунтов", "Esc / F1 — закрыть"]
        {
            assert!(full.contains(label), "missing full help: {label}");
        }
    }

    #[test]
    fn link_only_menu_does_not_advertise_profile_deletion() {
        let mut app = fixture();
        app.dialog = Some(Dialog::Accounts {
            source: Some(Mode::SoundCloud),
            choice: 0,
        });
        app.status.clear();
        let mut term = Terminal::new(TestBackend::new(48, 14)).unwrap();
        let frame = term.draw(|f| draw(f, &mut app)).unwrap();
        let rendered: String = frame
            .buffer
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(rendered.contains("Открыть SoundCloud в браузере"));
        assert!(rendered.contains("Только ссылки"));
        assert!(rendered.contains("Esc назад"));
        assert!(!rendered.contains("Del удалить"));
        assert!(
            app.hits
                .iter()
                .all(|(_, hit)| matches!(hit, Hit::DialogChoice(_)))
        );
    }

    #[test]
    fn account_login_replaces_settings_until_dismissed() {
        let mut app = fixture();
        app.settings_open = true;
        app.dialog = Some(Dialog::AccountLogin(Mode::Spotify));
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("Вход · Spotify"));
        assert!(!screen.contains("Настройки"));
        assert!(app.hits.is_empty());

        app.dialog = None;
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert!(
            app.hits
                .iter()
                .any(|(_, hit)| matches!(hit, Hit::Setting(_)))
        );
    }

    #[test]
    fn settings_columns_keep_action_labels_and_hit_targets_visible() {
        let mut app = fixture();
        app.settings_open = true;
        for width in [48, 80, 132] {
            let mut terminal = Terminal::new(TestBackend::new(width, 26)).unwrap();
            terminal.draw(|f| draw(f, &mut app)).unwrap();
            let buffer = terminal.backend().buffer();
            let rect = |index| {
                app.hits
                    .iter()
                    .find_map(|&(rect, ref hit)| match hit {
                        Hit::Setting(i) if *i == index => Some(rect),
                        _ => None,
                    })
                    .unwrap()
            };
            let row = |index| {
                let r = rect(index);
                (r.x..r.right())
                    .map(|x| buffer[(x, r.y)].symbol())
                    .collect::<String>()
            };
            assert_eq!(app.hits.len(), SETTINGS_COUNT);
            if width >= 80 {
                assert_eq!(rect(0).y, rect(9).y);
                assert!(rect(0).right() < rect(9).x);
            } else {
                assert_eq!(rect(0).x, rect(9).x);
                assert!(rect(0).y < rect(9).y);
            }
            assert!(row(2).contains("‹ Скруглённая ›"));
            for (index, action) in [(14, "Открыть · F3"), (16, "Открыть")] {
                let line = row(index);
                assert!(line.trim_end().ends_with(action));
                assert!(!line.contains(['‹', '›']));
            }
        }
    }
    #[test]
    fn equalizer_scrolls_to_all_bands_and_captures_mouse_targets() {
        let mut app = fixture();
        app.equalizer_open = true;
        for (width, height) in [(20, 8), (48, 14), (80, 24), (132, 45)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            for index in 0..crate::equalizer::ROWS {
                app.equalizer_selected = index;
                terminal
                    .draw(|f| {
                        if width < 48 || height < 14 {
                            equalizer(f, &mut app, f.area());
                        } else {
                            draw(f, &mut app);
                        }
                    })
                    .unwrap();
                assert!(
                    app.hits
                        .iter()
                        .any(|(_, h)| matches!(h, Hit::EqSetting(i) if *i == index))
                );
                assert!(app.hits.iter().all(|(r, h)| matches!(h, Hit::EqSetting(_))
                    && r.right() <= width
                    && r.bottom() <= height));
            }
        }
    }
    #[test]
    fn lightning_preserves_panel_content_and_stays_in_gutter() {
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
        let rect = Rect::new(3, 2, 30, 8);
        terminal
            .draw(|f| {
                f.render_widget(
                    Paragraph::new("Заголовок трека").block(block("Обзор", true)),
                    lightning_inner(rect),
                );
            })
            .unwrap();
        let original = terminal.backend().buffer().clone();
        let mut frames = std::collections::HashSet::new();
        for tick in 0..60 {
            terminal
                .draw(|f| {
                    f.render_widget(
                        Paragraph::new("Заголовок трека").block(block("Обзор", true)),
                        lightning_inner(rect),
                    );
                    lightning(f, rect, tick);
                })
                .unwrap();
            let pixels: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|c| c.symbol())
                .collect();
            assert!(
                pixels
                    .chars()
                    .any(|c| ('\u{2801}'..='\u{28ff}').contains(&c))
            );
            frames.insert(pixels);
            for y in 0..12 {
                for x in 0..40 {
                    let pos = (x, y).into();
                    if !rect.contains(pos) || lightning_inner(rect).contains(pos) {
                        assert_eq!(terminal.backend().buffer()[(x, y)], original[(x, y)]);
                    }
                }
            }
        }
        assert!(frames.len() > 20, "Contour must animate");
    }
    // Decode the actual bytes sent by Crossterm, using a terminal whose
    // Unicode 16 width for U+2637 differs from unicode-width 0.2.0 (15.1).
    // TestBackend alone cannot detect this: it never interprets terminal output.
    fn unicode16_terminal_row(buffer: &ratatui::buffer::Buffer) -> Vec<char> {
        use ratatui::backend::{Backend, CrosstermBackend};
        use unicode_width::UnicodeWidthChar;
        let previous = ratatui::buffer::Buffer::empty(buffer.area);
        let mut bytes = Vec::new();
        CrosstermBackend::new(&mut bytes)
            .draw(previous.diff(buffer).into_iter())
            .unwrap();
        let output = String::from_utf8(bytes).unwrap();
        let mut chars = output.chars();
        let mut x = 0;
        let mut row = vec![' '; buffer.area.width as usize];
        while let Some(c) = chars.next() {
            if c == '\u{1b}' {
                assert_eq!(chars.next(), Some('['));
                let mut params = String::new();
                for code in chars.by_ref() {
                    if code.is_ascii_alphabetic() {
                        match code {
                            'H' => {
                                x = params.split(';').nth(1).unwrap().parse::<usize>().unwrap() - 1
                            }
                            'm' => (),
                            _ => panic!("Unexpected terminal command: {code}"),
                        }
                        break;
                    }
                    params.push(code);
                }
            } else {
                if x < row.len() {
                    row[x] = c;
                }
                x += if c == '\u{2637}' {
                    2
                } else {
                    c.width().unwrap_or(0)
                };
            }
        }
        row
    }
    #[test]
    fn queue_navigation_does_not_shift_neighboring_panels_on_unicode16_terminals() {
        let mut app = fixture();
        app.lightning = false;
        app.show_cover = false;
        let mut terminal = Terminal::new(TestBackend::new(132, 38)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let rect = app
            .hits
            .iter()
            .find_map(|(r, hit)| matches!(hit, Hit::Nav(5)).then_some(*r))
            .unwrap();
        let mut row = ratatui::buffer::Buffer::empty(Rect::new(0, 0, 132, 1));
        for x in 0..132 {
            row[(x, 0)] = terminal.backend().buffer()[(x, rect.y)].clone();
        }
        let expected: Vec<char> = row
            .content
            .iter()
            .map(|c| c.symbol().chars().next().unwrap())
            .collect();
        assert_eq!(unicode16_terminal_row(&row), expected);

        // Reproduce the reported one-column shift with the original queue icon.
        let icon_x = (rect.x..rect.right())
            .find(|&x| row[(x, 0)].symbol() == "#")
            .unwrap();
        row[(icon_x, 0)].set_symbol("\u{2637}");
        assert_eq!(unicode_width::UnicodeWidthStr::width("\u{2637}"), 1);
        let broken = unicode16_terminal_row(&row);
        let border_x = rect.right() as usize;
        assert_ne!(broken[border_x], expected[border_x]);
        assert_eq!(broken[border_x + 1], expected[border_x]);
    }
    #[test]
    fn like_status_is_visible_in_cover_queue_and_player() {
        let mut app = fixture();
        let id = app.queue.current().unwrap().id.clone();
        assert_eq!(app.like_status(&id), None);
        assert_eq!(
            like_indicator(&app, app.queue.current().unwrap(), true).content,
            "…"
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while app.like_status(&id).is_none() {
            app.pump();
            assert!(Instant::now() < deadline, "Likes did not load");
            std::thread::sleep(Duration::from_millis(5));
        }
        for (liked, symbol, label) in [(true, "♥", "♥ В лайках"), (false, "♡", "♡ Не в лайках")]
        {
            if liked {
                app.liked.insert(id.clone());
            } else {
                app.liked.remove(&id);
            }
            for width in [30, 80] {
                let mut terminal = Terminal::new(TestBackend::new(width, 25)).unwrap();
                terminal
                    .draw(|f| {
                        cover_card(f, &mut app, Rect::new(0, 0, width, 10));
                        right(f, &mut app, Rect::new(0, 10, width, 8));
                        player(f, &mut app, Rect::new(0, 18, width, 7));
                    })
                    .unwrap();
                let buffer = terminal.backend().buffer();
                let row = |y| -> String { (0..width).map(|x| buffer[(x, y)].symbol()).collect() };
                assert!(row(7).contains(symbol), "Cover status missing");
                assert!(
                    row(11).contains(&format!("▶ {symbol}")),
                    "Queue status missing"
                );
                assert!(
                    row(19).contains(if width < 60 { symbol } else { label }),
                    "Player status missing"
                );
            }
        }
    }
    #[test]
    fn player_volume_uses_keys_and_wheel_at_minimum_terminal_width() {
        use crossterm::event::{
            KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };

        let mut app = fixture();
        app.audio.set_volume(195.0).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(48, 14)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let volume = app
            .hits
            .iter()
            .find_map(|(rect, hit)| matches!(hit, Hit::Volume).then_some(*rect))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let label: String = (volume.x..volume.right())
            .map(|x| buffer[(x, volume.y)].symbol())
            .collect();
        assert_eq!(label.trim(), "Громкость: 195%");

        let mouse = |kind| MouseEvent {
            kind,
            column: volume.right() - 1,
            row: volume.y,
            modifiers: KeyModifiers::NONE,
        };
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Drag(MouseButton::Left),
        ] {
            app.mouse(mouse(kind));
            assert_eq!(app.audio.volume, 195.0);
        }
        app.mouse(mouse(MouseEventKind::ScrollUp));
        assert_eq!(app.audio.volume, 200.0);
        app.mouse(mouse(MouseEventKind::ScrollDown));
        assert_eq!(app.audio.volume, 195.0);
        app.key(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::NONE));
        assert_eq!(app.audio.volume, 190.0);
        app.key(KeyEvent::new(KeyCode::Char('+'), KeyModifiers::NONE));
        assert_eq!(app.audio.volume, 195.0);
    }

    #[test]
    fn lyrics_button_opens_live_text_and_seeking_updates_highlight() {
        use crossterm::event::{
            KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };

        let mut app = fixture();
        app.show_cover = false;
        let current = app.queue.current().unwrap();
        app.audio
            .play_spotify(&current.id, current.duration(), false)
            .unwrap();
        app.audio.pause(true).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(48, 14)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let button = app
            .hits
            .iter()
            .find_map(|(rect, hit)| matches!(hit, Hit::Lyrics).then_some(*rect))
            .unwrap();
        app.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: button.x,
            row: button.y,
            modifiers: KeyModifiers::NONE,
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            app.pump();
            if matches!(&app.dialog, Some(Dialog::Lyrics(view)) if view.result.is_some()) {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        for (width, height) in [(48, 14), (132, 38)] {
            terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let frame = terminal.draw(|f| draw(f, &mut app)).unwrap();
            let titles: String = frame.buffer.content[..usize::from(width)]
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(titles.split_once("Караоке").unwrap().0.contains("Обложка"));
        }
        for (position, expected) in [
            (0.0, "› Пример"),
            (5.0, "› Текущая строка"),
            (0.0, "› Пример"),
        ] {
            app.audio.seek(position).unwrap();
            let frame = terminal.draw(|f| draw(f, &mut app)).unwrap();
            let screen: String = frame
                .buffer
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(screen.contains(expected), "{screen}");
        }
        let click = MouseEventKind::Down(MouseButton::Left);
        terminal = Terminal::new(TestBackend::new(48, 20)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let wrapped = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, Hit::LyricLine(_, 8000)))
            .unwrap()
            .0;
        assert!(wrapped.height > 1);
        app.mouse(MouseEvent {
            kind: click,
            column: wrapped.x,
            row: wrapped.bottom() - 1,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.audio.position(), 8.0);
        assert!(app.audio.paused);
        if let Some(Dialog::Lyrics(view)) = &mut app.dialog {
            view.track.id.push_str("-other");
        }
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert!(
            !app.hits
                .iter()
                .any(|(_, h)| matches!(h, Hit::LyricLine(..) | Hit::LyricsMode))
        );
        if let Some(Dialog::Lyrics(view)) = &mut app.dialog {
            view.track = app.queue.current().unwrap().clone();
        }
        terminal = Terminal::new(TestBackend::new(132, 38)).unwrap();
        app.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert!(app.compact_lyrics);
        let line_area = |ms| {
            app.hits
                .iter()
                .find_map(|(area, hit)| {
                    matches!(hit, Hit::LyricLine(_, start) if *start == ms).then_some(*area)
                })
                .unwrap()
        };
        assert_eq!(line_area(4000).bottom() + 1, line_area(8000).y);
        assert!(
            !app.hits
                .iter()
                .any(|(_, h)| matches!(h, Hit::LyricLine(_, 0)))
        );
        let mut mouse = |app: &mut App, target: fn(&Hit) -> bool, kind| {
            terminal.draw(|f| draw(f, app)).unwrap();
            let rect = app.hits.iter().find(|(_, hit)| target(hit)).unwrap().0;
            app.mouse(MouseEvent {
                kind,
                column: rect.x + rect.width / 2,
                row: rect.y,
                modifiers: KeyModifiers::NONE,
            });
        };
        mouse(
            &mut app,
            |hit| matches!(hit, Hit::LyricLine(_, 4000)),
            click,
        );
        assert_eq!(app.audio.position(), 4.0);
        mouse(&mut app, |hit| matches!(hit, Hit::LyricsMode), click);
        assert!(!app.compact_lyrics);
        let shuffle = app.queue.shuffle;
        mouse(&mut app, |hit| matches!(hit, Hit::Shuffle), click);
        assert_ne!(app.queue.shuffle, shuffle);
        let volume = app.audio.volume;
        mouse(
            &mut app,
            |hit| matches!(hit, Hit::Volume),
            MouseEventKind::ScrollDown,
        );
        assert_eq!(app.audio.volume, volume - 5.0);
        mouse(&mut app, |hit| matches!(hit, Hit::Seek), click);
        assert!(app.audio.position() > 0.0);
        mouse(&mut app, |hit| matches!(hit, Hit::Pause), click);
        assert!(!app.audio.paused);
        mouse(&mut app, |hit| matches!(hit, Hit::Equalizer), click);
        assert!(app.equalizer_open);
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.equalizer_open);
        mouse(&mut app, |hit| matches!(hit, Hit::Help), click);
        assert!(app.help);
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.help);
        assert!(matches!(app.dialog, Some(Dialog::Lyrics(_))));
        mouse(&mut app, |hit| matches!(hit, Hit::QueueToggle), click);
        assert!(app.dialog.is_none());
        assert_eq!(app.page.route, Route::Queue);
    }
    #[test]
    fn renders_all_terminal_sizes() {
        let mut app = App::new(None, true, true).unwrap();
        app.page = crate::api::Backend::new(None, true)
            .unwrap()
            .page(Route::Home)
            .unwrap();
        app.loading = false;
        for (w, h) in [(132, 38), (80, 24), (48, 14), (30, 8)] {
            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
            t.draw(|f| draw(f, &mut app)).unwrap();
        }
    }
    #[test]
    fn artist_sections_keep_every_selected_item_visible() {
        let mut app = fixture();
        app.page = crate::api::Backend::new(None, true)
            .unwrap()
            .page(Route::Artist("aster-city".into()))
            .unwrap();
        app.loading = false;
        for (width, height) in [(90, 24), (48, 14), (30, 10)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let count = app.page.items.len();
            for selected in (0..count).chain((0..count).rev()) {
                app.page.selected = selected;
                app.hits.clear();
                terminal.draw(|f| content(f, &mut app, f.area())).unwrap();
                assert!(
                    app.hits.iter().any(|(rect, hit)| {
                        matches!(hit, Hit::Row(i) if *i == selected) && rect.y < height - 2
                    }),
                    "selection {selected} hidden at {width}x{height}"
                );
            }
        }
        app.page.selected = 0;
        app.page.offset = 0;
        let mut terminal = Terminal::new(TestBackend::new(90, 30)).unwrap();
        terminal.draw(|f| content(f, &mut app, f.area())).unwrap();
        let rendered = format!("{:?}", terminal.backend().buffer());
        for label in ["Популярные треки", "Альбомы", "Похожие исполнители"]
        {
            assert!(rendered.contains(label));
        }
        assert!(rendered.contains("Все треки"));
        assert!(
            app.hits
                .iter()
                .any(|(_, hit)| matches!(hit, Hit::ArtistRadio))
        );
    }

    #[test]
    fn artist_page_and_modal_render() {
        let mut app = App::new(None, true, true).unwrap();
        app.page = crate::api::Backend::new(None, true)
            .unwrap()
            .page(Route::Artist("aster-city".into()))
            .unwrap();
        app.loading = false;
        let mut t = Terminal::new(TestBackend::new(132, 38)).unwrap();
        t.draw(|f| draw(f, &mut app)).unwrap();
        let text = format!("{:?}", t.backend().buffer());
        assert!(text.contains("Aster City"));
        app.help = true;
        t.draw(|f| draw(f, &mut app)).unwrap();
        app.help = false;
        app.input = Some("Ночная музыка".into());
        t.draw(|f| draw(f, &mut app)).unwrap();
    }
}
