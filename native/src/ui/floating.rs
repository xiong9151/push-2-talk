//! Native egui floating windows:
//! - [`OverlayState`]: dictation / assistant recording overlay + multi-result picker.
//! - [`NotificationState`]: vocabulary-learning suggestion toasts.
//! - [`ResultPanelState`]: AI assistant multi-turn result panel with Markdown.
//!
//! `ui/mod.rs` owns the viewports (frameless / transparent / always-on-top) and
//! calls `show(ui, &core)` only while `is_visible()` returns `true`.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::text::Galley;
use egui::{
    pos2, vec2, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Frame, Id, Key, Label,
    Layout, Margin, Modifiers, Painter, Pos2, Rect, Response, RichText, ScrollArea, Sense, Stroke,
    StrokeKind, Ui, Vec2,
};

use crate::app::Core;
use crate::events::AppEvent;
use crate::learning::coordinator::LearningSuggestion;
use crate::types::{
    ConversationStatePayload, ConversationTurnPayload, PresetProgressEvent, TranscriptionResultItem,
    TurnCompletePayload, TurnPendingPayload,
};

// ============================================================================
// Palette
// ============================================================================

const CRAIL: Color32 = Color32::from_rgb(0xD9, 0x77, 0x57);
const CRAIL_HOVER: Color32 = Color32::from_rgb(0xE2, 0x87, 0x69);
const CRAIL_DEEP: Color32 = Color32::from_rgb(0xC0, 0x5F, 0x3F);
const CRAIL_DARK_HOVER: Color32 = Color32::from_rgb(0xF0, 0x9A, 0x7E);
const CRAIL_LIGHT: Color32 = Color32::from_rgb(0xE6, 0x8A, 0x6E);
const SAGE: Color32 = Color32::from_rgb(0x78, 0x8C, 0x5D);
const SAGE_DEEP: Color32 = Color32::from_rgb(0x5F, 0x7A, 0x4D);
const SAGE_LIGHT: Color32 = Color32::from_rgb(0x9C, 0xAD, 0x85);
const SAGE_LIGHT_HOVER: Color32 = Color32::from_rgb(0xAC, 0xBD, 0x95);
const INK: Color32 = Color32::from_rgb(0x14, 0x14, 0x13);
const PAPER: Color32 = Color32::from_rgb(0xFA, 0xF9, 0xF5);
const SAND: Color32 = Color32::from_rgb(0xE8, 0xE6, 0xDC);
const STONE_DARK: Color32 = Color32::from_rgb(0xB0, 0xAE, 0xA5);
const STONE_500: Color32 = Color32::from_rgb(0x78, 0x71, 0x6C);
const STONE_300: Color32 = Color32::from_rgb(0xD6, 0xD3, 0xD1);
const DARK_BG: Color32 = Color32::from_rgb(0x14, 0x14, 0x13);
const DARK_HEADER: Color32 = Color32::from_rgb(0x1E, 0x1E, 0x1D);
const DARK_CONTENT: Color32 = Color32::from_rgb(0x1A, 0x1A, 0x19);
const RED_LIGHT: Color32 = Color32::from_rgb(0xDC, 0x26, 0x26);
const RED_DARK: Color32 = Color32::from_rgb(0xF8, 0x71, 0x71);

const SILENCE_THRESHOLD: f32 = 0.005;
// 百炼 MCP 需要临时上传音频并由远端拉取识别，实测通常 30–60 秒（极端情况接近 HTTP 超时上限）。
// 超时只负责在异常卡死时收起浮窗，不能早于后端上传 + MCP 请求的最长耗时。
const TRANSCRIBING_TIMEOUT: Duration = Duration::from_secs(180);

fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

fn with_alpha(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

fn font(size: f32) -> FontId {
    FontId::proportional(size)
}

fn mono_font(size: f32) -> FontId {
    FontId::monospace(size)
}

// ============================================================================
// Small shared painting / widget helpers
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum Icon {
    None,
    X,
    Check,
    Copy,
    CopyCheck,
    Send,
    ChevronDown,
    Alert,
    Clock,
    Chat,
    FileText,
    Sparkles,
    Play,
}

fn paint_icon(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    if icon == Icon::None {
        return;
    }
    let w = rect.width();
    let h = rect.height();
    let s = w.min(h);
    let stroke_w = (s * 0.12).clamp(1.3, 2.2);
    let stroke = Stroke::new(stroke_w, color);
    let p = |x: f32, y: f32| -> Pos2 { rect.min + vec2(x * w, y * h) };
    match icon {
        Icon::None => {}
        Icon::X => {
            painter.line_segment([p(0.22, 0.22), p(0.78, 0.78)], stroke);
            painter.line_segment([p(0.78, 0.22), p(0.22, 0.78)], stroke);
        }
        Icon::Check => {
            painter.line_segment([p(0.18, 0.52), p(0.42, 0.76)], stroke);
            painter.line_segment([p(0.42, 0.76), p(0.82, 0.26)], stroke);
        }
        Icon::Copy => {
            let back = Rect::from_min_max(p(0.16, 0.16), p(0.62, 0.66));
            let front = Rect::from_min_max(p(0.36, 0.34), p(0.82, 0.84));
            painter.rect_stroke(back, CornerRadius::same(2), stroke, StrokeKind::Inside);
            painter.rect_stroke(front, CornerRadius::same(2), stroke, StrokeKind::Inside);
        }
        Icon::CopyCheck => {
            let front = Rect::from_min_max(p(0.12, 0.3), p(0.58, 0.88));
            painter.rect_stroke(front, CornerRadius::same(2), stroke, StrokeKind::Inside);
            painter.line_segment([p(0.62, 0.55), p(0.74, 0.68)], stroke);
            painter.line_segment([p(0.74, 0.68), p(0.94, 0.34)], stroke);
        }
        Icon::Send => {
            painter.line_segment([p(0.16, 0.5), p(0.82, 0.5)], stroke);
            painter.line_segment([p(0.55, 0.24), p(0.82, 0.5)], stroke);
            painter.line_segment([p(0.55, 0.76), p(0.82, 0.5)], stroke);
        }
        Icon::ChevronDown => {
            painter.line_segment([p(0.24, 0.38), p(0.5, 0.64)], stroke);
            painter.line_segment([p(0.5, 0.64), p(0.76, 0.38)], stroke);
        }
        Icon::Alert => {
            let tri = vec![p(0.5, 0.12), p(0.92, 0.84), p(0.08, 0.84)];
            painter.add(egui::Shape::closed_line(tri, stroke));
            painter.line_segment([p(0.5, 0.38), p(0.5, 0.6)], stroke);
            painter.circle_filled(p(0.5, 0.72), stroke_w * 0.7, color);
        }
        Icon::Clock => {
            painter.circle_stroke(rect.center(), s * 0.38, stroke);
            painter.line_segment([rect.center(), rect.center() + vec2(0.0, -s * 0.24)], stroke);
            painter.line_segment(
                [rect.center(), rect.center() + vec2(s * 0.18, s * 0.05)],
                stroke,
            );
        }
        Icon::Chat => {
            let bubble = Rect::from_min_max(p(0.1, 0.16), p(0.9, 0.72));
            painter.rect_stroke(bubble, CornerRadius::same(3), stroke, StrokeKind::Inside);
            painter.line_segment([p(0.28, 0.72), p(0.2, 0.88)], stroke);
            painter.line_segment([p(0.2, 0.88), p(0.46, 0.72)], stroke);
        }
        Icon::FileText => {
            let page = Rect::from_min_max(p(0.22, 0.1), p(0.78, 0.9));
            painter.rect_stroke(page, CornerRadius::same(2), stroke, StrokeKind::Inside);
            painter.line_segment([p(0.34, 0.38), p(0.66, 0.38)], stroke);
            painter.line_segment([p(0.34, 0.54), p(0.66, 0.54)], stroke);
            painter.line_segment([p(0.34, 0.7), p(0.56, 0.7)], stroke);
        }
        Icon::Sparkles => {
            let big = vec![
                p(0.46, 0.08),
                p(0.54, 0.4),
                p(0.86, 0.48),
                p(0.54, 0.56),
                p(0.46, 0.88),
                p(0.38, 0.56),
                p(0.06, 0.48),
                p(0.38, 0.4),
            ];
            painter.add(egui::Shape::convex_polygon(big, color, Stroke::NONE));
            let small = vec![
                p(0.8, 0.08),
                p(0.85, 0.22),
                p(0.98, 0.28),
                p(0.85, 0.34),
                p(0.8, 0.48),
                p(0.75, 0.34),
                p(0.62, 0.28),
                p(0.75, 0.22),
            ];
            painter.add(egui::Shape::convex_polygon(small, color, Stroke::NONE));
        }
        Icon::Play => {
            let tri = vec![p(0.28, 0.16), p(0.84, 0.5), p(0.28, 0.84)];
            painter.add(egui::Shape::convex_polygon(tri, color, Stroke::NONE));
        }
    }
}

fn paint_robot_icon(painter: &Painter, rect: Rect, color: Color32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let stroke = Stroke::new(1.4, color);
    let head = Rect::from_center_size(c + vec2(0.0, 1.5), vec2(s * 0.78, s * 0.62));
    painter.rect_stroke(head, CornerRadius::same(3), stroke, StrokeKind::Inside);
    // Antenna
    painter.line_segment([c + vec2(0.0, -s * 0.46), c + vec2(0.0, -s * 0.32)], stroke);
    painter.circle_filled(c + vec2(0.0, -s * 0.48), 1.4, color);
    // Eyes
    let eye_y = c.y - s * 0.04;
    painter.circle_filled(pos2(c.x - s * 0.18, eye_y), 1.5, color);
    painter.circle_filled(pos2(c.x + s * 0.18, eye_y), 1.5, color);
    // Mouth
    painter.line_segment(
        [
            pos2(c.x - s * 0.16, c.y + s * 0.2),
            pos2(c.x + s * 0.16, c.y + s * 0.2),
        ],
        Stroke::new(1.2, color),
    );
}

fn paint_spinner(painter: &Painter, center: Pos2, radius: f32, color: Color32, time: f64) {
    // 270 degree arc rotating clockwise.
    let start = (time * std::f64::consts::TAU / 1.1) as f32;
    let sweep = std::f32::consts::PI * 1.5;
    let steps = 18;
    let mut pts = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let a = start + sweep * (i as f32 / steps as f32);
        pts.push(center + vec2(a.cos(), a.sin()) * radius);
    }
    painter.add(egui::Shape::line(pts, Stroke::new(1.6, color)));
}

fn truncate_to_width(painter: &Painter, text: &str, text_font: FontId, max_width: f32) -> String {
    if text.is_empty() || max_width <= 0.0 {
        return String::new();
    }
    let full = painter.layout_no_wrap(text.to_string(), text_font.clone(), Color32::WHITE);
    if full.size().x <= max_width {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let s: String = chars[..mid].iter().collect();
        let w = painter
            .layout_no_wrap(s, text_font.clone(), Color32::WHITE)
            .size()
            .x;
        if w <= max_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut s: String = chars[..lo].iter().collect();
    s.push('…');
    s
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let mut s: String = text.chars().take(max_chars).collect();
    s.push('…');
    s
}

fn format_duration_ms(ms: u64) -> String {
    let total_seconds = ms as f32 / 1000.0;
    if total_seconds < 60.0 {
        format!("{:.1}s", total_seconds)
    } else {
        let minutes = (ms / 60000) as u64;
        let seconds = ((ms % 60000) / 1000) as u64;
        format!("{}m {}s", minutes, seconds)
    }
}

fn format_timing_display(asr_time_ms: u64, llm_time_ms: u64) -> String {
    if asr_time_ms > 0 {
        let total = asr_time_ms.saturating_add(llm_time_ms);
        format!(
            "ASR {} · LLM {} · 总计 {}",
            format_duration_ms(asr_time_ms),
            format_duration_ms(llm_time_ms),
            format_duration_ms(total)
        )
    } else {
        format!("LLM {}", format_duration_ms(llm_time_ms))
    }
}

/// A compact custom-painted button used across the floating windows so their
/// look is independent of the global egui widget style.
struct FlatButton<'a> {
    label: &'a str,
    icon: Icon,
    fill: Color32,
    hover_fill: Color32,
    stroke: Stroke,
    text_color: Color32,
    padding: Vec2,
    min_size: Vec2,
    font_size: f32,
    corner_radius: u8,
    enabled: bool,
}

impl egui::Widget for FlatButton<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let galley = if self.label.is_empty() {
            None
        } else {
            Some(
                ui.painter()
                    .layout_no_wrap(self.label.to_string(), font(self.font_size), self.text_color),
            )
        };
        let text_w = galley.as_ref().map(|g| g.size().x).unwrap_or(0.0);
        let text_h = galley.as_ref().map(|g| g.size().y).unwrap_or(0.0);
        let icon_w = if self.icon == Icon::None { 0.0 } else { 15.0 };
        let gap = if icon_w > 0.0 && text_w > 0.0 { 6.0 } else { 0.0 };
        let content_w = icon_w + gap + text_w;
        let content_h = text_h.max(icon_w).max(14.0);
        let size = vec2(
            (content_w + self.padding.x * 2.0).max(self.min_size.x),
            (content_h + self.padding.y * 2.0).max(self.min_size.y),
        );
        let sense = if self.enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let (rect, response) = ui.allocate_exact_size(size, sense);
        if ui.is_rect_visible(rect) {
            let hovered = self.enabled && response.hovered();
            let fill = if hovered { self.hover_fill } else { self.fill };
            let painter = ui.painter();
            if fill.a() > 0 {
                painter.rect_filled(rect, CornerRadius::same(self.corner_radius), fill);
            }
            if self.stroke.width > 0.0 {
                painter.rect_stroke(
                    rect,
                    CornerRadius::same(self.corner_radius),
                    self.stroke,
                    StrokeKind::Inside,
                );
            }
            let mut x = rect.center().x - content_w / 2.0;
            let cy = rect.center().y;
            if icon_w > 0.0 {
                let irect = Rect::from_center_size(pos2(x + icon_w / 2.0, cy), Vec2::splat(icon_w));
                paint_icon(painter, irect, self.icon, self.text_color);
                x += icon_w + gap;
            }
            if let Some(galley) = galley {
                painter.galley(pos2(x, cy - galley.size().y / 2.0), galley, self.text_color);
            }
        }
        if self.enabled {
            response.on_hover_cursor(CursorIcon::PointingHand)
        } else {
            response.on_hover_cursor(CursorIcon::NotAllowed)
        }
    }
}

