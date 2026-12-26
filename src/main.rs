mod accounts;
mod api;
mod app;
mod audio;
mod clipboard;
mod config;
mod control;
mod cover;
mod discord;
mod equalizer;
mod lyrics;
mod media;
mod mixed;
mod model;
mod spotify;
mod ui;
mod update;

use anyhow::Result;
use clap::{ArgGroup, Parser};
#[derive(Parser)]
#[command(version, about = "Яндекс Музыка в терминале · Rust / Ratatui")]
#[command(group(
    ArgGroup::new("startup_mode")
        .args(["demo", "login", "logout", "check_audio", "check_media"])
        .multiple(false)
))]
struct Args {
    #[arg(long, help = "Офлайн-демо без звука и авторизации")]
    demo: bool,
    #[arg(long, help = "Вход через код устройства Яндекса")]
    login: bool,
    #[arg(long, help = "Удалить сохранённый токен")]
    logout: bool,
    #[arg(long, help = "Проверить встроенный аудиовыход")]
    check_audio: bool,
    #[arg(long, help = "Проверить системные медиакнопки")]
    check_media: bool,
    #[arg(long, help = "Отключить интеграцию с системным плеером")]
    #[arg(conflicts_with = "check_media")]
    no_media: bool,
    #[arg(
        long,
        help = "Локальный API для приложений (127.0.0.1:17867, отдельный ключ control.token)",
        conflicts_with_all = ["login", "logout", "check_audio", "check_media", "snapshot"]
    )]
    api: bool,
    #[arg(long, requires = "api", help = "Другой локальный порт для --api")]
    api_port: Option<std::num::NonZeroU16>,
    #[arg(
        long,
        help = "Сохранить текстовый снимок интерфейса (для проверки)",
        hide = true,
        conflicts_with_all = ["login", "logout", "check_audio", "check_media"]
    )]
    snapshot: Option<std::path::PathBuf>,
}
impl Args {
    fn startup_token(&self, lookup: impl FnOnce() -> Option<String>) -> Option<String> {
        if self.demo { None } else { lookup() }
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("Ошибка: {e:#}");
        std::process::exit(1);
    }
}
fn run() -> Result<()> {
    let args = Args::parse();
    // Dependencies enable both Rustls providers, so select one before any TLS client starts.
    rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| anyhow::anyhow!("Не удалось установить криптопровайдер Rustls"))?;
    if args.login {
        return api::login();
    }
    if args.logout {
        config::logout()?;
        println!("Сохранённый токен удалён. YM_TOKEN задаётся отдельно.");
        return Ok(());
    }
    if args.check_audio {
        let _a = audio::Audio::new(false, 70.0)?;
        println!("OK: встроенный аудиовыход открыт");
        return Ok(());
    }
    if args.check_media {
        let _m = media::Media::new()?;
        println!("OK: системная медиасессия инициализирована");
        return Ok(());
    }
    let token = args.startup_token(config::token);
    let mut app = app::App::new(token.as_deref(), args.demo, args.no_media)?;
    if let Some(path) = args.snapshot {
        return ui::snapshot(&mut app, &path);
    }
    if !args.demo {
        app.check_updates();
    }
    let mut server = if args.api {
        let port = args.api_port.map_or(control::PORT, |p| p.get());
        Some(control::Server::bind(port, &config::dir())?)
    } else {
        None
    };
    app::run(&mut app, server.as_mut())?;
    drop(server);
    let update = app.install_update.take();
    drop(app);
    if let Some(release) = update {
        update::launch(&release)?;
    }
    Ok(())
}

#[cfg(test)]
mod cli_tests {
    use super::*;
    use clap::error::ErrorKind;

    #[test]
    fn control_server_requires_explicit_opt_in_and_player_mode() {
        assert!(!Args::try_parse_from(["ymtui"]).unwrap().api);
        assert!(Args::try_parse_from(["ymtui", "--api-port", "1234"]).is_err());
        assert!(Args::try_parse_from(["ymtui", "--api", "--api-port", "0"]).is_err());
        assert!(Args::try_parse_from(["ymtui", "--api", "--snapshot", "out.txt"]).is_err());
        for command in ["--login", "--logout", "--check-audio", "--check-media"] {
            assert!(Args::try_parse_from(["ymtui", "--api", command]).is_err());
        }
        let args =
            Args::try_parse_from(["ymtui", "--demo", "--api", "--api-port", "1234"]).unwrap();
        assert_eq!(args.api_port.unwrap().get(), 1234);
    }

    #[test]
    fn exclusive_modes_are_rejected_before_they_can_run() {
        let modes = [
            "--demo",
            "--login",
            "--logout",
            "--check-audio",
            "--check-media",
        ];
        for (i, first) in modes.iter().enumerate() {
            for second in modes.iter().skip(i + 1) {
                let err = Args::try_parse_from(["ymtui", *first, *second])
                    .err()
                    .unwrap();
                assert_eq!(err.kind(), ErrorKind::ArgumentConflict, "{first} {second}");
            }
        }
        assert!(Args::try_parse_from(["ymtui", "--no-media", "--check-media"]).is_err());
    }

    #[test]
    fn snapshot_is_allowed_in_demo_but_not_with_session_commands_or_checks() {
        assert!(
            Args::try_parse_from(["ymtui", "--demo", "--no-media", "--snapshot", "out.txt"])
                .is_ok()
        );
        for command in ["--login", "--logout", "--check-audio", "--check-media"] {
            let err = Args::try_parse_from(["ymtui", "--snapshot", "out.txt", command])
                .err()
                .unwrap();
            assert_eq!(err.kind(), ErrorKind::ArgumentConflict);
        }
    }

    #[test]
    fn demo_never_looks_up_saved_or_environment_credentials() {
        let demo = Args::try_parse_from(["ymtui", "--demo"]).unwrap();
        assert_eq!(
            demo.startup_token(|| panic!("demo must not load a credential")),
            None
        );
        let live = Args::try_parse_from(["ymtui"]).unwrap();
        assert_eq!(
            live.startup_token(|| Some("test-fixture".into()))
                .as_deref(),
            Some("test-fixture")
        );
    }
}
