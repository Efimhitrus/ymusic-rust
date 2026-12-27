//! Простое логирование в stdout (если он есть) и в `%APPDATA%\YandexMusicRust\ymusic.log`.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

static STDOUT_OK: AtomicBool = AtomicBool::new(false);

pub fn init_log() {
    STDOUT_OK.store(crate::console::stdout_is_valid(), Ordering::Relaxed);
    let path = crate::config::log_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > 2 * 1024 * 1024 {
            let _ = std::fs::remove_file(&path);
        }
    }
}

pub fn log_line(msg: &str) {
    let line = format!("{} {msg}\n", crate::api::utc_now_iso());
    if STDOUT_OK.load(Ordering::Relaxed) {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(line.as_bytes());
        let _ = out.flush();
    }
    let path = crate::config::log_path();
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = f.write_all(line.as_bytes());
    }
}
