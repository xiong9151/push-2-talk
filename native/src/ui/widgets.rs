//! Reusable widgets and visual helpers built on the paper theme.

use egui::{
    Align, Align2, Button, Color32, ComboBox, Context, CornerRadius, FontId, Frame, Id, InnerResponse,
    Label, Layout, Margin, Order, Response, RichText, ScrollArea, Sense, Shadow, Spinner, Stroke,
    StrokeKind, TextEdit, TextStyle, Ui, Vec2,
};

use crate::ui::theme::{self, *};

// ==================== Tones ====================

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Info,
    Success,
    Warning,
    Error,
}

impl Tone {
    pub fn colors(self) -> (Color32, Color32, Color32) {
        match self {
            Tone::Info => (STEEL, alpha(STEEL, 22), alpha(STEEL, 70)),
            Tone::Success => (SAGE, alpha(SAGE, 22), alpha(SAGE, 70)),
            Tone::Warning => (AMBER, AMBER_BG, AMBER_BORDER),
            Tone::Error => (RED, RED_BG, RED_BORDER),
        }
    }
}

// ==================== Buttons ====================

pub fn primary_button(ui: &mut Ui, text: &str, enabled: bool) -> bool {
    let button = Button::new(RichText::new(text).color(WHITE).strong().size(13.5))
        .fill(CRAIL)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(10))
        .min_size(Vec2::new(0.0, 34.0));
    ui.add_enabled(enabled, button).clicked()
}

pub fn dark_button(ui: &mut Ui, text: &str, enabled: bool) -> bool {
    let button = Button::new(RichText::new(text).color(WHITE).strong().size(13.5))
        .fill(INK)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(10))
        .min_size(Vec2::new(0.0, 34.0));
    ui.add_enabled(enabled, button).clicked()
}

pub fn secondary_button(ui: &mut Ui, text: &str, enabled: bool) -> bool {
    let button = Button::new(RichText::new(text).color(INK).strong().size(13.0))
        .fill(WHITE)
        .stroke(Stroke::new(1.0, SAND))
        .corner_radius(CornerRadius::same(10))
        .min_size(Vec2::new(0.0, 32.0));
    ui.add_enabled(enabled, button).clicked()
}

pub fn small_button(ui: &mut Ui, text: &str, enabled: bool) -> bool {
    let button = Button::new(RichText::new(text).color(INK).size(12.0))
        .fill(WHITE)
        .stroke(Stroke::new(1.0, SAND))
        .corner_radius(CornerRadius::same(8))
        .min_size(Vec2::new(0.0, 26.0));
    ui.add_enabled(enabled, button).clicked()
}

pub fn danger_button(ui: &mut Ui, text: &str, enabled: bool) -> bool {
    let button = Button::new(RichText::new(text).color(RED).strong().size(13.0))
        .fill(RED_BG)
        .stroke(Stroke::new(1.0, RED_BORDER))
        .corner_radius(CornerRadius::same(10))
        .min_size(Vec2::new(0.0, 32.0));
    ui.add_enabled(enabled, button).clicked()
}

pub fn danger_small_button(ui: &mut Ui, text: &str, enabled: bool) -> bool {
    let button = Button::new(RichText::new(text).color(RED).size(12.0))
        .fill(RED_BG)
        .stroke(Stroke::new(1.0, RED_BORDER))
        .corner_radius(CornerRadius::same(8))
        .min_size(Vec2::new(0.0, 26.0));
    ui.add_enabled(enabled, button).clicked()
}

pub fn link_button(ui: &mut Ui, text: &str, enabled: bool) -> bool {
    let button = Button::new(RichText::new(text).color(STEEL).strong().size(12.0)).frame(false);
    ui.add_enabled(enabled, button).clicked()
}

/// Small square glyph button (e.g. "×", "＋", "改"). Returns true when clicked.
pub fn glyph_button(ui: &mut Ui, glyph: &str, tip: &str, enabled: bool) -> bool {
    let button = Button::new(RichText::new(glyph).size(12.5).color(MUTED_TEXT))
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(6))
        .min_size(Vec2::new(24.0, 24.0));
    let resp = ui.add_enabled(enabled, button);
    let resp = if tip.is_empty() { resp } else { resp.on_hover_text(tip) };
    resp.clicked()
}

// ==================== Toggle / segmented ====================

