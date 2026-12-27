//! Иконки официального приложения (лист `assets/icons_sheet.png`, собранный из его
//! `sprite.svg`) и виджеты в стиле Яндекс Музыки.

use crate::theme::{self, Palette};
use egui::{Color32, CornerRadius, Pos2, Rect, Response, Sense, Stroke, Ui, Vec2};
use std::collections::HashMap;

/// Текстуры иконок, загруженные из листа (белые иконки на чёрном фоне → альфа-маска).
pub struct Icons {
    map: HashMap<String, egui::TextureHandle>,
}

impl Icons {
    pub fn load(ctx: &egui::Context) -> Self {
        let mut map = HashMap::new();
        let names: Vec<&str> = include_str!("../assets/icons.txt")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        let sheet = match image::load_from_memory(include_bytes!("../assets/icons_sheet.png")) {
            Ok(img) => img.to_rgba8(),
            Err(_) => return Self { map },
        };
        let tile: u32 = 64;
        let cols: u32 = 8;
        for (idx, name) in names.iter().enumerate() {
            let x0 = (idx as u32 % cols) * tile;
            let y0 = (idx as u32 / cols) * tile;
            if x0 + tile > sheet.width() || y0 + tile > sheet.height() {
                continue;
            }
            let mut rgba = vec![0u8; (tile * tile * 4) as usize];
            for y in 0..tile {
                for x in 0..tile {
                    let p = sheet.get_pixel(x0 + x, y0 + y);
                    let lum = p[0].max(p[1]).max(p[2]);
                    let i = ((y * tile + x) * 4) as usize;
                    rgba[i] = 255;
                    rgba[i + 1] = 255;
                    rgba[i + 2] = 255;
                    rgba[i + 3] = lum;
                }
            }
            let img = egui::ColorImage::from_rgba_unmultiplied([tile as usize, tile as usize], &rgba);
            map.insert(
                (*name).to_string(),
                ctx.load_texture(format!("ym-icon-{name}"), img, egui::TextureOptions::LINEAR),
            );
        }
        // Чёткий логотип «Яндекс Музыка» 320×320 (тот же рисунок, что в тайле, но
        // в 5 раз детальнее) — иначе при увеличении до ширины сайдбара он мылится.
        if let Some(tex) = mask_texture(ctx, "ym-logo-text", include_bytes!("../assets/logo_text.png")) {
            map.insert("logo_text".to_string(), tex);
        }
        Self { map }
    }

    pub fn draw(&self, painter: &egui::Painter, name: &str, rect: Rect, tint: Color32) {
        if let Some(tex) = self.map.get(name) {
            painter.image(
                tex.id(),
                rect,
                Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
                tint,
            );
        }
    }

    /// Показать иконку как виджет (для использования в `ui.horizontal`).
    pub fn show(&self, ui: &mut Ui, name: &str, size: f32, tint: Color32) -> Option<Response> {
        let tex = self.map.get(name)?;
        let img = egui::Image::new(egui::load::SizedTexture::new(tex.id(), Vec2::splat(size)))
            .fit_to_exact_size(Vec2::splat(size))
            .tint(tint);
        Some(ui.add(img))
    }

    pub fn has(&self, name: &str) -> bool {
        self.map.contains_key(name)
    }
}

/// Плавный переход bool → 0..1 с замедлением в конце.
/// egui сам просит перерисовку, пока анимация не закончилась, — в покое лишних кадров нет.
pub fn anim_bool(ctx: &egui::Context, id: egui::Id, value: bool, time: f32) -> f32 {
    ctx.animate_bool_with_time_and_easing(id, value, time, egui::emath::easing::cubic_out)
}

/// Плавное изменение числового значения (радиус ползунка, прогресс загрузки).
pub fn anim_value(ctx: &egui::Context, id: egui::Id, value: f32, time: f32) -> f32 {
    ctx.animate_value_with_time(id, value, time)
}

/// Анимация наведения для виджета: короткая и без лишних перерисовок после неё.
pub fn hover_t(ui: &Ui, id: egui::Id, hovered: bool) -> f32 {
    anim_bool(ui.ctx(), id.with("ym-hover"), hovered, 0.13)
}

