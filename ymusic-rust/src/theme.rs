//! Тема в стиле официального приложения Яндекс Музыки: токены цветов из его CSS
//! (`--ym-*`), шрифты YS Text / YS Music Headline, тёмная и светлая темы.

use egui::{Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle};
use std::sync::Arc;

/// Палитра, собранная из токенов официального приложения (тёмная тема).
#[derive(Clone, Copy)]
pub struct Palette {
    /// Фон контента (`--ym-background-color-primary-enabled-content`).
    pub bg: Color32,
    /// Базовый фон: сайдбар, верхняя панель (`...-enabled-basic`).
    pub panel: Color32,
    /// Фон плеера (`...-enabled-player`).
    pub player: Color32,
    /// Карточки/поповеры (`...-enabled-popover`).
    pub card: Color32,
    pub card_hover: Color32,
    pub input: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub dim: Color32,
    pub border: Color32,
    pub error: Color32,
    pub success: Color32,
    /// Непрозрачные эквиваленты полупрозрачных поверхностей официальной темы
    /// (egui смешивает цвета в линейном пространстве, поэтому заранее смешанные
    /// sRGB-цвета выглядят как в Chromium).
    pub btn: Color32,
    pub btn_hover: Color32,
    pub btn_pressed: Color32,
}

pub fn palette(dark: bool) -> Palette {
    if dark {
        Palette {
            bg: Color32::from_rgb(0x12, 0x12, 0x12),
            panel: Color32::from_rgb(0x0d, 0x0d, 0x0d),
            player: Color32::from_rgb(0x14, 0x14, 0x14),
            card: Color32::from_rgb(0x1a, 0x1a, 0x1a),
            card_hover: Color32::from_rgb(0x29, 0x29, 0x29),
            input: Color32::from_rgb(0x1f, 0x1f, 0x1f),
            text: Color32::from_rgb(0xff, 0xff, 0xff),
            muted: Color32::from_rgba_unmultiplied(255, 255, 255, 140),
            dim: Color32::from_rgba_unmultiplied(255, 255, 255, 84),
            border: Color32::from_rgba_unmultiplied(255, 255, 255, 24),
            error: Color32::from_rgb(0xff, 0x5c, 0x4d),
            success: Color32::from_rgb(0x37, 0xc8, 0x4f),
            btn: Color32::from_rgb(0x25, 0x25, 0x25),
            btn_hover: Color32::from_rgb(0x2f, 0x2f, 0x2f),
            btn_pressed: Color32::from_rgb(0x4b, 0x4b, 0x4b),
        }
    } else {
        Palette {
            bg: Color32::from_rgb(0xf6, 0xf6, 0xf8),
            panel: Color32::from_rgb(0xff, 0xff, 0xff),
            player: Color32::from_rgb(0xff, 0xff, 0xff),
            card: Color32::from_rgb(0xff, 0xff, 0xff),
            card_hover: Color32::from_rgb(0xe6, 0xe6, 0xea),
            input: Color32::from_rgb(0xec, 0xec, 0xf0),
            text: Color32::from_rgb(0x0d, 0x0d, 0x0d),
            muted: Color32::from_rgba_unmultiplied(0, 0, 0, 140),
            dim: Color32::from_rgba_unmultiplied(0, 0, 0, 84),
            border: Color32::from_rgba_unmultiplied(0, 0, 0, 24),
            error: Color32::from_rgb(0xe5, 0x39, 0x35),
            success: Color32::from_rgb(0x1d, 0xb9, 0x54),
            btn: Color32::from_rgb(0xe2, 0xe2, 0xe4),
            btn_hover: Color32::from_rgb(0xd6, 0xd6, 0xd9),
            btn_pressed: Color32::from_rgb(0xbb, 0xbb, 0xbf),
        }
    }
}

pub fn parse_hex(s: &str) -> Option<Color32> {
    let s = s.trim().trim_start_matches('#');
    let hex = if s.len() == 3 {
        s.chars().flat_map(|c| [c, c]).collect::<String>()
    } else {
        s.to_string()
    };
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Color32::from_rgb(r, g, b))
}

pub fn to_hex(c: Color32) -> String {
    format!("#{:02X}{:02X}{:02X}", c.r(), c.g(), c.b())
}

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| -> u8 { (x as f32 + (y as f32 - x as f32) * t).round() as u8 };
    Color32::from_rgb(lerp(a.r(), b.r()), lerp(a.g(), b.g()), lerp(a.b(), b.b()))
}

pub fn lighten(c: Color32, t: f32) -> Color32 {
    mix(c, Color32::WHITE, t)
}

pub fn darken(c: Color32, t: f32) -> Color32 {
    mix(c, Color32::BLACK, t)
}

pub fn with_alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

