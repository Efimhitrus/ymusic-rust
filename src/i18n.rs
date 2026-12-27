//! Локализация интерфейса: русский (по умолчанию) и английский.
//!
//! Строки хранятся прямо в месте использования: `i18n::t("русский", "English")`
//! (текущий язык UI в глобальном атомике) или `i18n::tlang(lang, ...)`, когда
//! язык известен явно (например, при сборке меню трея). Переключение языка в
//! настройках вызывает `set_lang`, обновляет заголовок окна, меню трея и
//! перерисовывает интерфейс. В CLI и логах язык не меняется.

use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Ru,
    En,
}

impl Lang {
    /// `"en"` (без учёта регистра) — английский, всё остальное — русский.
    pub fn from_code(code: &str) -> Self {
        if code.trim().eq_ignore_ascii_case("en") {
            Lang::En
        } else {
            Lang::Ru
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Lang::Ru => "ru",
            Lang::En => "en",
        }
    }

    /// Название языка в переключателе — всегда на самом языке.
    pub fn label(self) -> &'static str {
        match self {
            Lang::Ru => "Русский",
            Lang::En => "English",
        }
    }
}

impl Default for Lang {
    fn default() -> Self {
        Lang::Ru
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(Lang::Ru as u8);

/// Установить язык интерфейса (вызывается при старте и смене в настройках).
pub fn set_lang(lang: Lang) {
    CURRENT.store(lang as u8, Ordering::Relaxed);
}

/// Текущий язык интерфейса.
pub fn current() -> Lang {
    match CURRENT.load(Ordering::Relaxed) {
        1 => Lang::En,
        _ => Lang::Ru,
    }
}

pub fn is_en() -> bool {
    current() == Lang::En
}

/// Перевод строки для текущего языка интерфейса (`ru` по умолчанию, `en` — английский).
pub fn t(ru: &'static str, en: &'static str) -> &'static str {
    if is_en() {
        en
    } else {
        ru
    }
}

/// Перевод строки для явно заданного языка.
pub fn tlang(lang: Lang, ru: &'static str, en: &'static str) -> &'static str {
    match lang {
        Lang::Ru => ru,
        Lang::En => en,
    }
}

/// Заголовок главного окна (и подсказка значка трея без трека).
pub fn app_title() -> &'static str {
    t(
        "Яндекс Музыка — Rust Edition",
        "Yandex Music — Rust Edition",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lang_from_code_handles_known_and_unknown() {
        assert_eq!(Lang::from_code("en"), Lang::En);
        assert_eq!(Lang::from_code("EN"), Lang::En);
        assert_eq!(Lang::from_code(" En "), Lang::En);
        assert_eq!(Lang::from_code("ru"), Lang::Ru);
        assert_eq!(Lang::from_code(""), Lang::Ru);
        assert_eq!(Lang::from_code("de"), Lang::Ru);
        assert_eq!(Lang::default(), Lang::Ru);
    }

    #[test]
    fn tlang_picks_selected_language() {
        assert_eq!(tlang(Lang::Ru, "Привет", "Hello"), "Привет");
        assert_eq!(tlang(Lang::En, "Привет", "Hello"), "Hello");
        assert_eq!(Lang::Ru.code(), "ru");
        assert_eq!(Lang::En.code(), "en");
        assert_eq!(Lang::Ru.label(), "Русский");
        assert_eq!(Lang::En.label(), "English");
    }
}
