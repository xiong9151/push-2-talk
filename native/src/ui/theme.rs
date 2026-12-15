//! Design tokens and global egui style for the paper ("朱砂") theme.
//!
//! Colors mirror the old React frontend CSS variables:
//! ink `#141413`, paper `#FAF9F5`, sand `#E8E6DC`, panel `#F3F1E8`,
//! crail `#D97757`, steel `#6A9BCC`, sage `#788C5D`.

use std::sync::Arc;

use egui::style::WidgetVisuals;
use egui::{
    Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Id, Margin, Shadow,
    Stroke, TextStyle, Visuals,
};

// ==================== Palette ====================

pub const INK: Color32 = Color32::from_rgb(0x14, 0x14, 0x13);
pub const PAPER: Color32 = Color32::from_rgb(0xFA, 0xF9, 0xF5);
pub const SAND: Color32 = Color32::from_rgb(0xE8, 0xE6, 0xDC);
pub const STONE_DARK: Color32 = Color32::from_rgb(0xB0, 0xAE, 0xA5);
pub const PANEL: Color32 = Color32::from_rgb(0xF3, 0xF1, 0xE8);
pub const CRAIL: Color32 = Color32::from_rgb(0xD9, 0x77, 0x57);
pub const STEEL: Color32 = Color32::from_rgb(0x6A, 0x9B, 0xCC);
pub const SAGE: Color32 = Color32::from_rgb(0x78, 0x8C, 0x5D);

pub const WHITE: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);
pub const MUTED_TEXT: Color32 = Color32::from_rgb(0x7A, 0x77, 0x6E);
pub const FAINT_TEXT: Color32 = Color32::from_rgb(0x9C, 0x99, 0x90);

// Status colors (slightly muted to sit well on paper).
pub const RED: Color32 = Color32::from_rgb(0xC0, 0x39, 0x2B);
pub const RED_BG: Color32 = Color32::from_rgb(0xFD, 0xEC, 0xEA);
pub const RED_BORDER: Color32 = Color32::from_rgb(0xF5, 0xC2, 0xBC);
pub const GREEN: Color32 = Color32::from_rgb(0x3F, 0x7D, 0x4F);
pub const GREEN_BG: Color32 = Color32::from_rgb(0xEC, 0xF5, 0xEE);
pub const GREEN_BORDER: Color32 = Color32::from_rgb(0xC2, 0xDF, 0xC8);
pub const AMBER: Color32 = Color32::from_rgb(0xA8, 0x6A, 0x14);
pub const AMBER_BG: Color32 = Color32::from_rgb(0xFC, 0xF2, 0xE0);
pub const AMBER_BORDER: Color32 = Color32::from_rgb(0xF0, 0xD8, 0xAD);
pub const VIOLET: Color32 = Color32::from_rgb(0x7C, 0x5C, 0xB8);
pub const VIOLET_BG: Color32 = Color32::from_rgb(0xF1, 0xEB, 0xFA);

/// Convert to a translucent color (alpha is applied against the background).
pub fn alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

/// Blend a color toward white; `t` in 0.0..=1.0 (0 = original, 1 = white).
pub fn lighten(c: Color32, t: f32) -> Color32 {
    let f = |v: u8| -> u8 {
        (v as f32 + (255.0 - v as f32) * t.clamp(0.0, 1.0)).round() as u8
    };
    Color32::from_rgb(f(c.r()), f(c.g()), f(c.b()))
}

/// Blend a color toward ink; `t` in 0.0..=1.0.
pub fn darken(c: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let f = |v: u8, target: u8| -> u8 {
        (v as f32 + (target as f32 - v as f32) * t).round() as u8
    };
    Color32::from_rgb(f(c.r(), INK.r()), f(c.g(), INK.g()), f(c.b(), INK.b()))
}

/// Standard card frame: white fill, sand border, rounded 16.
pub fn card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(WHITE)
        .stroke(Stroke::new(1.0, SAND))
        .corner_radius(CornerRadius::same(16))
        .inner_margin(Margin::same(20))
}

/// Inner panel frame: paper fill, sand border, rounded 12.
pub fn panel_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(PAPER)
        .stroke(Stroke::new(1.0, SAND))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 12))
}

/// Modal frame: white fill, sand border, rounded 16, soft shadow.
pub fn modal_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(WHITE)
        .stroke(Stroke::new(1.0, SAND))
        .corner_radius(CornerRadius::same(16))
        .inner_margin(Margin::same(24))
        .shadow(Shadow {
            offset: [0, 10],
            blur: 36,
            spread: 0,
            color: Color32::from_black_alpha(46),
        })
}

// ==================== Install ====================

const THEME_INSTALLED_ID: &str = "ptt_theme_installed_v1";