/// Плавная интерполяция цвета вместе с альфой (для hover-переходов).
pub fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| -> u8 { (x as f32 + (y as f32 - x as f32) * t).round() as u8 };
    // Color32 внутри хранит premultiplied-компоненты, поэтому интерполируем их.
    Color32::from_rgba_premultiplied(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()), f(a.a(), b.a()))
}

/// Умножить альфу цвета (для появления/исчезновения без смены оттенка).
pub fn fade(c: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    Color32::from_rgba_premultiplied(
        (c.r() as f32 * t).round() as u8,
        (c.g() as f32 * t).round() as u8,
        (c.b() as f32 * t).round() as u8,
        (c.a() as f32 * t).round() as u8,
    )
}

/// Акцентный цвет для текста/иконок: в светлой теме чуть темнее ради контраста.
pub fn accent_for(dark: bool, accent: Color32) -> Color32 {
    if dark {
        accent
    } else {
        darken(accent, 0.25)
    }
}

// ------------------------------------------------------------------ шрифты

const FAM_MEDIUM: &str = "ys-medium";
const FAM_BOLD: &str = "ys-bold";
const FAM_HEAVY: &str = "ys-heavy";
const FAM_HEADLINE: &str = "ys-headline";

pub fn font_regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn font_medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(Arc::from(FAM_MEDIUM)))
}

pub fn font_bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(Arc::from(FAM_BOLD)))
}

pub fn font_heavy(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(Arc::from(FAM_HEAVY)))
}

/// Дисплейный шрифт заголовков YS Music Headline.
pub fn font_headline(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(Arc::from(FAM_HEADLINE)))
}

/// Подключить шрифты: по умолчанию — официальные YS Text / YS Music Headline,
/// либо один из кастомных шрифтов мода (JetBrains Mono, Andy, Minecraft).
pub fn apply_fonts(ctx: &Context, font: &str) {
    let mut fonts = FontDefinitions::default();
    let default_prop = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    // Фолбэк для эмодзи/символов (без Ubuntu-Light, чтобы не подменял кириллицу).
    let emoji_fallback: Vec<String> = default_prop
        .iter()
        .filter(|n| n.as_str() != "Ubuntu-Light")
        .cloned()
        .collect();

    let custom: Option<(&str, &[u8])> = match font {
        "jetbrains" => Some((
            "font-custom",
            include_bytes!("../assets/fonts/jetbrains_mono.ttf").as_slice(),
        )),
        "andy" => Some((
            "font-custom",
            include_bytes!("../assets/fonts/andy.ttf").as_slice(),
        )),
        "minecraft" => Some((
            "font-custom",
            include_bytes!("../assets/fonts/minecraft.ttf").as_slice(),
        )),
        _ => None,
    };

    let families = [
        FontFamily::Proportional,
        FontFamily::Monospace,
        FontFamily::Name(Arc::from(FAM_MEDIUM)),
        FontFamily::Name(Arc::from(FAM_BOLD)),
        FontFamily::Name(Arc::from(FAM_HEAVY)),
        FontFamily::Name(Arc::from(FAM_HEADLINE)),
    ];

    if let Some((name, bytes)) = custom {
        fonts
            .font_data
            .insert(name.to_string(), Arc::new(FontData::from_static(bytes)));
        for fam in families {
            let mut list = vec![name.to_string()];
            if fam == FontFamily::Proportional || matches!(fam, FontFamily::Name(_)) {
                list.extend(emoji_fallback.iter().cloned());
            } else {
                list.extend(default_prop.iter().cloned());
            }
            fonts.families.insert(fam, list);
        }
        ctx.set_fonts(fonts);
        return;
    }

    let ys_fonts: [(&str, &[u8]); 5] = [
        ("ys-regular", include_bytes!("../assets/fonts/ys_regular.ttf").as_slice()),
        ("ys-medium", include_bytes!("../assets/fonts/ys_medium.ttf").as_slice()),
        ("ys-bold", include_bytes!("../assets/fonts/ys_bold.ttf").as_slice()),
        ("ys-heavy", include_bytes!("../assets/fonts/ys_heavy.ttf").as_slice()),
        ("ys-headline", include_bytes!("../assets/fonts/ysmusic_headline.ttf").as_slice()),
    ];
    for (name, bytes) in ys_fonts {
        fonts
            .font_data
            .insert(name.to_string(), Arc::new(FontData::from_static(bytes)));
    }

    // Proportional: YS Text Regular + эмодзи-фолбэк.
    let mut prop = vec!["ys-regular".to_string()];
    prop.extend(emoji_fallback.iter().cloned());
    fonts.families.insert(FontFamily::Proportional, prop);

    // Monospace: стандартный Hack + YS Text для кириллицы.
    let mut mono = fonts
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();
    mono.push("ys-regular".to_string());
    fonts.families.insert(FontFamily::Monospace, mono);

    // Именованные семейства начертаний.
    for (fam_name, primary, extra) in [
        (FAM_MEDIUM, "ys-medium", &["ys-regular"][..]),
        (FAM_BOLD, "ys-bold", &["ys-medium", "ys-regular"][..]),
        (FAM_HEAVY, "ys-heavy", &["ys-bold", "ys-regular"][..]),
        (FAM_HEADLINE, "ys-headline", &["ys-heavy", "ys-bold", "ys-regular"][..]),
    ] {
        let mut list = vec![primary.to_string()];
        list.extend(extra.iter().map(|s| s.to_string()));
        list.extend(emoji_fallback.iter().cloned());
        fonts
            .families
            .insert(FontFamily::Name(Arc::from(fam_name)), list);
    }
    ctx.set_fonts(fonts);
}