// ============================================================================
// OVERLAY
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum OverlayStatus {
    Recording,
    Transcribing,
    Results,
}

#[derive(Clone)]
struct PresetRow {
    index: usize,
    name: String,
    status: String,
    text: Option<String>,
}

#[derive(Clone)]
struct DisplayRow {
    row_index: usize,
    row_name: String,
    label: String,
    status: String,
    text: String,
    play_processed: bool,
}

struct OverlayConfirm {
    text: String,
    label: String,
    cancel_presets: bool,
}

pub struct OverlayState {
    visible: bool,
    status: OverlayStatus,
    locked: bool,
    is_submitting: bool,
    theme_dark: bool,
    enable_live_transcript: bool,
    enable_audio_debug: bool,
    config_loaded: bool,
    live_transcript: String,

    target_level: f32,
    current_level: f32,
    anim_time: f32,

    result_items: Vec<TranscriptionResultItem>,
    preset_rows: Vec<PresetRow>,
    selected_index: usize,
    entered_results: bool,
    preset_gen: Option<u64>,
    /// 用户已选择/关闭本轮结果后，忽略同一代际迟到的 PresetProgress（如已取消任务事件）
    blocked_progress_gen: Option<u64>,
    results_focus_pending: bool,
    results_scroll: f32,
    retrying: HashSet<usize>,
    /// 上一次在结果列表里观察到的鼠标位置；用于只在鼠标移动时更新选中行
    last_pointer_pos: Option<Pos2>,
    /// 结果列表首次显示时先记录鼠标基准位置，不因列表恰好出现在鼠标下而抢选
    hover_armed: bool,

    transcribing_since: Option<Instant>,
    repaint_boost: u8,
}