/// Install fonts + visuals. Idempotent (per egui context).
pub fn install(ctx: &egui::Context) {
    let id = Id::unique(THEME_INSTALLED_ID);
    let already = ctx.data(|d| d.get_temp::<bool>(id).unwrap_or(false));
    if already {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(id, true));

    install_fonts(ctx);
    ctx.set_theme(egui::ThemePreference::Light);

    let visuals = build_visuals();

    ctx.all_styles_mut(|style| {
        style.visuals = visuals.clone();
        let text_styles = [
            (TextStyle::Heading, FontId::new(22.0, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(14.0, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(13.5, FontFamily::Proportional)),
            (TextStyle::Small, FontId::new(11.5, FontFamily::Proportional)),
            (TextStyle::Monospace, FontId::new(12.5, FontFamily::Monospace)),
        ];
        for (style_name, font) in text_styles {
            style.text_styles.insert(style_name, font);
        }
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.interact_size = egui::vec2(36.0, 32.0);
        style.spacing.window_margin = Margin::same(16);
        style.spacing.menu_margin = Margin::same(8);
        style.spacing.combo_width = 220.0;
        style.spacing.text_edit_width = 240.0;
        style.spacing.extra_text_line_spacing = 2.0;
        style.visuals = visuals.clone();
    });
    ctx.set_visuals(visuals);
}

fn build_visuals() -> Visuals {
    let mut v = Visuals::light();
    v.dark_mode = false;
    v.override_text_color = None;

    v.panel_fill = PAPER;
    v.window_fill = WHITE;
    v.window_stroke = Stroke::new(1.0, SAND);
    v.window_corner_radius = CornerRadius::same(14);
    v.window_shadow = Shadow {
        offset: [0, 8],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(34),
    };
    v.popup_shadow = Shadow {
        offset: [0, 6],
        blur: 20,
        spread: 0,
        color: Color32::from_black_alpha(28),
    };
    v.menu_corner_radius = CornerRadius::same(10);
    v.extreme_bg_color = WHITE;
    v.text_edit_bg_color = Some(WHITE);
    v.faint_bg_color = PANEL;
    v.hyperlink_color = STEEL;
    v.warn_fg_color = AMBER;
    v.error_fg_color = RED;
    v.selection.bg_fill = alpha(CRAIL, 72);
    v.selection.stroke = Stroke::new(1.0, CRAIL);
    v.weak_text_alpha = 0.65;

    let widget = |fill: Color32, stroke: Stroke, fg: Color32| WidgetVisuals {
        bg_fill: fill,
        weak_bg_fill: fill,
        bg_stroke: stroke,
        fg_stroke: Stroke::new(1.0, fg),
        corner_radius: CornerRadius::same(10),
        expansion: 0.0,
    };

    v.widgets.noninteractive = WidgetVisuals {
        bg_fill: PAPER,
        weak_bg_fill: PAPER,
        bg_stroke: Stroke::new(1.0, SAND),
        fg_stroke: Stroke::new(1.0, INK),
        corner_radius: CornerRadius::same(8),
        expansion: 0.0,
    };
    v.widgets.inactive = widget(WHITE, Stroke::new(1.0, SAND), INK);
    v.widgets.hovered = widget(PANEL, Stroke::new(1.0, STONE_DARK), INK);
    v.widgets.active = widget(SAND, Stroke::new(1.0, STONE_DARK), INK);
    v.widgets.open = widget(WHITE, Stroke::new(1.0, SAND), INK);

    v
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    let load = |candidates: &[(&str, u32)]| -> Option<FontData> {
        for (path, face_index) in candidates {
            if let Ok(bytes) = std::fs::read(path) {
                if !bytes.is_empty() {
                    return Some(FontData::from_blob(Arc::new(bytes), *face_index));
                }
            }
        }
        None
    };

    // 与 VS Code（Windows 默认设置）保持一致：
    // - UI/正文字体：Segoe UI（拉丁） + 微软雅黑（中文回退）
    // - 等宽字体：Consolas（代码/密钥等） + 微软雅黑（中文回退）
    if let Some(font) = load(&[
        ("C:\\Windows\\Fonts\\segoeui.ttf", 0),
        ("C:\\Windows\\Fonts\\msyh.ttf", 0),
    ]) {
        fonts
            .font_data
            .insert("ptt-ui-latin".to_string(), Arc::new(font));
    }
    if let Some(font) = load(&[
        ("C:\\Windows\\Fonts\\msyh.ttc", 0),
        ("C:\\Windows\\Fonts\\msyh.ttf", 0),
        ("C:\\Windows\\Fonts\\Deng.ttf", 0),
    ]) {
        fonts
            .font_data
            .insert("ptt-ui-cjk".to_string(), Arc::new(font));
    }
    if let Some(font) = load(&[
        ("C:\\Windows\\Fonts\\consola.ttf", 0),
        ("C:\\Windows\\Fonts\\CascadiaMono.ttf", 0),
        ("C:\\Windows\\Fonts\\msyh.ttc", 0),
    ]) {
        fonts
            .font_data
            .insert("ptt-mono-latin".to_string(), Arc::new(font));
    }

    if let Some(family) = fonts.families.get_mut(&FontFamily::Proportional) {
        let mut insert_at = 0usize;
        if fonts.font_data.contains_key("ptt-ui-latin") {
            family.insert(insert_at, "ptt-ui-latin".to_string());
            insert_at += 1;
        }
        if fonts.font_data.contains_key("ptt-ui-cjk") {
            family.insert(insert_at, "ptt-ui-cjk".to_string());
        }
    }
    if let Some(family) = fonts.families.get_mut(&FontFamily::Monospace) {
        let mut insert_at = 0usize;
        if fonts.font_data.contains_key("ptt-mono-latin") {
            family.insert(insert_at, "ptt-mono-latin".to_string());
            insert_at += 1;
        }
        if fonts.font_data.contains_key("ptt-ui-cjk") {
            family.insert(insert_at, "ptt-ui-cjk".to_string());
        }
    }

    ctx.set_fonts(fonts);
}