/// Мягкое замедление в конце для самостоятельных анимаций (страницы, трек, панель).
pub fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// Белый рисунок на чёрном фоне → текстура «белый цвет + альфа-маска» (для тонирования).
fn mask_texture(ctx: &egui::Context, name: &str, png: &[u8]) -> Option<egui::TextureHandle> {
    let img = image::load_from_memory(png).ok()?.to_rgba8();
    let (w, h) = (img.width() as usize, img.height() as usize);
    if w == 0 || h == 0 {
        return None;
    }
    let mut rgba = vec![0u8; w * h * 4];
    for (i, p) in img.pixels().enumerate() {
        let lum = p[0].max(p[1]).max(p[2]);
        let o = i * 4;
        rgba[o] = 255;
        rgba[o + 1] = 255;
        rgba[o + 2] = 255;
        rgba[o + 3] = lum;
    }
    let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
    Some(ctx.load_texture(name, image, egui::TextureOptions::LINEAR))
}

/// Квадратная кнопка-иконка (прозрачная, с подсветкой при наведении).
pub fn icon_button(
    ui: &mut Ui,
    icons: &Icons,
    name: &str,
    size: f32,
    icon_size: f32,
    color: Color32,
    hover_bg: Color32,
    tooltip: &str,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let hov = hover_t(ui, resp.id, resp.hovered());
    if hov > 0.001 {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(10), theme::fade(hover_bg, hov));
    }
    let irect = Rect::from_center_size(rect.center(), Vec2::splat(icon_size));
    icons.draw(ui.painter(), name, irect, color);
    if tooltip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tooltip)
    }
}

/// Кнопка-иконка, нарисованная в абсолютной позиции (для ручной вёрстки панели).
pub fn paint_icon_button(
    ui: &mut Ui,
    icons: &Icons,
    id: egui::Id,
    center: Pos2,
    button_size: f32,
    icon_size: f32,
    icon: &str,
    color: Color32,
    hover_bg: Color32,
    tooltip: &str,
) -> Response {
    let rect = Rect::from_center_size(center, Vec2::splat(button_size));
    let resp = ui.interact(rect, id, Sense::click());
    let hov = hover_t(ui, id, resp.hovered());
    if hov > 0.001 {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(10), theme::fade(hover_bg, hov));
    }
    icons.draw(
        ui.painter(),
        icon,
        Rect::from_center_size(center, Vec2::splat(icon_size)),
        color,
    );
    if tooltip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tooltip)
    }
}

/// Круглая кнопка с заливкой (жёлтая Play/Пауза в плеере).
pub fn circle_icon_button(
    ui: &mut Ui,
    icons: &Icons,
    name: &str,
    diameter: f32,
    icon_size: f32,
    bg: Color32,
    fg: Color32,
    tooltip: &str,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(diameter), Sense::click());
    let hov = hover_t(ui, resp.id, resp.hovered());
    let press = anim_bool(
        ui.ctx(),
        resp.id.with("ym-press"),
        resp.is_pointer_button_down_on(),
        0.08,
    );
    let fill = theme::lerp(bg, theme::lighten(bg, 0.16), hov);
    let k = 1.0 - press * 0.035;
    ui.painter()
        .circle_filled(rect.center(), diameter * 0.5 * k, fill);
    let irect = Rect::from_center_size(rect.center(), Vec2::splat(icon_size * k));
    icons.draw(ui.painter(), name, irect, fg);
    if tooltip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tooltip)
    }
}

/// Ширина строки текста без переноса (для расчёта ширины центрируемых строк).
pub fn text_width(ui: &Ui, text: &str, font: egui::FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_string(), font, Color32::WHITE)
        .size()
        .x
}