impl OverlayState {
    pub fn new() -> Self {
        Self {
            visible: false,
            status: OverlayStatus::Recording,
            locked: false,
            is_submitting: false,
            theme_dark: false,
            enable_live_transcript: false,
            enable_audio_debug: false,
            config_loaded: false,
            live_transcript: String::new(),
            target_level: 0.0,
            current_level: 0.0,
            anim_time: 0.0,
            result_items: Vec::new(),
            preset_rows: Vec::new(),
            selected_index: 0,
            entered_results: false,
            preset_gen: None,
            blocked_progress_gen: None,
            results_focus_pending: false,
            results_scroll: 0.0,
            retrying: HashSet::new(),
            last_pointer_pos: None,
            hover_armed: false,
            transcribing_since: None,
            repaint_boost: 0,
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    fn boost(&mut self) {
        self.repaint_boost = self.repaint_boost.max(2);
    }

    fn load_config(&mut self, core: &Arc<Core>) {
        let cfg = core.config_snapshot();
        self.theme_dark = cfg.theme == "dark";
        self.enable_live_transcript = cfg.enable_live_transcript;
        self.enable_audio_debug = cfg.enable_audio_debug;
        self.config_loaded = true;
    }

    fn reset_session(&mut self) {
        self.status = OverlayStatus::Recording;
        self.locked = false;
        self.live_transcript.clear();
        self.target_level = 0.0;
        self.current_level = 0.0;
        self.anim_time = 0.0;
        self.result_items.clear();
        self.preset_rows.clear();
        self.selected_index = 0;
        self.entered_results = false;
        self.preset_gen = None;
        self.results_focus_pending = false;
        self.results_scroll = 0.0;
        self.retrying.clear();
        self.last_pointer_pos = None;
        self.hover_armed = false;
        self.transcribing_since = None;
    }

    fn hide_and_reset(&mut self) {
        if let Some(gen) = self.preset_gen {
            self.blocked_progress_gen = Some(gen);
        }
        self.visible = false;
        self.is_submitting = false;
        self.reset_session();
        self.boost();
    }

    pub fn handle_event(&mut self, event: &AppEvent, core: &Arc<Core>) {
        match event {
            AppEvent::AudioLevel(level) => {
                if level.is_finite() && *level > 0.0 {
                    self.target_level = level.powf(0.45).min(1.0);
                } else {
                    self.target_level = 0.0;
                }
            }
            AppEvent::RecordingStarted => {
                self.visible = true;
                self.is_submitting = false;
                self.blocked_progress_gen = None;
                self.reset_session();
                self.boost();
            }
            AppEvent::RecordingLocked => {
                self.visible = true;
                self.status = OverlayStatus::Recording;
                self.locked = true;
                self.is_submitting = false;
                self.transcribing_since = None;
                self.boost();
            }
            AppEvent::RecordingStopped => {
                self.visible = true;
                self.status = OverlayStatus::Transcribing;
                self.locked = false;
                self.target_level = 0.0;
                self.current_level = 0.0;
                self.transcribing_since = Some(Instant::now());
                self.boost();
            }
            AppEvent::Transcribing => {
                self.visible = true;
                self.status = OverlayStatus::Transcribing;
                self.locked = false;
                self.target_level = 0.0;
                self.current_level = 0.0;
                self.transcribing_since = Some(Instant::now());
                self.boost();
            }
            AppEvent::LiveTranscript(text) => {
                self.live_transcript = text.clone();
                self.boost();
            }
            AppEvent::TranscriptionComplete(_) => {
                self.hide_and_reset();
            }
            AppEvent::TranscriptionResults(items) => {
                if !self.preset_rows.is_empty() {
                    // Progressive preset list owns the results view: retries
                    // for failed presets must stay available, and successful
                    // rows are already present as PresetProgress events.
                    return;
                }
                self.result_items = items.clone();
                self.selected_index = 0;
                self.status = OverlayStatus::Results;
                self.entered_results = true;
                self.visible = true;
                self.results_scroll = 0.0;
                self.results_focus_pending = true;
                self.last_pointer_pos = None;
                self.hover_armed = false;
                self.transcribing_since = None;
                self.boost();
            }
            AppEvent::PresetProgress(progress) => {
                self.handle_preset_progress(progress);
            }
            AppEvent::TranscriptionCancelled | AppEvent::OverlayHide | AppEvent::Error(_) => {
                self.hide_and_reset();
            }
            AppEvent::ConfigUpdated => {
                self.load_config(core);
                self.boost();
            }
            _ => {}
        }
    }

    fn handle_preset_progress(&mut self, progress: &PresetProgressEvent) {
        if let Some(g) = progress.gen {
            if self.blocked_progress_gen == Some(g) {
                // 用户已确认/取消本轮结果；忽略仍在收尾的预设任务事件
                return;
            }
        }
        if let Some(g) = progress.gen {
            match self.preset_gen {
                None => self.preset_gen = Some(g),
                Some(current) => {
                    if g < current {
                        return;
                    }
                    if g > current {
                        self.preset_gen = Some(g);
                        self.preset_rows.clear();
                        self.result_items.clear();
                        self.selected_index = 0;
                        self.entered_results = false;
                        self.results_scroll = 0.0;
                        self.retrying.clear();
                    }
                }
            }
        }
        if self.is_submitting {
            return;
        }
        let idx = progress.index;
        self.retrying.remove(&idx);
        while self.preset_rows.len() <= idx {
            let i = self.preset_rows.len();
            self.preset_rows.push(PresetRow {
                index: i,
                name: String::new(),
                status: "pending".to_string(),
                text: None,
            });
        }
        let previous_name = self.preset_rows[idx].name.clone();
        let name = if progress.name.trim().is_empty() {
            previous_name
        } else {
            progress.name.clone()
        };
        self.preset_rows[idx] = PresetRow {
            index: idx,
            name,
            status: progress.status.clone(),
            text: progress.text.clone(),
        };
        if !self.entered_results {
            self.entered_results = true;
            self.status = OverlayStatus::Results;
            self.selected_index = 0;
            self.results_focus_pending = true;
            self.results_scroll = 0.0;
            self.last_pointer_pos = None;
            self.hover_armed = false;
            self.transcribing_since = None;
        }
        self.visible = true;
        self.boost();
    }

    fn showing_progress(&self) -> bool {
        !self.preset_rows.is_empty()
    }

    fn display_rows(&self) -> Vec<DisplayRow> {
        if self.showing_progress() {
            self.preset_rows
                .iter()
                .map(|row| {
                    let label = if row.name.trim().is_empty() {
                        if row.index == 0 {
                            "原始文本".to_string()
                        } else {
                            format!("预设 {}", row.index + 1)
                        }
                    } else {
                        row.name.clone()
                    };
                    let row_name = if row.name.trim().is_empty() {
                        label.clone()
                    } else {
                        row.name.clone()
                    };
                    DisplayRow {
                        row_index: row.index,
                        row_name,
                        label,
                        status: row.status.clone(),
                        text: row.text.clone().unwrap_or_default(),
                        play_processed: self.enable_audio_debug && row.index == 0,
                    }
                })
                .collect()
        } else {
            self.result_items
                .iter()
                .map(|item| DisplayRow {
                    row_index: 0,
                    row_name: item.label.clone(),
                    label: item.label.clone(),
                    status: "done".to_string(),
                    text: item.text.clone(),
                    play_processed: false,
                })
                .collect()
        }
    }

    fn selectable_positions(rows: &[DisplayRow]) -> Vec<usize> {
        rows.iter()
            .enumerate()
            .filter(|(_, row)| row.status == "done" && !row.text.trim().is_empty())
            .map(|(i, _)| i)
            .collect()
    }

    fn handle_keys(&mut self, ctx: &egui::Context, core: &Arc<Core>) {
        match self.status {
            OverlayStatus::Results => {
                if self.is_submitting {
                    return;
                }
                if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                    core.dismiss_overlay();
                    self.hide_and_reset();
                    return;
                }
                let rows = self.display_rows();
                let selectable = Self::selectable_positions(&rows);
                if selectable.is_empty() {
                    return;
                }
                if ctx.input_mut(|i| i.consume_key(Modifiers::SHIFT | Modifiers::NONE, Key::Tab)) {
                    self.move_selection(&selectable, false);
                } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab)) {
                    self.move_selection(&selectable, true);
                } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown)) {
                    self.move_selection(&selectable, true);
                } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp)) {
                    self.move_selection(&selectable, false);
                } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
                    if let Some(row) = rows.get(self.selected_index) {
                        if row.status == "done" && !row.text.trim().is_empty() {
                            let confirm = OverlayConfirm {
                                text: row.text.clone(),
                                label: row.label.clone(),
                                cancel_presets: self.showing_progress(),
                            };
                            self.confirm(core, confirm);
                        }
                    }
                }
            }
            OverlayStatus::Recording => {
                if self.is_submitting {
                    return;
                }
                if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                    core.cancel_current(true);
                    self.hide_and_reset();
                } else if self.locked
                    && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter))
                {
                    self.finish_locked(core);
                }
            }
            OverlayStatus::Transcribing => {
                if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                    core.cancel_current(true);
                    self.hide_and_reset();
                }
            }
        }
    }

    fn move_selection(&mut self, selectable: &[usize], forward: bool) {
        if selectable.is_empty() {
            return;
        }
        let current_pos = selectable.iter().position(|&p| p == self.selected_index);
        let next = match current_pos {
            Some(pos) if forward => (pos + 1) % selectable.len(),
            Some(pos) => (pos + selectable.len() - 1) % selectable.len(),
            None if forward => 0,
            None => selectable.len() - 1,
        };
        self.selected_index = selectable[next];
    }

    fn confirm(&mut self, core: &Arc<Core>, confirm: OverlayConfirm) {
        if self.is_submitting || confirm.text.trim().is_empty() {
            return;
        }
        self.is_submitting = true;
        // Hide locally right away so the target window can regain focus before
        // the backend waits 50ms for the overlay to disappear.
        if confirm.cancel_presets {
            self.blocked_progress_gen = self.preset_gen;
        }
        self.visible = false;
        self.boost();
        if confirm.cancel_presets {
            core.cancel_pending_presets();
        }
        let core2 = Arc::clone(core);
        let text = confirm.text;
        let label = Some(confirm.label);
        core.rt.spawn(async move {
            let _ = core2.select_transcription_result(text, label).await;
        });
    }

    fn finish_locked(&mut self, core: &Arc<Core>) {
        if self.is_submitting {
            return;
        }
        self.is_submitting = true;
        if core.finish_locked_recording().is_err() {
            self.is_submitting = false;
        }
        self.boost();
    }

    fn cancel_locked(&mut self, core: &Arc<Core>) {
        if self.is_submitting {
            return;
        }
        self.is_submitting = true;
        core.cancel_current(true);
        self.hide_and_reset();
    }

    pub fn show(&mut self, ui: &mut Ui, core: &Arc<Core>) {
        if !self.visible {
            return;
        }
        if !self.config_loaded {
            self.load_config(core);
        }
        let ctx = ui.ctx().clone();

        // Animation / timers.
        match self.status {
            OverlayStatus::Recording => {
                self.locked = core.is_locked() || self.locked;
                let target = self.target_level;
                let current = self.current_level;
                let speed = if target > current { 0.5 } else { 0.06 };
                let mut next = current + (target - current) * speed;
                if next < SILENCE_THRESHOLD {
                    next = 0.0;
                }
                self.current_level = next;
                self.anim_time = (self.anim_time + 0.08) % (std::f32::consts::PI * 100.0);
                ctx.request_repaint_after(Duration::from_millis(16));
            }
            OverlayStatus::Transcribing => {
                if let Some(since) = self.transcribing_since {
                    if since.elapsed() >= TRANSCRIBING_TIMEOUT {
                        self.visible = false;
                        self.is_submitting = false;
                        self.reset_session();
                        core.hide_overlay();
                        return;
                    }
                }
                ctx.request_repaint_after(Duration::from_millis(16));
            }
            OverlayStatus::Results => {
                if self
                    .preset_rows
                    .iter()
                    .any(|r| r.status == "processing")
                    || self.showing_progress()
                        && self.preset_rows.iter().any(|r| r.status == "pending")
                {
                    ctx.request_repaint_after(Duration::from_millis(80));
                }
            }
        }

        if self.results_focus_pending {
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.results_focus_pending = false;
        }

        self.handle_keys(&ctx, core);
        if !self.visible {
            ctx.request_repaint();
            return;
        }

        let dark = self.theme_dark;
        let now = Instant::now();
        egui::CentralPanel::default()
            .frame(Frame::NONE)
            .show(ui, |ui| {
                let viewport = ui.max_rect();
                match self.status {
                    OverlayStatus::Recording => self.draw_recording(ui, viewport, core, dark),
                    OverlayStatus::Transcribing => {
                        self.draw_transcribing(ui, viewport, dark, now)
                    }
                    OverlayStatus::Results => self.draw_results(ui, viewport, core, dark),
                }
            });

        if self.repaint_boost > 0 {
            self.repaint_boost -= 1;
            ctx.request_repaint();
        }
    }

    fn draw_recording(
        &mut self,
        ui: &mut Ui,
        viewport: Rect,
        core: &Arc<Core>,
        dark: bool,
    ) {
        let painter = ui.painter().clone();
        let show_live =
            self.enable_live_transcript && !self.live_transcript.trim().is_empty();
        let pill_w = if self.locked {
            170.0
        } else if show_live {
            230.0
        } else {
            120.0
        };
        let pill_h = if self.locked {
            48.0
        } else if show_live {
            66.0
        } else {
            48.0
        };
        let bottom_margin = 28.0;
        let pill = Rect::from_min_size(
            pos2(
                viewport.center().x - pill_w / 2.0,
                viewport.bottom() - bottom_margin - pill_h,
            ),
            vec2(pill_w, pill_h),
        );
        paint_capsule(&painter, pill, dark, self.locked);

        let bar_color = if dark { PAPER } else { CRAIL };
        if self.locked {
            let btn_size = 36.0;
            let cancel_rect = Rect::from_center_size(
                pos2(pill.left() + 10.0 + btn_size / 2.0, pill.center().y),
                Vec2::splat(btn_size),
            );
            let finish_rect = Rect::from_center_size(
                pos2(pill.right() - 10.0 - btn_size / 2.0, pill.center().y),
                Vec2::splat(btn_size),
            );
            let cancel_resp = ui
                .interact(cancel_rect, Id::unique("overlay_cancel_btn"), Sense::click())
                .on_hover_text("取消 (Esc)");
            let finish_resp = ui
                .interact(finish_rect, Id::unique("overlay_finish_btn"), Sense::click())
                .on_hover_text("发送 (Enter)");
            paint_locked_button(
                &painter,
                cancel_rect,
                cancel_resp.hovered(),
                dark,
                false,
                self.is_submitting,
            );
            paint_locked_button(
                &painter,
                finish_rect,
                finish_resp.hovered(),
                dark,
                true,
                self.is_submitting,
            );
            draw_wave_bars(
                &painter,
                pill.center().x,
                pill.center().y,
                self.current_level,
                self.anim_time,
                &[0.35, 0.55, 0.8, 1.0, 0.8, 0.55, 0.35],
                3.0,
                26.0,
                bar_color,
                0.8,
            );
            if cancel_resp.clicked() {
                self.cancel_locked(core);
            } else if finish_resp.clicked() {
                self.finish_locked(core);
            }
        } else {
            let wave_center_y = if show_live {
                pill.top() + 8.0 + 16.0
            } else {
                pill.center().y
            };
            draw_wave_bars(
                &painter,
                pill.center().x,
                wave_center_y,
                self.current_level,
                self.anim_time,
                &[0.3, 0.45, 0.65, 0.85, 1.0, 0.85, 0.65, 0.45, 0.3],
                3.0,
                28.0,
                bar_color,
                1.0,
            );
            if show_live {
                let text = truncate_to_width(
                    &painter,
                    &self.live_transcript,
                    font(11.0),
                    pill_w - 24.0,
                );
                let live_color = if dark {
                    rgba(250, 249, 245, 153)
                } else {
                    STONE_DARK
                };
                painter.text(
                    pos2(pill.center().x, pill.bottom() - 17.0),
                    Align2::CENTER_CENTER,
                    text,
                    font(11.0),
                    live_color,
                );
            }
        }
    }

    fn draw_transcribing(
        &mut self,
        ui: &mut Ui,
        viewport: Rect,
        dark: bool,
        now: Instant,
    ) {
        let painter = ui.painter().clone();
        let pill = Rect::from_center_size(
            pos2(viewport.center().x, viewport.bottom() - 28.0 - 24.0),
            vec2(120.0, 48.0),
        );
        paint_capsule(&painter, pill, dark, false);

        let elapsed = self
            .transcribing_since
            .map(|t| now.saturating_duration_since(t).as_secs_f32())
            .unwrap_or(0.0);
        let dots_total = 9.0 * 4.0 + 8.0 * 3.0;
        let spinner_size = 18.0;
        let spinner_gap = 8.0;
        let total = dots_total + spinner_gap + spinner_size;
        let left = pill.center().x - total / 2.0;
        let cy = pill.center().y;

        let dot_base = if dark { PAPER } else { INK };
        for i in 0..9 {
            let phase = (elapsed - i as f32 * 0.1).rem_euclid(1.0);
            let pulse = 0.5 - 0.5 * (phase * std::f32::consts::TAU).cos();
            let opacity = 0.4 + 0.6 * pulse;
            let radius = 2.0 * (0.8 + 0.2 * pulse);
            let cx = left + i as f32 * 7.0 + 2.0;
            painter.circle_filled(
                pos2(cx, cy),
                radius,
                with_alpha(dot_base, (opacity * if dark { 204.0 } else { 102.0 }).round() as u8),
            );
        }

        let spinner_center = pos2(left + dots_total + spinner_gap + spinner_size / 2.0, cy);
        let spinner_color = if dark { PAPER } else { STONE_DARK };
        let angle = elapsed * std::f32::consts::TAU / 1.5;
        painter.circle_stroke(spinner_center, 3.0, Stroke::new(1.4, spinner_color));
        for k in 0..8 {
            let a = angle + k as f32 * std::f32::consts::TAU / 8.0;
            let dir = vec2(a.cos(), a.sin());
            painter.line_segment(
                [
                    spinner_center + dir * 4.6,
                    spinner_center + dir * 7.5,
                ],
                Stroke::new(1.4, spinner_color),
            );
        }
    }

    fn draw_results(
        &mut self,
        ui: &mut Ui,
        viewport: Rect,
        core: &Arc<Core>,
        dark: bool,
    ) {
        let rows = self.display_rows();
        let painter = ui.painter().clone();
        let card_w = 340.0f32;
        let bottom_margin = 12.0f32;
        let header_h = 32.0f32;
        let hint_h = 24.0f32;

        let card_bg = if dark { DARK_BG } else { PAPER };
        let card_border = if dark {
            rgba(232, 230, 220, 38)
        } else {
            SAND
        };
        let text_color = if dark { PAPER } else { INK };
        let muted = if dark {
            rgba(250, 249, 245, 128)
        } else {
            STONE_DARK
        };
        let label_color = CRAIL;
        let error_color = if dark { RED_DARK } else { RED_LIGHT };

        if rows.is_empty() {
            let card = Rect::from_min_size(
                pos2(
                    viewport.center().x - card_w / 2.0,
                    viewport.bottom() - bottom_margin - 48.0,
                ),
                vec2(card_w, 48.0),
            );
            paint_card(&painter, card, 16, card_bg, card_border, dark);
            painter.text(
                card.center(),
                Align2::CENTER_CENTER,
                "等待处理结果...",
                font(13.0),
                muted,
            );
            return;
        }

        let card_left = viewport.center().x - card_w / 2.0;
        let text_wrap = card_w - 28.0;
        let selectable = Self::selectable_positions(&rows);
        if !selectable.contains(&self.selected_index) {
            if let Some(&first) = selectable.first() {
                self.selected_index = first;
            }
        }

        let mut row_layouts: Vec<(Arc<Galley>, Arc<Galley>, f32)> = Vec::with_capacity(rows.len());
        let mut total_rows_h = 0.0f32;
        for row in &rows {
            let pending = row.status == "pending";
            let alpha = if pending { 0.4 } else { 1.0 };
            let lc = if pending {
                with_alpha(label_color, 102)
            } else {
                label_color
            };
            let label_text = format!(
                "{}{}",
                row.label.to_uppercase(),
                if row.status == "processing" {
                    "  "
                } else {
                    ""
                }
            );
            let label_galley =
                painter.layout(label_text, font(11.0), lc, text_wrap);
            let (status_text, sc) = match row.status.as_str() {
                "done" => (row.text.clone(), text_color),
                "processing" => ("正在处理...".to_string(), muted),
                "pending" => ("等待中...".to_string(), muted),
                "error" => ("处理失败".to_string(), error_color),
                "cancelled" => ("已取消".to_string(), muted),
                _ => (row.text.clone(), text_color),
            };
            let sc = if pending { with_alpha(sc, 102) } else { sc };
            let tc = if pending { with_alpha(sc, 102) } else { sc };
            let _ = alpha;
            let text_galley = if status_text.is_empty() {
                painter.layout_no_wrap(String::new(), font(15.0), tc)
            } else {
                let fsize = match row.status.as_str() {
                    "done" => 15.0,
                    _ => 14.0,
                };
                painter.layout(status_text, font(fsize), tc, text_wrap)
            };
            let h = 8.0 + label_galley.size().y + 2.0 + text_galley.size().y + 8.0;
            total_rows_h += h;
            row_layouts.push((label_galley, text_galley, h));
        }

        let max_list_h = (viewport.height() - bottom_margin - header_h - hint_h - 4.0).max(80.0);
        let list_h = total_rows_h.min(max_list_h);
        let max_scroll = (total_rows_h - list_h).max(0.0);
        let card_h = header_h + list_h + hint_h;
        let card = Rect::from_min_size(
            pos2(card_left, viewport.bottom() - bottom_margin - card_h),
            vec2(card_w, card_h),
        );
        let list_rect = Rect::from_min_size(
            pos2(card.left(), card.top() + header_h),
            vec2(card.width(), list_h),
        );

        // Wheel scrolling when the cursor is over the list.
        let scroll_delta = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll_delta.abs() > 0.0 && max_scroll > 0.0 {
            let over_list = ui
                .input(|i| i.pointer.hover_pos())
                .is_some_and(|p| list_rect.contains(p));
            if over_list {
                self.results_scroll = (self.results_scroll - scroll_delta).clamp(0.0, max_scroll);
            }
        }
        // Keep selected row in view.
        if max_scroll > 0.0 {
            let mut y_before = 0.0f32;
            for (i, (_, _, h)) in row_layouts.iter().enumerate() {
                if i == self.selected_index {
                    if y_before < self.results_scroll {
                        self.results_scroll = y_before;
                    }
                    let row_bottom = y_before + *h;
                    if row_bottom > self.results_scroll + list_h {
                        self.results_scroll = row_bottom - list_h;
                    }
                    break;
                }
                y_before += *h;
            }
            self.results_scroll = self.results_scroll.clamp(0.0, max_scroll);
        } else {
            self.results_scroll = 0.0;
        }

        paint_card(&painter, card, 16, card_bg, card_border, dark);

        // Header.
        painter.text(
            pos2(card.left() + 14.0, card.top() + header_h / 2.0),
            Align2::LEFT_CENTER,
            "选择处理结果",
            font(12.0),
            muted,
        );
        let mut play_recorded_rect: Option<Rect> = None;
        if self.enable_audio_debug {
            let label = "▶ 播放录音";
            let galley = painter.layout_no_wrap(label.to_string(), font(11.0), CRAIL);
            let btn_w = galley.size().x + 16.0;
            let btn_h = 22.0;
            let rect = Rect::from_min_size(
                pos2(
                    card.right() - 12.0 - btn_w,
                    card.top() + (header_h - btn_h) / 2.0,
                ),
                vec2(btn_w, btn_h),
            );
            let resp = ui
                .interact(rect, Id::unique("overlay_play_recorded"), Sense::click())
                .on_hover_text("播放录制的音频");
            let fill = if resp.hovered() {
                if dark {
                    rgba(230, 138, 110, 38)
                } else {
                    rgba(217, 119, 87, 31)
                }
            } else if dark {
                rgba(250, 249, 245, 13)
            } else {
                rgba(20, 20, 19, 10)
            };
            let border = if resp.hovered() {
                rgba(217, 119, 87, 77)
            } else if dark {
                rgba(250, 249, 245, 38)
            } else {
                rgba(20, 20, 19, 31)
            };
            painter.rect_filled(rect, CornerRadius::same(10), fill);
            painter.rect_stroke(
                rect,
                CornerRadius::same(10),
                Stroke::new(1.0, border),
                StrokeKind::Inside,
            );
            painter.galley(
                pos2(
                    rect.center().x - galley.size().x / 2.0,
                    rect.center().y - galley.size().y / 2.0,
                ),
                galley,
                CRAIL,
            );
            if resp.clicked() {
                let _ = core.play_recorded_audio();
            }
            play_recorded_rect = Some(rect);
        }

        // Header bottom divider + hint top divider.
        let divider = if dark {
            rgba(250, 249, 245, 20)
        } else {
            rgba(20, 20, 19, 15)
        };
        painter.line_segment(
            [
                pos2(card.left(), card.top() + header_h),
                pos2(card.right(), card.top() + header_h),
            ],
            Stroke::new(1.0, divider),
        );
        painter.line_segment(
            [
                pos2(card.left(), card.bottom() - hint_h),
                pos2(card.right(), card.bottom() - hint_h),
            ],
            Stroke::new(1.0, divider),
        );

        // Rows (clipped to list rect).
        let list_painter = painter.with_clip_rect(list_rect.intersect(viewport));
        let row_hover_bg = if dark {
            rgba(250, 249, 245, 15)
        } else {
            rgba(20, 20, 19, 10)
        };
        let row_selected_bg = if dark {
            rgba(217, 119, 87, 51)
        } else {
            rgba(217, 119, 87, 31)
        };
        let row_divider = if dark {
            rgba(250, 249, 245, 10)
        } else {
            rgba(20, 20, 19, 10)
        };

        let iface_spinner_time = ui.input(|i| i.time);
        // 仅当鼠标真的移动时才更新选中行；否则鼠标停在某一行上会不断覆盖
        // 键盘方向键/Tab 刚切换的选中项，导致无法用方向键选择。
        let pointer_pos = ui.input(|i| i.pointer.hover_pos());
        let pointer_moved = if !self.hover_armed {
            self.hover_armed = true;
            false
        } else {
            match (self.last_pointer_pos, pointer_pos) {
                (Some(prev), Some(cur)) => prev.distance(cur) > 0.5,
                // 从窗口外移入结果窗视为鼠标移动
                (None, Some(_)) => true,
                _ => false,
            }
        };
        self.last_pointer_pos = pointer_pos;

        let mut confirm_action: Option<OverlayConfirm> = None;
        let mut retry_action: Option<(usize, String)> = None;
        let mut play_processed_requested = false;
        let mut scroll_y = 0.0f32;
        for (i, row) in rows.iter().enumerate() {
            let (label_galley, text_galley, row_h) = &row_layouts[i];
            let row_top = row_top_in_list(i, &row_layouts);
            let visible_top = list_rect.top() + row_top - self.results_scroll;
            let row_rect = Rect::from_min_size(
                pos2(card.left(), visible_top),
                vec2(card.width(), *row_h),
            );
            let _ = scroll_y;
            scroll_y += *row_h;

            let partially_visible = row_rect.bottom() > list_rect.top()
                && row_rect.top() < list_rect.bottom();
            let done = row.status == "done" && !row.text.trim().is_empty();
            let selected = i == self.selected_index;
            let hovered = partially_visible
                && pointer_pos.is_some_and(|p| row_rect.contains(p));

            // 鼠标移动到可选项上才改变选中行；鼠标停住时把选择权交还给方向键/Tab
            if pointer_moved && hovered && done && !self.is_submitting {
                self.selected_index = i;
            }

            let row_resp = if partially_visible && done && !self.is_submitting {
                Some(ui.interact(
                    row_rect,
                    Id::unique(("overlay_result_row", i)),
                    Sense::click(),
                ))
            } else {
                None
            };

            if partially_visible {
                if selected {
                    list_painter.rect_filled(
                        row_rect,
                        CornerRadius::ZERO,
                        row_selected_bg,
                    );
                    list_painter.rect_filled(
                        Rect::from_min_size(
                            row_rect.min,
                            vec2(3.0, row_rect.height()),
                        ),
                        CornerRadius::ZERO,
                        CRAIL,
                    );
                } else if hovered || row_resp.as_ref().is_some_and(|r| r.hovered()) {
                    list_painter.rect_filled(row_rect, CornerRadius::ZERO, row_hover_bg);
                }

                let left_pad = if selected { 11.0 } else { 14.0 };
                let lx = card.left() + left_pad;
                let mut y = row_rect.top() + 8.0;
                list_painter.galley(
                    pos2(lx, y),
                    Arc::clone(label_galley),
                    label_color,
                );
                let label_w = label_galley.size().x;
                if row.status == "processing" {
                    let sp_center = pos2(
                        lx + label_w + 8.0,
                        y + label_galley.size().y / 2.0,
                    );
                    paint_spinner(
                        &list_painter,
                        sp_center,
                        5.0,
                        muted,
                        iface_spinner_time,
                    );
                }
                y += label_galley.size().y + 2.0;

                // Retry button for failed preset rows (keeps the selection UI
                // alive so the user can retry, pick original, or dismiss).
                if self.showing_progress() && row.status == "error" && row.row_index > 0 {
                    let btn_w = 42.0f32;
                    let btn_h = 20.0f32;
                    let retry_rect = Rect::from_min_size(
                        pos2(card.right() - 12.0 - btn_w, row_rect.top() + 5.0),
                        vec2(btn_w, btn_h),
                    );
                    let retrying = self.retrying.contains(&row.row_index);
                    let retry_enabled = !retrying && !self.is_submitting;
                    let sense = if retry_enabled {
                        Sense::click()
                    } else {
                        Sense::hover()
                    };
                    let retry_resp = ui.interact(
                        retry_rect,
                        Id::unique(("overlay_retry_preset", i)),
                        sense,
                    );
                    let retry_resp = if retry_enabled {
                        retry_resp.on_hover_cursor(CursorIcon::PointingHand)
                    } else {
                        retry_resp
                    };
                    let hovered_retry = retry_enabled && retry_resp.hovered();
                    let retry_fill = if hovered_retry {
                        if dark {
                            rgba(230, 138, 110, 38)
                        } else {
                            rgba(217, 119, 87, 31)
                        }
                    } else if dark {
                        rgba(250, 249, 245, 13)
                    } else {
                        rgba(20, 20, 19, 10)
                    };
                    let retry_border = if hovered_retry {
                        rgba(217, 119, 87, 96)
                    } else if dark {
                        rgba(250, 249, 245, 38)
                    } else {
                        rgba(20, 20, 19, 31)
                    };
                    let retry_text_color = if retry_enabled {
                        CRAIL
                    } else {
                        with_alpha(CRAIL, 110)
                    };
                    list_painter.rect_filled(retry_rect, CornerRadius::same(10), retry_fill);
                    list_painter.rect_stroke(
                        retry_rect,
                        CornerRadius::same(10),
                        Stroke::new(1.0, retry_border),
                        StrokeKind::Inside,
                    );
                    list_painter.text(
                        retry_rect.center(),
                        Align2::CENTER_CENTER,
                        if retrying { "重试中" } else { "重试" },
                        font(11.0),
                        retry_text_color,
                    );
                    if retry_resp.clicked() {
                        retry_action = Some((row.row_index, row.row_name.clone()));
                    }
                }

                // Play processed audio button on preset row 0 (debug).
                let mut play_rect: Option<Rect> = None;
                if row.play_processed {
                    let size = 20.0;
                    let pr = Rect::from_min_size(
                        pos2(lx + label_w + 10.0, row_rect.top() + 4.0),
                        Vec2::splat(size),
                    );
                    let play_resp = ui
                        .interact(
                            pr,
                            Id::unique(("overlay_play_processed", i)),
                            Sense::click(),
                        )
                        .on_hover_text("播放处理后的音频");
                    let pfill = if play_resp.hovered() {
                        if dark {
                            rgba(230, 138, 110, 38)
                        } else {
                            rgba(217, 119, 87, 31)
                        }
                    } else {
                        Color32::TRANSPARENT
                    };
                    list_painter.rect_filled(pr, CornerRadius::same(10), pfill);
                    paint_icon(
                        &list_painter,
                        pr.shrink(3.0),
                        Icon::Play,
                        if play_resp.hovered() { CRAIL } else { muted },
                    );
                    if play_resp.clicked() {
                        play_processed_requested = true;
                    }
                    play_rect = Some(pr);
                }

                list_painter.galley(
                    pos2(lx, y),
                    Arc::clone(text_galley),
                    text_color,
                );

                if i + 1 < rows.len() {
                    list_painter.line_segment(
                        [
                            pos2(card.left(), row_rect.bottom() - 0.5),
                            pos2(card.right(), row_rect.bottom() - 0.5),
                        ],
                        Stroke::new(1.0, row_divider),
                    );
                }

                let play_hovered = play_rect.is_some_and(|pr| {
                    ui.input(|inp| inp.pointer.hover_pos())
                        .is_some_and(|p| pr.contains(p))
                });
                if done
                    && !self.is_submitting
                    && row_resp.as_ref().is_some_and(|r| r.clicked())
                    && !play_hovered
                {
                    confirm_action = Some(OverlayConfirm {
                        text: row.text.clone(),
                        label: row.label.clone(),
                        cancel_presets: self.showing_progress(),
                    });
                }
            }
        }

        // Hint footer.
        painter.text(
            pos2(
                card.center().x,
                card.bottom() - hint_h / 2.0,
            ),
            Align2::CENTER_CENTER,
            "Tab 选择 · Enter 确认 · Esc 取消",
            font(10.0),
            with_alpha(muted, (muted.a() as f32 * 0.7).round() as u8),
        );

        // Ensure card border stays crisp above row backgrounds.
        painter.rect_stroke(
            card,
            CornerRadius::same(16),
            Stroke::new(1.0, card_border),
            StrokeKind::Inside,
        );
        let _ = play_recorded_rect;

        if play_processed_requested {
            let core2 = Arc::clone(core);
            core.rt.spawn(async move {
                let _ = core2.play_processed_audio().await;
            });
        }
        if let Some((row_index, row_name)) = retry_action {
            if self.retrying.insert(row_index) {
                core.retry_preset_result(row_index, row_name);
                self.boost();
            }
        }
        if let Some(confirm) = confirm_action {
            self.confirm(core, confirm);
        }
    }
}

