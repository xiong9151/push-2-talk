//! Markdown rendering for assistant replies.
//!
//! Uses `egui_commonmark` (GFM tables, task lists, strikethrough and
//! `better_syntax_highlighting` code blocks) with palette overrides that match
//! the light / dark PushToTalk paper & ink design.

use std::cell::RefCell;

use egui::{Color32, FontFamily, FontId, TextStyle, Ui};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};

thread_local! {
    /// `CommonMarkCache` keeps parsed viewers / images / resources per thread.
    /// The UI runs on one thread, and re-creating the cache every frame is
    /// expensive because it loads syntect's default syntax & theme sets.
    static COMMONMARK_CACHE: RefCell<CommonMarkCache> =
        RefCell::new(CommonMarkCache::default());
}

/// Render `text` as Markdown into `ui`.
///
/// `dark` selects the palette; it is applied through a scoped `Ui` style so the
/// rest of the panel is unaffected.
pub fn show_markdown(ui: &mut Ui, text: &str, dark: bool) {
    if text.trim().is_empty() {
        return;
    }

    let (text_color, weak_color, link_color, code_bg) = if dark {
        (
            Color32::from_rgb(0xE8, 0xE6, 0xDC),
            Color32::from_rgb(0x99, 0x97, 0x90),
            Color32::from_rgb(0x6A, 0x9B, 0xCC),
            Color32::from_rgb(0x2A, 0x2A, 0x28),
        )
    } else {
        (
            Color32::from_rgb(0x14, 0x14, 0x13),
            Color32::from_rgb(0x78, 0x71, 0x6C),
            Color32::from_rgb(0x6A, 0x9B, 0xCC),
            Color32::from_rgb(0xF5, 0xF4, 0xF0),
        )
    };

    let mut style = (**ui.style()).clone();
    let mut visuals = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.override_text_color = Some(text_color);
    visuals.weak_text_color = Some(weak_color);
    visuals.hyperlink_color = link_color;
    visuals.extreme_bg_color = code_bg;
    visuals.code.bg_color = code_bg;
    visuals.code.text_color = Some(text_color);
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(217, 119, 87, 80);
    visuals.selection.stroke = egui::Stroke::new(1.0, text_color);
    style.visuals = visuals;

    // Compact typography for the result panel while preserving whatever CJK
    // font families `ui::mod` / `theme` installed globally.
    const SIZES: [(TextStyle, f32); 5] = [
        (TextStyle::Small, 11.0),
        (TextStyle::Body, 13.0),
        (TextStyle::Monospace, 12.0),
        (TextStyle::Button, 13.0),
        (TextStyle::Heading, 17.0),
    ];
    for (text_style, size) in SIZES {
        if let Some(font) = style.text_styles.get_mut(&text_style) {
            font.size = size;
        } else {
            style
                .text_styles
                .insert(text_style, FontId::new(size, FontFamily::Proportional));
        }
    }
    // A little tighter than egui's default spacing; CSS paragraphs were 8px.
    style.spacing.item_spacing = egui::vec2(4.0, 4.0);

    ui.scope(|ui| {
        ui.set_style(style);
        COMMONMARK_CACHE.with(|cache| {
            if let Ok(mut cache) = cache.try_borrow_mut() {
                CommonMarkViewer::new().show(ui, &mut cache, text);
            } else {
                // Re-entrant call (should never happen): plain fallback.
                let color = if dark {
                    Color32::from_rgb(0xE8, 0xE6, 0xDC)
                } else {
                    Color32::from_rgb(0x14, 0x14, 0x13)
                };
                ui.label(egui::RichText::new(text).color(color));
            }
        });
    });
}