#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod i18n;
mod model;
mod providers;
mod quota_io;
mod tray_icon;
mod ui;

use config::AppConfig;
use providers::{antigravity, claude, collect_snapshot};

fn main() {
    // Background quota reads must not start Antigravity's separate update process.
    std::env::set_var("AGY_CLI_DISABLE_AUTO_UPDATE", "true");

    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("probe") => {
            let cfg = AppConfig::load();
            let snap = collect_snapshot(&cfg, true);
            println!(
                "{}",
                serde_json::to_string_pretty(&snap).unwrap_or_else(|_| "{}".to_string())
            );
        }
        Some("capture-claude") => claude::capture_from_stdin(),
        Some("capture-agy") => antigravity::capture_from_stdin(),
        Some("setup-claude") => {
            let cfg = AppConfig::load();
            println!("{}", claude::setup_statusline(cfg.is_english()));
        }
        Some("setup-agy") => {
            let cfg = AppConfig::load();
            println!("{}", antigravity::setup_statusline(cfg.is_english()));
        }
        Some("--show") => ui::run_tray_app(true, false),
        Some("--startup") => ui::run_tray_app(false, true),
        _ => ui::run_tray_app(false, false),
    }
}