/// Custom iOS-style switch. Returns a response whose `.clicked()` signals a change.
pub fn toggle(ui: &mut Ui, checked: bool, accent: Color32, enabled: bool) -> Response {
    let size = Vec2::new(40.0, 22.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let ctx = ui.ctx().clone();
    let hovered = response.hovered() && enabled;
    let t = ctx.animate_bool_with_time(response.id.with("anim"), checked, 0.12);
    let track_color = if checked {
        accent
    } else if hovered {
        STONE_DARK
    } else {
        SAND
    };
    let track_color = if enabled {
        track_color
    } else {
        alpha(track_color, 110)
    };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(11), track_color);
    let knob_x = egui::lerp((rect.left() + 11.0)..=(rect.right() - 11.0), t);
    let center = egui::pos2(knob_x, rect.center().y);
    painter.circle_filled(center, 8.5, alpha(INK, 30));
    painter.circle_filled(egui::pos2(knob_x, rect.center().y - 0.5), 8.0, WHITE);
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

/// Segmented control. Returns true if selection changed.
pub fn segmented<T: PartialEq + Clone>(
    ui: &mut Ui,
    current: &mut T,
    options: &[(T, &str)],
    accent: Color32,
    enabled: bool,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        for (value, label) in options {
            let selected = *value == *current;
            let fill = if selected { accent } else { WHITE };
            let fg = if selected { WHITE } else if enabled { INK } else { MUTED_TEXT };
            let button = Button::new(RichText::new(*label).color(fg).strong().size(12.5))
                .fill(fill)
                .stroke(if selected {
                    Stroke::NONE
                } else {
                    Stroke::new(1.0, SAND)
                })
                .corner_radius(CornerRadius::same(9))
                .min_size(Vec2::new(60.0, 30.0));
            if ui.add_enabled(enabled, button).clicked() && !selected {
                *current = value.clone();
                changed = true;
            }
        }
    });
    changed
}

/// Small custom checkbox (16px). Returns true if clicked (caller toggles value).
pub fn mini_check(ui: &mut Ui, checked: bool, accent: Color32, enabled: bool) -> bool {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(17.0), sense);
    let painter = ui.painter();
    if checked {
        painter.rect_filled(rect, CornerRadius::same(5), accent);
        let c = rect.center();
        let stroke = Stroke::new(1.8, WHITE);
        painter.line_segment(
            [egui::pos2(c.x - 3.8, c.y + 0.2), egui::pos2(c.x - 1.0, c.y + 3.0)],
            stroke,
        );
        painter.line_segment(
            [egui::pos2(c.x - 1.0, c.y + 3.0), egui::pos2(c.x + 4.0, c.y - 3.0)],
            stroke,
        );
    } else {
        painter.rect(
            rect,
            CornerRadius::same(5),
            WHITE,
            Stroke::new(1.0, if resp.hovered() && enabled { STONE_DARK } else { SAND }),
            egui::StrokeKind::Inside,
        );
    }
    if resp.hovered() && enabled {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

pub fn checkbox(ui: &mut Ui, checked: &mut bool, label: &str, enabled: bool) -> bool {
    ui.add_enabled(enabled, egui::Checkbox::new(checked, label)).changed()
}

// ==================== Inputs ====================

pub fn text_input(ui: &mut Ui, id_salt: &str, value: &mut String, hint: &str, enabled: bool) -> Response {
    let edit = TextEdit::singleline(value)
        .id_salt(id_salt)
        .hint_text(hint)
        .desired_width(f32::INFINITY);
    ui.add_enabled(enabled, edit)
}

pub fn text_area(
    ui: &mut Ui,
    id_salt: &str,
    value: &mut String,
    hint: &str,
    rows: usize,
    mono: bool,
    enabled: bool,
) -> Response {
    let font = if mono {
        FontId::monospace(12.5)
    } else {
        FontId::proportional(13.5)
    };
    let edit = TextEdit::multiline(value)
        .id_salt(id_salt)
        .hint_text(hint)
        .desired_rows(rows)
        .desired_width(f32::INFINITY)
        .font(font);
    ui.add_enabled(enabled, edit)
}

/// Password-style input with a show/hide toggle. Returns the edit response.
pub fn api_key_input(
    ui: &mut Ui,
    id_salt: &str,
    value: &mut String,
    show: &mut bool,
    hint: &str,
    enabled: bool,
) -> Response {
    let mut resp_out = None;
    ui.horizontal(|ui| {
        let toggle_w = 46.0;
        let edit_w = (ui.available_width() - toggle_w - 6.0).max(80.0);
        let edit = TextEdit::singleline(value)
            .id_salt(id_salt)
            .hint_text(hint)
            .password(!*show)
            .desired_width(edit_w);
        let resp = ui.add_enabled(enabled, edit);
        let toggle = Button::new(RichText::new(if *show { "隐藏" } else { "显示" }).size(11.5).color(MUTED_TEXT))
            .fill(WHITE)
            .stroke(Stroke::new(1.0, SAND))
            .corner_radius(CornerRadius::same(8))
            .min_size(Vec2::new(toggle_w, 30.0));
        if ui.add(toggle).clicked() {
            *show = !*show;
        }
        resp_out = Some(resp);
    });
    resp_out.unwrap_or_else(|| ui.interact(egui::Rect::NOTHING, Id::unique(("missing", id_salt)), Sense::hover()))
}

/// ComboBox select. Returns true if selection changed.
pub fn select<T: PartialEq + Clone>(
    ui: &mut Ui,
    id_salt: &str,
    current: &mut T,
    options: &[(T, String)],
    width: f32,
    enabled: bool,
) -> bool {
    let mut changed = false;
    let selected_label = options
        .iter()
        .find(|(v, _)| v == current)
        .map(|(_, label)| label.clone())
        .unwrap_or_default();
    ui.add_enabled_ui(enabled, |ui| {
        ComboBox::from_id_salt(id_salt)
            .width(width)
            .selected_text(RichText::new(selected_label).size(13.0).color(if enabled { INK } else { MUTED_TEXT }))
            .show_ui(ui, |ui| {
                for (value, label) in options {
                    let selected = *value == *current;
                    if ui.selectable_label(selected, label).clicked() && !selected {
                        *current = value.clone();
                        changed = true;
                    }
                }
            });
    });
    changed
}

// ==================== Badges & labels ====================

/// Wrap-aware pill widget: uses `allocate_exact_size` (wrap-aware in egui 0.38)
/// instead of `Frame::show` (which calls `allocate_rect` and therefore never wraps
/// inside `horizontal_wrapped`, causing cards to overflow their containers).
pub fn pill_stroked(
    ui: &mut Ui,
    text: &str,
    fg: Color32,
    bg: Color32,
    stroke: Option<Stroke>,
    font_size: f32,
    pad: Vec2,
    corner_radius: u8,
) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), FontId::proportional(font_size), fg);
    let size = galley.size() + pad * 2.0;
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(corner_radius), bg);
    if let Some(stroke) = stroke {
        painter.rect_stroke(rect, CornerRadius::same(corner_radius), stroke, StrokeKind::Inside);
    }
    painter.galley(rect.min + pad, galley, fg);
    response
}