/// Применить палитру и стили виджетов к контексту egui.
pub fn apply_theme(ctx: &Context, accent: Color32, dark: bool) {
    let pal = palette(dark);
    let accent_ui = accent_for(dark, accent);
    ctx.set_theme(if dark {
        egui::ThemePreference::Dark
    } else {
        egui::ThemePreference::Light
    });

    let mut visuals = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.panel_fill = pal.panel;
    visuals.window_fill = pal.card;
    visuals.extreme_bg_color = pal.input;
    visuals.faint_bg_color = pal.card;
    visuals.code_bg_color = pal.input;
    visuals.override_text_color = Some(pal.text);
    visuals.window_stroke = Stroke::new(1.0_f32, pal.border);
    visuals.window_corner_radius = CornerRadius::same(16);
    visuals.menu_corner_radius = CornerRadius::same(12);
    visuals.hyperlink_color = accent_ui;
    visuals.selection.bg_fill = with_alpha(accent, 110);
    visuals.selection.stroke = Stroke::NONE;

    let sec = |a: u8| -> Color32 {
        if dark {
            Color32::from_rgba_unmultiplied(255, 255, 255, a)
        } else {
            Color32::from_rgba_unmultiplied(0, 0, 0, a)
        }
    };
    let widgets = &mut visuals.widgets;
    widgets.noninteractive.bg_fill = pal.panel;
    widgets.noninteractive.weak_bg_fill = pal.panel;
    widgets.noninteractive.bg_stroke = Stroke::NONE;
    widgets.noninteractive.fg_stroke = Stroke::new(1.2_f32, pal.text);
    widgets.noninteractive.corner_radius = CornerRadius::same(10);

    widgets.inactive.bg_fill = pal.btn;
    widgets.inactive.weak_bg_fill = pal.btn;
    widgets.inactive.bg_stroke = Stroke::NONE;
    widgets.inactive.fg_stroke = Stroke::new(1.2_f32, pal.text);
    widgets.inactive.corner_radius = CornerRadius::same(10);

    widgets.hovered.bg_fill = pal.btn_hover;
    widgets.hovered.weak_bg_fill = pal.btn_hover;
    widgets.hovered.bg_stroke = Stroke::NONE;
    widgets.hovered.fg_stroke = Stroke::new(1.2_f32, pal.text);
    widgets.hovered.corner_radius = CornerRadius::same(10);

    widgets.active.bg_fill = pal.btn_pressed;
    widgets.active.weak_bg_fill = pal.btn_pressed;
    widgets.active.bg_stroke = Stroke::NONE;
    widgets.active.fg_stroke = Stroke::new(1.2_f32, pal.text);
    widgets.active.corner_radius = CornerRadius::same(10);

    widgets.open.bg_fill = pal.btn_hover;
    widgets.open.weak_bg_fill = pal.btn_hover;
    widgets.open.bg_stroke = Stroke::NONE;
    widgets.open.fg_stroke = Stroke::new(1.2_f32, pal.text);
    widgets.open.corner_radius = CornerRadius::same(10);
    let _ = sec;

    ctx.set_visuals(visuals);
    ctx.style_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(14.0, 8.0);
        style.spacing.interact_size.y = 34.0;
        style.spacing.window_margin = egui::Margin::same(12);
        // Плавные, но короткие переходы стандартных виджетов (чекбоксы, кнопки).
        style.animation_time = 0.12;
        style.text_styles.insert(TextStyle::Body, font_regular(15.0));
        style.text_styles.insert(TextStyle::Button, font_medium(15.0));
        style.text_styles.insert(TextStyle::Small, font_regular(13.0));
        style.text_styles.insert(TextStyle::Heading, font_headline(24.0));
        style.text_styles.insert(TextStyle::Monospace, FontId::new(13.5, FontFamily::Monospace));
    });
}
