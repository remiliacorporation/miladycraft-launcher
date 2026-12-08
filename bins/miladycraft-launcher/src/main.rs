#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod open_ext;
mod theme;
mod views;

use std::fs::OpenOptions;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use ss_core::{EMBEDDED_FLAGSHIP_ICON_PNG, LauncherCore};

use crate::app::{
    LauncherApp, NORMAL_HEIGHT, NORMAL_MIN_HEIGHT, NORMAL_MIN_WIDTH, NORMAL_WIDTH, POWER_HEIGHT,
    POWER_MIN_HEIGHT, POWER_MIN_WIDTH, POWER_WIDTH,
};

#[derive(Parser, Debug, PartialEq, Eq)]
#[command(name = "miladycraft-launcher", version, about = "Miladycraft Launcher")]
struct Cli {
    /// Open directly into Power Mode.
    #[arg(long)]
    power_mode: bool,

    /// Store all launcher data beside the executable (`./data`).
    #[arg(long)]
    portable: bool,

    /// Override the launcher data directory.
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

/// Strips macOS LaunchServices process serial number flags (`-psn_0_...`) that
/// Finder / Dock / Spotlight can pass to `.app` bundles before `clap` parses argv.
fn parse_cli_from<I, T>(args: I) -> Cli
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let filtered = args
        .into_iter()
        .enumerate()
        .filter(|(idx, arg)| {
            if *idx == 0 {
                return true;
            }
            let os: std::ffi::OsString = arg.clone().into();
            !os.to_string_lossy().starts_with("-psn_")
        })
        .map(|(_, arg)| arg);
    Cli::parse_from(filtered)
}

fn main() -> Result<()> {
    let cli = parse_cli_from(std::env::args_os());
    let core = Arc::new(LauncherCore::open_with_overrides(
        cli.data_dir.as_deref(),
        cli.portable,
    )?);
    init_file_logging(&core.data_root);

    let settings = core.load_settings().unwrap_or_default();
    let initial_power = cli.power_mode || settings.power_mode;
    let window_icon = load_window_icon();

    #[cfg(target_os = "linux")]
    let platform_specific = iced::window::settings::PlatformSpecific {
        application_id: "miladycraft-launcher".to_owned(),
        ..Default::default()
    };
    #[cfg(not(target_os = "linux"))]
    let platform_specific = iced::window::settings::PlatformSpecific::default();

    let (size, min_size) = if initial_power {
        (
            iced::Size::new(POWER_WIDTH, POWER_HEIGHT),
            iced::Size::new(POWER_MIN_WIDTH, POWER_MIN_HEIGHT),
        )
    } else {
        (
            iced::Size::new(NORMAL_WIDTH, NORMAL_HEIGHT),
            iced::Size::new(NORMAL_MIN_WIDTH, NORMAL_MIN_HEIGHT),
        )
    };

    let window_settings = iced::window::Settings {
        size,
        min_size: Some(min_size),
        position: iced::window::Position::Centered,
        resizable: true,
        decorations: false,
        icon: window_icon,
        platform_specific,
        ..Default::default()
    };

    iced::application(
        move || LauncherApp::boot(Arc::clone(&core), initial_power),
        LauncherApp::update,
        LauncherApp::view,
    )
    .font(theme::EMBEDDED_REMILIA_MINCHO_OTF)
    .title(LauncherApp::title)
    .theme(LauncherApp::theme)
    .subscription(LauncherApp::subscription)
    .window(window_settings)
    .run()?;

    Ok(())
}

fn init_file_logging(data_root: &std::path::Path) {
    let log_path = data_root.join("launcher.log");
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    if let Ok(file) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
            .try_init();
    } else {
        let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    }
}

fn load_window_icon() -> Option<iced::window::Icon> {
    let img = image::load_from_memory(EMBEDDED_FLAGSHIP_ICON_PNG).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    iced::window::icon::from_rgba(rgba.into_raw(), w, h).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_macos_launchservices_psn_arg() {
        let cli = parse_cli_from(["miladycraft-launcher", "-psn_0_123456"]);
        assert_eq!(
            cli,
            Cli {
                power_mode: false,
                portable: false,
                data_dir: None,
            }
        );
    }

    #[test]
    fn preserves_real_flags_alongside_macos_psn_arg() {
        let cli = parse_cli_from([
            "miladycraft-launcher",
            "-psn_0_987654",
            "--power-mode",
            "--portable",
        ]);
        assert!(cli.power_mode);
        assert!(cli.portable);
        assert!(cli.data_dir.is_none());
    }
}
