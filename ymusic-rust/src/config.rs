//! Настройки клиента и пути к данным.
//!
//! Всё хранится в `%APPDATA%\YandexMusicRust\config.json` (Linux/macOS —
//! `~/.config/YandexMusicRust/config.json`), аудио-кэш — в
//! `%LOCALAPPDATA%\YandexMusicRust\cache\audio`.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

pub const APP_DIR: &str = "YandexMusicRust";
pub const DEFAULT_ACCENT: &str = "#FED42A";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// OAuth-токен (`OAuth <token>` / просто `<token>`).
    pub token: Option<String>,
    /// `lossless` | `nq` | `lq`
    pub quality: String,
    pub download_folder: String,
    pub volume: f32,
    pub accent: String,
    pub dark: bool,
    pub scale: f32,
    /// `system` | `jetbrains` | `andy` | `minecraft`
    pub font: String,
    /// Язык интерфейса: `ru` (по умолчанию) | `en`.
    pub language: String,
    pub discord_enabled: bool,
    pub discord_mod_button: bool,
    /// Сохранять рядом с треком обложку `*.jpg`.
    pub save_cover_file: bool,
    /// Показывать значок «E» у треков с explicit-контентом.
    pub show_explicit: bool,
    /// Предел размера аудио-кэша в мегабайтах.
    pub cache_limit_mb: u64,
    /// Закрытие окна (крестик) сворачивает приложение в трей.
    pub close_to_tray: bool,
    /// Сворачивание окна (кнопка «—») прячет его в трей.
    pub minimize_to_tray: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            token: None,
            quality: "lossless".to_string(),
            download_folder: default_download_folder(),
            volume: 0.8,
            accent: DEFAULT_ACCENT.to_string(),
            dark: true,
            scale: 1.0,
            font: "system".to_string(),
            language: "ru".to_string(),
            discord_enabled: true,
            discord_mod_button: true,
            save_cover_file: false,
            show_explicit: true,
            cache_limit_mb: 512,
            close_to_tray: true,
            minimize_to_tray: true,
        }
    }
}

impl Config {
    /// Нормализовать токен: убрать пробелы и префикс `OAuth `.
    pub fn clean_token(raw: &str) -> String {
        let t = raw.trim();
        let t = t.strip_prefix("OAuth ").or_else(|| t.strip_prefix("oauth ")).unwrap_or(t);
        t.trim().to_string()
    }

    pub fn has_session(&self) -> bool {
        self.token.as_deref().map(|t| !t.is_empty()).unwrap_or(false)
    }

    pub fn quality_enum(&self) -> crate::api::Quality {
        crate::api::Quality::from_str(&self.quality)
    }
}

fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// `%APPDATA%\YandexMusicRust` на Windows, `~/.config/YandexMusicRust` иначе.
pub fn data_dir() -> PathBuf {
    if cfg!(target_os = "windows") {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return PathBuf::from(appdata).join(APP_DIR);
        }
        return home_dir().join("AppData").join("Roaming").join(APP_DIR);
    }
    home_dir().join(".config").join(APP_DIR)
}

/// Каталог кэша (`%LOCALAPPDATA%\YandexMusicRust\cache` на Windows).
pub fn cache_dir() -> PathBuf {
    if cfg!(target_os = "windows") {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local).join(APP_DIR).join("cache");
        }
        return data_dir().join("cache");
    }
    home_dir().join(".cache").join(APP_DIR)
}

pub fn audio_cache_dir() -> PathBuf {
    cache_dir().join("audio")
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

pub fn log_path() -> PathBuf {
    data_dir().join("ymusic.log")
}

pub fn default_download_folder() -> String {
    if cfg!(target_os = "windows") {
        format!("{}\\YandexMod Download", home_dir().display())
    } else {
        format!("{}/YandexMod Download", home_dir().display())
    }
}

pub fn load() -> Config {
    match fs::read_to_string(config_path()) {
        Ok(text) => {
            let mut cfg = serde_json::from_str::<Config>(&text).unwrap_or_default();
            // Неизвестный/пустой код языка трактуем как русский (язык по умолчанию).
            if cfg.language.trim().is_empty() {
                cfg.language = "ru".to_string();
            }
            // Миграция со старого акцента по умолчанию (#4A9EFF) на жёлтый Яндекса (#FED42A).
            if cfg.accent.eq_ignore_ascii_case("#4A9EFF") {
                cfg.accent = DEFAULT_ACCENT.to_string();
                save(&cfg);
            }
            cfg
        }
        Err(_) => Config::default(),
    }
}

pub fn save(cfg: &Config) {
    let path = config_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    match serde_json::to_string_pretty(cfg) {
        Ok(text) => {
            let _ = fs::write(&path, text);
        }
        Err(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_config_without_language_defaults_to_russian() {
        let cfg: Config = serde_json::from_str(r#"{"quality":"nq","dark":false}"#).unwrap();
        assert_eq!(cfg.language, "ru");
        assert_eq!(cfg.quality, "nq");
        assert!(!cfg.dark);
    }

    #[test]
    fn language_field_is_persisted() {
        let cfg: Config = serde_json::from_str(r#"{"language":"en"}"#).unwrap();
        assert_eq!(cfg.language, "en");
        let text = serde_json::to_string(&cfg).unwrap();
        assert!(text.contains("\"language\":\"en\""));
    }

    #[test]
    fn default_language_is_russian() {
        assert_eq!(Config::default().language, "ru");
    }
}
