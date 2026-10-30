use crate::{
    app::{App, CATEGORIES, Focus, Hit},
    model::*,
};
use anyhow::Result;
use ratatui::{
    Frame, Terminal,
    backend::TestBackend,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Gauge, Paragraph, Wrap},
};
use std::{
    path::Path,
    time::{Duration, Instant},
};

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
    let vertical = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(4),
        Constraint::Length(6),
        Constraint::Length(if app.visual.footer { 1 } else { 0 }),
    ])
    .split(area);
    header(f, app, vertical[0]);
    let side = if area.width >= 90 { 24 } else { 18 };
    let show_right = app.show_queue && area.width >= 110;
    app.queue_visible = show_right;
    if !show_right && app.focus == Focus::Queue {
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
    navigation(f, app, columns[0]);
    content(f, app, columns[1]);
    if show_right {
        let sidebar = if app.show_cover && app.queue.current().is_some() && columns[2].height >= 23
        {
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
    } else if app.demo {
        "DEMO · без звука   / Поиск   a Исполнитель   A Альбом   Tab Панели   ? Помощь".into()
    } else {
        "/ Поиск   a Исполнитель   A Альбом   e В очередь   Tab Панели   ? Помощь".into()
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
        help(f, area);
    }
    if let Some(input) = &app.input {
        let query = input.clone();
        input_modal(f, app, area, &query);
    }
    if app.settings_open {
        settings(f, app, area);
    }
    if app.equalizer_open {
        equalizer(f, app, area);
    }
}
fn settings(f: &mut Frame, app: &mut App, area: Rect) {
    let r = modal(area, 70, 23);
    f.render_widget(Clear, r);
    let b = block("Настройки", true);
    let inner = b.inner(r);
    f.render_widget(b, r);
    app.hits.clear();
    let enabled = |value| if value { "Вкл" } else { "Выкл" };
    let visual = app.visual;
    let rows = [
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
        (
            "Discord RPC",
            format!("{} · {}", enabled(app.discord_rpc), app.discord.status()),
        ),
    ];
    let available = inner.height.saturating_sub(4) as usize;
    let offset = app
        .settings_selected
        .saturating_sub(available.saturating_sub(1));
    for (index, (label, value)) in rows.iter().enumerate().skip(offset).take(available) {
        let rect = line_rect(inner, (index - offset) as u16);
        let selected = app.settings_selected == index;
        let label_width = (inner.width as usize).saturating_sub(24).clamp(18, 30);
        f.render_widget(
            Paragraph::new(format!(
                " {} {:label_width$} ‹ {} ›",
                if selected { "›" } else { " " },
                label,
                value
            ))
            .style(if selected {
                bold(GREEN).bg(theme_color(SELECTED))
            } else {
                style(TEXT)
            }),
            rect,
        );
        hit(app, rect, Hit::Setting(index));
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
        " ↑/↓ Выбрать · ←/→ Изменить · Esc Закрыть",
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
fn cover_card(f: &mut Frame, app: &mut App, r: Rect) {
    let b = block("Обложка", false);
    let inner = b.inner(r);
    f.render_widget(b, r);
    let Some(track) = app.queue.current().cloned() else {
        return;
    };
    let image_area = Rect::new(
        inner.x + 1,
        inner.y,
        inner.width.saturating_sub(2),
        inner.height.saturating_sub(3),
    );
    if app.covers.get(&track.cover).is_some() && app.covers.supported() {
        if !app.settings_open && !app.equalizer_open && !app.help && app.input.is_none() {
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
        }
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
    text(
        f,
        line_rect(inner, inner.height.saturating_sub(2)),
        track.title.as_str(),
        TEXT,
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
            Span::styled("YaMusic", bold(TEXT)),
        ]))
        .block(Block::default().padding(ratatui::widgets::Padding::top(1))),
        cols[0],
    );
    let search = block("", false);
    f.render_widget(
        Paragraph::new("  /  Поиск музыки, исполнителей, альбомов")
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
    for (i, name) in names.iter().enumerate() {
        let row = line_rect(inner, 1 + i as u16 * if app.visual.compact { 1 } else { 2 });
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
    if inner.height >= 21 {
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
fn content(f: &mut Frame, app: &mut App, r: Rect) {
    hit(app, r, Hit::Panel(Focus::Content));
    let b = block("Обзор", app.focus == Focus::Content);
    let inner = b.inner(r);
    f.render_widget(b, r);
    if inner.height < 5 {
        return;
    }
    let nav = Rect::new(inner.x + 1, inner.y, 3, 1);
    text(f, nav, " ‹ ", TEXT);
    hit(app, nav, Hit::Back);
    let nav = Rect::new(inner.x + 5, inner.y, 3, 1);
    text(f, nav, " › ", TEXT);
    hit(app, nav, Hit::Forward);
    let count = app.visible().len();
    text(
        f,
        Rect::new(inner.x + 10, inner.y, inner.width.saturating_sub(11), 1),
        format!("ВАША КОЛЛЕКЦИЯ  /  {count}"),
        MUTED,
    );
    f.render_widget(
        Paragraph::new(app.page.title.clone()).style(bold(GREEN)),
        Rect::new(inner.x + 1, inner.y + 2, inner.width.saturating_sub(2), 1),
    );
    let description_h = if inner.height < 14 || app.visual.compact {
        0
    } else if matches!(app.page.route, Route::Artist(_)) {
        3
    } else {
        1
    };
    f.render_widget(
        Paragraph::new(app.page.description.clone())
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
    if app.page.route == Route::Radio {
        let mut x = inner.x;
        for (i, c) in CATEGORIES.iter().enumerate() {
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
        y += 2;
    }
    let bottom = inner.bottom().saturating_sub(1);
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
    let visible = app.visible();
    if visible.is_empty() {
        f.render_widget(
            Paragraph::new(if !app.filter.is_empty() {
                "Ничего не найдено\n/ — изменить фильтр"
            } else {
                "Здесь пока тихо\n/ — найти музыку · 2 — запустить волну"
            })
            .style(style(MUTED)),
            Rect::new(inner.x + 2, y, inner.width.saturating_sub(4), 3),
        );
        return;
    }
    let columns = track_columns(inner.width);
    draw_cells(
        f,
        Rect::new(inner.x, y, inner.width, 1),
        &columns,
        &[
            "#".into(),
            "НАЗВАНИЕ".into(),
            "ИСПОЛНИТЕЛЬ".into(),
            "АЛЬБОМ".into(),
            "ВРЕМЯ".into(),
        ],
        style(MUTED),
    );
    y += 1;
    let height = bottom.saturating_sub(y) as usize;
    app.page.selected = app.page.selected.min(visible.len() - 1);
    if app.page.selected < app.page.offset {
        app.page.offset = app.page.selected;
    }
    if app.page.selected >= app.page.offset + height {
        app.page.offset = app.page.selected.saturating_sub(height.saturating_sub(1));
    }
    for (row, (position, index)) in visible
        .iter()
        .enumerate()
        .skip(app.page.offset)
        .take(height)
        .enumerate()
    {
        let item = &app.page.items[*index];
        let chosen = position == app.page.selected;
        let current =
            matches!(item,Item::Track(t)if app.queue.current().map(|c|c.id==t.id).unwrap_or(false));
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
                    if app.liked.contains(&t.id) {
                        "♥ "
                    } else {
                        ""
                    },
                    t.title
                ),
                t.artist(),
                t.album.title.clone(),
                time(t.duration()),
            ],
            _ => vec![
                number,
                item.title(),
                item.subtitle(),
                String::new(),
                "→".into(),
            ],
        };
        let rect = Rect::new(inner.x, y + row as u16, inner.width, 1);
        let s = if chosen {
            (if app.visual.bold_selection {
                bold(TEXT)
            } else {
                style(TEXT)
            })
            .bg(theme_color(SELECTED))
        } else if current {
            style(GREEN)
        } else {
            style(TEXT)
        };
        f.render_widget(Block::default().style(s), rect);
        draw_cells(f, rect, &columns, &cells, s);
        let is_track = matches!(item, Item::Track(_));
        hit(app, rect, Hit::Row(position));
        if is_track {
            let cells = Layout::horizontal(columns.clone()).split(rect);
            hit(app, cells[2], Hit::RowArtist(position));
            hit(app, cells[3], Hit::RowAlbum(position));
        }
    }
    let footer = format!(
        " {} / {}   Enter Открыть · a Артист · e В очередь",
        app.page.selected + 1,
        visible.len()
    );
    text(f, Rect::new(inner.x, bottom, inner.width, 1), footer, MUTED);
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
fn draw_cells(f: &mut Frame, r: Rect, constraints: &[Constraint], cells: &[String], s: Style) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(constraints)
        .split(r);
    for (i, c) in cells.iter().enumerate() {
        f.render_widget(
            Paragraph::new(
                c.chars()
                    .filter(|c| !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}'))
                    .collect::<String>(),
            )
            .style(s),
            cols[i],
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
    let height = inner.height.saturating_sub(2) as usize;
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
            Paragraph::new(format!(" {} {}", if current { "▶" } else { "·" }, t.title)).style(
                if i == app.queue_selected && app.focus == Focus::Queue {
                    bold(TEXT).bg(theme_color(SELECTED))
                } else {
                    style(if current { GREEN } else { TEXT })
                },
            ),
            rect,
        );
        app.hits.push((rect, Hit::Queue(i)));
    }
    if app.queue.tracks.is_empty() {
        text(f, line_rect(inner, 1), " e — добавить трек", MUTED);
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
    text(
        f,
        line_rect(inner, 0),
        format!(" {}{}", if app.resolving { "◌ " } else { "" }, title),
        TEXT,
    );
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
    let controls = [
        ("  |◀  ".to_string(), Hit::Previous),
        (
            if app.audio.playing && !app.audio.paused {
                "  Ⅱ  "
            } else {
                "  ▶  "
            }
            .into(),
            Hit::Pause,
        ),
        ("  ▶|  ".into(), Hit::Next),
        (
            format!(" Повтор:{} ", app.queue.repeat.label()),
            Hit::Repeat,
        ),
        (
            format!(
                " Случайно:{} ",
                if app.queue.shuffle { "да" } else { "нет" }
            ),
            Hit::Shuffle,
        ),
        (
            format!(" Громкость:{:3.0}% ", app.audio.volume),
            Hit::Volume,
        ),
        (" EQ ".into(), Hit::Equalizer),
        (" Очередь ".into(), Hit::QueueToggle),
        (" ? ".into(), Hit::Help),
    ];
    let mut x = inner.x;
    for (label, h) in controls {
        let width = label.chars().count() as u16;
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
fn help(f: &mut Frame, area: Rect) {
    let r = modal(area, 80, 29);
    f.render_widget(Clear, r);
    f.render_widget(
        Paragraph::new(vec![
            Line::styled("Музыка под рукой", bold(GREEN)),
            Line::from(""),
            Line::from("1 Главная   2 Волна   3 Любимое   4 Плейлисты   5 Поиск   6 Очередь"),
            Line::from(""),
            Line::from("Tab / Shift+Tab   Переключить панель"),
            Line::from("j/k или ↑/↓       Выбрать строку · PgUp/PgDn — страница"),
            Line::from("Enter             Открыть / воспроизвести · двойной клик мышью"),
            Line::from("/                 Поиск · на странице радио — локальный фильтр"),
            Line::from("Ctrl+F            Глобальный поиск с любого экрана"),
            Line::from("a / A             Исполнитель / альбом выбранного трека"),
            Line::from("w                 Радио исполнителя"),
            Line::from("Alt+← / Alt+→      Назад / вперёд · Esc — назад"),
            Line::from(""),
            Line::from("Пробел            Пауза / продолжить"),
            Line::from("x                 Остановить, отменить загрузку потока и радио"),
            Line::from("n / p             Следующий / предыдущий трек"),
            Line::from("← / →             Перемотать на 5 секунд · клик по шкале — перейти"),
            Line::from("+ / -             Громкость 0–200%"),
            Line::from("l                 Добавить / удалить из любимого"),
            Line::from("e                 Добавить в очередь"),
            Line::from("y / н             Скопировать ссылку на выбранный трек"),
            Line::from("Delete / J / K    Удалить / переместить в очереди"),
            Line::from("r / s / Q         Повтор / случайный порядок / панель очереди"),
            Line::from("[ / ] (х / ъ)     Категория радио"),
            Line::from("F3                Эквалайзер: 31 полоса и пресеты"),
            Line::from("F5                Обновить страницу"),
            Line::from("F2                Настройки оформления и обложки"),
            Line::from("? / F1 / Esc      Закрыть справку · q — выход из приложения"),
        ])
        .block(block("Горячие клавиши", true))
        .style(style(TEXT)),
        r,
    );
}
fn input_modal(f: &mut Frame, app: &App, area: Rect, query: &str) {
    let r = modal(area, 76, 7);
    f.render_widget(Clear, r);
    let b = block(
        if !app.input_global {
            "Фильтр станций"
        } else {
            "Поиск по Яндекс Музыке"
        },
        true,
    );
    let inner = b.inner(r);
    f.render_widget(b, r);
    text(
        f,
        line_rect(inner, 0),
        " Название трека, имя исполнителя или альбом",
        MUTED,
    );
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
        " Enter — найти   Esc — закрыть   Ctrl+U — очистить",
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
    fn cover_visibility_and_settings_modal_do_not_leak_mouse_targets() {
        let mut app = fixture();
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
        let mut terminal = Terminal::new(TestBackend::new(132, 38)).unwrap();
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
        let buffer = terminal.backend().buffer();
        assert!(
            buffer
                .content
                .iter()
                .any(|cell| cell.symbol().contains('\u{1b}'))
        );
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
