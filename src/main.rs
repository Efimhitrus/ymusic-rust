//! ymusic — лёгкий нативный клиент Яндекс Музыки на Rust + egui.
//!
//! Без Electron/Chromium, React, Sentry, ffmpeg и телеметрии:
//!   * API Яндекс Музыки (reqwest + native-tls/SChannel);
//!   * AES-CTR расшифровка `encraw` (RustCrypto);
//!   * воспроизведение MP3/FLAC/AAC/M4A (rodio + symphonia);
//!   * теги и обложки (lofty);
//!   * Discord Rich Presence по локальному IPC.

// В release под Windows — GUI-приложение без окна консоли.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod audio;
mod audio_decoder;
mod backend;
mod bus;
mod cli;
mod config;
mod console;
mod crypto;
mod discord;
mod download;
mod i18n;
mod log;
mod models;
mod smtc;
mod theme;
mod tray;
mod ui;
mod widgets;

pub use log::log_line;

/// Явный AppUserModelID: по нему Windows группирует окно/уведомления и показывает
/// источник в медиа-панели (`Yandex.Music` → «Яндекс Музыка» в lyrics-overlay).
#[cfg(windows)]
fn set_app_user_model_id() {
    use windows::core::HSTRING;
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    // SAFETY: Win32-функция принимает валидную UTF-16 строку; вызывается до создания окон.
    let res = unsafe {
        SetCurrentProcessExplicitAppUserModelID(&HSTRING::from("Yandex.Music"))
    };
    match res {
        Ok(()) => {
            // SAFETY: Win32-функция не имеет предусловий; буфер строки на процесс не освобождаем.
            let actual: String = unsafe {
                use windows::Win32::UI::Shell::GetCurrentProcessExplicitAppUserModelID;
                match GetCurrentProcessExplicitAppUserModelID() {
                    Ok(p) => format!("{:?}", p.to_string()),
                    Err(e) => format!("<ошибка: {e}>"),
                }
            };
            log_line(&format!("app: AppUserModelID процесса = {actual}"));
        }
        Err(e) => log_line(&format!("app: не удалось задать AppUserModelID: {e}")),
    }
}

#[cfg(not(windows))]
fn set_app_user_model_id() {}

fn load_icon() -> Option<egui::IconData> {
    let bytes: &[u8] = include_bytes!("../assets/icon.png");
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = (img.width(), img.height());
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        console::setup_cli_console();
        log::init_log();
        let code = cli::run(&args);
        std::process::exit(code);
    }
    log::init_log();
    set_app_user_model_id();

    // Язык интерфейса из настроек (русский по умолчанию). Заголовок окна
    // и меню трея собираются уже на выбранном языке.
    let startup_cfg = config::load();
    i18n::set_lang(i18n::Lang::from_code(&startup_cfg.language));

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1280.0, 820.0])
        .with_min_inner_size([980.0, 620.0])
        .with_title(i18n::app_title());
    if let Some(icon) = load_icon() {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    log_line(&format!(
        "ymusic {} запускается (настройки: {})",
        env!("CARGO_PKG_VERSION"),
        config::config_path().display()
    ));
    eframe::run_native(
        "ymusic",
        options,
        Box::new(|cc| Ok(Box::new(ui::YMusicApp::new(cc)))),
    )
}