fn row_top_in_list(index: usize, layouts: &[(Arc<Galley>, Arc<Galley>, f32)]) -> f32 {
    layouts[..index].iter().map(|(_, _, h)| *h).sum()
}

fn paint_capsule(painter: &Painter, rect: Rect, dark: bool, locked: bool) {
    let radius = 24;
    let shadow_alpha = if dark { 40 } else { 16 };
    painter.rect_filled(
        rect.translate(vec2(0.0, 4.0)).expand(2.0),
        CornerRadius::same(radius),
        rgba(0, 0, 0, shadow_alpha),
    );
    painter.rect_filled(
        rect,
        CornerRadius::same(radius),
        if dark { DARK_BG } else { PAPER },
    );
    let border = if dark {
        rgba(232, 230, 220, 38)
    } else {
        SAND
    };
    let _ = locked;
    painter.rect_stroke(
        rect,
        CornerRadius::same(radius),
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
}

fn paint_card(painter: &Painter, rect: Rect, radius: u8, fill: Color32, border: Color32, dark: bool) {
    painter.rect_filled(
        rect.translate(vec2(0.0, 4.0)).expand(2.0),
        CornerRadius::same(radius),
        rgba(0, 0, 0, if dark { 48 } else { 18 }),
    );
    painter.rect_filled(rect, CornerRadius::same(radius), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(radius),
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
}

fn paint_locked_button(
    painter: &Painter,
    rect: Rect,
    hovered: bool,
    dark: bool,
    is_finish: bool,
    disabled: bool,
) {
    let base_bg = if dark {
        rgba(250, 249, 245, 16)
    } else {
        rgba(20, 20, 19, 8)
    };
    let base_border = if dark {
        rgba(232, 230, 220, 30)
    } else {
        rgba(20, 20, 19, 20)
    };
    let accent = if is_finish {
        if dark { SAGE_LIGHT } else { SAGE }
    } else if dark {
        CRAIL_LIGHT
    } else {
        CRAIL
    };
    let hover_accent = if is_finish {
        if dark { SAGE_LIGHT } else { SAGE }
    } else if dark {
        CRAIL_LIGHT
    } else {
        CRAIL
    };
    let fill = if disabled {
        with_alpha(base_bg, 102)
    } else if hovered {
        with_alpha(hover_accent, if dark { 38 } else { 31 })
    } else {
        base_bg
    };
    let border = if disabled {
        with_alpha(base_border, 102)
    } else if hovered {
        with_alpha(hover_accent, 77)
    } else {
        base_border
    };
    let color = if disabled {
        with_alpha(accent, 110)
    } else if is_finish {
        if dark {
            if hovered { SAGE_LIGHT_HOVER } else { SAGE_LIGHT }
        } else if hovered {
            SAGE_DEEP
        } else {
            SAGE
        }
    } else if dark {
        if hovered {
            CRAIL_DARK_HOVER
        } else {
            CRAIL_LIGHT
        }
    } else if hovered {
        CRAIL_DEEP
    } else {
        CRAIL
    };
    let c = rect.center();
    let r = rect.width() / 2.0;
    painter.circle_filled(c, r, fill);
    painter.circle_stroke(c, r - 0.5, Stroke::new(1.0, border));
    paint_icon(
        painter,
        rect.shrink(9.0),
        if is_finish { Icon::Check } else { Icon::X },
        color,
    );
}

fn draw_wave_bars(
    painter: &Painter,
    center_x: f32,
    center_y: f32,
    level: f32,
    time: f32,
    base_scales: &[f32],
    bar_w: f32,
    max_h: f32,
    color: Color32,
    opacity: f32,
) {
    let count = base_scales.len();
    let gap = 3.0f32;
    let total = count as f32 * bar_w + (count.saturating_sub(1)) as f32 * gap;
    let mid = (count as f32 - 1.0) / 2.0;
    let min_h = 3.0f32;
    for (i, base_scale) in base_scales.iter().enumerate() {
        let height = if level <= 0.0 {
            min_h
        } else {
            let distance = (i as f32 - mid).abs();
            let flow_wave = (time * 1.2 - distance * 0.6).sin() * 0.15;
            let turbulence = (time * 2.5 + i as f32 * 1.7).cos() * 0.12 * level;
            let dynamic_scale = base_scale + flow_wave * level + turbulence;
            (min_h + level * dynamic_scale * (max_h - min_h)).clamp(min_h, max_h)
        };
        let x = center_x - total / 2.0 + i as f32 * (bar_w + gap) + bar_w / 2.0;
        let rect = Rect::from_center_size(pos2(x, center_y), vec2(bar_w, height));
        painter.rect_filled(
            rect,
            CornerRadius::same(2),
            with_alpha(color, (opacity * 255.0).round() as u8),
        );
    }
}

// ============================================================================
// VOCABULARY LEARNING NOTIFICATION
// ============================================================================

#[derive(Clone, Copy)]
struct NotifColors {
    dark: bool,
    bg: Color32,
    border: Color32,
    text: Color32,
    muted: Color32,
    subtle: Color32,
    sage: Color32,
    red: Color32,
    footer_border: Color32,
    ignore_hover: Color32,
    add_hover: Color32,
    badge_bg: Color32,
    sage_bg: Color32,
}

impl NotifColors {
    fn new(dark: bool) -> Self {
        if dark {
            Self {
                dark,
                bg: DARK_HEADER,
                border: rgba(232, 230, 220, 30),
                text: PAPER,
                muted: Color32::from_rgb(0x99, 0x99, 0x99),
                subtle: Color32::from_rgb(0x77, 0x77, 0x77),
                sage: SAGE_LIGHT,
                red: RED_DARK,
                footer_border: rgba(232, 230, 220, 26),
                ignore_hover: rgba(250, 249, 245, 15),
                add_hover: rgba(156, 173, 133, 26),
                badge_bg: rgba(156, 173, 133, 38),
                sage_bg: rgba(156, 173, 133, 38),
            }
        } else {
            Self {
                dark,
                bg: Color32::WHITE,
                border: SAND,
                text: INK,
                muted: STONE_500,
                subtle: Color32::from_rgb(0xA8, 0xA2, 0x9E),
                sage: SAGE,
                red: RED_DARK,
                footer_border: SAND,
                ignore_hover: rgba(20, 20, 19, 8),
                add_hover: rgba(120, 140, 93, 20),
                badge_bg: rgba(120, 140, 93, 31),
                sage_bg: rgba(120, 140, 93, 31),
            }
        }
    }
}

enum DiffLayout {
    Inline {
        orig: Arc<Galley>,
        corr: Arc<Galley>,
    },
    Stacked {
        orig: Arc<Galley>,
        corr: Arc<Galley>,
    },
}

struct CardLayout {
    word: Arc<Galley>,
    badge: Arc<Galley>,
    diff: DiffLayout,
    reason: Option<Arc<Galley>>,
    error: Option<Arc<Galley>>,
    word_h: f32,
    diff_h: f32,
    height: f32,
}

struct LearningCard {
    suggestion: LearningSuggestion,
    remaining: f32,
    hovered: bool,
    submitting: bool,
    error: Option<String>,
}

fn category_label(category: &str) -> String {
    match category {
        "proper_noun" => "专有名词".to_string(),
        "term" => "专业术语".to_string(),
        "frequent" => "高频词汇".to_string(),
        other => other.to_string(),
    }
}

fn card_layout(
    painter: &Painter,
    suggestion: &LearningSuggestion,
    error: Option<&str>,
    nc: &NotifColors,
) -> CardLayout {
    let inner_w = 320.0 - 32.0;
    let header_h = 18.0;
    let footer_h = 40.0;

    let word_text = truncate_to_width(painter, &suggestion.word, font(18.0), inner_w - 90.0);
    let word = painter.layout_no_wrap(word_text, font(18.0), nc.text);
    let badg_text = category_label(&suggestion.category);
    let badge = painter.layout_no_wrap(badg_text, font(11.0), nc.sage);
    let word_h = word.size().y.max(18.0);

    let mono = mono_font(14.0);
    let arrow_w = 18.0f32;
    let gap = 8.0f32;
    let corr_box_extra = 12.0f32;
    let orig_full = painter.layout_no_wrap(suggestion.original.clone(), mono.clone(), nc.red);
    let corr_full = painter.layout_no_wrap(suggestion.corrected.clone(), mono.clone(), nc.sage);
    let fits = orig_full.size().x + gap + arrow_w + gap + corr_full.size().x + corr_box_extra
        <= inner_w;
    let diff = if fits {
        DiffLayout::Inline {
            orig: orig_full,
            corr: corr_full,
        }
    } else {
        let orig = painter.layout(suggestion.original.clone(), mono.clone(), nc.red, inner_w);
        let corr = painter.layout(
            suggestion.corrected.clone(),
            mono,
            nc.sage,
            (inner_w - corr_box_extra).max(40.0),
        );
        DiffLayout::Stacked { orig, corr }
    };
    let diff_h = match &diff {
        DiffLayout::Inline { orig, corr } => orig.size().y.max(corr.size().y + 4.0).max(18.0),
        DiffLayout::Stacked { orig, corr } => orig.size().y + 6.0 + corr.size().y + 4.0,
    };

    let reason = if suggestion.reason.trim().is_empty() {
        None
    } else {
        Some(painter.layout(
            suggestion.reason.clone(),
            font(12.0),
            nc.muted,
            inner_w,
        ))
    };
    let error_galley = error.map(|message| {
        painter.layout(message.to_string(), font(11.0), nc.red, inner_w)
    });

    let reason_h = reason.as_ref().map(|g| g.size().y).unwrap_or(0.0);
    let error_h = error_galley
        .as_ref()
        .map(|g| 6.0 + g.size().y)
        .unwrap_or(0.0);
    let height = 16.0
        + header_h
        + 8.0
        + word_h
        + 10.0
        + diff_h
        + 10.0
        + reason_h
        + error_h
        + 12.0
        + footer_h;

    CardLayout {
        word,
        badge,
        diff,
        reason,
        error: error_galley,
        word_h,
        diff_h,
        height,
    }
}

fn paint_strikethrough(painter: &Painter, pos: Pos2, galley: &Arc<Galley>, color: Color32) {
    for row in &galley.rows {
        let r = row.rect().translate(pos.to_vec2());
        if r.width() <= 0.0 {
            continue;
        }
        painter.line_segment(
            [pos2(r.left(), r.center().y), pos2(r.right(), r.center().y)],
            Stroke::new(2.0, color),
        );
    }
}

fn draw_notification_card(
    ui: &mut Ui,
    rect: Rect,
    card: &LearningCard,
    layout: &CardLayout,
    nc: &NotifColors,
) -> (bool, bool) {
    let painter = ui.painter().clone();
    let footer_h = 40.0f32;
    let footer_y = rect.bottom() - footer_h;
    let mid_x = rect.center().x;
    let ignore_rect = Rect::from_min_max(pos2(rect.left(), footer_y), pos2(mid_x, rect.bottom()));
    let add_rect = Rect::from_min_max(
        pos2(mid_x + 0.5, footer_y),
        pos2(rect.right(), rect.bottom()),
    );

    let sense = if card.submitting {
        Sense::hover()
    } else {
        Sense::click()
    };
    let ignore_resp = ui
        .interact(
            ignore_rect,
            Id::unique(("notif_ignore", card.suggestion.id.as_str())),
            sense,
        )
        .on_hover_cursor(if card.submitting {
            CursorIcon::Default
        } else {
            CursorIcon::PointingHand
        });
    let add_resp = ui
        .interact(
            add_rect,
            Id::unique(("notif_add", card.suggestion.id.as_str())),
            sense,
        )
        .on_hover_cursor(if card.submitting {
            CursorIcon::Default
        } else {
            CursorIcon::PointingHand
        });

    // Card background + shadow.
    painter.rect_filled(
        rect.translate(vec2(0.0, 4.0)).expand(2.0),
        CornerRadius::same(16),
        rgba(0, 0, 0, if nc.dark { 60 } else { 18 }),
    );
    painter.rect_filled(rect, CornerRadius::same(16), nc.bg);

    // Footer hover backgrounds (matching rounded bottom corners).
    if ignore_resp.hovered() && !card.submitting {
        painter.rect_filled(
            ignore_rect,
            CornerRadius {
                nw: 0,
                ne: 0,
                sw: 16,
                se: 0,
            },
            nc.ignore_hover,
        );
    }
    if add_resp.hovered() && !card.submitting {
        painter.rect_filled(
            add_rect,
            CornerRadius {
                nw: 0,
                ne: 0,
                sw: 0,
                se: 16,
            },
            nc.add_hover,
        );
    }

    let inner_left = rect.left() + 16.0;
    let inner_right = rect.right() - 16.0;
    let mut y = rect.top() + 16.0;

    // Header row.
    let header_cy = y + 9.0;
    paint_icon(
        &painter,
        Rect::from_min_size(pos2(inner_left, y + 1.0), Vec2::splat(16.0)),
        Icon::Sparkles,
        nc.sage,
    );
    painter.text(
        pos2(inner_left + 22.0, header_cy),
        Align2::LEFT_CENTER,
        "学习建议",
        font(12.0),
        nc.muted,
    );
    painter.text(
        pos2(inner_right, header_cy),
        Align2::RIGHT_CENTER,
        format!("{}s", card.remaining.ceil().max(0.0) as i32),
        font(11.0),
        nc.subtle,
    );
    y += 18.0 + 8.0;

    // Word + category badge.
    painter.galley(pos2(inner_left, y), Arc::clone(&layout.word), nc.text);
    let badge_w = layout.badge.size().x + 16.0;
    let badge_h = 18.0f32;
    let mut badge_x = inner_left + layout.word.size().x + 8.0;
    if badge_x + badge_w > inner_right {
        badge_x = (inner_right - badge_w).max(inner_left);
    }
    let badge_y = y + (layout.word_h - badge_h) / 2.0;
    let badge_rect = Rect::from_min_size(pos2(badge_x, badge_y), vec2(badge_w, badge_h));
    painter.rect_filled(badge_rect, CornerRadius::same(9), nc.badge_bg);
    painter.galley(
        pos2(
            badge_rect.left() + 8.0,
            badge_rect.center().y - layout.badge.size().y / 2.0,
        ),
        Arc::clone(&layout.badge),
        nc.sage,
    );
    y += layout.word_h + 10.0;

    // Diff display.
    match &layout.diff {
        DiffLayout::Inline { orig, corr } => {
            let orig_y = y + (layout.diff_h - orig.size().y) / 2.0;
            painter.galley(pos2(inner_left, orig_y), Arc::clone(orig), nc.red);
            paint_strikethrough(
                &painter,
                pos2(inner_left, orig_y),
                orig,
                with_alpha(nc.red, 204),
            );
            let arrow_cx = inner_left + orig.size().x + 8.0 + 9.0;
            let arrow_cy = y + layout.diff_h / 2.0;
            let arrow_color = if nc.dark { STONE_500 } else { STONE_300 };
            let arrow_stroke = Stroke::new(1.4, arrow_color);
            painter.line_segment(
                [pos2(arrow_cx - 6.0, arrow_cy), pos2(arrow_cx + 6.0, arrow_cy)],
                arrow_stroke,
            );
            painter.line_segment(
                [pos2(arrow_cx + 1.5, arrow_cy - 4.0), pos2(arrow_cx + 6.0, arrow_cy)],
                arrow_stroke,
            );
            painter.line_segment(
                [pos2(arrow_cx + 1.5, arrow_cy + 4.0), pos2(arrow_cx + 6.0, arrow_cy)],
                arrow_stroke,
            );
            let corr_x = arrow_cx + 9.0 + 8.0;
            let corr_h = corr.size().y + 4.0;
            let corr_y = y + (layout.diff_h - corr_h) / 2.0;
            let corr_rect =
                Rect::from_min_size(pos2(corr_x, corr_y), vec2(corr.size().x + 12.0, corr_h));
            painter.rect_filled(corr_rect, CornerRadius::same(4), nc.sage_bg);
            painter.galley(
                pos2(corr_x + 6.0, corr_y + 2.0),
                Arc::clone(corr),
                nc.sage,
            );
        }
        DiffLayout::Stacked { orig, corr } => {
            let orig_pos = pos2(inner_left, y);
            painter.galley(orig_pos, Arc::clone(orig), nc.red);
            paint_strikethrough(&painter, orig_pos, orig, with_alpha(nc.red, 204));
            let corr_y = y + orig.size().y + 6.0;
            let corr_rect = Rect::from_min_size(
                pos2(inner_left, corr_y),
                vec2((corr.size().x + 12.0).min(inner_w_of(rect)), corr.size().y + 4.0),
            );
            painter.rect_filled(corr_rect, CornerRadius::same(4), nc.sage_bg);
            painter.galley(
                pos2(inner_left + 6.0, corr_y + 2.0),
                Arc::clone(corr),
                nc.sage,
            );
        }
    }
    y += layout.diff_h + 10.0;

    // Reason.
    if let Some(reason) = &layout.reason {
        painter.galley(pos2(inner_left, y), Arc::clone(reason), nc.muted);
        y += reason.size().y;
    }
    // Inline error (only shown if adding the word failed).
    if let Some(error) = &layout.error {
        y += 6.0;
        painter.galley(pos2(inner_left, y), Arc::clone(error), nc.red);
    }

    // Footer divider lines.
    painter.line_segment(
        [pos2(rect.left(), footer_y), pos2(rect.right(), footer_y)],
        Stroke::new(1.0, nc.footer_border),
    );
    painter.line_segment(
        [pos2(mid_x, footer_y + 1.0), pos2(mid_x, rect.bottom() - 1.0)],
        Stroke::new(1.0, nc.footer_border),
    );

    // Footer buttons.
    let ignore_color = if card.submitting {
        with_alpha(nc.muted, 128)
    } else {
        nc.muted
    };
    let add_color = if card.submitting {
        with_alpha(nc.sage, 128)
    } else {
        nc.sage
    };
    let ignore_galley = painter.layout_no_wrap("忽略".to_string(), font(14.0), ignore_color);
    let ignore_w = 16.0 + 6.0 + ignore_galley.size().x;
    let icx = ignore_rect.center().x;
    let icy = ignore_rect.center().y;
    paint_icon(
        &painter,
        Rect::from_center_size(pos2(icx - ignore_w / 2.0 + 8.0, icy), Vec2::splat(16.0)),
        Icon::X,
        ignore_color,
    );
    painter.galley(
        pos2(icx - ignore_w / 2.0 + 22.0, icy - ignore_galley.size().y / 2.0),
        ignore_galley,
        ignore_color,
    );

    let add_galley = painter.layout_no_wrap("添加".to_string(), font(14.0), add_color);
    let add_w = 16.0 + 6.0 + add_galley.size().x;
    let acx = add_rect.center().x;
    let acy = add_rect.center().y;
    paint_icon(
        &painter,
        Rect::from_center_size(pos2(acx - add_w / 2.0 + 8.0, acy), Vec2::splat(16.0)),
        Icon::Check,
        add_color,
    );
    painter.galley(
        pos2(acx - add_w / 2.0 + 22.0, acy - add_galley.size().y / 2.0),
        add_galley,
        add_color,
    );

    // Border on top for crisp edges.
    painter.rect_stroke(
        rect,
        CornerRadius::same(16),
        Stroke::new(1.0, nc.border),
        StrokeKind::Inside,
    );

    (
        add_resp.clicked() && !card.submitting,
        ignore_resp.clicked() && !card.submitting,
    )
}

fn inner_w_of(rect: Rect) -> f32 {
    rect.width() - 32.0
}

pub struct NotificationState {
    visible: bool,
    cards: Vec<LearningCard>,
    dark: bool,
    config_loaded: bool,
    last_frame: Option<Instant>,
    repaint_boost: u8,
}

impl NotificationState {
    pub fn new() -> Self {
        Self {
            visible: false,
            cards: Vec::new(),
            dark: false,
            config_loaded: false,
            last_frame: None,
            repaint_boost: 0,
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible && !self.cards.is_empty()
    }

    fn boost(&mut self) {
        self.repaint_boost = self.repaint_boost.max(2);
    }

    fn load_config(&mut self, core: &Arc<Core>) {
        self.dark = core.runtime_theme() == "dark";
        self.config_loaded = true;
    }

    pub fn handle_event(&mut self, event: &AppEvent, core: &Arc<Core>) {
        match event {
            AppEvent::VocabularyLearningSuggestion(suggestion) => {
                if self
                    .cards
                    .iter()
                    .any(|c| c.suggestion.word == suggestion.word)
                {
                    return;
                }
                self.cards.push(LearningCard {
                    suggestion: suggestion.clone(),
                    remaining: 5.0,
                    hovered: false,
                    submitting: false,
                    error: None,
                });
                while self.cards.len() > 3 {
                    self.cards.remove(0);
                }
                core.note_learning_suggestion(
                    suggestion.id.clone(),
                    suggestion.word.clone(),
                );
                self.visible = true;
                self.last_frame = None;
                self.boost();
            }
            AppEvent::ConfigUpdated => {
                self.load_config(core);
                self.boost();
            }
            _ => {}
        }
    }

    fn add_card(&mut self, core: &Arc<Core>, idx: usize) {
        let word = {
            let Some(card) = self.cards.get(idx) else {
                return;
            };
            if card.submitting {
                return;
            }
            card.suggestion.word.clone()
        };
        if let Some(card) = self.cards.get_mut(idx) {
            card.submitting = true;
            card.error = None;
        }
        // Synchronous config write: quick (same as old frontend invoke).
        match core.add_learned_word(&word, "auto") {
            Ok(()) => {
                if idx < self.cards.len() {
                    self.cards.remove(idx);
                }
            }
            Err(e) => {
                if let Some(card) = self.cards.get_mut(idx) {
                    card.error = Some(e);
                    card.submitting = false;
                }
            }
        }
        if self.cards.is_empty() {
            self.visible = false;
        }
        self.boost();
    }

    fn dismiss_card(&mut self, core: &Arc<Core>, idx: usize) {
        let id = {
            let Some(card) = self.cards.get(idx) else {
                return;
            };
            card.suggestion.id.clone()
        };
        core.dismiss_learning_suggestion(&id);
        if idx < self.cards.len() {
            self.cards.remove(idx);
        }
        if self.cards.is_empty() {
            self.visible = false;
        }
        self.boost();
    }

    pub fn show(&mut self, ui: &mut Ui, core: &Arc<Core>) {
        if !self.is_visible() {
            return;
        }
        if !self.config_loaded {
            self.load_config(core);
        }
        let ctx = ui.ctx().clone();
        let now = Instant::now();
        let dt = self
            .last_frame
            .map(|t| now.saturating_duration_since(t).as_secs_f32().clamp(0.0, 0.5))
            .unwrap_or(0.0);
        self.last_frame = Some(now);

        // Keyboard acts on the first card only (fixes old bug acting on all).
        let can_act = self.cards.first().is_some_and(|c| !c.submitting);
        if can_act {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
                self.add_card(core, 0);
            } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                self.dismiss_card(core, 0);
            }
        }
        if self.cards.is_empty() {
            self.visible = false;
            ctx.request_repaint();
            return;
        }

        let nc = NotifColors::new(self.dark);
        let mut add_ids: Vec<String> = Vec::new();
        let mut dismiss_ids: Vec<String> = Vec::new();
        let mut hover_flags: Vec<bool> = vec![false; self.cards.len()];

        egui::CentralPanel::default()
            .frame(Frame::NONE)
            .show(ui, |ui| {
                let viewport = ui.max_rect();
                let layouts: Vec<CardLayout> = self
                    .cards
                    .iter()
                    .map(|card| {
                        card_layout(
                            ui.painter(),
                            &card.suggestion,
                            card.error.as_deref(),
                            &nc,
                        )
                    })
                    .collect();
                let gap = 12.0f32;
                let total_h: f32 = layouts.iter().map(|l| l.height).sum::<f32>()
                    + gap * self.cards.len().saturating_sub(1) as f32;
                let bottom_margin = 24.0f32;
                let mut y = (viewport.bottom() - bottom_margin - total_h).max(8.0);
                let hover_pos = ui.input(|i| i.pointer.hover_pos());
                for i in 0..self.cards.len() {
                    let rect = Rect::from_min_size(
                        pos2(viewport.center().x - 160.0, y),
                        vec2(320.0, layouts[i].height),
                    );
                    let hovered = hover_pos.is_some_and(|p| rect.contains(p));
                    hover_flags[i] = hovered;
                    let (add_clicked, dismiss_clicked) =
                        draw_notification_card(ui, rect, &self.cards[i], &layouts[i], &nc);
                    if add_clicked {
                        add_ids.push(self.cards[i].suggestion.id.clone());
                    }
                    if dismiss_clicked {
                        dismiss_ids.push(self.cards[i].suggestion.id.clone());
                    }
                    y += layouts[i].height + gap;
                }
            });

        // Countdown ticking (paused while hovered).
        let mut expired_ids: Vec<String> = Vec::new();
        for (i, card) in self.cards.iter_mut().enumerate() {
            let hovered = hover_flags.get(i).copied().unwrap_or(false);
            card.hovered = hovered;
            if !hovered && !card.submitting && card.remaining > 0.0 {
                card.remaining -= dt;
                if card.remaining <= 0.0 {
                    card.remaining = 0.0;
                    expired_ids.push(card.suggestion.id.clone());
                }
            }
        }

        // Apply dismiss / expiry first, then adds (IDs keep indices stable).
        for id in expired_ids.iter().chain(dismiss_ids.iter()) {
            if let Some(idx) = self
                .cards
                .iter()
                .position(|c| c.suggestion.id == *id)
            {
                core.dismiss_learning_suggestion(id);
                self.cards.remove(idx);
            }
        }
        for id in add_ids {
            if let Some(idx) = self
                .cards
                .iter()
                .position(|c| c.suggestion.id == id)
            {
                self.add_card(core, idx);
            }
        }

        if self.cards.is_empty() {
            self.visible = false;
            ctx.request_repaint();
        } else {
            // Countdown label and auto-dismiss.
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        if self.repaint_boost > 0 {
            self.repaint_boost -= 1;
            ctx.request_repaint();
        }
    }
}

// ============================================================================
// ASSISTANT RESULT PANEL
// ============================================================================

#[derive(Clone, Copy)]
struct PanelColors {
    dark: bool,
    bg: Color32,
    border: Color32,
    border_soft: Color32,
    header_bg: Color32,
    content_bg: Color32,
    footer_bg: Color32,
    text: Color32,
    muted: Color32,
    faint: Color32,
    placeholder: Color32,
    bubble_bg: Color32,
    bubble_border: Color32,
    divider: Color32,
    input_bg: Color32,
    input_border: Color32,
    secondary_bg: Color32,
    secondary_hover_bg: Color32,
    secondary_border: Color32,
    secondary_text: Color32,
    icon_hover_bg: Color32,
    error_bg: Color32,
    error_border: Color32,
    error_text: Color32,
    pill_bg: Color32,
    jump_bg: Color32,
    jump_border: Color32,
    disabled_bg: Color32,
    disabled_text: Color32,
}

impl PanelColors {
    fn new(dark: bool) -> Self {
        if dark {
            Self {
                dark,
                bg: DARK_BG,
                border: rgba(232, 230, 220, 26),
                border_soft: rgba(232, 230, 220, 20),
                header_bg: DARK_HEADER,
                content_bg: DARK_CONTENT,
                footer_bg: DARK_HEADER,
                text: Color32::from_rgb(0xE8, 0xE6, 0xDC),
                muted: Color32::from_rgb(0x99, 0x99, 0x99),
                faint: Color32::from_rgb(0x77, 0x77, 0x77),
                placeholder: rgba(160, 160, 160, 130),
                bubble_bg: rgba(255, 255, 255, 8),
                bubble_border: rgba(232, 230, 220, 15),
                divider: rgba(232, 230, 220, 20),
                input_bg: rgba(255, 255, 255, 13),
                input_border: rgba(255, 255, 255, 26),
                secondary_bg: rgba(255, 255, 255, 13),
                secondary_hover_bg: rgba(255, 255, 255, 26),
                secondary_border: Color32::from_rgb(0x33, 0x33, 0x33),
                secondary_text: Color32::from_rgb(0xCC, 0xCC, 0xCC),
                icon_hover_bg: rgba(255, 255, 255, 20),
                error_bg: rgba(239, 68, 68, 20),
                error_border: rgba(239, 68, 68, 51),
                error_text: RED_DARK,
                pill_bg: rgba(255, 255, 255, 20),
                jump_bg: rgba(255, 255, 255, 31),
                jump_border: rgba(255, 255, 255, 38),
                disabled_bg: Color32::from_rgb(0x33, 0x33, 0x33),
                disabled_text: Color32::from_rgb(0x66, 0x66, 0x66),
            }
        } else {
            Self {
                dark,
                bg: PAPER,
                border: SAND,
                border_soft: rgba(232, 230, 220, 180),
                header_bg: SAND,
                content_bg: Color32::WHITE,
                footer_bg: SAND,
                text: INK,
                muted: STONE_500,
                faint: STONE_500,
                placeholder: rgba(120, 113, 108, 150),
                bubble_bg: rgba(0, 0, 0, 5),
                bubble_border: rgba(0, 0, 0, 10),
                divider: rgba(0, 0, 0, 15),
                input_bg: rgba(0, 0, 0, 8),
                input_border: rgba(0, 0, 0, 20),
                secondary_bg: Color32::WHITE,
                secondary_hover_bg: rgba(0, 0, 0, 8),
                secondary_border: SAND,
                secondary_text: INK,
                icon_hover_bg: rgba(0, 0, 0, 15),
                error_bg: rgba(239, 68, 68, 13),
                error_border: rgba(239, 68, 68, 51),
                error_text: RED_LIGHT,
                pill_bg: rgba(0, 0, 0, 15),
                jump_bg: rgba(0, 0, 0, 15),
                jump_border: rgba(0, 0, 0, 20),
                disabled_bg: Color32::from_rgb(0xDD, 0xDD, 0xDD),
                disabled_text: Color32::from_rgb(0x99, 0x99, 0x99),
            }
        }
    }
}

fn input_edit_id() -> Id {
    Id::unique("result_panel_input_edit")
}

/// Consume a plain Enter press (without Shift) from the input queue so the
/// multiline `TextEdit` does not insert a newline in the same frame.
fn consume_enter_without_shift(ctx: &egui::Context) -> bool {
    ctx.input_mut(|input| {
        let has_plain_enter = input.events.iter().any(|event| {
            matches!(
                event,
                egui::Event::Key {
                    key: Key::Enter,
                    pressed: true,
                    modifiers,
                    ..
                } if !modifiers.shift
            )
        });
        if !has_plain_enter {
            return false;
        }
        input.events.retain(|event| match event {
            egui::Event::Key {
                key: Key::Enter,
                pressed: true,
                modifiers,
                ..
            } if !modifiers.shift => false,
            egui::Event::Text(text) if text == "\n" || text == "\r" => false,
            _ => true,
        });
        true
    })
}

fn draw_turn_divider(ui: &mut Ui, index: usize, c: &PanelColors) {
    ui.add_space(4.0);
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 22.0), Sense::hover());
    let painter = ui.painter();
    let text = format!("追问 #{}", index);
    let galley = painter.layout_no_wrap(text, font(11.0), c.muted);
    let tx = rect.center().x - galley.size().x / 2.0;
    let cy = rect.center().y;
    painter.galley(
        pos2(tx, cy - galley.size().y / 2.0),
        galley.clone(),
        c.muted,
    );
    let line_stroke = Stroke::new(1.0, c.divider);
    let left_start = rect.left() + 16.0;
    let left_end = (tx - 10.0).max(left_start);
    painter.line_segment([pos2(left_start, cy), pos2(left_end, cy)], line_stroke);
    let right_start = (tx + galley.size().x + 10.0).min(rect.right() - 16.0);
    let right_end = rect.right() - 16.0;
    painter.line_segment([pos2(right_start, cy), pos2(right_end, cy)], line_stroke);
    ui.add_space(2.0);
}