/// Горизонтальная строка заданной ширины, выровненная по центру в родительской
/// вертикальной раскладке с `Align::Center`. Обычный `ui.horizontal` в такой
/// раскладке растягивается на всю доступную ширину и прижимает содержимое влево,
/// поэтому ширина группы (измеренная через [`text_width`] и размеры виджетов)
/// задаётся явно.
pub fn centered_row<R>(
    ui: &mut Ui,
    width: f32,
    height: f32,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> R {
    let width = width.clamp(0.0, ui.available_width());
    ui.allocate_ui_with_layout(
        Vec2::new(width, height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_width(width);
            add_contents(ui)
        },
    )
    .inner
}

/// Основная жёлтая кнопка в стиле Яндекс Музыки (чёрный текст на `#fed42a`).
pub fn primary_button(ui: &mut Ui, text: &str, accent: Color32) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), theme::font_medium(15.0), Color32::BLACK);
    let size = Vec2::new(galley.size().x + 36.0, 38.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let hov = hover_t(ui, resp.id, resp.hovered());
    let press = anim_bool(
        ui.ctx(),
        resp.id.with("ym-press"),
        resp.is_pointer_button_down_on(),
        0.08,
    );
    let fill = if resp.is_pointer_button_down_on() {
        theme::darken(accent, 0.08)
    } else {
        theme::lerp(accent, theme::lighten(accent, 0.18), hov)
    };
    let draw_rect = rect.shrink(press);
    ui.painter()
        .rect_filled(draw_rect, CornerRadius::same(10), fill);
    ui.painter().galley(
        Pos2::new(
            draw_rect.center().x - galley.size().x * 0.5,
            draw_rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        Color32::BLACK,
    );
    resp
}

/// Кнопка с иконкой и текстом (например, «▶ Слушать» в шапке плейлиста).
pub fn icon_text_button(
    ui: &mut Ui,
    icons: &Icons,
    icon: &str,
    text: &str,
    accent: Option<Color32>,
    pal: Palette,
) -> Response {
    let fg = match accent {
        Some(_) => Color32::BLACK,
        None => pal.text,
    };
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), theme::font_medium(14.5), fg);
    let icon_sz = 18.0;
    let gap = 8.0;
    let pad = 14.0;
    let size = Vec2::new(galley.size().x + icon_sz + gap + pad * 2.0, 38.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let hov = hover_t(ui, resp.id, resp.hovered());
    let press = anim_bool(
        ui.ctx(),
        resp.id.with("ym-press"),
        resp.is_pointer_button_down_on(),
        0.08,
    );
    let fill = match accent {
        Some(a) => {
            if resp.is_pointer_button_down_on() {
                theme::darken(a, 0.08)
            } else {
                theme::lerp(a, theme::lighten(a, 0.18), hov)
            }
        }
        None => {
            if resp.is_pointer_button_down_on() {
                pal.btn_pressed
            } else {
                theme::lerp(pal.btn, pal.btn_hover, hov)
            }
        }
    };
    let draw_rect = rect.shrink(press);
    ui.painter()
        .rect_filled(draw_rect, CornerRadius::same(10), fill);
    let icon_rect = Rect::from_center_size(
        Pos2::new(
            draw_rect.left() + pad + icon_sz * 0.5,
            draw_rect.center().y,
        ),
        Vec2::splat(icon_sz),
    );
    icons.draw(ui.painter(), icon, icon_rect, fg);
    ui.painter().galley(
        Pos2::new(
            draw_rect.left() + pad + icon_sz + gap,
            draw_rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        fg,
    );
    resp
}

/// Вращающийся индикатор загрузки (дуга на круглой кнопке Play).
pub fn paint_spinner(painter: &egui::Painter, center: Pos2, radius: f32, color: Color32, time: f32) {
    let start = time * 5.0;
    let mut pts = Vec::with_capacity(25);
    let steps = 24;
    for i in 0..=steps {
        let a = start + (i as f32 / steps as f32) * std::f32::consts::TAU * 0.72;
        pts.push(Pos2::new(
            center.x + a.cos() * radius,
            center.y + a.sin() * radius,
        ));
    }
    painter.add(egui::Shape::line(pts, Stroke::new(2.5_f32, color)));
}

/// Тонкая полоса перемотки в стиле Яндекс Музыки: белая заливка, кружок и
/// всплывающая подсказка со временем при наведении/перетаскивании.
pub fn seek_bar(
    ui: &mut Ui,
    width: f32,
    frac: f32,
    dragging: &mut Option<f32>,
    fill: Color32,
    pal: Palette,
    duration_secs: f64,
) -> Option<f32> {
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(width.max(60.0), 18.0), Sense::click_and_drag());
    let pointer = ui.ctx().pointer_hover_pos();
    let mut commit: Option<f32> = None;
    let mut hover_frac: Option<f32> = None;
    if rect.width() > 0.0 {
        if let Some(pos) = pointer {
            if rect.contains(pos) {
                hover_frac = Some(((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0));
            }
        }
    }
    if (resp.dragged() || resp.clicked()) && rect.width() > 0.0 {
        if let Some(pos) = resp.interact_pointer_pos() {
            let f = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
            *dragging = Some(f);
            hover_frac = Some(f);
        }
    }
    if resp.drag_stopped() || resp.clicked() {
        commit = Some(dragging.take().unwrap_or(frac.clamp(0.0, 1.0)));
    }
    let draw_frac = dragging.unwrap_or(frac).clamp(0.0, 1.0);
    let active = resp.hovered() || resp.dragged();
    let y = rect.center().y;
    let track = Rect::from_min_max(
        Pos2::new(rect.left(), y - 2.0),
        Pos2::new(rect.right(), y + 2.0),
    );
    let painter = ui.painter();
    let track_color = theme::mix(pal.player, pal.text, 0.18);
    painter.rect_filled(track, CornerRadius::same(2), track_color);
    let x = rect.left() + rect.width() * draw_frac;
    if draw_frac > 0.0 {
        let filled = Rect::from_min_max(track.min, Pos2::new(x, track.max.y));
        painter.rect_filled(filled, CornerRadius::same(2), fill);
    }
    let knob_target = if resp.dragged() {
        7.0
    } else if resp.hovered() {
        6.0
    } else {
        0.0
    };
    let knob_r = anim_value(ui.ctx(), resp.id.with("ym-knob"), knob_target, 0.12);
    if knob_r > 0.05 {
        painter.circle_filled(Pos2::new(x, y), knob_r, fill);
    }
    // Подсказка со временем под курсором/ползунком
    if active {
        if let Some(hf) = hover_frac {
            let secs = hf as f64 * duration_secs.max(0.0);
            let txt = crate::download::format_time(secs);
            let galley = painter.layout_no_wrap(txt, theme::font_medium(11.5), Color32::WHITE);
            let pad_x = 8.0;
            let h = 20.0;
            let w = galley.size().x + pad_x * 2.0;
            let cx = (rect.left() + rect.width() * hf)
                .clamp(rect.left() + w * 0.5, rect.right() - w * 0.5);
            let t_rect = Rect::from_center_size(Pos2::new(cx, rect.top() - 11.0), Vec2::new(w, h));
            painter.rect_filled(
                t_rect,
                CornerRadius::same(6),
                theme::mix(pal.card, pal.text, 0.16),
            );
            painter.galley(
                Pos2::new(
                    t_rect.left() + pad_x,
                    t_rect.center().y - galley.size().y * 0.5,
                ),
                galley,
                Color32::WHITE,
            );
        }
    }
    commit
}

/// Компактный слайдер громкости в том же стиле, что и полоса перемотки.
pub fn volume_slider(ui: &mut Ui, frac: f32, pal: Palette) -> Option<f32> {
    let width = 92.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 20.0), Sense::click_and_drag());
    let mut changed: Option<f32> = None;
    if (resp.dragged() || resp.clicked()) && rect.width() > 0.0 {
        if let Some(pos) = resp.interact_pointer_pos() {
            changed = Some(((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0));
        }
    }
    let draw_frac = changed.unwrap_or(frac).clamp(0.0, 1.0);
    let hovered = resp.hovered() || resp.dragged();
    let y = rect.center().y;
    let track = Rect::from_min_max(
        Pos2::new(rect.left(), y - 2.0),
        Pos2::new(rect.right(), y + 2.0),
    );
    let painter = ui.painter();
    let fill = pal.text;
    let track_color = theme::mix(pal.player, pal.text, 0.18);
    painter.rect_filled(track, CornerRadius::same(2), track_color);
    let x = rect.left() + rect.width() * draw_frac;
    if draw_frac > 0.0 {
        let filled = Rect::from_min_max(track.min, Pos2::new(x, track.max.y));
        painter.rect_filled(filled, CornerRadius::same(2), fill);
    }
    let target_r = if resp.dragged() {
        6.5
    } else if hovered {
        5.5
    } else {
        4.0
    };
    let r = anim_value(ui.ctx(), resp.id.with("ym-knob"), target_r, 0.12);
    painter.circle_filled(Pos2::new(x, y), r, fill);
    changed
}