pub fn badge(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) -> Response {
    pill_stroked(
        ui,
        text,
        fg,
        bg,
        None,
        10.5,
        Vec2::new(6.0, 2.0),
        6,
    )
}

pub fn kbd(ui: &mut Ui, text: &str) {
    // wrap-aware: allocate_exact_size participates in horizontal_wrapped layout
    let galley = ui.painter().layout_no_wrap(
        text.to_string(),
        FontId::monospace(11.0),
        INK,
    );
    let pad = Vec2::new(6.0, 3.0);
    let (rect, _) = ui.allocate_exact_size(galley.size() + pad * 2.0, Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(6), PANEL);
    painter.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0, SAND),
        StrokeKind::Inside,
    );
    painter.galley(rect.min + pad, galley, INK);
}

pub fn section_label(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(11.5).strong().color(FAINT_TEXT));
}

pub fn page_title(ui: &mut Ui, title: &str, subtitle: &str) {
    ui.label(RichText::new(title).size(20.0).strong().color(INK));
    if !subtitle.is_empty() {
        ui.label(RichText::new(subtitle).size(12.0).color(FAINT_TEXT));
    }
}

/// Red pulsing-style dot (static) used for update indicators.
pub fn red_dot(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
    let c = rect.center();
    ui.painter().circle_filled(c, 5.5, alpha(RED, 60));
    ui.painter().circle_filled(c, 3.5, RED);
}

// ==================== Layout helpers ====================

pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
    theme::card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui)
    })
}

pub fn panel_card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
    theme::panel_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui)
    })
}

pub fn banner(ui: &mut Ui, tone: Tone, text: &str, loading: bool) {
    let (fg, bg, border) = tone.colors();
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if loading {
                    ui.add(Spinner::new().size(12.0).color(fg));
                } else {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                    ui.painter().circle_filled(rect.center(), 3.5, fg);
                }
                ui.add(Label::new(RichText::new(text).size(12.0).color(INK)).wrap());
            });
        });
}

pub fn error_banner_with_close(ui: &mut Ui, text: &str) -> bool {
    let mut dismiss = false;
    Frame::new()
        .fill(RED_BG)
        .stroke(Stroke::new(1.0, RED_BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("!").size(13.0).strong().color(RED));
                ui.add(Label::new(RichText::new(text).size(12.0).color(RED)).wrap());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if glyph_button(ui, "×", "关闭", true) {
                        dismiss = true;
                    }
                });
            });
        });
    dismiss
}