fn draw_user_bubble(
    ui: &mut Ui,
    instruction: &str,
    selected_text: Option<&str>,
    has_selection: bool,
    c: &PanelColors,
) {
    Frame::NONE
        .inner_margin(Margin {
            left: 16,
            right: 16,
            top: 12,
            bottom: 10,
        })
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                let (irect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                paint_icon(ui.painter(), irect.shrink(1.0), Icon::Chat, c.muted);
                ui.add(
                    Label::new(RichText::new(instruction).size(13.0).color(c.text)).wrap(),
                );
            });
            if has_selection {
                if let Some(selected) = selected_text {
                    ui.add_space(6.0);
                    ui.horizontal_top(|ui| {
                        let (irect, _) =
                            ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                        paint_icon(
                            ui.painter(),
                            irect.shrink(1.0),
                            Icon::FileText,
                            c.muted,
                        );
                        let truncated = truncate_chars(selected, 100);
                        ui.add(
                            Label::new(
                                RichText::new(format!("原文: {}", truncated))
                                    .size(12.0)
                                    .color(c.muted),
                            )
                            .wrap(),
                        );
                    });
                }
            }
        });
}

fn draw_assistant_bubble(
    ui: &mut Ui,
    response: &str,
    asr_time_ms: u64,
    llm_time_ms: u64,
    dark: bool,
    c: &PanelColors,
) {
    Frame::NONE
        .inner_margin(Margin {
            left: 16,
            right: 16,
            top: 0,
            bottom: 10,
        })
        .show(ui, |ui| {
            Frame::NONE
                .fill(c.bubble_bg)
                .stroke(Stroke::new(1.0, c.bubble_border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin {
                    left: 12,
                    right: 12,
                    top: 8,
                    bottom: 8,
                })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    crate::ui::markdown::show_markdown(ui, response, dark);
                });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let (irect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
                paint_icon(ui.painter(), irect, Icon::Clock, c.faint);
                ui.add(
                    Label::new(
                        RichText::new(format_timing_display(asr_time_ms, llm_time_ms))
                            .size(11.0)
                            .color(c.faint),
                    ),
                );
            });
        });
}