/// Чип-переключатель (выбранный — жёлтый с чёрным текстом, как primary-кнопка).
pub fn chip(ui: &mut Ui, text: &str, selected: bool, accent: Color32, pal: Palette) -> Response {
    let font = theme::font_medium(14.0);
    let measured = ui
        .painter()
        .layout_no_wrap(text.to_string(), font.clone(), Color32::BLACK);
    let size = Vec2::new(measured.size().x + 28.0, 34.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let hov = hover_t(ui, resp.id, resp.hovered());
    let sel = anim_bool(ui.ctx(), resp.id.with("ym-sel"), selected, 0.16);
    let fg = theme::lerp(pal.text, Color32::BLACK, sel);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font, fg);
    let base = theme::lerp(pal.btn, pal.btn_hover, hov);
    let bg = theme::lerp(base, theme::lighten(accent, 0.08 * hov), sel);
    ui.painter().rect_filled(rect, CornerRadius::same(17), bg);
    ui.painter().galley(
        Pos2::new(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        fg,
    );
    resp
}

/// Кружок-свотч для выбора акцентного цвета.
pub fn color_swatch(ui: &mut Ui, color: Color32, selected: bool, size: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let c = rect.center();
    let hov = hover_t(ui, resp.id, resp.hovered());
    let sel = anim_bool(ui.ctx(), resp.id.with("ym-sel"), selected, 0.16);
    let painter = ui.painter();
    let ring = hov.max(sel);
    if ring > 0.001 {
        let ring_col = theme::lerp(theme::lighten(color, 0.3), color, sel);
        painter.circle_stroke(
            c,
            size * 0.5 - 1.0,
            Stroke::new(1.5 + 0.5 * sel, theme::fade(ring_col, ring)),
        );
    }
    painter.circle_filled(c, size * 0.5 - 3.0 - 1.5 * sel, color);
    resp
}

/// Маленькая плашка-бейдж (например, "E", "HQ", "Lossless").
pub fn pill(ui: &mut Ui, text: &str, bg: Color32, fg: Color32) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), theme::font_medium(11.0), fg);
    let pad_x = 7.0;
    let h = 20.0;
    let size = Vec2::new(galley.size().x + pad_x * 2.0, h);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    ui.painter().galley(
        Pos2::new(rect.left() + pad_x, rect.center().y - galley.size().y * 0.5),
        galley,
        fg,
    );
    resp
}