/// Standard settings row: title + subtitle on the left, control on the right.
/// The closure receives a right-to-left UI (first widget added appears rightmost).
pub fn setting_row<R>(
    ui: &mut Ui,
    title: &str,
    subtitle: &str,
    add_control: impl FnOnce(&mut Ui) -> R,
) -> R {
    Frame::new()
        .fill(PAPER)
        .stroke(Stroke::new(1.0, SAND))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(title).size(13.5).strong().color(INK));
                    if !subtitle.is_empty() {
                        ui.label(RichText::new(subtitle).size(11.0).color(FAINT_TEXT));
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    add_control(ui)
                })
                .inner
            })
            .inner
        })
        .inner
}

/// Vertical divider drawn as a thin line spanning available height (approx).
pub fn vline(ui: &mut Ui, height: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(1.0, height), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::ZERO, SAND);
}

pub fn hline(ui: &mut Ui) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 1.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::ZERO, SAND);
}

/// Read-only scrollable text box (paper background, sand border).
pub fn scroll_text_box(
    ui: &mut Ui,
    id_salt: &str,
    text: &str,
    max_height: f32,
    mono: bool,
    min_height: f32,
) {
    Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(1.0, SAND))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ScrollArea::vertical()
                .id_salt(id_salt)
                .max_height(max_height)
                .min_scrolled_height(min_height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let mut rich = RichText::new(text).size(13.0).color(INK);
                    if mono {
                        rich = rich.font(FontId::monospace(12.5));
                    }
                    ui.add(Label::new(rich).wrap());
                });
        });
}

/// A clickable card used for link tiles / empty drop areas.
pub fn clickable_card<R>(
    ui: &mut Ui,
    enabled: bool,
    add: impl FnOnce(&mut Ui) -> R,
) -> (Response, R) {
    let out = Frame::new()
        .fill(PAPER)
        .stroke(Stroke::new(1.0, SAND))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        });
    let response = if enabled {
        out.response.interact(Sense::click())
    } else {
        out.response
    };
    if response.hovered() && enabled {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    (response, out.inner)
}

// ==================== Modal ====================

/// Show a centered modal. Returns `(content_result, backdrop_clicked)`.
pub fn modal<R>(
    ctx: &Context,
    id: &str,
    title: &str,
    width: f32,
    add: impl FnOnce(&mut Ui) -> R,
) -> (R, bool) {
    let response = egui::Modal::new(Id::unique(id))
        .frame(theme::modal_frame())
        .backdrop_color(Color32::from_black_alpha(90))
        .show(ctx, |ui| {
            ui.set_width(width);
            ui.label(RichText::new(title).size(17.0).strong().color(INK));
            ui.add_space(10.0);
            add(ui)
        });
    (response.inner, response.backdrop_response.clicked())
}

// ==================== Toasts ====================

pub fn toast_pill(
    ctx: &Context,
    id: &str,
    anchor: Align2,
    offset: [f32; 2],
    text: &str,
    fg: Color32,
    bg: Color32,
    stroke: Stroke,
) {
    egui::Area::new(Id::unique(id))
        .anchor(anchor, Vec2::new(offset[0], offset[1]))
        .order(Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            Frame::new()
                .fill(bg)
                .stroke(stroke)
                .corner_radius(CornerRadius::same(20))
                .inner_margin(Margin::symmetric(14, 8))
                .shadow(Shadow {
                    offset: [0, 4],
                    blur: 18,
                    spread: 0,
                    color: Color32::from_black_alpha(30),
                })
                .show(ui, |ui| {
                    ui.set_max_width(420.0);
                    ui.add(Label::new(RichText::new(text).size(12.5).color(fg).strong()).wrap());
                });
        });
}

/// Wraps text to a single line with truncation to `max_chars`.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

/// Format an integer with thousand separators (1234567 -> "1,234,567").
pub fn format_number(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out.chars().rev().collect()
}

/// Paint a tiny activity spinner inline (egui Spinner as widget).
pub fn spinner(ui: &mut Ui, color: Color32) {
    ui.add(Spinner::new().size(13.0).color(color));
}

/// Default text style lookups (used to keep sizes consistent).
pub fn small_text(_ui: &Ui) -> TextStyle {
    TextStyle::Small
}
/// Simple word chip (wrap-aware). Returns its Response; use `.clicked()` etc.
pub fn word_chip(ui: &mut Ui, word: &str) -> Response {
    pill_stroked(
        ui,
        word,
        crate::ui::theme::INK,
        crate::ui::theme::PANEL,
        Some(Stroke::new(1.0, crate::ui::theme::SAND)),
        11.5,
        Vec2::new(8.0, 4.0),
        8,
    )
}