fn draw_loading_bubble(ui: &mut Ui, c: &PanelColors) {
    Frame::NONE
        .inner_margin(Margin {
            left: 16,
            right: 16,
            top: 0,
            bottom: 10,
        })
        .show(ui, |ui| {
            Frame::NONE
                .fill(c.bubble_bg)
                .stroke(Stroke::new(1.0, c.bubble_border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin {
                    left: 12,
                    right: 12,
                    top: 12,
                    bottom: 12,
                })
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let time = ui.input(|i| i.time);
                        let (irect, _) =
                            ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                        paint_spinner(ui.painter(), irect.center(), 5.5, c.muted, time);
                        ui.add_space(2.0);
                        ui.add(Label::new(
                            RichText::new("AI 思考中...").size(13.0).color(c.muted),
                        ));
                    });
                });
        });
}

fn draw_error_bubble(ui: &mut Ui, message: &str, c: &PanelColors) {
    Frame::NONE
        .inner_margin(Margin {
            left: 16,
            right: 16,
            top: 0,
            bottom: 10,
        })
        .show(ui, |ui| {
            Frame::NONE
                .fill(c.error_bg)
                .stroke(Stroke::new(1.0, c.error_border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin {
                    left: 12,
                    right: 12,
                    top: 8,
                    bottom: 8,
                })
                .show(ui, |ui| {
                    ui.horizontal_top(|ui| {
                        let (irect, _) =
                            ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                        paint_icon(
                            ui.painter(),
                            irect.shrink(1.0),
                            Icon::Alert,
                            c.error_text,
                        );
                        ui.add(
                            Label::new(
                                RichText::new(message).size(13.0).color(c.error_text),
                            )
                            .wrap(),
                        );
                    });
                });
        });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CopyFeedback {
    Latest,
    All,
}

pub struct ResultPanelState {
    visible: bool,
    turns: Vec<ConversationTurnPayload>,
    pending: Option<TurnPendingPayload>,
    error: Option<String>,
    input: String,
    sending_text: bool,
    async_errors: Arc<Mutex<Vec<String>>>,
    dark: bool,
    config_loaded: bool,
    copy_feedback: Option<CopyFeedback>,
    copy_feedback_until: Option<Instant>,
    scroll_to_bottom: bool,
    at_bottom: bool,
    auto_scroll_frames: u8,
    pulled: bool,
    focus_pending: bool,
    repaint_boost: u8,
}

impl ResultPanelState {
    pub fn new() -> Self {
        Self {
            visible: false,
            turns: Vec::new(),
            pending: None,
            error: None,
            input: String::new(),
            sending_text: false,
            async_errors: Arc::new(Mutex::new(Vec::new())),
            dark: false,
            config_loaded: false,
            copy_feedback: None,
            copy_feedback_until: None,
            scroll_to_bottom: false,
            at_bottom: true,
            auto_scroll_frames: 0,
            pulled: false,
            focus_pending: false,
            repaint_boost: 0,
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    fn boost(&mut self) {
        self.repaint_boost = self.repaint_boost.max(2);
    }

    fn load_config(&mut self, core: &Arc<Core>) {
        let theme = core.runtime_theme();
        let theme = if theme.is_empty() {
            core.config_snapshot().theme
        } else {
            theme
        };
        self.dark = theme == "dark";
        self.config_loaded = true;
    }

    fn clear_local(&mut self) {
        self.visible = false;
        self.turns.clear();
        self.pending = None;
        self.error = None;
        self.input.clear();
        self.sending_text = false;
        self.copy_feedback = None;
        self.copy_feedback_until = None;
        self.scroll_to_bottom = false;
        self.at_bottom = true;
        self.auto_scroll_frames = 0;
        self.pulled = false;
        self.focus_pending = false;
        self.boost();
    }

    fn dismiss_local(&mut self, core: &Arc<Core>) {
        core.dismiss_conversation();
        self.clear_local();
    }

    pub fn handle_event(&mut self, event: &AppEvent, core: &Arc<Core>) {
        match event {
            AppEvent::AssistantTurnComplete(payload) => {
                self.handle_turn_complete(payload, core);
            }
            AppEvent::AssistantTurnPending(payload) => {
                let was_visible = self.visible;
                self.visible = true;
                self.pending = Some(payload.clone());
                self.error = None;
                self.sending_text = false;
                if self.turns.is_empty() {
                    if let Some(state) = core.get_conversation_state() {
                        if !state.turns.is_empty() {
                            self.turns = state.turns;
                            self.pulled = true;
                        }
                    }
                }
                if !was_visible {
                    self.focus_pending = true;
                    self.at_bottom = true;
                    self.scroll_to_bottom = true;
                } else if self.at_bottom {
                    self.scroll_to_bottom = true;
                }
                self.boost();
            }
            AppEvent::AssistantTurnError(payload) => {
                let was_visible = self.visible;
                self.visible = true;
                self.error = Some(payload.error_message.clone());
                self.pending = None;
                self.sending_text = false;
                if !was_visible {
                    self.focus_pending = true;
                    self.at_bottom = true;
                }
                if self.at_bottom {
                    self.scroll_to_bottom = true;
                }
                self.boost();
            }
            AppEvent::AssistantConversationCleared | AppEvent::HideResultPanel => {
                self.clear_local();
            }
            AppEvent::ConfigUpdated => {
                self.load_config(core);
                self.boost();
            }
            _ => {}
        }
    }

    fn handle_turn_complete(&mut self, payload: &TurnCompletePayload, core: &Arc<Core>) {
        let was_visible = self.visible;
        self.visible = true;
        self.pending = None;
        self.error = None;
        self.sending_text = false;
        self.copy_feedback = None;
        self.copy_feedback_until = None;

        if !payload.is_followup {
            self.turns = vec![payload.turn.clone()];
            self.pulled = true;
        } else {
            if self.turns.is_empty() {
                if let Some(state) = core.get_conversation_state() {
                    if !state.turns.is_empty() {
                        self.turns = state.turns;
                        self.pulled = true;
                    }
                }
            }
            let duplicate = self.turns.last().is_some_and(|last| {
                last.user_instruction == payload.turn.user_instruction
                    && last.assistant_response == payload.turn.assistant_response
                    && last.asr_time_ms == payload.turn.asr_time_ms
                    && last.llm_time_ms == payload.turn.llm_time_ms
            });
            if !duplicate {
                self.turns.push(payload.turn.clone());
            }
            if self.turns.is_empty() {
                self.turns.push(payload.turn.clone());
            }
            self.pulled = true;
        }
        if !was_visible {
            self.focus_pending = true;
            self.at_bottom = true;
            self.scroll_to_bottom = true;
        } else if self.at_bottom {
            self.scroll_to_bottom = true;
        }
        self.boost();
    }

    fn set_copy_feedback(&mut self, feedback: CopyFeedback) {
        self.copy_feedback = Some(feedback);
        self.copy_feedback_until = Some(Instant::now() + Duration::from_secs(2));
    }

    fn copy_latest(&mut self, core: &Arc<Core>) {
        if self.turns.is_empty() {
            return;
        }
        match core.copy_latest_reply() {
            Ok(()) => self.set_copy_feedback(CopyFeedback::Latest),
            Err(e) => {
                self.error = Some(e);
                self.boost();
            }
        }
        self.boost();
    }

    fn copy_all(&mut self, core: &Arc<Core>) {
        if self.turns.is_empty() {
            return;
        }
        match core.copy_full_conversation() {
            Ok(()) => self.set_copy_feedback(CopyFeedback::All),
            Err(e) => {
                self.error = Some(e);
                self.boost();
            }
        }
        self.boost();
    }

    fn send_input(&mut self, core: &Arc<Core>, ctx: &egui::Context) {
        let text = self.input.trim().to_string();
        if text.is_empty() || self.pending.is_some() || self.sending_text {
            return;
        }
        self.input.clear();
        self.sending_text = true;
        self.error = None;
        self.copy_feedback = None;
        self.copy_feedback_until = None;
        let core2 = Arc::clone(core);
        let errors = Arc::clone(&self.async_errors);
        let ui_ctx = ctx.clone();
        core.rt.spawn(async move {
            if let Err(e) = core2.send_text_question(text).await {
                errors
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(e);
                ui_ctx.request_repaint();
            }
        });
        self.boost();
    }

    fn draw_header(&mut self, ui: &mut Ui, core: &Arc<Core>, c: &PanelColors) {
        let header_frame = Frame::NONE
            .fill(c.header_bg)
            .corner_radius(CornerRadius {
                nw: 12,
                ne: 12,
                sw: 0,
                se: 0,
            })
            .inner_margin(Margin {
                left: 16,
                right: 16,
                top: 10,
                bottom: 10,
            });
        let resp = egui::Panel::top("result_panel_header")
            .frame(header_frame)
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (irect, _) =
                        ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                    paint_robot_icon(ui.painter(), irect, c.text);
                    ui.add(Label::new(
                        RichText::new("AI 助手").size(14.0).strong().color(c.text),
                    ));
                    if self.turns.len() > 1 {
                        Frame::NONE
                            .fill(c.pill_bg)
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin {
                                left: 7,
                                right: 7,
                                top: 2,
                                bottom: 2,
                            })
                            .show(ui, |ui| {
                                ui.add(Label::new(
                                    RichText::new(format!("{} 轮", self.turns.len()))
                                        .size(11.0)
                                        .color(c.muted),
                                ));
                            });
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let close = FlatButton {
                            label: "",
                            icon: Icon::X,
                            fill: Color32::TRANSPARENT,
                            hover_fill: c.icon_hover_bg,
                            stroke: Stroke::NONE,
                            text_color: c.muted,
                            padding: vec2(0.0, 0.0),
                            min_size: Vec2::splat(28.0),
                            font_size: 13.0,
                            corner_radius: 6,
                            enabled: true,
                        };
                        if ui.add(close).on_hover_text("关闭 (Esc)").clicked() {
                            self.dismiss_local(core);
                        }
                    });
                });
            });
        let hrect = resp.response.rect;
        ui.painter().line_segment(
            [
                pos2(hrect.left(), hrect.bottom() - 0.5),
                pos2(hrect.right(), hrect.bottom() - 0.5),
            ],
            Stroke::new(1.0, c.border_soft),
        );
        if !self.visible {
            return;
        }
        // Draggable title area (excluding the close button).
        let drag_rect = Rect::from_min_max(
            hrect.min,
            pos2((hrect.right() - 44.0).max(hrect.left()), hrect.bottom()),
        );
        let drag = ui.interact(
            drag_rect,
            ui.scope_id().with("result_panel_header_drag"),
            Sense::click_and_drag(),
        );
        let primary_pressed = ui.input(|i| i.pointer.primary_pressed());
        if drag.drag_started() || (drag.is_pointer_button_down_on() && primary_pressed) {
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
    }

    fn draw_footer(&mut self, ui: &mut Ui, core: &Arc<Core>, c: &PanelColors) {
        let footer_frame = Frame::NONE
            .fill(c.footer_bg)
            .corner_radius(CornerRadius {
                nw: 0,
                ne: 0,
                sw: 12,
                se: 12,
            })
            .inner_margin(Margin {
                left: 16,
                right: 16,
                top: 10,
                bottom: 10,
            });
        let resp = egui::Panel::bottom("result_panel_footer")
            .frame(footer_frame)
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let can_copy = !self.turns.is_empty();
                        let primary_label =
                            if self.copy_feedback == Some(CopyFeedback::Latest) {
                                "已复制"
                            } else if self.turns.len() > 1 {
                                "复制最新回复"
                            } else {
                                "复制"
                            };
                        let primary_icon =
                            if self.copy_feedback == Some(CopyFeedback::Latest) {
                                Icon::CopyCheck
                            } else {
                                Icon::Copy
                            };
                        let primary = FlatButton {
                            label: primary_label,
                            icon: primary_icon,
                            fill: if can_copy { CRAIL } else { c.disabled_bg },
                            hover_fill: if can_copy { CRAIL_HOVER } else { c.disabled_bg },
                            stroke: Stroke::NONE,
                            text_color: if can_copy {
                                Color32::WHITE
                            } else {
                                c.disabled_text
                            },
                            padding: vec2(14.0, 6.0),
                            min_size: vec2(0.0, 32.0),
                            font_size: 13.0,
                            corner_radius: 8,
                            enabled: can_copy,
                        };
                        if ui.add(primary).clicked() {
                            self.copy_latest(core);
                        }
                        if self.turns.len() > 1 {
                            let label =
                                if self.copy_feedback == Some(CopyFeedback::All) {
                                    "已复制全部"
                                } else {
                                    "复制全部"
                                };
                            let icon = if self.copy_feedback == Some(CopyFeedback::All) {
                                Icon::CopyCheck
                            } else {
                                Icon::Copy
                            };
                            let copy_all = FlatButton {
                                label,
                                icon,
                                fill: c.secondary_bg,
                                hover_fill: c.secondary_hover_bg,
                                stroke: Stroke::new(1.0, c.secondary_border),
                                text_color: c.secondary_text,
                                padding: vec2(12.0, 6.0),
                                min_size: vec2(0.0, 32.0),
                                font_size: 13.0,
                                corner_radius: 8,
                                enabled: true,
                            };
                            if ui.add(copy_all).clicked() {
                                self.copy_all(core);
                            }
                        }
                        let close = FlatButton {
                            label: "关闭",
                            icon: Icon::X,
                            fill: c.secondary_bg,
                            hover_fill: c.secondary_hover_bg,
                            stroke: Stroke::new(1.0, c.secondary_border),
                            text_color: c.secondary_text,
                            padding: vec2(12.0, 6.0),
                            min_size: vec2(0.0, 32.0),
                            font_size: 13.0,
                            corner_radius: 8,
                            enabled: true,
                        };
                        if ui.add(close).clicked() {
                            self.dismiss_local(core);
                        }
                    });
                });
            });
        let r = resp.response.rect;
        ui.painter().line_segment(
            [
                pos2(r.left(), r.top() + 0.5),
                pos2(r.right(), r.top() + 0.5),
            ],
            Stroke::new(1.0, c.border_soft),
        );
    }

    fn draw_input(&mut self, ui: &mut Ui, core: &Arc<Core>, c: &PanelColors) {
        let is_processing = self.pending.is_some() || self.sending_text;
        let mut input = std::mem::take(&mut self.input);
        let mut send_clicked = false;

        let frame = Frame::NONE
            .fill(c.bg)
            .inner_margin(Margin {
                left: 16,
                right: 16,
                top: 8,
                bottom: 8,
            });
        let resp = egui::Panel::bottom("result_panel_input")
            .frame(frame)
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let edit_w = (ui.available_width() - 34.0 - 8.0 - 6.0).max(60.0);
                    let edit_frame = Frame::NONE
                        .fill(c.input_bg)
                        .stroke(Stroke::new(1.0, c.input_border))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin {
                            left: 2,
                            right: 2,
                            top: 2,
                            bottom: 2,
                        });
                    edit_frame.show(ui, |ui| {
                        ui.set_width(edit_w);
                        ui.add_enabled_ui(!is_processing, |ui| {
                            ScrollArea::vertical()
                                .id_salt("result_panel_input_scroll")
                                .max_height(72.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::TextEdit::multiline(&mut input)
                                            .id(input_edit_id())
                                            .hint_text(
                                                RichText::new("输入追问...")
                                                    .color(c.placeholder),
                                            )
                                            .desired_rows(1)
                                            .desired_width((edit_w - 16.0).max(40.0))
                                            .frame(Frame::NONE)
                                            .margin(Margin::ZERO)
                                            .font(FontId::proportional(13.0))
                                            .text_color(c.text),
                                    );
                                });
                        });
                    });
                    let can_send = !is_processing && !input.trim().is_empty();
                    let send = FlatButton {
                        label: "",
                        icon: Icon::Send,
                        fill: if can_send { CRAIL } else { c.disabled_bg },
                        hover_fill: if can_send {
                            CRAIL_HOVER
                        } else {
                            c.disabled_bg
                        },
                        stroke: Stroke::NONE,
                        text_color: if can_send {
                            Color32::WHITE
                        } else {
                            c.disabled_text
                        },
                        padding: vec2(0.0, 0.0),
                        min_size: Vec2::splat(34.0),
                        font_size: 13.0,
                        corner_radius: 8,
                        enabled: can_send,
                    };
                    if ui.add(send).clicked() {
                        send_clicked = true;
                    }
                });
            });
        let r = resp.response.rect;
        ui.painter().line_segment(
            [
                pos2(r.left(), r.top() + 0.5),
                pos2(r.right(), r.top() + 0.5),
            ],
            Stroke::new(1.0, c.border_soft),
        );

        self.input = input;
        if send_clicked {
            let ctx = ui.ctx().clone();
            self.send_input(core, &ctx);
        }
    }

    fn draw_messages(&mut self, ui: &mut Ui, c: &PanelColors) {
        let dark = c.dark;
        let turns = std::mem::take(&mut self.turns);
        let pending = self.pending.clone();
        let error = self.error.clone();
        let want_scroll = self.scroll_to_bottom;
        self.scroll_to_bottom = false;
        if want_scroll {
            self.auto_scroll_frames = 20;
        }
        let auto_scroll_frames = self.auto_scroll_frames;
        let force_bottom = want_scroll || auto_scroll_frames > 0;
        let mut new_at_bottom = self.at_bottom;
        let mut jump_clicked = false;

        let frame = Frame::NONE.fill(c.content_bg);
        egui::CentralPanel::default()
            .frame(frame)
            .show(ui, |ui| {
                let area_rect = ui.max_rect();
                let out = ScrollArea::vertical()
                    .id_salt("result_panel_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for (i, turn) in turns.iter().enumerate() {
                            if i > 0 {
                                draw_turn_divider(ui, i, c);
                            }
                            draw_user_bubble(
                                ui,
                                &turn.user_instruction,
                                turn.selected_text.as_deref(),
                                turn.has_selection,
                                c,
                            );
                            draw_assistant_bubble(
                                ui,
                                &turn.assistant_response,
                                turn.asr_time_ms,
                                turn.llm_time_ms,
                                dark,
                                c,
                            );
                        }
                        if let Some(p) = &pending {
                            if !turns.is_empty() {
                                draw_turn_divider(ui, turns.len(), c);
                            }
                            draw_user_bubble(
                                ui,
                                &p.user_instruction,
                                p.selected_text.as_deref(),
                                p.has_selection,
                                c,
                            );
                            draw_loading_bubble(ui, c);
                        }
                        if let Some(message) = &error {
                            draw_error_bubble(ui, message, c);
                        }
                        if turns.is_empty() && pending.is_none() && error.is_none() {
                            ui.add_space(120.0);
                            ui.vertical_centered(|ui| {
                                ui.add(Label::new(
                                    RichText::new("等待 AI 助手结果...")
                                        .size(14.0)
                                        .color(c.muted),
                                ));
                            });
                        }
                        ui.add_space(10.0);
                        if want_scroll {
                            let bottom = ui.min_rect().bottom();
                            let max_rect = ui.max_rect();
                            ui.scroll_to_rect(
                                Rect::from_min_max(
                                    pos2(max_rect.left(), bottom - 1.0),
                                    pos2(max_rect.right(), bottom),
                                ),
                                Some(Align::BOTTOM),
                            );
                        }
                    });

                let max_scroll = (out.content_size.y - out.inner_rect.height()).max(0.0);
                let offset = out.state.clamped_offset().y;
                let at_bottom = max_scroll <= 0.0 || (max_scroll - offset) <= 30.0;
                new_at_bottom = if force_bottom { true } else { at_bottom };
                let jump_visible =
                    !new_at_bottom && (turns.len() > 1 || pending.is_some());
                if jump_visible {
                    let btn_size = vec2(132.0, 28.0);
                    let btn_rect = Rect::from_min_size(
                        pos2(
                            area_rect.right() - 16.0 - btn_size.x,
                            area_rect.bottom() - 8.0 - btn_size.y,
                        ),
                        btn_size,
                    );
                    let btn = FlatButton {
                        label: "查看最新回复",
                        icon: Icon::ChevronDown,
                        fill: c.jump_bg,
                        hover_fill: c.secondary_hover_bg,
                        stroke: Stroke::new(1.0, c.jump_border),
                        text_color: c.text,
                        padding: vec2(10.0, 4.0),
                        min_size: vec2(0.0, 28.0),
                        font_size: 12.0,
                        corner_radius: 14,
                        enabled: true,
                    };
                    if ui.put(btn_rect, btn).clicked() {
                        jump_clicked = true;
                    }
                }
            });

        self.turns = turns;
        self.at_bottom = new_at_bottom;
        if auto_scroll_frames > 0 {
            self.auto_scroll_frames = auto_scroll_frames - 1;
            self.at_bottom = true;
        }
        if jump_clicked {
            self.scroll_to_bottom = true;
            self.at_bottom = true;
            self.auto_scroll_frames = 20;
            self.boost();
        }
        if want_scroll {
            self.boost();
        }
    }

    pub fn show(&mut self, ui: &mut Ui, core: &Arc<Core>) {
        if !self.visible {
            return;
        }
        if !self.config_loaded {
            self.load_config(core);
        }
        let ctx = ui.ctx().clone();

        // Async errors from spawned commands (send_text_question failures).
        let errs: Vec<String> = {
            let mut guard = self.async_errors.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        if !errs.is_empty() {
            self.error = Some(errs.join("\n"));
            self.sending_text = false;
            self.boost();
        }

        // Lazy pull of backend conversation state.
        if !self.pulled {
            self.pulled = true;
            if self.turns.is_empty() && self.pending.is_none() {
                if let Some(ConversationStatePayload { turns, .. }) =
                    core.get_conversation_state()
                {
                    if !turns.is_empty() {
                        self.turns = turns;
                        if self.at_bottom {
                            self.scroll_to_bottom = true;
                        }
                        self.boost();
                    }
                }
            }
        }

        // Copy feedback expiry.
        if let Some(until) = self.copy_feedback_until {
            let now = Instant::now();
            if now >= until {
                self.copy_feedback = None;
                self.copy_feedback_until = None;
            } else {
                ctx.request_repaint_after(until - now);
            }
        }

        if self.focus_pending {
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.focus_pending = false;
        }

        // Window-level Esc closes the panel (old behavior: even while typing).
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.dismiss_local(core);
            ctx.request_repaint();
            return;
        }

        // Enter sends while the input is focused; Shift+Enter inserts newline.
        let is_processing = self.pending.is_some() || self.sending_text;
        if !is_processing
            && ctx.memory(|m| m.has_focus(input_edit_id()))
            && consume_enter_without_shift(&ctx)
        {
            self.send_input(core, &ctx);
        }

        let dark = self.dark;
        egui::CentralPanel::default()
            .frame(Frame::NONE)
            .show(ui, |ui| {
                let full = ui.max_rect();
                let colors = PanelColors::new(dark);
                self.draw_header(ui, core, &colors);
                if !self.visible {
                    return;
                }
                self.draw_footer(ui, core, &colors);
                if !self.visible {
                    return;
                }
                self.draw_input(ui, core, &colors);
                if !self.visible {
                    return;
                }
                self.draw_messages(ui, &colors);
                ui.painter().rect_stroke(
                    full.shrink(0.5),
                    CornerRadius::same(12),
                    Stroke::new(1.0, colors.border),
                    StrokeKind::Inside,
                );
            });

        if self.pending.is_some() || self.sending_text {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        if self.auto_scroll_frames > 0 {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        if self.repaint_boost > 0 {
            self.repaint_boost -= 1;
            ctx.request_repaint();
        }
    }
}