/// Заголовок раздела (YS Music Headline, как в официальном приложении).
pub fn section_title(ui: &mut Ui, text: &str, pal: &Palette) {
    ui.label(
        egui::RichText::new(text)
            .font(theme::font_headline(24.0))
            .color(pal.text),
    );
}

/// Крупный заголовок страницы.
pub fn page_title(ui: &mut Ui, text: &str, pal: &Palette) {
    ui.label(
        egui::RichText::new(text)
            .font(theme::font_headline(32.0))
            .color(pal.text),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centered_row_stays_centered_in_centered_column() {
        egui::__run_test_ui(|ui| {
            let panel_center = ui.available_rect_before_wrap().center().x;
            let mut row_center = 0.0;
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), 0.0),
                egui::Layout::top_down(egui::Align::Center),
                |ui| {
                    // Внутри top_down(Align::Center) обычный ui.horizontal растягивается
                    // на всю ширину (содержимое слева), а centered_row должен остаться
                    // по центру колонки.
                    row_center = centered_row(ui, 120.0, 24.0, |ui| {
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::new(120.0, 24.0), Sense::hover());
                        rect.center().x
                    });
                },
            );
            assert!(
                (row_center - panel_center).abs() <= 1.0,
                "row_center={row_center}, panel_center={panel_center}"
            );
        });
    }

    #[test]
    fn centered_row_clamps_width_to_available() {
        egui::__run_test_ui(|ui| {
            let avail = ui.available_width();
            let got = centered_row(ui, avail + 500.0, 20.0, |ui| ui.available_width());
            assert!(got <= avail + 0.5, "got={got}, avail={avail}");
            assert!(got >= avail - 0.5, "got={got}, avail={avail}");
        });
    }
}
