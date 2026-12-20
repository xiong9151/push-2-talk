//! Main-window page implementations and modals.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use egui::{
    Align, Align2, Button, Color32, CornerRadius, FontId, Frame, Label, Layout, Margin, RichText,
    ScrollArea, Sense, Stroke, TextEdit, Ui, Vec2,
};

use crate::app::{ConfigFieldPatch, Core};
use crate::config::{
    AsrLanguageMode, AsrProvider, CustomAsrAuthType, CustomAsrMode, CustomAsrProvider,
    HotkeyKey, LlmConfig, LlmPreset, LlmProvider, SharedLlmConfig,
};
use crate::types::TranscriptionResult;
use crate::ui::main_window::{
    CustomAsrDraft, DictFilter, HotkeyTarget, MainWindowState, Page, ProviderEditor, UiStatus,
    UpdateStatus,
};
use crate::ui::theme::{
    alpha, AMBER, AMBER_BG, CRAIL, FAINT_TEXT, GREEN, GREEN_BG, GREEN_BORDER,
    INK, MUTED_TEXT, PANEL, PAPER, RED, RED_BG, RED_BORDER, SAGE, SAND, STEEL, STONE_DARK, VIOLET,
    VIOLET_BG, WHITE,
};
use crate::ui::widgets::{self, Tone};

const EXTERNAL_LINKS: [(&str, &str, &str, Color32, &str); 4] = [
    (
        "文",
        "使用教程",
        "查看完整使用说明",
        STEEL,
        "https://ncn18msloi7t.feishu.cn/wiki/NFM3wAcWNi0IGTkUqkVckxWWntb",
    ),
    (
        "钥",
        "API Key 申请",
        "获取各平台密钥",
        SAGE,
        "https://ncn18msloi7t.feishu.cn/wiki/ZnBZwSNjpisUdYkKks1cbes8nGb",
    ),
    (
        "新",
        "更新日志",
        "了解版本变化",
        CRAIL,
        "https://ncn18msloi7t.feishu.cn/wiki/EmTFwwtIfigqQDkXjBIc3oDonPd",
    ),
    (
        "码",
        "GitHub 仓库",
        "查看源码与反馈",
        INK,
        "https://github.com/xiong9151/push-2-talk",
    ),
];

// ==================== Small helpers ====================

fn format_ms(ms: u64) -> String {
    format!("{:.2}s", ms as f64 / 1000.0)
}

fn format_ms_short(ms: u64) -> String {
    format!("{:.1}", ms as f64 / 1000.0)
}

fn format_timestamp(ms: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|dt| dt.format("%H:%M:%S").to_string())
        .unwrap_or_else(|| "--:--:--".to_string())
}

fn host_of(endpoint: &str) -> String {
    let s = endpoint.trim();
    let s = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(s);
    s.split('/').next().unwrap_or(s).to_string()
}

fn format_latency(ms: u64) -> String {
    if ms < 1000 {
        format!("{}ms", ms)
    } else {
        format!("{:.2}s", ms as f64 / 1000.0)
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{} B", bytes)
    }
}

fn asr_provider_name(p: &AsrProvider) -> &'static str {
    match p {
        AsrProvider::Qwen => "阿里千问",
        AsrProvider::Doubao => "豆包",
        AsrProvider::DoubaoIme => "豆包输入法",
        AsrProvider::SiliconFlow => "硅基移动",
        AsrProvider::Custom => "自定义 ASR",
    }
}

fn asr_model_name(p: &AsrProvider) -> &'static str {
    match p {
        AsrProvider::Qwen => "qwen3-asr-flash",
        AsrProvider::Doubao => "Doubao-Seed-ASR-2.0",
        AsrProvider::DoubaoIme => "免费 (自动注册)",
        AsrProvider::SiliconFlow => "SenseVoiceSmall",
        AsrProvider::Custom => "用户配置",
    }
}

pub struct BindingInfo {
    pub has_provider: bool,
    pub provider_name: String,
    pub model: String,
    pub endpoint: String,
    pub follows_default: bool,
    pub has_key: bool,
}

fn feature_binding(
    shared: &SharedLlmConfig,
    feature: &str,
    explicit_id: Option<&str>,
) -> BindingInfo {
    if shared.providers.is_empty() {
        return BindingInfo {
            has_provider: false,
            provider_name: "未配置".to_string(),
            model: "未配置".to_string(),
            endpoint: String::new(),
            follows_default: explicit_id.map(|s| s.trim().is_empty()).unwrap_or(true),
            has_key: false,
        };
    }
    let follows_default = explicit_id.map(|s| s.trim().is_empty()).unwrap_or(true);
    let target_id = explicit_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(shared.default_provider_id.as_str());
    let provider = shared
        .get_provider(target_id)
        .or_else(|| shared.providers.first());
    match provider {
        Some(p) => {
            let model = shared
                .get_feature_model_option(feature)
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| p.default_model.clone());
            BindingInfo {
                has_provider: true,
                provider_name: p.name.clone(),
                model,
                endpoint: p.endpoint.clone(),
                follows_default,
                has_key: !p.api_key.trim().is_empty(),
            }
        }
        None => BindingInfo {
            has_provider: false,
            provider_name: "未配置".to_string(),
            model: "未配置".to_string(),
            endpoint: String::new(),
            follows_default,
            has_key: false,
        },
    }
}

fn effective_polishing(shared: &SharedLlmConfig, llm: &LlmConfig) -> BindingInfo {
    if let Some(preset) = llm.presets.iter().find(|p| p.id == llm.active_preset_id) {
        if let Some(pid) = preset.provider_id.as_deref() {
            if let Some(provider) = shared.get_provider(pid) {
                let model = preset
                    .model
                    .clone()
                    .filter(|m| !m.trim().is_empty())
                    .unwrap_or_else(|| provider.default_model.clone());
                return BindingInfo {
                    has_provider: true,
                    provider_name: provider.name.clone(),
                    model,
                    endpoint: provider.endpoint.clone(),
                    follows_default: false,
                    has_key: !provider.api_key.trim().is_empty(),
                };
            }
        }
    }
    feature_binding(shared, "polishing", shared.polishing_provider_id.as_deref())
}

fn empty_custom_provider() -> CustomAsrProvider {
    CustomAsrProvider {
        name: String::new(),
        endpoint: String::new(),
        api_key: String::new(),
        auth_type: CustomAsrAuthType::ApiKey,
        auth_header_name: String::new(),
        model_id: String::new(),
        modes: vec![CustomAsrMode::Http],
        language: "auto".to_string(),
        sample_rate: 16000,
        response_format: "json".to_string(),
        custom_config: String::new(),
        enabled: true,
    }
}

fn auth_type_label(a: &CustomAsrAuthType) -> &'static str {
    match a {
        CustomAsrAuthType::ApiKey => "API Key 请求头",
        CustomAsrAuthType::Bearer => "Bearer Token",
        CustomAsrAuthType::CustomHeader => "自定义请求头",
    }
}

fn mode_labels(modes: &[CustomAsrMode]) -> String {
    let mut parts = Vec::new();
    for m in modes {
        match m {
            CustomAsrMode::Http => parts.push("HTTP"),
            CustomAsrMode::Realtime => parts.push("实时（WebSocket）"),
            CustomAsrMode::BailianMcp => parts.push("百炼 MCP（阿里）"),
        }
    }
    if parts.is_empty() {
        "未设置".to_string()
    } else {
        parts.join(" / ")
    }
}

fn new_provider_id() -> String {
    uuid::Uuid::new_v4().to_string().chars().take(12).collect()
}

fn new_preset_id() -> String {
    uuid::Uuid::new_v4().to_string().chars().take(8).collect()
}

fn tab_pill(ui: &mut Ui, label: &str, active: bool) -> bool {
    let button = Button::new(
        RichText::new(label)
            .size(12.5)
            .strong()
            .color(if active { WHITE } else { INK }),
    )
    .fill(if active { INK } else { WHITE })
    .stroke(if active {
        Stroke::NONE
    } else {
        Stroke::new(1.0, SAND)
    })
    .corner_radius(CornerRadius::same(16))
    .min_size(Vec2::new(88.0, 30.0));
    ui.add(button).clicked()
}

fn filter_pill(ui: &mut Ui, label: &str, active: bool, accent: Color32) -> bool {
    let button = Button::new(
        RichText::new(label)
            .size(11.5)
            .strong()
            .color(if active { WHITE } else { accent }),
    )
    .fill(if active { accent } else { WHITE })
    .stroke(Stroke::new(1.0, if active { accent } else { SAND }))
    .corner_radius(CornerRadius::same(14))
    .min_size(Vec2::new(0.0, 27.0));
    ui.add(button).clicked()
}

fn pill_button(ui: &mut Ui, text: &str, fg: Color32, bg: Color32, tip: &str) -> bool {
    let out = Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(10.5).strong().color(fg));
        });
    let resp = out.response.interact(Sense::click());
    let resp = if tip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tip)
    };
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

fn preset_label_for_result(cfg: &crate::config::AppConfig, result: &TranscriptionResult) -> String {
    if result.mode.as_deref() == Some("assistant") {
        return "AI 助手".to_string();
    }
    let names: Vec<String> = cfg
        .llm_config
        .presets
        .iter()
        .filter(|p| p.selected_for_display)
        .map(|p| p.name.clone())
        .collect();
    if !names.is_empty() {
        return names.join(" / ");
    }
    if cfg.enable_dictionary_enhancement {
        "词库增强".to_string()
    } else if cfg.enable_llm_post_process {
        "智能润色".to_string()
    } else {
        "文本规范化".to_string()
    }
}

// ==================== Dashboard & right panel ====================

pub fn show_right_panel(ui: &mut Ui, core: &Arc<Core>, st: &mut MainWindowState) {
    let mut cfg = st.config.clone();
    let busy = st.is_config_locked(core);
    let mut changed = false;
    let mut nav_page: Option<Page> = None;
    let mut add_word_input = st.dict_new_word.clone();
    let entries = st.dict_entries.clone();

    ScrollArea::vertical()
        .id_salt("ptt_right_panel_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // ASR engine
            widgets::section_label(ui, "语音识别引擎");
            let enabled_customs: Vec<String> = cfg
                .custom_asr_providers
                .iter()
                .filter(|p| p.enabled)
                .map(|p| p.name.clone())
                .collect();
            let mut opts: Vec<(AsrProvider, String)> = vec![
                (
                    AsrProvider::Qwen,
                    format!("{} · {}", asr_provider_name(&AsrProvider::Qwen), asr_model_name(&AsrProvider::Qwen)),
                ),
                (
                    AsrProvider::Doubao,
                    format!("{} · {}", asr_provider_name(&AsrProvider::Doubao), asr_model_name(&AsrProvider::Doubao)),
                ),
                (
                    AsrProvider::DoubaoIme,
                    format!(
                        "{} · {}",
                        asr_provider_name(&AsrProvider::DoubaoIme),
                        asr_model_name(&AsrProvider::DoubaoIme)
                    ),
                ),
            ];
            if !enabled_customs.is_empty() || cfg.asr_config.selection.active_provider == AsrProvider::Custom
            {
                opts.push((AsrProvider::Custom, "自定义 ASR".to_string()));
            }
            if widgets::select(
                ui,
                "rp_asr_provider",
                &mut cfg.asr_config.selection.active_provider,
                &opts,
                ui.available_width().max(200.0),
                !busy,
            ) {
                changed = true;
            }
            if cfg.asr_config.selection.active_provider == AsrProvider::Custom {
                let name = if cfg.asr_config.selection.active_custom_asr_name.trim().is_empty() {
                    "未选择自定义提供商"
                } else {
                    cfg.asr_config.selection.active_custom_asr_name.as_str()
                };
                ui.label(RichText::new(name).size(10.5).color(FAINT_TEXT));
            }
            ui.add_space(14.0);

            // Shortcuts
            widgets::section_label(ui, "快捷键");
            widgets::card(ui, |ui| {
                let release_keys = cfg
                    .dual_hotkey_config
                    .dictation
                    .release_mode_keys
                    .clone()
                    .filter(|k| !k.is_empty())
                    .unwrap_or_else(|| vec![HotkeyKey::F2]);
                let rows = [
                    (
                        "按住录音",
                        cfg.dual_hotkey_config.dictation.format_display(),
                    ),
                    (
                        "短按开关录音",
                        release_keys
                            .iter()
                            .map(|k| k.display_name())
                            .collect::<Vec<_>>()
                            .join("+"),
                    ),
                    (
                        "按住唤起快捷助手",
                        cfg.dual_hotkey_config.assistant.format_display(),
                    ),
                ];
                for (label, keys) in rows {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(label).size(11.5).color(MUTED_TEXT));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            widgets::kbd(ui, &keys);
                        });
                    });
                }
            });
            ui.add_space(14.0);

            // Statement polishing card
            Frame::new()
                .fill(WHITE)
                .stroke(Stroke::new(1.0, SAND))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("语句润色").size(12.5).strong().color(INK));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if widgets::toggle(ui, cfg.enable_llm_post_process, CRAIL, !busy).clicked() {
                                cfg.enable_llm_post_process = !cfg.enable_llm_post_process;
                                changed = true;
                            }
                        });
                    });
                    ui.add_space(6.0);

                    let any_selected = cfg
                        .llm_config
                        .presets
                        .iter()
                        .any(|p| p.selected_for_display);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("多结果选择").size(11.0).strong().color(MUTED_TEXT));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if widgets::toggle(ui, any_selected, SAGE, !busy).clicked() {
                                let next = !any_selected;
                                for p in cfg.llm_config.presets.iter_mut() {
                                    p.selected_for_display = next;
                                }
                                cfg.enable_result_selection = next;
                                changed = true;
                            }
                        });
                    });
                    let mut preset_changed = false;
                    for preset in cfg.llm_config.presets.iter_mut() {
                        let mut checked = preset.selected_for_display;
                        if widgets::checkbox(ui, &mut checked, &preset.name, !busy) && checked != preset.selected_for_display {
                            preset.selected_for_display = checked;
                            preset_changed = true;
                        }
                    }
                    if preset_changed {
                        let any = cfg
                            .llm_config
                            .presets
                            .iter()
                            .any(|p| p.selected_for_display);
                        cfg.enable_result_selection = any;
                        changed = true;
                    }

                    ui.add_space(4.0);
                    widgets::hline(ui);
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("词库增强").size(12.0).strong().color(INK));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if widgets::toggle(
                                ui,
                                cfg.enable_dictionary_enhancement,
                                SAGE,
                                !busy,
                            )
                            .clicked()
                            {
                                cfg.enable_dictionary_enhancement =
                                    !cfg.enable_dictionary_enhancement;
                                changed = true;
                            }
                        });
                    });
                    let binding = effective_polishing(&cfg.llm_config.shared, &cfg.llm_config);
                    if (cfg.enable_llm_post_process || cfg.enable_dictionary_enhancement)
                        && !binding.has_key
                    {
                        ui.add_space(4.0);
                        ui.add(
                            Label::new(
                                RichText::new("LLM API Key 未配置，请到 Presets 中设置")
                                    .size(10.5)
                                    .color(RED),
                            )
                            .wrap(),
                        );
                    }
                });
            ui.add_space(14.0);

            // Realtime / HTTP
            if cfg.asr_config.selection.active_provider == AsrProvider::DoubaoIme {
                Frame::new()
                    .fill(alpha(STEEL, 20))
                    .stroke(Stroke::new(1.0, alpha(STEEL, 70)))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new("豆包输入法专属模式").size(11.5).strong().color(STEEL));
                        ui.label(RichText::new("自动使用流式模式，无需配置").size(10.5).color(STEEL));
                    });
            } else {
                widgets::panel_card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(RichText::new("实时流式模式").size(12.0).strong().color(INK));
                            ui.label(RichText::new("关闭后使用 HTTP 模式").size(10.5).color(FAINT_TEXT));
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if widgets::toggle(ui, cfg.use_realtime_asr, STEEL, !busy).clicked() {
                                cfg.use_realtime_asr = !cfg.use_realtime_asr;
                                changed = true;
                            }
                        });
                    });
                });
            }
            ui.add_space(14.0);

            // Personal dictionary
            ui.horizontal(|ui| {
                widgets::section_label(ui, "个人词库");
                ui.label(RichText::new("?").size(11.0).color(FAINT_TEXT))
                    .on_hover_text("豆包不支持词库增强；词库会用于识别与 TNL 纠错。");
            });
            ui.horizontal(|ui| {
                let edit_w = (ui.available_width() - 56.0).max(100.0);
                let resp = ui.add_enabled(
                    !busy,
                    TextEdit::singleline(&mut add_word_input)
                        .id_salt("rp_dict_input")
                        .hint_text("添加词条...")
                        .desired_width(edit_w),
                );
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let clicked = widgets::primary_button(ui, "＋", !busy && !add_word_input.trim().is_empty());
                if enter || clicked {
                    let word = add_word_input.trim().to_string();
                    if !word.is_empty() {
                        match core.add_learned_word(&word, "manual") {
                            Ok(()) => {
                                add_word_input.clear();
                                st.dict_entries = core.dictionary_entries();
                                cfg.dictionary = st.dict_entries.clone();
                            }
                            Err(e) => st.notify_error(e),
                        }
                    }
                }
            });
            let total = entries.len();
            let show_n = if total > 7 { 6 } else { 7 };
            ui.horizontal_wrapped(|ui| {
                for entry in entries.iter().rev().take(show_n) {
                    let word = crate::dictionary_utils::extract_word(entry);
                    widgets::word_chip(ui, word);
                }
                if total > 7 {
                    if widgets::small_button(ui, &format!("+{}", total - show_n), true) {
                        nav_page = Some(Page::Dictionary);
                    }
                }
            });
            ui.add_space(18.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("PushToTalk").size(11.0).strong().color(FAINT_TEXT));
            });
        });

    st.dict_new_word = add_word_input;
    st.config = cfg;
    if let Some(p) = nav_page {
        st.page = p;
    }
    if changed {
        st.save_full(core);
    }
}

pub fn show_dashboard(ui: &mut Ui, _core: &Arc<Core>, st: &mut MainWindowState) {
    let cfg = st.config.clone();
    let live = st.live_transcript.clone();
    let last_result = st.last_result.clone();
    let mut copy_request: Option<String> = None;
    let mut nav_page: Option<Page> = None;

    // Transcript display
    widgets::card(ui, |ui| {
        if !live.trim().is_empty() {
            ui.horizontal(|ui| {
                ui.label(RichText::new("实时转写").size(14.0).strong().color(INK));
                ui.label(
                    RichText::new(format!("{} 字", live.chars().count()))
                        .size(11.0)
                        .color(FAINT_TEXT),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::glyph_button(ui, "复制", "复制实时文本", true) {
                        copy_request = Some(live.clone());
                    }
                });
            });
            ui.add_space(6.0);
            widgets::scroll_text_box(ui, "dash_live_text", &live, 240.0, false, 110.0);
        } else if let Some(res) = &last_result {
            let title = if res.mode.as_deref() == Some("assistant") && res.original_text.is_some() {
                "AI 助手"
            } else {
                "转写结果"
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(title).size(14.0).strong().color(INK));
                widgets::badge(
                    ui,
                    &format!("ASR {}", format_ms(res.asr_time_ms)),
                    STEEL,
                    alpha(STEEL, 22),
                );
                if let Some(llm_ms) = res.llm_time_ms {
                    widgets::badge(
                        ui,
                        &format!("LLM {}", format_ms(llm_ms)),
                        SAGE,
                        alpha(SAGE, 22),
                    );
                }
                widgets::badge(
                    ui,
                    &format!("共 {}", format_ms(res.total_time_ms)),
                    MUTED_TEXT,
                    PANEL,
                );
                let applied = res
                    .tnl_diagnostics
                    .as_ref()
                    .map(|d| {
                        d.candidates
                            .iter()
                            .filter(|c| {
                                matches!(
                                    c.decision,
                                    crate::tnl::TnlCandidateDecision::AppliedLocal
                                        | crate::tnl::TnlCandidateDecision::AppliedLlm
                                )
                            })
                            .count()
                    })
                    .unwrap_or(0);
                if applied > 0 {
                    widgets::badge(
                        ui,
                        &format!("热词修正 {}", applied),
                        CRAIL,
                        alpha(CRAIL, 20),
                    );
                }
                ui.label(
                    RichText::new(format!("{} 字", res.text.chars().count()))
                        .size(11.0)
                        .color(FAINT_TEXT),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::glyph_button(ui, "复制", "复制结果", true) {
                        copy_request = Some(res.text.clone());
                    }
                });
            });
            ui.add_space(8.0);

            if let Some(selected) = res.selected_text.as_ref().filter(|s| !s.trim().is_empty()) {
                widgets::panel_card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("引用文本").size(11.0).strong().color(CRAIL));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if widgets::glyph_button(ui, "复制", "复制引用文本", true) {
                                copy_request = Some(selected.clone());
                            }
                        });
                    });
                    ui.add(Label::new(RichText::new(selected).size(12.0).color(MUTED_TEXT)).wrap());
                });
                ui.add_space(8.0);
            }

            if let Some(original) = &res.original_text {
                let is_assistant = res.mode.as_deref() == Some("assistant");
                let left_title = if is_assistant { "用户问题" } else { "原始转录" };
                let right_title = preset_label_for_result(&cfg, res);
                ui.columns(2, |cols| {
                    transcript_column(
                        &mut cols[0],
                        left_title,
                        original,
                        PANEL,
                        MUTED_TEXT,
                        &mut copy_request,
                    );
                    let right_fill = if is_assistant {
                        alpha(CRAIL, 18)
                    } else {
                        alpha(CRAIL, 16)
                    };
                    transcript_column(
                        &mut cols[1],
                        &right_title,
                        &res.text,
                        right_fill,
                        CRAIL,
                        &mut copy_request,
                    );
                });
            } else {
                widgets::scroll_text_box(ui, "dash_result_text", &res.text, 240.0, false, 120.0);
            }
        } else {
            ui.vertical_centered(|ui| {
                ui.add_space(34.0);
                ui.label(RichText::new("按下快捷键开始说话...").size(13.0).color(FAINT_TEXT));
                ui.label(
                    RichText::new("识别结果将显示在这里")
                        .size(11.0)
                        .color(FAINT_TEXT),
                );
                ui.add_space(30.0);
            });
        }
    });

    ui.add_space(14.0);

    // Recent activity
    ui.horizontal(|ui| {
        widgets::section_label(ui, "最近");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::link_button(ui, "查看全部", true) {
                nav_page = Some(Page::History);
            }
        });
    });
    let records: Vec<_> = st.history.iter().take(12).cloned().collect();
    if records.is_empty() {
        Frame::new()
            .fill(WHITE)
            .stroke(Stroke::new(1.0, SAND))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(20))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("暂无历史记录").size(12.5).color(FAINT_TEXT));
                });
            });
    }
    for record in &records {
        let (badge_text, badge_fg, badge_bg) = if !record.success {
            ("失败".to_string(), RED, RED_BG)
        } else if record.mode.as_deref() == Some("assistant") {
            ("AI 助手".to_string(), STEEL, alpha(STEEL, 22))
        } else if record.polished_text.is_some() {
            (
                record
                    .preset_name
                    .clone()
                    .unwrap_or_else(|| "智能润色".to_string()),
                CRAIL,
                alpha(CRAIL, 20),
            )
        } else {
            ("原始转写".to_string(), MUTED_TEXT, PANEL)
        };
        let body = record.copy_text();
        Frame::new()
            .fill(WHITE)
            .stroke(Stroke::new(1.0, SAND))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(14, 11))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format_timestamp(record.timestamp))
                            .font(FontId::monospace(10.5))
                            .color(FAINT_TEXT),
                    );
                    widgets::badge(ui, &badge_text, badge_fg, badge_bg);
                    if record.success {
                        ui.label(
                            RichText::new(format!("{}s", format_ms_short(record.total_time_ms)))
                                .size(10.5)
                                .color(FAINT_TEXT),
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if record.success
                            && !body.is_empty()
                            && widgets::glyph_button(ui, "复制", "复制", true)
                        {
                            copy_request = Some(body.clone());
                        }
                    });
                });
                ui.add_space(2.0);
                let text = if body.is_empty() {
                    "（空）".to_string()
                } else {
                    widgets::truncate_chars(&body, 240)
                };
                ui.add(
                    Label::new(
                        RichText::new(text)
                            .size(12.5)
                            .color(if record.success { INK } else { RED }),
                    )
                    .wrap(),
                );
            });
        ui.add_space(6.0);
    }

    if let Some(text) = copy_request {
        st.copy_text(&text);
    }
    if let Some(p) = nav_page {
        st.page = p;
    }
}

fn transcript_column(
    ui: &mut Ui,
    title: &str,
    text: &str,
    fill: Color32,
    title_color: Color32,
    copy_request: &mut Option<String>,
) {
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, SAND))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).size(11.0).strong().color(title_color));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::glyph_button(ui, "复制", "复制", true) {
                        *copy_request = Some(text.to_string());
                    }
                });
            });
            ui.add_space(2.0);
            ScrollArea::vertical()
                .id_salt(("transcript_col", title))
                .max_height(220.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.add(Label::new(RichText::new(text).size(12.5).color(INK)).wrap());
                });
        });
}

// ==================== ASR page ====================

pub fn show_asr(ui: &mut Ui, core: &Arc<Core>, st: &mut MainWindowState) {
    let mut cfg = st.config.clone();
    let busy = st.is_config_locked(core);
    let mut immediate = false;
    let mut text_changed = false;
    let enabled_customs: Vec<String> = cfg
        .custom_asr_providers
        .iter()
        .filter(|p| p.enabled)
        .map(|p| p.name.clone())
        .collect();

    widgets::card(ui, |ui| {
        widgets::section_label(ui, "识别引擎");
        ui.add_space(4.0);
        widgets::banner(
            ui,
            Tone::Info,
            "ASR 用于语音转文字：支持千问 / 豆包 / 自定义 ASR（含阿里云百炼 MCP）+ 备用模型。",
            false,
        );
        ui.add_space(10.0);

        ui.label(RichText::new("主模型").size(13.0).strong().color(INK));
        ui.add_space(4.0);
        widgets::panel_card(ui, |ui| {
            ui.label(RichText::new("服务商").size(11.5).strong().color(MUTED_TEXT));
            let mut opts: Vec<(AsrProvider, String)> = vec![
                (AsrProvider::Qwen, "阿里千问".to_string()),
                (AsrProvider::Doubao, "豆包".to_string()),
                (AsrProvider::DoubaoIme, "豆包输入法".to_string()),
            ];
            if !enabled_customs.is_empty() || cfg.asr_config.selection.active_provider == AsrProvider::Custom {
                opts.push((AsrProvider::Custom, "自定义 ASR".to_string()));
            }
            if widgets::select(
                ui,
                "asr_provider",
                &mut cfg.asr_config.selection.active_provider,
                &opts,
                240.0,
                !busy,
            ) {
                immediate = true;
            }
            ui.add_space(6.0);

            match cfg.asr_config.selection.active_provider {
                AsrProvider::Qwen => {
                    ui.label(RichText::new("API Key").size(11.5).strong().color(MUTED_TEXT));
                    if widgets::api_key_input(
                        ui,
                        "asr_qwen_key",
                        &mut cfg.asr_config.credentials.qwen_api_key,
                        &mut st.asr_show_key,
                        "sk-...",
                        !busy,
                    )
                    .changed()
                    {
                        text_changed = true;
                    }
                }
                AsrProvider::Doubao => {
                    ui.columns(2, |cols| {
                        cols[0].label(RichText::new("APP ID").size(11.5).strong().color(MUTED_TEXT));
                        if widgets::text_input(
                            &mut cols[0],
                            "asr_doubao_app_id",
                            &mut cfg.asr_config.credentials.doubao_app_id,
                            "",
                            !busy,
                        )
                        .changed()
                        {
                            text_changed = true;
                        }
                        cols[1].label(
                            RichText::new("Access Token").size(11.5).strong().color(MUTED_TEXT),
                        );
                        if widgets::api_key_input(
                            &mut cols[1],
                            "asr_doubao_token",
                            &mut cfg.asr_config.credentials.doubao_access_token,
                            &mut st.asr_show_key,
                            "",
                            !busy,
                        )
                        .changed()
                        {
                            text_changed = true;
                        }
                    });
                }
                AsrProvider::Custom => {
                    ui.label(
                        RichText::new("自定义提供商")
                            .size(11.5)
                            .strong()
                            .color(MUTED_TEXT),
                    );
                    let mut current = cfg.asr_config.selection.active_custom_asr_name.clone();
                    let mut opts: Vec<(String, String)> =
                        vec![(String::new(), "-- 请选择 --".to_string())];
                    for name in &enabled_customs {
                        opts.push((name.clone(), name.clone()));
                    }
                    if widgets::select(
                        ui,
                        "asr_custom_name",
                        &mut current,
                        &opts,
                        240.0,
                        !busy,
                    ) {
                        cfg.asr_config.selection.active_custom_asr_name = current;
                        immediate = true;
                    }
                }
                AsrProvider::DoubaoIme => {
                    widgets::banner(
                        ui,
                        Tone::Success,
                        "无需配置，首次使用时自动注册设备凭据。",
                        false,
                    );
                }
                AsrProvider::SiliconFlow => {}
            }
            ui.add_space(4.0);
            let model_line = if cfg.asr_config.selection.active_provider == AsrProvider::Custom {
                let name = cfg.asr_config.selection.active_custom_asr_name.trim();
                if name.is_empty() {
                    "用户配置".to_string()
                } else {
                    name.to_string()
                }
            } else {
                asr_model_name(&cfg.asr_config.selection.active_provider).to_string()
            };
            ui.label(
                RichText::new(format!("模型：{}", model_line))
                    .size(11.0)
                    .color(FAINT_TEXT),
            );
            ui.add_space(8.0);
            ui.label(RichText::new("识别语言").size(11.5).strong().color(MUTED_TEXT));
            let lang_opts = vec![
                (AsrLanguageMode::Auto, "自动识别（推荐）".to_string()),
                (AsrLanguageMode::Zh, "中文优先".to_string()),
            ];
            if widgets::select(
                ui,
                "asr_language",
                &mut cfg.asr_config.language_mode,
                &lang_opts,
                220.0,
                !busy,
            ) {
                immediate = true;
            }
        });

        ui.add_space(14.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("备用模型").size(13.0).strong().color(INK));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let is_ime = cfg.asr_config.selection.active_provider == AsrProvider::DoubaoIme;
                let can_toggle = !busy && !is_ime;
                if widgets::toggle(
                    ui,
                    cfg.asr_config.selection.enable_fallback,
                    CRAIL,
                    can_toggle,
                )
                .clicked()
                {
                    let next = !cfg.asr_config.selection.enable_fallback;
                    cfg.asr_config.selection.enable_fallback = next;
                    if next {
                        cfg.asr_config.selection.fallback_provider = Some(AsrProvider::SiliconFlow);
                    } else {
                        cfg.asr_config.selection.fallback_provider = None;
                        cfg.asr_config.selection.fallback_custom_asr_name.clear();
                    }
                    immediate = true;
                }
            });
        });
        if cfg.asr_config.selection.active_provider == AsrProvider::DoubaoIme {
            ui.label(
                RichText::new("豆包输入法模式暂不支持备用模型配置")
                    .size(11.0)
                    .color(FAINT_TEXT),
            );
        } else if cfg.asr_config.selection.enable_fallback {
            ui.add_space(4.0);
            widgets::panel_card(ui, |ui| {
                ui.label(RichText::new("备用服务商").size(11.5).strong().color(MUTED_TEXT));
                let mut current = if cfg.asr_config.selection.fallback_provider
                    == Some(AsrProvider::Custom)
                {
                    format!("custom:{}", cfg.asr_config.selection.fallback_custom_asr_name)
                } else {
                    "siliconflow".to_string()
                };
                let mut opts = vec![(
                    "siliconflow".to_string(),
                    "硅基移动 (SenseVoiceSmall)".to_string(),
                )];
                for name in &enabled_customs {
                    opts.push((format!("custom:{}", name), format!("{} (自定义)", name)));
                }
                if widgets::select(ui, "asr_fallback_provider", &mut current, &opts, 260.0, !busy) {
                    if let Some(name) = current.strip_prefix("custom:") {
                        cfg.asr_config.selection.fallback_provider = Some(AsrProvider::Custom);
                        cfg.asr_config.selection.fallback_custom_asr_name = name.to_string();
                    } else {
                        cfg.asr_config.selection.fallback_provider = Some(AsrProvider::SiliconFlow);
                        cfg.asr_config.selection.fallback_custom_asr_name.clear();
                    }
                    immediate = true;
                }
                let model_line = if cfg.asr_config.selection.fallback_provider == Some(AsrProvider::Custom) {
                    let name = cfg.asr_config.selection.fallback_custom_asr_name.trim();
                    if name.is_empty() {
                        "未选择自定义提供商".to_string()
                    } else {
                        name.to_string()
                    }
                } else {
                    "SenseVoiceSmall".to_string()
                };
                ui.label(
                    RichText::new(format!("模型：{}", model_line))
                        .size(11.0)
                        .color(FAINT_TEXT),
                );
            });
        }
    });

    st.config = cfg;
    if immediate {
        st.save_full(core);
    } else if text_changed {
        st.mark_dirty();
    }
}

// ==================== Custom ASR page ====================

fn custom_summary_row(ui: &mut Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.add_sized(
            [72.0, 18.0],
            Label::new(RichText::new(label).size(11.0).strong().color(FAINT_TEXT)),
        );
        ui.add(Label::new(RichText::new(value).size(12.0).color(INK)).wrap());
    });
}

fn custom_provider_form(
    ui: &mut Ui,
    prefix: &str,
    p: &mut CustomAsrProvider,
    show_key: &mut bool,
    enabled: bool,
) -> bool {
    let mut changed = false;
    let id = |suffix: &str| format!("{}_{}", prefix, suffix);

    ui.label(RichText::new("显示名称").size(11.0).strong().color(MUTED_TEXT));
    if widgets::text_input(ui, &id("name"), &mut p.name, "例如：我的 ASR 服务", enabled).changed() {
        changed = true;
    }
    ui.add_space(4.0);
    ui.label(RichText::new("服务端点 URL").size(11.0).strong().color(MUTED_TEXT));
    if widgets::text_input(
        ui,
        &id("endpoint"),
        &mut p.endpoint,
        "https://api.example.com/v1/audio/transcriptions",
        enabled,
    )
    .changed()
    {
        changed = true;
    }
    ui.add_space(4.0);
    ui.label(RichText::new("认证方式").size(11.0).strong().color(MUTED_TEXT));
    let mut auth_idx = match p.auth_type {
        CustomAsrAuthType::ApiKey => 0usize,
        CustomAsrAuthType::Bearer => 1usize,
        CustomAsrAuthType::CustomHeader => 2usize,
    };
    let auth_opts = vec![
        (0usize, "API Key 请求头".to_string()),
        (1usize, "Bearer Token".to_string()),
        (2usize, "自定义请求头".to_string()),
    ];
    if widgets::select(ui, &id("auth"), &mut auth_idx, &auth_opts, 220.0, enabled) {
        p.auth_type = match auth_idx {
            0 => CustomAsrAuthType::ApiKey,
            1 => CustomAsrAuthType::Bearer,
            _ => CustomAsrAuthType::CustomHeader,
        };
        changed = true;
    }
    if matches!(p.auth_type, CustomAsrAuthType::CustomHeader) {
        ui.add_space(4.0);
        ui.label(RichText::new("自定义认证头名称").size(11.0).strong().color(MUTED_TEXT));
        if widgets::text_input(
            ui,
            &id("header"),
            &mut p.auth_header_name,
            "Authorization",
            enabled,
        )
        .changed()
        {
            changed = true;
        }
    }
    ui.add_space(4.0);
    ui.label(RichText::new("API Key").size(11.0).strong().color(MUTED_TEXT));
    if widgets::api_key_input(
        ui,
        &id("api_key"),
        &mut p.api_key,
        show_key,
        "输入 API Key",
        enabled,
    )
    .changed()
    {
        changed = true;
    }
    ui.add_space(4.0);
    ui.label(RichText::new("模型 ID").size(11.0).strong().color(MUTED_TEXT));
    if widgets::text_input(ui, &id("model_id"), &mut p.model_id, "如: sensevoice-small", enabled).changed() {
        changed = true;
    }
    ui.add_space(4.0);
    ui.label(RichText::new("支持的传输模式").size(11.0).strong().color(MUTED_TEXT));
    let mut http = p.modes.iter().any(|m| matches!(m, CustomAsrMode::Http));
    let mut realtime = p.modes.iter().any(|m| matches!(m, CustomAsrMode::Realtime));
    let mut bailian_mcp = p
        .modes
        .iter()
        .any(|m| matches!(m, CustomAsrMode::BailianMcp));
    ui.horizontal(|ui| {
        if ui.add_enabled(enabled, egui::Checkbox::new(&mut http, "HTTP")).changed() {
            changed = true;
        }
        if ui
            .add_enabled(enabled, egui::Checkbox::new(&mut realtime, "实时（WebSocket）"))
            .changed()
        {
            changed = true;
        }
        if ui
            .add_enabled(enabled, egui::Checkbox::new(&mut bailian_mcp, "百炼 MCP（阿里）"))
            .changed()
        {
            changed = true;
        }
    });
    if bailian_mcp {
        ui.label(
            RichText::new(
                "百炼 MCP 仅接受公网音频 URL：识别时会临时上传音频到 filebin.net（匿名、随机路径）并在完成后立即删除；整段识别通常需要 30–60 秒，期间请保持等待。",
            )
            .size(10.5)
            .color(FAINT_TEXT),
        );
    }
    if changed {
        let mut modes = Vec::new();
        if http {
            modes.push(CustomAsrMode::Http);
        }
        if realtime {
            modes.push(CustomAsrMode::Realtime);
        }
        if bailian_mcp {
            modes.push(CustomAsrMode::BailianMcp);
        }
        if modes.is_empty() {
            modes.push(CustomAsrMode::Http);
        }
        p.modes = modes;
    }
    ui.add_space(4.0);
    ui.columns(2, |cols| {
        cols[0].label(RichText::new("语言").size(11.0).strong().color(MUTED_TEXT));
        if widgets::text_input(&mut cols[0], &id("language"), &mut p.language, "auto", enabled).changed() {
            changed = true;
        }
        cols[1].label(RichText::new("采样率 (Hz)").size(11.0).strong().color(MUTED_TEXT));
        let rate = cols[1].add_enabled(
            enabled,
            egui::DragValue::new(&mut p.sample_rate)
                .speed(100)
                .range(1000..=192000),
        );
        if rate.changed() {
            changed = true;
        }
    });
    ui.add_space(4.0);
    ui.label(RichText::new("响应格式").size(11.0).strong().color(MUTED_TEXT));
    if widgets::text_input(ui, &id("response_format"), &mut p.response_format, "json", enabled).changed() {
        changed = true;
    }
    ui.add_space(4.0);
    ui.label(RichText::new("自定义配置 JSON").size(11.0).strong().color(MUTED_TEXT));
    if widgets::text_area(ui, &id("custom_config"), &mut p.custom_config, "{}", 3, true, enabled).changed() {
        changed = true;
    }
    ui.add_space(4.0);
    if ui.add_enabled(enabled, egui::Checkbox::new(&mut p.enabled, "启用该提供商")).changed() {
        changed = true;
    }
    changed
}

pub fn show_custom_asr(ui: &mut Ui, core: &Arc<Core>, st: &mut MainWindowState) {
    let mut cfg = st.config.clone();
    let busy = st.is_config_locked(core);
    let mut draft = st.custom_draft.take();
    let mut saved = false;
    let providers = cfg.custom_asr_providers.clone();
    let mut expanded_state = st.custom_expanded;
    let testing = st.custom_testing;

    let mut new_draft = false;
    let mut edit_request: Option<usize> = None;
    let mut expand_toggle: Option<usize> = None;
    let mut delete_idx: Option<usize> = None;
    let mut test_idx: Option<usize> = None;
    let mut draft_add = false;
    let mut draft_cancel = false;
    let mut edit_save = false;
    let mut edit_cancel = false;

    // Header
    widgets::card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new("自定义 ASR 提供商").size(15.0).strong().color(INK));
                ui.label(
                    RichText::new("配置 OpenAI 兼容接口、DeepSeek 或阿里云百炼 MCP 等自定义语音识别服务")
                        .size(11.5)
                        .color(FAINT_TEXT),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::primary_button(ui, "＋ 添加提供商", !busy && draft.is_none()) {
                    new_draft = true;
                }
            });
        });
        ui.add_space(6.0);
        widgets::banner(
            ui,
            Tone::Info,
            "支持 OpenAI Chat Completions 音频输入、DeepSeek 官方 ASR、阿里云百炼 MCP（SpeechGenerateText）等协议，可配置多个提供商并用于主模型或备用模型。",
            false,
        );
    });
    ui.add_space(12.0);

    // Add form
    if let Some(d) = draft.as_mut() {
        if d.index.is_none() {
            Frame::new()
                .fill(WHITE)
                .stroke(Stroke::new(1.0, alpha(CRAIL, 120)))
                .corner_radius(CornerRadius::same(16))
                .inner_margin(Margin::same(18))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("添加提供商").size(14.0).strong().color(INK));
                    ui.add_space(8.0);
                    custom_provider_form(ui, "custom_new", &mut d.provider, &mut d.show_key, !busy);
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if widgets::primary_button(ui, "添加", !busy) {
                            draft_add = true;
                        }
                        if widgets::secondary_button(ui, "取消", true) {
                            draft_cancel = true;
                        }
                    });
                });
            ui.add_space(10.0);
        }
    }

    if providers.is_empty() && draft.is_none() {
        Frame::new()
            .fill(WHITE)
            .stroke(Stroke::new(1.0, SAND))
            .corner_radius(CornerRadius::same(16))
            .inner_margin(Margin::same(24))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("暂无自定义 ASR 提供商").size(13.0).strong().color(MUTED_TEXT));
                    ui.label(
                        RichText::new("点击右上角“添加提供商”创建你的第一个自定义识别服务")
                            .size(11.5)
                            .color(FAINT_TEXT),
                    );
                });
            });
    }

    for (i, p) in providers.iter().enumerate() {
        Frame::new()
            .fill(WHITE)
            .stroke(Stroke::new(1.0, SAND))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                    ui.painter()
                        .circle_filled(r.center(), 4.0, if p.enabled { GREEN } else { STONE_DARK });
                    let name = if p.name.trim().is_empty() {
                        "(未命名)"
                    } else {
                        p.name.as_str()
                    };
                    ui.label(RichText::new(name).size(13.5).strong().color(INK));
                    if p.enabled {
                        widgets::badge(ui, "已启用", GREEN, GREEN_BG);
                    } else {
                        widgets::badge(ui, "已停用", MUTED_TEXT, PANEL);
                    }
                    ui.add(
                        Label::new(RichText::new(&p.endpoint).size(11.0).color(FAINT_TEXT))
                            .truncate(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::glyph_button(ui, "×", "删除", !busy && draft.is_none()) {
                            delete_idx = Some(i);
                        }
                        let test_label = if testing == Some(i) { "测试中..." } else { "测试" };
                        if widgets::small_button(
                            ui,
                            test_label,
                            !busy && testing.is_none() && draft.is_none(),
                        ) {
                            test_idx = Some(i);
                        }
                        if widgets::small_button(ui, "编辑", !busy && draft.is_none()) {
                            edit_request = Some(i);
                        }
                        let expand_label = if expanded_state == Some(i) { "收起" } else { "详情" };
                        if widgets::glyph_button(ui, expand_label, "", true) {
                            expand_toggle = Some(i);
                        }
                    });
                });

                let is_editing = draft.as_ref().and_then(|d| d.index) == Some(i);
                if expanded_state == Some(i) && !is_editing {
                    ui.add_space(6.0);
                    widgets::hline(ui);
                    ui.add_space(6.0);
                    custom_summary_row(ui, "端点", &p.endpoint);
                    custom_summary_row(ui, "模型", &p.model_id);
                    custom_summary_row(ui, "认证方式", auth_type_label(&p.auth_type));
                    custom_summary_row(ui, "语言", &p.language);
                    custom_summary_row(ui, "模式", &mode_labels(&p.modes));
                    custom_summary_row(ui, "采样率", &format!("{} Hz", p.sample_rate));
                    custom_summary_row(ui, "响应格式", &p.response_format);
                }
                if is_editing {
                    if let Some(d) = draft.as_mut() {
                        ui.add_space(6.0);
                        widgets::hline(ui);
                        ui.add_space(8.0);
                        custom_provider_form(
                            ui,
                            &format!("custom_edit_{}", i),
                            &mut d.provider,
                            &mut d.show_key,
                            !busy,
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if widgets::primary_button(ui, "保存", !busy) {
                                edit_save = true;
                            }
                            if widgets::secondary_button(ui, "取消", true) {
                                edit_cancel = true;
                            }
                        });
                    }
                }
            });
        ui.add_space(8.0);
    }

    // Apply draft requests
    if new_draft && draft.is_none() {
        draft = Some(CustomAsrDraft {
            index: None,
            provider: empty_custom_provider(),
            show_key: false,
        });
    }
    if edit_request.is_some() && draft.is_none() {
        if let Some(idx) = edit_request {
            if let Some(p) = cfg.custom_asr_providers.get(idx).cloned() {
                draft = Some(CustomAsrDraft {
                    index: Some(idx),
                    provider: p,
                    show_key: false,
                });
            }
        }
    }

    let is_valid = |p: &CustomAsrProvider| -> bool {
        !p.name.trim().is_empty() && !p.endpoint.trim().is_empty() && !p.model_id.trim().is_empty()
    };

    match draft.as_mut() {
        Some(d) if d.index.is_none() => {
            if draft_cancel {
                draft = None;
            } else if draft_add {
                if !is_valid(&d.provider) {
                    st.notify_error("请先填写提供商名称、服务端点和模型 ID");
                } else {
                    let mut p = d.provider.clone();
                    p.name = p.name.trim().to_string();
                    p.endpoint = p.endpoint.trim().to_string();
                    p.model_id = p.model_id.trim().to_string();
                    if p.sample_rate == 0 {
                        p.sample_rate = 16000;
                    }
                    if p.modes.is_empty() {
                        p.modes = vec![CustomAsrMode::Http];
                    }
                    cfg.custom_asr_providers.push(p);
                    expanded_state = Some(cfg.custom_asr_providers.len() - 1);
                    saved = true;
                    draft = None;
                    st.notify_success("已添加自定义 ASR 提供商");
                }
            }
        }
        Some(d) if d.index.is_some() => {
            if edit_cancel {
                draft = None;
            } else if edit_save {
                let idx = d.index.unwrap_or(0);
                if !is_valid(&d.provider) {
                    st.notify_error("请先填写提供商名称、服务端点和模型 ID");
                } else if idx < cfg.custom_asr_providers.len() {
                    let mut p = d.provider.clone();
                    p.name = p.name.trim().to_string();
                    p.endpoint = p.endpoint.trim().to_string();
                    p.model_id = p.model_id.trim().to_string();
                    if p.sample_rate == 0 {
                        p.sample_rate = 16000;
                    }
                    if p.modes.is_empty() {
                        p.modes = vec![CustomAsrMode::Http];
                    }
                    let old_name = cfg.custom_asr_providers[idx].name.clone();
                    if old_name != p.name {
                        if cfg.asr_config.selection.active_custom_asr_name == old_name {
                            cfg.asr_config.selection.active_custom_asr_name = p.name.clone();
                        }
                        if cfg.asr_config.selection.fallback_custom_asr_name == old_name {
                            cfg.asr_config.selection.fallback_custom_asr_name = p.name.clone();
                        }
                    }
                    cfg.custom_asr_providers[idx] = p;
                    saved = true;
                    draft = None;
                    st.notify_success("已更新自定义 ASR 提供商");
                }
            }
        }
        _ => {}
    }

    if let Some(idx) = expand_toggle {
        expanded_state = if expanded_state == Some(idx) {
            None
        } else {
            Some(idx)
        };
    }

    let mut deletion_name: Option<String> = None;
    if let Some(idx) = delete_idx {
        if draft.is_none() && idx < cfg.custom_asr_providers.len() {
            let removed = cfg.custom_asr_providers.remove(idx);
            deletion_name = Some(removed.name.clone());
            if cfg.asr_config.selection.active_custom_asr_name == removed.name {
                cfg.asr_config.selection.active_custom_asr_name.clear();
            }
            if cfg.asr_config.selection.fallback_custom_asr_name == removed.name {
                cfg.asr_config.selection.fallback_custom_asr_name.clear();
            }
            expanded_state = match expanded_state {
                Some(e) if e == idx => None,
                Some(e) if e > idx => Some(e - 1),
                other => other,
            };
            saved = true;
        }
    }

    if let Some(idx) = test_idx {
        if idx < cfg.custom_asr_providers.len() && st.custom_testing.is_none() {
            let provider = cfg.custom_asr_providers[idx].clone();
            if provider.name.trim().is_empty() {
                st.notify_error("请先填写提供商名称");
            } else if provider.endpoint.trim().is_empty() {
                st.notify_error("请先填写服务端点 URL");
            } else if provider.model_id.trim().is_empty() {
                st.notify_error("请先填写模型 ID");
            } else {
                st.custom_testing = Some(idx);
                let (tx, rx) = std::sync::mpsc::channel();
                core.rt.spawn(async move {
                    let res = crate::app::asr::test_custom_asr(&provider).await;
                    let _ = tx.send((idx, res));
                });
                st.custom_test_rx = Some(rx);
            }
        }
    }

    if let Some(name) = deletion_name {
        st.notify_success(format!("已删除提供商：{}", name));
    }

    st.custom_draft = draft;
    st.custom_expanded = expanded_state;
    st.config = cfg;
    if saved {
        st.save_full(core);
    }
}

// ==================== Models page ====================

enum ModelsAction {
    Edit(String),
    Delete(String),
    FocusPreset(String),
}

fn provider_card(
    ui: &mut Ui,
    provider: &LlmProvider,
    shared: &SharedLlmConfig,
    presets: &[LlmPreset],
    can_delete: bool,
    busy: bool,
) -> Option<ModelsAction> {
    let mut action: Option<ModelsAction> = None;
    Frame::new()
        .fill(WHITE)
        .stroke(Stroke::new(1.0, SAND))
        .corner_radius(CornerRadius::same(16))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let is_default = shared.default_provider_id == provider.id;
            let polishing_bound = shared.polishing_provider_id.as_deref() == Some(provider.id.as_str())
                || (shared.polishing_provider_id.is_none() && is_default);
            let assistant_bound = shared.assistant_provider_id.as_deref() == Some(provider.id.as_str())
                || (shared.assistant_provider_id.is_none() && is_default);
            let learning_bound = shared.learning_provider_id.as_deref() == Some(provider.id.as_str())
                || (shared.learning_provider_id.is_none() && is_default);

            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(&provider.name).size(14.5).strong().color(INK));
                    ui.add_space(2.0);
                    ui.horizontal_wrapped(|ui| {
                        if is_default {
                            widgets::badge(ui, "默认", AMBER, AMBER_BG);
                        }
                        if polishing_bound {
                            widgets::badge(ui, "语句润色 · 词库增强", CRAIL, alpha(CRAIL, 20));
                        }
                        if assistant_bound {
                            widgets::badge(ui, "AI 助手", STEEL, alpha(STEEL, 22));
                        }
                        if learning_bound {
                            widgets::badge(ui, "词库学习", SAGE, alpha(SAGE, 22));
                        }
                        let refs: Vec<&LlmPreset> = presets
                            .iter()
                            .filter(|p| p.provider_id.as_deref() == Some(provider.id.as_str()))
                            .collect();
                        if refs.len() <= 2 {
                            for preset in refs {
                                if pill_button(
                                    ui,
                                    &preset.name,
                                    VIOLET,
                                    VIOLET_BG,
                                    &format!("预设“{}”使用了此提供商，点击前往", preset.name),
                                ) {
                                    action = Some(ModelsAction::FocusPreset(preset.id.clone()));
                                }
                            }
                        } else if let Some(first) = refs.first() {
                            let tip = refs
                                .iter()
                                .map(|p| p.name.as_str())
                                .collect::<Vec<_>>()
                                .join("、");
                            if pill_button(
                                ui,
                                &format!("+{}", refs.len()),
                                VIOLET,
                                VIOLET_BG,
                                &format!("使用的预设：{}", tip),
                            ) {
                                action = Some(ModelsAction::FocusPreset(first.id.clone()));
                            }
                        }
                    });
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if can_delete
                        && widgets::danger_small_button(ui, "删除", !busy)
                    {
                        action = Some(ModelsAction::Delete(provider.id.clone()));
                    }
                    if widgets::small_button(ui, "编辑", !busy) {
                        action = Some(ModelsAction::Edit(provider.id.clone()));
                    }
                });
            });

            ui.add_space(8.0);
            widgets::hline(ui);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_sized(
                    [62.0, 18.0],
                    Label::new(RichText::new("Model").size(10.5).strong().color(FAINT_TEXT)),
                );
                ui.add(
                    Label::new(
                        RichText::new(&provider.default_model)
                            .font(FontId::monospace(12.0))
                            .color(INK),
                    )
                    .truncate(),
                );
            });
            ui.horizontal(|ui| {
                ui.add_sized(
                    [62.0, 18.0],
                    Label::new(RichText::new("Endpoint").size(10.5).strong().color(FAINT_TEXT)),
                );
                let resp = ui.add(
                    Label::new(
                        RichText::new(&provider.endpoint)
                            .font(FontId::monospace(11.5))
                            .color(MUTED_TEXT),
                    )
                    .truncate(),
                );
                resp.on_hover_text(&provider.endpoint);
            });
        });
    action
}

fn binding_card<R>(
    ui: &mut Ui,
    title: &str,
    hint: &str,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    Frame::new()
        .fill(PAPER)
        .stroke(Stroke::new(1.0, SAND))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_min_height(112.0);
            ui.label(RichText::new(title).size(10.5).strong().color(MUTED_TEXT));
            ui.add_space(4.0);
            let r = add(ui);
            ui.label(RichText::new(hint).size(10.0).color(FAINT_TEXT));
            r
        })
        .inner
}

pub fn show_models(ui: &mut Ui, core: &Arc<Core>, st: &mut MainWindowState) {
    let mut cfg = st.config.clone();
    let busy = st.is_config_locked(core);
    let mut changed = false;
    let mut open_add = false;
    let mut actions: Vec<ModelsAction> = Vec::new();
    let mut nav_preset: Option<String> = None;

    let provider_options: Vec<(String, String)> = cfg
        .llm_config
        .shared
        .providers
        .iter()
        .map(|p| (p.id.clone(), p.name.clone()))
        .collect();
    let mut polishing_options = vec![(String::new(), "跟随默认".to_string())];
    polishing_options.extend(provider_options.iter().cloned());
    let override_count = cfg
        .llm_config
        .presets
        .iter()
        .filter(|p| p.provider_id.is_some())
        .count();
    let first_override = cfg
        .llm_config
        .presets
        .iter()
        .find(|p| p.provider_id.is_some())
        .map(|p| p.id.clone());

    // Feature bindings
    widgets::card(ui, |ui| {
        ui.label(RichText::new("功能默认绑定").size(15.0).strong().color(INK));
        ui.label(
            RichText::new("为不同的 AI 助手功能指定默认的 LLM 提供商")
                .size(11.5)
                .color(FAINT_TEXT),
        );
        ui.add_space(10.0);
        ui.columns(4, |cols| {
            // Default
            let r = binding_card(&mut cols[0], "默认提供商", "未指定功能时的兜底选择", |ui| {
                let mut current = cfg.llm_config.shared.default_provider_id.clone();
                if widgets::select(
                    ui,
                    "bind_default",
                    &mut current,
                    &provider_options,
                    (ui.available_width() - 8.0).max(120.0),
                    !busy && !provider_options.is_empty(),
                ) {
                    cfg.llm_config.shared.default_provider_id = current;
                    changed = true;
                }
            });
            let _ = r;

            // Polishing
            binding_card(&mut cols[1], "语句润色 · 词库增强", "用于润色与词库注入", |ui| {
                let mut current = cfg
                    .llm_config
                    .shared
                    .polishing_provider_id
                    .clone()
                    .unwrap_or_default();
                if widgets::select(
                    ui,
                    "bind_polishing",
                    &mut current,
                    &polishing_options,
                    (ui.available_width() - 8.0).max(120.0),
                    !busy,
                ) {
                    cfg.llm_config.shared.polishing_provider_id = if current.is_empty() {
                        None
                    } else {
                        Some(current)
                    };
                    changed = true;
                }
                if override_count > 0 {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("{} 个预设使用了独立模型", override_count))
                                .size(10.0)
                                .color(FAINT_TEXT),
                        );
                        if widgets::link_button(ui, "查看", true) {
                            if let Some(id) = first_override.clone() {
                                nav_preset = Some(id);
                            }
                        }
                    });
                }
            });

            // Assistant
            binding_card(&mut cols[2], "AI 助手", "用于语音指令处理", |ui| {
                let mut current = cfg
                    .llm_config
                    .shared
                    .assistant_provider_id
                    .clone()
                    .unwrap_or_default();
                if widgets::select(
                    ui,
                    "bind_assistant",
                    &mut current,
                    &polishing_options,
                    (ui.available_width() - 8.0).max(120.0),
                    !busy,
                ) {
                    cfg.llm_config.shared.assistant_provider_id = if current.is_empty() {
                        None
                    } else {
                        Some(current)
                    };
                    changed = true;
                }
            });

            // Learning
            binding_card(&mut cols[3], "词库学习", "用于自动提取专业术语", |ui| {
                let mut current = cfg
                    .llm_config
                    .shared
                    .learning_provider_id
                    .clone()
                    .unwrap_or_default();
                if widgets::select(
                    ui,
                    "bind_learning",
                    &mut current,
                    &polishing_options,
                    (ui.available_width() - 8.0).max(120.0),
                    !busy,
                ) {
                    cfg.llm_config.shared.learning_provider_id = if current.is_empty() {
                        None
                    } else {
                        Some(current)
                    };
                    changed = true;
                }
            });
        });
    });

    ui.add_space(16.0);

    // Provider list header
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(RichText::new("提供商列表").size(18.0).strong().color(INK));
            ui.label(
                RichText::new("管理你的 LLM 模型 API 连接配置")
                    .size(11.5)
                    .color(FAINT_TEXT),
            );
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::dark_button(ui, "＋ 添加提供商", !busy) {
                open_add = true;
            }
        });
    });
    ui.add_space(8.0);

    if cfg.llm_config.shared.providers.is_empty() {
        let (resp, _) = widgets::clickable_card(ui, !busy, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(22.0);
                ui.label(RichText::new("暂无提供商").size(14.0).strong().color(MUTED_TEXT));
                ui.label(
                    RichText::new("支持 OpenAI、DeepSeek、智谱等所有兼容 OpenAI 格式的 API")
                        .size(12.0)
                        .color(FAINT_TEXT),
                );
                ui.label(RichText::new("点击此处添加第一个提供商").size(11.5).color(STEEL));
                ui.add_space(22.0);
            });
        });
        if resp.clicked() && !busy {
            open_add = true;
        }
    } else {
        let providers = cfg.llm_config.shared.providers.clone();
        let can_delete = providers.len() > 1;
        for row in providers.chunks(2) {
            ui.columns(2, |cols| {
                for (i, p) in row.iter().enumerate() {
                    if let Some(action) = provider_card(
                        &mut cols[i],
                        p,
                        &cfg.llm_config.shared,
                        &cfg.llm_config.presets,
                        can_delete,
                        busy,
                    ) {
                        actions.push(action);
                    }
                }
            });
            ui.add_space(10.0);
        }
    }

    // Apply actions
    if open_add && !busy {
        let provider = LlmProvider {
            id: new_provider_id(),
            name: String::new(),
            endpoint: String::new(),
            api_key: String::new(),
            default_model: String::new(),
            reasoning_effort: None,
            extra_body: None,
        };
        st.provider_editor = Some(ProviderEditor::new(provider, true));
    }
    for action in actions {
        match action {
            ModelsAction::Edit(id) => {
                if let Some(p) = cfg.llm_config.shared.get_provider(&id).cloned() {
                    st.provider_editor = Some(ProviderEditor::new(p, false));
                }
            }
            ModelsAction::Delete(id) => {
                if cfg.llm_config.shared.providers.len() <= 1 {
                    st.notify_error("至少保留一个提供商");
                } else {
                    st.provider_delete_confirm = Some(id);
                }
            }
            ModelsAction::FocusPreset(id) => {
                st.focus_preset = Some(id);
                st.page = Page::Llm;
            }
        }
    }
    if let Some(id) = nav_preset {
        st.focus_preset = Some(id);
        st.page = Page::Llm;
    }

    st.config = cfg;
    if changed {
        st.save_full(core);
    }
}

// ==================== LLM presets page ====================

pub fn show_llm(ui: &mut Ui, core: &Arc<Core>, st: &mut MainWindowState) {
    let mut cfg = st.config.clone();
    let busy = st.is_config_locked(core);
    let mut immediate_changed = false;
    let mut text_changed = false;
    let mut navigated_models = false;

    let total_w = ui.available_width();
    let left_w = 268.0f32.min((total_w * 0.36).max(210.0));
    let right_w = (total_w - left_w - 14.0).max(280.0);

    ui.horizontal_top(|ui| {
        // ----- Left: preset list -----
        ui.vertical(|ui| {
            ui.set_width(left_w);
            ui.set_max_width(left_w);
            Frame::new()
                .fill(PANEL)
                .stroke(Stroke::new(1.0, SAND))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    widgets::banner(ui, Tone::Info, "Ctrl+Win 听写时使用", false);
                    ui.add_space(8.0);
                    let add_btn = Button::new(RichText::new("＋ 新增预设").size(12.5).strong().color(INK))
                        .fill(WHITE)
                        .stroke(Stroke::new(1.0, SAND))
                        .corner_radius(CornerRadius::same(10))
                        .min_size(Vec2::new(ui.available_width(), 32.0));
                    if ui.add_enabled(!busy, add_btn).clicked() {
                        let new_id = new_preset_id();
                        cfg.llm_config.presets.push(LlmPreset {
                            id: new_id.clone(),
                            name: "新预设".to_string(),
                            system_prompt: String::new(),
                            provider_id: None,
                            model: None,
                            selected_for_display: true,
                        });
                        cfg.llm_config.active_preset_id = new_id;
                        immediate_changed = true;
                    }
                    ui.add_space(8.0);

                    let presets_snapshot = cfg.llm_config.presets.clone();
                    let active_id = cfg.llm_config.active_preset_id.clone();
                    let focus = st.focus_preset.clone();
                    let mut select_id: Option<String> = None;
                    let mut delete_id: Option<String> = None;

                    for p in &presets_snapshot {
                        let active = p.id == active_id;
                        let highlighted = focus.as_deref() == Some(p.id.as_str());
                        let mut delete_clicked = false;
                        let out = Frame::new()
                            .fill(if active { WHITE } else { Color32::TRANSPARENT })
                            .stroke(if highlighted {
                                Stroke::new(2.0, alpha(CRAIL, 150))
                            } else if active {
                                Stroke::new(1.0, SAND)
                            } else {
                                Stroke::NONE
                            })
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    Frame::new()
                                        .fill(if active { alpha(CRAIL, 38) } else { alpha(SAND, 160) })
                                        .corner_radius(CornerRadius::same(6))
                                        .inner_margin(Margin::symmetric(5, 3))
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new("文")
                                                    .size(10.5)
                                                    .color(if active { CRAIL } else { MUTED_TEXT }),
                                            );
                                        });
                                    let reserved = if presets_snapshot.len() > 1 { 28.0 } else { 0.0 };
                                    let label_w = (ui.available_width() - reserved - 4.0).max(40.0);
                                    ui.add_sized(
                                        [label_w, 20.0],
                                        Label::new(
                                            RichText::new(if p.name.trim().is_empty() {
                                                "(未命名)"
                                            } else {
                                                p.name.as_str()
                                            })
                                            .size(12.5)
                                            .strong()
                                            .color(if active { INK } else { MUTED_TEXT }),
                                        )
                                        .truncate(),
                                    );
                                    if presets_snapshot.len() > 1
                                        && widgets::glyph_button(ui, "×", "删除预设", !busy)
                                    {
                                        delete_clicked = true;
                                    }
                                });
                            });
                        let resp = out.response.interact(Sense::click());
                        if resp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if delete_clicked {
                            delete_id = Some(p.id.clone());
                        } else if resp.clicked() && !active && !busy {
                            select_id = Some(p.id.clone());
                        }
                        ui.add_space(3.0);
                    }

                    if let Some(id) = select_id {
                        cfg.llm_config.active_preset_id = id;
                        st.focus_preset = None;
                        immediate_changed = true;
                    }
                    if let Some(id) = delete_id {
                        cfg.llm_config.presets.retain(|p| p.id != id);
                        if cfg.llm_config.active_preset_id == id {
                            if let Some(first) = cfg.llm_config.presets.first() {
                                cfg.llm_config.active_preset_id = first.id.clone();
                            }
                        }
                        if st.focus_preset.as_deref() == Some(id.as_str()) {
                            st.focus_preset = None;
                        }
                        immediate_changed = true;
                    }
                });
        });

        ui.add_space(14.0);

        // ----- Right: active preset editor -----
        ui.vertical(|ui| {
            ui.set_width(right_w);
            ui.set_max_width(right_w);
            Frame::new()
                .fill(WHITE)
                .stroke(Stroke::new(1.0, SAND))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::same(18))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let active_idx = cfg
                        .llm_config
                        .presets
                        .iter()
                        .position(|p| p.id == cfg.llm_config.active_preset_id)
                        .or(if cfg.llm_config.presets.is_empty() { None } else { Some(0) });
                    let Some(idx) = active_idx else {
                        ui.label(RichText::new("暂无预设").size(12.5).color(FAINT_TEXT));
                        return;
                    };
                    let mut preset = cfg.llm_config.presets[idx].clone();
                    let shared = cfg.llm_config.shared.clone();

                    widgets::section_label(ui, "预设名称");
                    if widgets::text_input(
                        ui,
                        "llm_preset_name",
                        &mut preset.name,
                        "预设名称",
                        !busy,
                    )
                    .changed()
                    {
                        text_changed = true;
                    }
                    ui.add_space(10.0);
                    widgets::section_label(ui, "SYSTEM PROMPT");
                    if widgets::text_area(
                        ui,
                        "llm_preset_prompt",
                        &mut preset.system_prompt,
                        "在这里定义 AI 的行为...",
                        10,
                        true,
                        !busy,
                    )
                    .changed()
                    {
                        text_changed = true;
                    }
                    ui.add_space(8.0);
                    widgets::hline(ui);
                    ui.add_space(8.0);

                    ui.horizontal(|ui| {
                        ui.label(RichText::new("LLM 模型").size(12.5).strong().color(INK));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if widgets::link_button(ui, "管理 Provider", !busy) {
                                navigated_models = true;
                            }
                        });
                    });
                    ui.add_space(4.0);

                    let polishing_default = feature_binding(
                        &shared,
                        "polishing",
                        shared.polishing_provider_id.as_deref(),
                    );
                    let inherit_label = if polishing_default.has_provider {
                        format!(
                            "跟随润色默认（{} · {}）",
                            polishing_default.provider_name, polishing_default.model
                        )
                    } else {
                        "跟随润色默认（未配置）".to_string()
                    };
                    let mut options: Vec<(Option<String>, String)> = vec![(None, inherit_label)];
                    for provider in &shared.providers {
                        let mut label = provider.name.clone();
                        if provider.api_key.trim().is_empty() {
                            label.push_str("（缺 API Key）");
                        }
                        options.push((Some(provider.id.clone()), label));
                    }
                    let mut current_provider = preset.provider_id.clone();
                    if let Some(pid) = &current_provider {
                        if !shared.providers.iter().any(|p| p.id == *pid) {
                            options.push((Some(pid.clone()), format!("(已删除) {}", pid)));
                        }
                    }
                    if widgets::select(
                        ui,
                        "llm_preset_provider",
                        &mut current_provider,
                        &options,
                        340.0,
                        !busy,
                    ) {
                        match current_provider {
                            None => {
                                preset.provider_id = None;
                                preset.model = None;
                            }
                            Some(pid) => {
                                preset.provider_id = Some(pid);
                                if let Some(m) = preset.model.take() {
                                    let trimmed = m.trim().to_string();
                                    preset.model = if trimmed.is_empty() {
                                        None
                                    } else {
                                        Some(trimmed)
                                    };
                                }
                            }
                        }
                        immediate_changed = true;
                    }
                    ui.add_space(6.0);

                    if let Some(pid) = preset.provider_id.clone() {
                        if let Some(provider) = shared.get_provider(&pid) {
                            ui.label(
                                RichText::new(format!(
                                    "模型 ID（可选，留空使用 Provider 默认 {}）",
                                    provider.default_model
                                ))
                                .size(11.0)
                                .color(MUTED_TEXT),
                            );
                            let mut model_input = preset.model.clone().unwrap_or_default();
                            if widgets::text_input(
                                ui,
                                "llm_preset_model_id",
                                &mut model_input,
                                &provider.default_model,
                                !busy,
                            )
                            .changed()
                            {
                                let trimmed = model_input.trim().to_string();
                                preset.model = if trimmed.is_empty() {
                                    None
                                } else {
                                    Some(trimmed)
                                };
                                text_changed = true;
                            }
                        } else {
                            let fallback = feature_binding(
                                &shared,
                                "polishing",
                                shared.polishing_provider_id.as_deref(),
                            );
                            widgets::banner(
                                ui,
                                Tone::Warning,
                                &format!(
                                    "该预设引用的 Provider 已被删除：{}。当前将回退使用默认模型：{}。请重新选择模型提供商。",
                                    pid, fallback.model
                                ),
                                false,
                            );
                        }
                    } else if !shared.providers.is_empty() {
                        let resolved = feature_binding(
                            &shared,
                            "polishing",
                            shared.polishing_provider_id.as_deref(),
                        );
                        ui.label(
                            RichText::new(format!(
                                "当前有效模型：{} · {}",
                                resolved.provider_name, resolved.model
                            ))
                            .size(11.0)
                            .color(FAINT_TEXT),
                        );
                    }

                    cfg.llm_config.presets[idx] = preset;
                });
        });
    });

    st.config = cfg;
    if navigated_models {
        st.page = Page::Models;
    }
    if immediate_changed {
        st.save_full(core);
    } else if text_changed {
        st.mark_dirty();
    }
}

// ==================== Assistant page ====================

pub fn show_assistant(ui: &mut Ui, core: &Arc<Core>, st: &mut MainWindowState) {
    let mut cfg = st.config.clone();
    let busy = st.is_config_locked(core);
    let mut changed = false;
    let mut save_clicked = false;
    let mut go_models = false;
    let binding = feature_binding(
        &cfg.llm_config.shared,
        "assistant",
        cfg.llm_config.shared.assistant_provider_id.as_deref(),
    );

    widgets::card(ui, |ui| {
        widgets::section_label(ui, "AI 助手");
        ui.add_space(4.0);
        widgets::banner(
            ui,
            Tone::Success,
            "AI 助手无需开关：按下热键即可处理选中文本或回答问题。",
            false,
        );
        ui.add_space(12.0);

        ui.label(RichText::new("LLM 连接配置").size(13.0).strong().color(INK));
        ui.add_space(4.0);
        widgets::panel_card(ui, |ui| {
            if !binding.has_provider {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("未配置 LLM 服务").size(12.5).color(MUTED_TEXT));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::link_button(ui, "前往配置", true) {
                            go_models = true;
                        }
                    });
                });
            } else {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(&binding.provider_name)
                                    .size(13.0)
                                    .strong()
                                    .color(INK),
                            );
                            if binding.follows_default {
                                widgets::badge(ui, "跟随默认", STEEL, alpha(STEEL, 22));
                            }
                        });
                        ui.label(
                            RichText::new(format!("模型：{}", binding.model))
                                .size(11.5)
                                .color(MUTED_TEXT),
                        );
                        ui.label(
                            RichText::new(format!("端点：{}", host_of(&binding.endpoint)))
                                .size(11.5)
                                .color(FAINT_TEXT),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::link_button(ui, "更换", true) {
                            go_models = true;
                        }
                    });
                });
            }
        });
        ui.add_space(12.0);

        ui.label(RichText::new("问答模式提示词").size(13.0).strong().color(INK));
        ui.label(RichText::new("无选中文本时，用于回答问题。").size(11.0).color(FAINT_TEXT));
        ui.add_space(4.0);
        if widgets::text_area(
            ui,
            "assistant_qa_prompt",
            &mut cfg.assistant_config.qa_system_prompt,
            "定义 AI 助手如何回答问题...",
            6,
            true,
            !busy,
        )
        .changed()
        {
            changed = true;
        }
        ui.add_space(12.0);

        ui.label(
            RichText::new("文本处理提示词")
                .size(13.0)
                .strong()
                .color(INK),
        );
        ui.label(
            RichText::new("有选中文本时，用于翻译、润色、总结等。")
                .size(11.0)
                .color(FAINT_TEXT),
        );
        ui.add_space(4.0);
        if widgets::text_area(
            ui,
            "assistant_text_prompt",
            &mut cfg.assistant_config.text_processing_system_prompt,
            "定义 AI 助手如何处理选中的文本...",
            6,
            true,
            !busy,
        )
        .changed()
        {
            changed = true;
        }
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("提示词修改后会自动保存")
                    .size(11.0)
                    .color(FAINT_TEXT),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::primary_button(ui, "保存配置", !busy) {
                    save_clicked = true;
                }
            });
        });
    });

    st.config = cfg;
    if go_models {
        st.page = Page::Models;
    }
    if save_clicked {
        st.save_full(core);
    } else if changed {
        st.mark_dirty();
    }
}

// ==================== Hotkeys page ====================

enum HotkeyRowAction {
    Start(HotkeyTarget),
    Cancel,
    Reset(HotkeyTarget),
}

fn hotkey_row(
    ui: &mut Ui,
    target: HotkeyTarget,
    keys: &[HotkeyKey],
    capturing_this: bool,
    live_keys: &[HotkeyKey],
    can_record: bool,
    locked: bool,
) -> Option<HotkeyRowAction> {
    let accent = match target {
        HotkeyTarget::Dictation => STEEL,
        HotkeyTarget::Assistant => CRAIL,
        HotkeyTarget::Release => AMBER,
    };
    let glyph = match target {
        HotkeyTarget::Dictation => "听",
        HotkeyTarget::Assistant => "助",
        HotkeyTarget::Release => "开",
    };
    let mut action: Option<HotkeyRowAction> = None;
    Frame::new()
        .fill(if capturing_this {
            alpha(CRAIL, 16)
        } else {
            Color32::TRANSPARENT
        })
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(10, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::hover());
                ui.painter().circle_filled(rect.center(), 18.0, alpha(accent, 24));
                ui.painter().text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    glyph,
                    FontId::proportional(14.0),
                    accent,
                );
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(target.label())
                            .size(13.5)
                            .strong()
                            .color(INK),
                    );
                    ui.horizontal_wrapped(|ui| {
                        if capturing_this {
                            widgets::pill_stroked(
                                ui,
                                "请按下按键...",
                                WHITE,
                                CRAIL,
                                None,
                                11.5,
                                Vec2::new(8.0, 3.0),
                                6,
                            );
                            if !live_keys.is_empty() {
                                let text = live_keys
                                    .iter()
                                    .map(|k| k.display_name())
                                    .collect::<Vec<_>>()
                                    .join(" + ");
                                widgets::kbd(ui, &text);
                            }
                        } else if keys.is_empty() {
                            ui.label(RichText::new("未设置").size(11.5).color(FAINT_TEXT));
                        } else {
                            for (i, key) in keys.iter().enumerate() {
                                if i > 0 {
                                    ui.label(RichText::new("+").size(11.0).color(FAINT_TEXT));
                                }
                                widgets::kbd(ui, key.display_name());
                            }
                        }
                    });
                    if target == HotkeyTarget::Release {
                        ui.label(
                            RichText::new("按一下开始，再按一下结束")
                                .size(10.0)
                                .color(FAINT_TEXT),
                        );
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if capturing_this {
                        if widgets::secondary_button(ui, "取消", true) {
                            action = Some(HotkeyRowAction::Cancel);
                        }
                    } else {
                        if widgets::small_button(ui, "重置默认", can_record) {
                            action = Some(HotkeyRowAction::Reset(target));
                        }
                        if widgets::secondary_button(ui, "录制", can_record) {
                            action = Some(HotkeyRowAction::Start(target));
                        }
                    }
                });
            });
        });
    let _ = locked;
    action
}

pub fn show_hotkeys(ui: &mut Ui, core: &Arc<Core>, st: &mut MainWindowState) {
    let cfg = st.config.clone();
    let locked = matches!(st.status, UiStatus::Recording | UiStatus::Transcribing) || core.is_busy();
    let capture = st
        .hotkey_capture
        .as_ref()
        .map(|c| (c.target, c.pressed.clone()));
    let capturing_target = capture.as_ref().map(|(t, _)| *t);
    let live_keys: Vec<HotkeyKey> = capture.as_ref().map(|(_, k)| k.clone()).unwrap_or_default();
    let can_record = !locked && capturing_target.is_none();
    let release_keys = cfg
        .dual_hotkey_config
        .dictation
        .release_mode_keys
        .clone()
        .filter(|k| !k.is_empty())
        .unwrap_or_else(|| vec![HotkeyKey::F2]);

    let mut action: Option<HotkeyRowAction> = None;

    widgets::card(ui, |ui| {
        ui.horizontal(|ui| {
            Frame::new()
                .fill(PANEL)
                .stroke(Stroke::new(1.0, SAND))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.label(RichText::new("键").size(13.0).strong().color(INK));
                });
            ui.vertical(|ui| {
                ui.label(RichText::new("快捷键映射").size(15.0).strong().color(INK));
                ui.label(
                    RichText::new("自定义全局快捷键以适应你的工作流")
                        .size(11.5)
                        .color(FAINT_TEXT),
                );
            });
        });
        if let Some((msg, _)) = &st.hotkey_error {
            ui.add_space(8.0);
            widgets::banner(ui, Tone::Error, msg, false);
        }
        ui.add_space(8.0);
        widgets::hline(ui);

        if let Some(a) = hotkey_row(
            ui,
            HotkeyTarget::Dictation,
            &cfg.dual_hotkey_config.dictation.keys,
            capturing_target == Some(HotkeyTarget::Dictation),
            &live_keys,
            can_record,
            locked,
        ) {
            action = Some(a);
        }
        widgets::hline(ui);
        if let Some(a) = hotkey_row(
            ui,
            HotkeyTarget::Assistant,
            &cfg.dual_hotkey_config.assistant.keys,
            capturing_target == Some(HotkeyTarget::Assistant),
            &live_keys,
            can_record,
            locked,
        ) {
            action = Some(a);
        }
        widgets::hline(ui);
        if let Some(a) = hotkey_row(
            ui,
            HotkeyTarget::Release,
            &release_keys,
            capturing_target == Some(HotkeyTarget::Release),
            &live_keys,
            can_record,
            locked,
        ) {
            action = Some(a);
        }
        ui.add_space(4.0);
        ui.label(
            RichText::new("提示：热键必须包含修饰键（Ctrl / Alt / Shift / Win）或使用功能键（F1-F12）；短按开关录音不能与语音听写快捷键相同。")
                .size(11.0)
                .color(FAINT_TEXT),
        );
    });

    match action {
        Some(HotkeyRowAction::Start(target)) => st.start_hotkey_capture(core, target),
        Some(HotkeyRowAction::Cancel) => st.cancel_hotkey_capture(core),
        Some(HotkeyRowAction::Reset(target)) => st.apply_hotkey_reset(core, target),
        None => {}
    }
}

// ==================== Dictionary page ====================

fn show_dictionary_personal(
    ui: &mut Ui,
    core: &Arc<Core>,
    st: &mut MainWindowState,
    new_word: &mut String,
    busy: bool,
) {
    widgets::banner(
        ui,
        Tone::Info,
        "添加专业术语、人名、地名等词条，将用于语音识别与热词纠错；识别后也可自动学习。",
        false,
    );
    ui.add_space(8.0);

    // Add input
    let mut add_requested = false;
    ui.horizontal(|ui| {
        let edit_w = (ui.available_width() - 86.0).max(120.0);
        let resp = ui.add_enabled(
            !busy,
            TextEdit::singleline(new_word)
                .id_salt("dict_add_input")
                .hint_text("输入新词条，按 Enter 添加")
                .desired_width(edit_w),
        );
        if resp.changed() {
            st.dict_error = None;
        }
        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let clicked = widgets::primary_button(ui, "添加", !busy && !new_word.trim().is_empty());
        if clicked || (enter && !busy) {
            add_requested = true;
        }
    });
    if add_requested {
        let word = new_word.trim().to_string();
        if !word.is_empty() {
            let exists = st
                .dict_entries
                .iter()
                .any(|e| crate::dictionary_utils::extract_word(e) == word);
            if exists {
                st.dict_error = Some(("该词条已存在".to_string(), Instant::now()));
            } else {
                match core.add_learned_word(&word, "manual") {
                    Ok(()) => {
                        new_word.clear();
                        st.dict_entries = core.dictionary_entries();
                        st.dict_error = None;
                    }
                    Err(e) => st.notify_error(e),
                }
            }
        }
    }
    if let Some((msg, _)) = &st.dict_error {
        ui.label(RichText::new(msg).size(11.5).color(RED));
    }

    ui.add_space(8.0);

    let mut selected = std::mem::take(&mut st.dict_selected);
    let mut editing = st.dict_editing.take();
    let focus_now = st.dict_edit_focus;
    st.dict_edit_focus = false;

    // Filter pills
    let total = st.dict_entries.len();
    let manual_count = st
        .dict_entries
        .iter()
        .filter(|e| !e.contains("|auto"))
        .count();
    let auto_count = total - manual_count;
    let mut delete_selected = false;
    ui.horizontal_wrapped(|ui| {
        if filter_pill(ui, &format!("全部 {}", total), st.dict_filter == DictFilter::All, INK) {
            if st.dict_filter != DictFilter::All {
                st.dict_filter = DictFilter::All;
                selected.clear();
            }
        }
        if filter_pill(
            ui,
            &format!("手动 {}", manual_count),
            st.dict_filter == DictFilter::Manual,
            STEEL,
        ) {
            if st.dict_filter != DictFilter::Manual {
                st.dict_filter = DictFilter::Manual;
                selected.clear();
            }
        }
        if filter_pill(
            ui,
            &format!("自动 {}", auto_count),
            st.dict_filter == DictFilter::Auto,
            SAGE,
        ) {
            if st.dict_filter != DictFilter::Auto {
                st.dict_filter = DictFilter::Auto;
                selected.clear();
            }
        }
        if !selected.is_empty() {
            ui.label(
                RichText::new(format!("已选 {} 项", selected.len()))
                    .size(11.0)
                    .color(MUTED_TEXT),
            );
            if widgets::danger_small_button(ui, "删除", !busy) {
                delete_selected = true;
            }
        }
    });
    if delete_selected && !selected.is_empty() {
        let words: Vec<String> = selected.iter().cloned().collect();
        match core.delete_dictionary_entries(&words) {
            Ok(()) => {
                st.dict_entries = core.dictionary_entries();
                selected.clear();
                if editing
                    .as_ref()
                    .map(|e| words.iter().any(|w| w == &e.old))
                    .unwrap_or(false)
                {
                    editing = None;
                }
            }
            Err(e) => st.notify_error(e),
        }
    }

    ui.add_space(4.0);
    let filtered: Vec<(String, bool)> = st
        .dict_entries
        .iter()
        .filter_map(|entry| {
            let is_auto = entry.contains("|auto");
            let keep = match st.dict_filter {
                DictFilter::All => true,
                DictFilter::Manual => !is_auto,
                DictFilter::Auto => is_auto,
            };
            if !keep {
                return None;
            }
            let word = crate::dictionary_utils::extract_word(entry).to_string();
            Some((word, is_auto))
        })
        .collect();

    if filtered.is_empty() {
        Frame::new()
            .fill(PANEL)
            .stroke(Stroke::new(1.0, SAND))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(20))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    let msg = match st.dict_filter {
                        DictFilter::All => "还没有词条，在上方输入添加",
                        DictFilter::Manual => "没有手动添加的词条",
                        DictFilter::Auto => "没有自动学习的词条",
                    };
                    ui.label(RichText::new(msg).size(12.0).color(FAINT_TEXT));
                });
            });
    } else {
        let all_selected = filtered.iter().all(|(w, _)| selected.contains(w));
        ui.horizontal(|ui| {
            if widgets::mini_check(ui, all_selected, CRAIL, !busy) {
                if all_selected {
                    for (w, _) in &filtered {
                        selected.remove(w);
                    }
                } else {
                    for (w, _) in &filtered {
                        selected.insert(w.clone());
                    }
                }
            }
            ui.label(RichText::new("全选当前列表").size(11.5).color(MUTED_TEXT));
        });
        ui.add_space(4.0);
    }

    let mut toggle_words: Vec<String> = Vec::new();
    let mut start_edit: Option<String> = None;
    let mut delete_word: Option<String> = None;
    let mut save_edit = false;
    let mut cancel_edit = false;
    let mut started_edit_this_frame = false;

    ui.horizontal_wrapped(|ui| {
        let row_left = ui.max_rect().left();
        let row_right = ui.max_rect().right();
        for (word, is_auto) in &filtered {
            let is_editing = editing.as_ref().map(|e| &e.old == word).unwrap_or(false);
            // egui 0.38 的 Frame::show 走 allocate_rect（不触发 horizontal_wrapped 换行），
            // 这里按估算宽度手动换行，避免词条 chip 溢出页面。
            let est_w = if is_editing {
                380.0
            } else {
                dict_chip_est_width(ui, word, *is_auto)
            };
            let cur = ui.cursor().min.x;
            if cur > row_left + 1.0 && cur + est_w > row_right {
                ui.end_row();
            }
            if is_editing {
                let ed = editing.as_mut().unwrap();
                Frame::new()
                    .fill(WHITE)
                    .stroke(Stroke::new(1.5, CRAIL))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(6, 4))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let resp = ui.add(
                                TextEdit::singleline(&mut ed.new)
                                    .id_salt(("dict_edit", word.as_str()))
                                    .desired_width(140.0),
                            );
                            if focus_now {
                                resp.request_focus();
                            }
                            let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                            let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
                            if enter {
                                save_edit = true;
                            }
                            if esc {
                                cancel_edit = true;
                            }
                            if widgets::small_button(ui, "保存", true) {
                                save_edit = true;
                            }
                            if widgets::glyph_button(ui, "×", "取消", true) {
                                cancel_edit = true;
                            }
                        });
                    });
                ui.add_space(2.0);
                continue;
            }
            let is_sel = selected.contains(word);
            Frame::new()
                .fill(if is_sel { alpha(CRAIL, 28) } else { WHITE })
                .stroke(Stroke::new(
                    1.0,
                    if is_sel { CRAIL } else { SAND },
                ))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if widgets::mini_check(ui, is_sel, CRAIL, !busy) {
                            toggle_words.push(word.clone());
                        }
                        let resp = ui.add(
                            Label::new(RichText::new(word).size(12.5).color(INK))
                                .sense(Sense::click()),
                        );
                        if resp.double_clicked() && !busy {
                            start_edit = Some(word.clone());
                        } else if resp.clicked() && !busy {
                            toggle_words.push(word.clone());
                        }
                        if *is_auto {
                            widgets::badge(ui, "自动", SAGE, alpha(SAGE, 22));
                        } else {
                            widgets::badge(ui, "手动", STEEL, alpha(STEEL, 22));
                        }
                        if widgets::glyph_button(ui, "改", "编辑", !busy) {
                            start_edit = Some(word.clone());
                        }
                        if widgets::glyph_button(ui, "×", "删除", !busy) {
                            delete_word = Some(word.clone());
                        }
                    });
                });
            ui.add_space(2.0);
        }
    });

    if !toggle_words.is_empty() {
        for w in toggle_words {
            if selected.contains(&w) {
                selected.remove(&w);
            } else {
                selected.insert(w);
            }
        }
    }
    if let Some(w) = start_edit {
        editing = Some(crate::ui::main_window::DictEditing {
            old: w.clone(),
            new: w,
        });
        started_edit_this_frame = true;
    }
    if cancel_edit {
        editing = None;
    }
    if save_edit {
        if let Some(ed) = editing.take() {
            let new = ed.new.trim().to_string();
            if new.is_empty() {
                st.dict_error = Some(("词条不能为空".to_string(), Instant::now()));
                editing = Some(ed);
            } else if new == ed.old {
                editing = None;
            } else if st
                .dict_entries
                .iter()
                .any(|e| crate::dictionary_utils::extract_word(e) == new)
            {
                st.dict_error = Some(("该词条已存在".to_string(), Instant::now()));
                editing = Some(ed);
            } else {
                match core.rename_dictionary_entry(&ed.old, &new) {
                    Ok(()) => {
                        st.dict_entries = core.dictionary_entries();
                        selected.remove(&ed.old);
                        selected.insert(new);
                        editing = None;
                        st.dict_error = None;
                    }
                    Err(e) => {
                        if e.contains("已存在") {
                            st.dict_error = Some(("该词条已存在".to_string(), Instant::now()));
                        } else {
                            st.notify_error(e);
                        }
                        editing = Some(ed);
                    }
                }
            }
        }
    }
    if let Some(word) = delete_word {
        match core.delete_dictionary_entries(&[word.clone()]) {
            Ok(()) => {
                st.dict_entries = core.dictionary_entries();
                selected.remove(&word);
                if editing
                    .as_ref()
                    .map(|e| e.old == word)
                    .unwrap_or(false)
                {
                    editing = None;
                }
            }
            Err(e) => st.notify_error(e),
        }
    }

    st.dict_selected = selected;
    st.dict_editing = editing;
    st.dict_edit_focus = started_edit_this_frame;
}

fn show_dictionary_builtin(
    ui: &mut Ui,
    st: &mut MainWindowState,
    cfg: &mut crate::config::AppConfig,
    immediate_changed: &mut bool,
    busy: bool,
) {
    widgets::banner(
        ui,
        Tone::Info,
        "选择领域词库后，将与个人词库一起用于识别与纠错。最多选择 5 个领域。",
        false,
    );
    if let Some((msg, _)) = &st.builtin_error {
        ui.add_space(6.0);
        widgets::banner(ui, Tone::Error, msg, false);
    }
    ui.add_space(8.0);

    let domains = st.builtin_domains.clone();
    let original = cfg.builtin_dictionary_domains.clone();
    let mut selected: Vec<String> = original.clone();

    let mut merged_words: Vec<String> = Vec::new();
    {
        let mut seen = HashSet::new();
        for (name, words) in &domains {
            if selected.iter().any(|d| d == name) {
                for w in words {
                    if seen.insert(w.clone()) {
                        merged_words.push(w.clone());
                    }
                }
            }
        }
    }

    let mut clear_clicked = false;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!(
                "已选 {}/5 个领域 · 共 {} 个词条",
                selected.len(),
                merged_words.len()
            ))
            .size(12.0)
            .strong()
            .color(MUTED_TEXT),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if !selected.is_empty() {
                if widgets::link_button(ui, "清空选择", !busy) {
                    clear_clicked = true;
                }
            }
        });
    });
    if clear_clicked {
        selected.clear();
    }
    ui.add_space(8.0);

    let mut limit_hit = false;
    let mut toggle_domain: Option<(String, bool)> = None;

    ui.columns(2, |cols| {
        // Left: domain list
        cols[0].vertical(|ui| {
            if domains.is_empty() {
                ui.label(
                    RichText::new("暂无可用的内置词库")
                        .size(12.0)
                        .color(FAINT_TEXT),
                );
            } else {
                ScrollArea::vertical()
                    .id_salt("builtin_domain_list")
                    .max_height(380.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (name, words) in &domains {
                            let is_sel = selected.iter().any(|d| d == name);
                            let disabled = busy || (!is_sel && selected.len() >= 5);
                            let out = Frame::new()
                                .fill(if is_sel { alpha(CRAIL, 20) } else { WHITE })
                                .stroke(Stroke::new(1.0, if is_sel { CRAIL } else { SAND }))
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(Margin::symmetric(10, 8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(name).size(12.5).strong().color(if disabled && !is_sel {
                                                FAINT_TEXT
                                            } else {
                                                INK
                                            }),
                                        );
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            if is_sel {
                                                ui.label(
                                                    RichText::new("已选")
                                                        .size(10.5)
                                                        .strong()
                                                        .color(CRAIL),
                                                );
                                            }
                                            ui.label(
                                                RichText::new(format!("{} 词", words.len()))
                                                    .size(10.5)
                                                    .color(FAINT_TEXT),
                                            );
                                        });
                                    });
                                });
                            let resp = if disabled {
                                out.response
                            } else {
                                out.response.interact(Sense::click())
                            };
                            if !disabled && resp.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if resp.clicked() && !disabled {
                                if is_sel {
                                    toggle_domain = Some((name.clone(), false));
                                } else if selected.len() >= 5 {
                                    limit_hit = true;
                                } else {
                                    toggle_domain = Some((name.clone(), true));
                                }
                            }
                            ui.add_space(5.0);
                        }
                    });
            }
        });

        // Right: preview
        cols[1].vertical(|ui| {
            Frame::new()
                .fill(PANEL)
                .stroke(Stroke::new(1.0, SAND))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    widgets::section_label(ui, "词库预览");
                    ui.add_space(4.0);
                    if merged_words.is_empty() {
                        ui.label(
                            RichText::new("请从左侧选择领域以预览词库")
                                .size(12.0)
                                .color(FAINT_TEXT),
                        );
                    } else {
                        ScrollArea::vertical()
                            .id_salt("builtin_word_preview")
                            .max_height(340.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    for word in &merged_words {
                                        widgets::word_chip(ui, word);
                                    }
                                });
                            });
                    }
                });
        });
    });

    if let Some((name, select)) = toggle_domain {
        if select {
            if selected.len() < 5 && !selected.iter().any(|d| d == &name) {
                selected.push(name);
            }
        } else {
            selected.retain(|d| d != &name);
        }
    }
    if limit_hit {
        st.builtin_error = Some(("最多可选择 5 个领域".to_string(), Instant::now()));
    }

    if selected != original {
        cfg.builtin_dictionary_domains = selected.into_iter().take(5).collect();
        *immediate_changed = true;
    }
}

fn dict_text_width(ui: &Ui, text: &str, size: f32) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_string(), FontId::proportional(size), Color32::BLACK)
        .size()
        .x
}

fn dict_chip_est_width(ui: &Ui, word: &str, is_auto: bool) -> f32 {
    let word_w = dict_text_width(ui, word, 12.5);
    let badge_txt = if is_auto { "自动" } else { "手动" };
    let badge_w = dict_text_width(ui, badge_txt, 10.5) + 12.0;
    // inner margins 16 + checkbox 17 + spacing 4*8=32 + word + badge + 2 buttons 48 + safety 6
    16.0 + 17.0 + word_w + badge_w + 48.0 + 32.0 + 8.0
}

pub fn show_dictionary(ui: &mut Ui, core: &Arc<Core>, st: &mut MainWindowState) {
    let mut cfg = st.config.clone();
    let busy = st.is_config_locked(core);
    let mut immediate_changed = false;
    let mut new_word = st.dict_new_word.clone();

    widgets::card(ui, |ui| {
        ui.horizontal(|ui| {
            Frame::new()
                .fill(alpha(STEEL, 24))
                .corner_radius(CornerRadius::same(9))
                .inner_margin(Margin::symmetric(9, 6))
                .show(ui, |ui| {
                    ui.label(RichText::new("词").size(14.0).strong().color(STEEL));
                });
            ui.vertical(|ui| {
                ui.label(RichText::new("词库").size(15.5).strong().color(INK));
                ui.label(
                    RichText::new("管理个人热词与内置领域词库")
                        .size(11.5)
                        .color(FAINT_TEXT),
                );
            });
        });
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if tab_pill(ui, "个人词库", !st.dict_tab_builtin) {
                if st.dict_tab_builtin {
                    st.dict_tab_builtin = false;
                    st.dict_editing = None;
                    st.dict_selected.clear();
                }
            }
            if tab_pill(ui, "内置词库", st.dict_tab_builtin) {
                if !st.dict_tab_builtin {
                    st.dict_tab_builtin = true;
                    st.dict_editing = None;
                    st.dict_selected.clear();
                }
            }
        });
        ui.add_space(12.0);

        if !st.dict_tab_builtin {
            show_dictionary_personal(ui, core, st, &mut new_word, busy);
        } else {
            show_dictionary_builtin(ui, st, &mut cfg, &mut immediate_changed, busy);
        }
    });

    st.dict_new_word = new_word;
    if immediate_changed {
        st.config = cfg;
        st.save_full(core);
    } else if !st.dict_tab_builtin {
        // Personal dictionary operations go through Core; keep the local copy fresh.
        st.config = core.config_snapshot();
        st.synced_version = core.config_version.load(std::sync::atomic::Ordering::SeqCst);
        st.dict_entries = core.dictionary_entries();
    }
}

// ==================== Preferences page ====================

fn format_audio_diagnostics(d: &crate::audio_recorder::AudioDiagnostics) -> String {
    let gain_hist = if d.gain_history.is_empty() {
        "（无）".to_string()
    } else {
        let min = d.gain_history.iter().cloned().fold(f32::INFINITY, f32::min);
        let max = d.gain_history.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
        format!(
            "{} 个采样点 (最小 {:.2}x / 最大 {:.2}x)",
            d.gain_history.len(),
            min,
            max
        )
    };
    format!(
        "时长: {:.1}s\n原始 RMS: {:.4}（说话时应在 0.01~0.3）\n原始峰值: {:.4}\n处理后 RMS: {:.4}\n最终增益: {:.2}x\n采样率: {}Hz → {}Hz\n声道数: {}\n原始样本数: {}\n增益历史: {}\nWAV 大小: {:.1}KB\n\n录音已保存到桌面并用于诊断\n提示：请观察原始 RMS 值。\n• 若原始 RMS >= 0.01：麦克风正常，问题在 ASR API\n• 若原始 RMS < 0.01：麦克风问题或录音系统故障",
        d.duration_secs,
        d.raw_rms,
        d.raw_peak,
        d.processed_rms,
        d.final_gain,
        d.device_sample_rate,
        d.target_sample_rate,
        d.channels,
        d.raw_sample_count,
        gain_hist,
        d.wav_size_bytes as f64 / 1024.0
    )
}

pub fn show_preferences(ui: &mut Ui, core: &Arc<Core>, st: &mut MainWindowState) {
    let cfg = st.config.clone();
    let lock = st.is_config_locked(core);
    let mut patch = ConfigFieldPatch::default();
    let mut patch_any = false;
    let mut diag_started = false;
    let mut check_update = false;
    let mut install_update = false;
    let mut autostart_clicked = false;

    let update_status = st.update.status;
    let update_available = st.update_available();
    let progress_frac = st.update_progress_fraction();
    let progress_bytes = st.update.progress_bytes;
    let progress_total = st.update.progress_total;
    let audio_diag_running = st.audio_diag_running;
    let audio_diag_result = st.audio_diag_result.clone();
    let autostart = st.autostart;
    let theme_options = [
        ("light".to_string(), "朱砂"),
        ("dark".to_string(), "墨色"),
    ];
    let close_action_options = [
        ("minimize".to_string(), "最小化到托盘"),
        ("close".to_string(), "直接退出"),
    ];

    widgets::card(ui, |ui| {
        ui.horizontal(|ui| {
            Frame::new()
                .fill(PANEL)
                .stroke(Stroke::new(1.0, SAND))
                .corner_radius(CornerRadius::same(9))
                .inner_margin(Margin::symmetric(9, 6))
                .show(ui, |ui| {
                    ui.label(RichText::new("偏").size(14.0).strong().color(INK));
                });
            ui.vertical(|ui| {
                ui.label(RichText::new("偏好设置").size(15.5).strong().color(INK));
                ui.label(
                    RichText::new("系统集成、悬浮窗与音频处理选项")
                        .size(11.5)
                        .color(FAINT_TEXT),
                );
            });
        });
        ui.add_space(12.0);

        widgets::setting_row(ui, "开机自启动", "系统启动后自动运行", |ui| {
            if widgets::toggle(ui, autostart, GREEN, true).clicked() {
                autostart_clicked = true;
            }
        });
        ui.add_space(8.0);

        widgets::setting_row(
            ui,
            "录音时静音其他应用",
            if cfg.enable_mute_other_apps {
                "录音期间自动静音"
            } else {
                "不干预音频"
            },
            |ui| {
                if widgets::toggle(ui, cfg.enable_mute_other_apps, CRAIL, !lock).clicked() {
                    patch.enable_mute_other_apps = Some(!cfg.enable_mute_other_apps);
                    patch_any = true;
                }
            },
        );
        ui.add_space(8.0);

        widgets::setting_row(
            ui,
            "自动词库学习",
            if cfg.learning_config.enabled {
                "AI 自动识别专业术语"
            } else {
                "手动管理词库"
            },
            |ui| {
                if widgets::toggle(ui, cfg.learning_config.enabled, SAGE, !lock).clicked() {
                    patch.learning_enabled = Some(!cfg.learning_config.enabled);
                    patch_any = true;
                }
                if cfg.learning_config.enabled {
                    if widgets::small_button(ui, "配置", !lock) {
                        st.learning_modal = true;
                    }
                }
            },
        );
        ui.add_space(8.0);

        widgets::setting_row(ui, "悬浮窗风格", "选择录音指示器外观", |ui| {
            let mut theme_val = cfg.theme.clone();
            if widgets::segmented(ui, &mut theme_val, &theme_options, CRAIL, !lock) {
                patch.theme = Some(theme_val);
                patch_any = true;
            }
        });
        ui.add_space(8.0);

        widgets::setting_row(
            ui,
            "关闭主窗口时",
            "点击右上角关闭按钮后的行为",
            |ui| {
                let mut action = if cfg.close_action.as_deref() == Some("close") {
                    "close".to_string()
                } else {
                    "minimize".to_string()
                };
                if widgets::segmented(ui, &mut action, &close_action_options, CRAIL, !lock) {
                    patch.set_close_action = true;
                    patch.close_action = Some(action);
                    patch_any = true;
                }
            },
        );
        ui.add_space(8.0);

        widgets::setting_row(
            ui,
            "结果选择窗口",
            "关闭后转录结果直接上屏，不显示悬浮窗选择",
            |ui| {
                if widgets::toggle(ui, cfg.enable_result_selection, STEEL, !lock).clicked() {
                    patch.enable_result_selection = Some(!cfg.enable_result_selection);
                    patch_any = true;
                }
            },
        );
        ui.add_space(8.0);

        widgets::setting_row(
            ui,
            "实时转写",
            "录音时在悬浮窗中实时显示识别文本",
            |ui| {
                if widgets::toggle(ui, cfg.enable_live_transcript, STEEL, !lock).clicked() {
                    patch.enable_live_transcript = Some(!cfg.enable_live_transcript);
                    patch_any = true;
                }
            },
        );
        ui.add_space(8.0);

        let update_subtitle = if update_status == UpdateStatus::Available {
            match st.update.info.as_ref() {
                Some(info) => format!("发现新版本 v{}", info.version),
                None => format!("当前版本 v{}", env!("CARGO_PKG_VERSION")),
            }
        } else {
            format!("当前版本 v{}", env!("CARGO_PKG_VERSION"))
        };
        let downloading = update_status == UpdateStatus::Downloading;
        let checking = update_status == UpdateStatus::Checking;
        widgets::setting_row(ui, "检查更新", &update_subtitle, |ui| {
            if update_available {
                widgets::red_dot(ui);
            }
            if widgets::secondary_button(
                ui,
                if checking { "检查中..." } else { "检查" },
                !checking && !downloading,
            ) {
                check_update = true;
            }
            if update_available || downloading {
                if widgets::secondary_button(
                    ui,
                    if downloading { "下载中..." } else { "更新" },
                    !downloading,
                ) {
                    install_update = true;
                }
            }
        });
        if downloading {
            Frame::new()
                .fill(PANEL)
                .stroke(Stroke::new(1.0, SAND))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 9))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if let Some(frac) = progress_frac {
                        ui.add(
                            egui::ProgressBar::new(frac)
                                .desired_height(10.0)
                                .fill(STEEL)
                                .show_percentage(),
                        );
                    } else {
                        ui.horizontal(|ui| {
                            widgets::spinner(ui, STEEL);
                            ui.label(RichText::new("正在下载更新...").size(11.5).color(MUTED_TEXT));
                        });
                    }
                    let bytes_text = match progress_total {
                        Some(total) => format!(
                            "已下载 {} / {}",
                            format_bytes(progress_bytes),
                            format_bytes(total)
                        ),
                        None => format!("已下载 {}", format_bytes(progress_bytes)),
                    };
                    ui.label(RichText::new(bytes_text).size(10.5).color(FAINT_TEXT));
                });
        }
        ui.add_space(8.0);

        widgets::setting_row(
            ui,
            "录音调试",
            "在选择窗口中显示播放按钮，可试听录制的音频",
            |ui| {
                if widgets::toggle(ui, cfg.enable_audio_debug, STEEL, !lock).clicked() {
                    patch.enable_audio_debug = Some(!cfg.enable_audio_debug);
                    patch_any = true;
                }
            },
        );

        ui.add_space(12.0);
        widgets::section_label(ui, "音频降噪");
        ui.add_space(3.0);
        Frame::new()
            .fill(PAPER)
            .stroke(Stroke::new(1.0, SAND))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("RNNoise 降噪强度").size(13.5).strong().color(INK));
                ui.label(
                    RichText::new("使用 RNNoise 神经网络降噪，值越高降噪越强")
                        .size(11.0)
                        .color(FAINT_TEXT),
                );
                ui.add_space(6.0);
                let mut strength = cfg.noise_reduction_strength;
                let options = [
                    (0u8, "关闭"),
                    (25u8, "25%"),
                    (50u8, "50%"),
                    (75u8, "75%"),
                    (100u8, "100%"),
                ];
                if widgets::segmented(ui, &mut strength, &options, STEEL, true) {
                    patch.noise_reduction_strength = Some(strength);
                    patch_any = true;
                }
            });

        ui.add_space(12.0);
        widgets::section_label(ui, "录音诊断");
        ui.add_space(3.0);
        Frame::new()
            .fill(PAPER)
            .stroke(Stroke::new(1.0, SAND))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new("录制测试音频").size(13.5).strong().color(INK));
                        ui.label(
                            RichText::new("录制 3 秒音频并保存到桌面，用于诊断“无有效语音”等问题")
                                .size(11.0)
                                .color(FAINT_TEXT),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let btn_text = if audio_diag_running {
                            "录音中..."
                        } else {
                            "录制 3 秒"
                        };
                        if widgets::secondary_button(
                            ui,
                            btn_text,
                            !audio_diag_running && !lock,
                        ) {
                            diag_started = true;
                        }
                    });
                });
                if let Some(res) = &audio_diag_result {
                    ui.add_space(8.0);
                    match res {
                        Ok(report) => {
                            Frame::new()
                                .fill(GREEN_BG)
                                .stroke(Stroke::new(1.0, GREEN_BORDER))
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(Margin::same(12))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.add(
                                        Label::new(
                                            RichText::new(report)
                                                .font(FontId::monospace(11.5))
                                                .color(INK),
                                        )
                                        .wrap(),
                                    );
                                });
                        }
                        Err(e) => {
                            widgets::banner(ui, Tone::Error, &format!("录音诊断失败：{}", e), false);
                        }
                    }
                } else if audio_diag_running {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        widgets::spinner(ui, STEEL);
                        ui.label(RichText::new("正在录制 3 秒音频...").size(11.5).color(MUTED_TEXT));
                    });
                }
            });
    });

    if autostart_clicked {
        let next = !st.autostart;
        match crate::system::set_autostart(next) {
            Ok(()) => {
                st.autostart = crate::system::get_autostart().unwrap_or(next);
                st.set_saved_ok();
            }
            Err(e) => st.notify_error(format!("设置开机自启动失败: {}", e)),
        }
    }
    if diag_started {
        st.audio_diag_running = true;
        st.audio_diag_result = None;
        let core_clone = Arc::clone(core);
        let (tx, rx) = std::sync::mpsc::channel();
        core.rt.spawn(async move {
            let res = core_clone
                .debug_audio_recording()
                .await
                .map(|d| format_audio_diagnostics(&d));
            let _ = tx.send(res);
        });
        st.audio_diag_rx = Some(rx);
    }
    if check_update {
        st.start_update_check(core);
    }
    if install_update {
        st.start_update_install(core);
    }
    if patch_any {
        st.patch_fields(core, patch);
    }
}

// ==================== History page ====================

fn tnl_decision_label(d: &crate::tnl::TnlCandidateDecision) -> &'static str {
    use crate::tnl::TnlCandidateDecision as D;
    match d {
        D::AppliedLocal => "本地应用",
        D::PendingLlm => "等待仲裁",
        D::AppliedLlm => "LLM 应用",
        D::RejectedLocal => "本地拒绝",
        D::RejectedLlm => "LLM 拒绝",
        D::SkippedDisabled => "未开启跳过",
        D::SkippedNoProcessor => "未配置 LLM",
        D::SkippedTimeout => "仲裁超时",
        D::SkippedError => "仲裁失败",
        D::SkippedLimit => "超出上限",
    }
}

fn tnl_source_label(s: &crate::tnl::TnlCandidateSource) -> &'static str {
    use crate::tnl::TnlCandidateSource as S;
    match s {
        S::SpokenSymbol => "口语符号",
        S::DictionaryExact => "词库精确",
        S::DictionaryFuzzy => "词库模糊",
        S::DictionaryPinyin => "拼音匹配",
        S::DictionaryPhonetic => "音近匹配",
        S::LetterMerge => "字母合并",
    }
}

fn history_column(
    ui: &mut Ui,
    title: &str,
    text: &str,
    fill: Color32,
    title_color: Color32,
    copy_request: &mut Option<String>,
) {
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, SAND))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).size(11.0).strong().color(title_color));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::glyph_button(ui, "复制", "复制", true) {
                        *copy_request = Some(text.to_string());
                    }
                });
            });
            ui.add_space(2.0);
            let shown = if text.is_empty() { "（空）" } else { text };
            ScrollArea::vertical()
                .id_salt(("history_col", title))
                .max_height(180.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.add(Label::new(RichText::new(shown).size(12.5).color(INK)).wrap());
                });
        });
}

fn history_record_card(
    ui: &mut Ui,
    record: &crate::ui::main_window::HistoryRecord,
    copy_request: &mut Option<String>,
) {
    let success = record.success;
    Frame::new()
        .fill(if success { WHITE } else { RED_BG })
        .stroke(Stroke::new(1.0, if success { SAND } else { RED_BORDER }))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(15))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format_timestamp(record.timestamp))
                        .font(FontId::monospace(10.5))
                        .color(FAINT_TEXT),
                );
                let applied = record.tnl_applied_count();
                if applied > 0 {
                    widgets::badge(ui, &format!("热词修正 {}", applied), CRAIL, alpha(CRAIL, 20));
                }
                if !success {
                    widgets::badge(ui, "失败", RED, RED_BG);
                } else {
                    if record.mode.as_deref() == Some("assistant") {
                        widgets::badge(ui, "AI 助手", STEEL, alpha(STEEL, 22));
                    } else if let Some(name) = &record.preset_name {
                        widgets::badge(ui, name, CRAIL, alpha(CRAIL, 20));
                    }
                    widgets::badge(
                        ui,
                        &format!("{}s", format_ms_short(record.total_time_ms)),
                        MUTED_TEXT,
                        PANEL,
                    );
                }
            });
            ui.add_space(4.0);

            if !success {
                let err = record
                    .error_message
                    .clone()
                    .unwrap_or_else(|| "未知错误".to_string());
                ui.add(
                    Label::new(RichText::new(widgets::truncate_chars(&err, 400)).size(12.5).color(RED))
                        .wrap(),
                );
            } else if let Some(polished) = &record.polished_text {
                if record.mode.as_deref() == Some("assistant") {
                    if let Some(sel) = record.selected_text.as_ref().filter(|s| !s.trim().is_empty()) {
                        Frame::new()
                            .fill(PANEL)
                            .stroke(Stroke::new(1.0, SAND))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(12, 9))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("引用文本").size(10.5).strong().color(CRAIL));
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if widgets::glyph_button(ui, "复制", "复制引用文本", true) {
                                            *copy_request = Some(sel.clone());
                                        }
                                    });
                                });
                                ui.add(
                                    Label::new(
                                        RichText::new(widgets::truncate_chars(sel, 320))
                                            .size(12.0)
                                            .color(MUTED_TEXT),
                                    )
                                    .wrap(),
                                );
                            });
                        ui.add_space(6.0);
                    }
                    ui.columns(2, |cols| {
                        history_column(
                            &mut cols[0],
                            "用户问题",
                            &record.original_text,
                            PANEL,
                            MUTED_TEXT,
                            copy_request,
                        );
                        history_column(
                            &mut cols[1],
                            "AI 助手",
                            polished,
                            alpha(CRAIL, 18),
                            CRAIL,
                            copy_request,
                        );
                    });
                } else {
                    let right_title = record
                        .preset_name
                        .clone()
                        .unwrap_or_else(|| "润色后".to_string());
                    ui.columns(2, |cols| {
                        history_column(
                            &mut cols[0],
                            "原始转写",
                            &record.original_text,
                            PANEL,
                            MUTED_TEXT,
                            copy_request,
                        );
                        history_column(
                            &mut cols[1],
                            &right_title,
                            polished,
                            alpha(CRAIL, 18),
                            CRAIL,
                            copy_request,
                        );
                    });
                }
            } else {
                history_column(
                    ui,
                    "转写结果",
                    &record.original_text,
                    PANEL,
                    MUTED_TEXT,
                    copy_request,
                );
            }

            if let Some(diag) = &record.tnl_diagnostics {
                let shown: Vec<_> = diag
                    .candidates
                    .iter()
                    .filter(|c| c.decision != crate::tnl::TnlCandidateDecision::PendingLlm)
                    .take(4)
                    .collect();
                let elapsed = diag.arbitration.as_ref().and_then(|a| a.elapsed_ms);
                if !shown.is_empty() || elapsed.is_some() {
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        for c in shown {
                            widgets::pill_stroked(
                                ui,
                                &format!(
                                    "{} → {}  {} · {}",
                                    widgets::truncate_chars(&c.original, 16),
                                    widgets::truncate_chars(&c.target, 16),
                                    tnl_decision_label(&c.decision),
                                    tnl_source_label(&c.source)
                                ),
                                SAGE,
                                alpha(SAGE, 18),
                                None,
                                10.5,
                                Vec2::new(6.0, 2.0),
                                6,
                            );
                        }
                        if let Some(ms) = elapsed {
                            ui.label(
                                RichText::new(format!("仲裁 {}ms", ms))
                                    .size(10.0)
                                    .color(FAINT_TEXT),
                            );
                        }
                    });
                }
            }
        });
}

pub fn show_history(ui: &mut Ui, core: &Arc<Core>, st: &mut MainWindowState) {
    let _ = core;
    let mut copy_request: Option<String> = None;

    widgets::card(ui, |ui| {
        let count = st.history.len();
        let mut clear_clicked = false;
        ui.horizontal(|ui| {
            Frame::new()
                .fill(alpha(STEEL, 24))
                .corner_radius(CornerRadius::same(9))
                .inner_margin(Margin::symmetric(9, 6))
                .show(ui, |ui| {
                    ui.label(RichText::new("史").size(14.0).strong().color(STEEL));
                });
            ui.vertical(|ui| {
                ui.label(RichText::new("历史记录").size(15.5).strong().color(INK));
                ui.label(RichText::new(format!("共 {} 条", count)).size(11.5).color(FAINT_TEXT));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if count > 0 && widgets::danger_small_button(ui, "清空", true) {
                    clear_clicked = true;
                }
            });
        });
        if clear_clicked {
            st.history.clear();
            crate::ui::main_window::save_history(&st.history);
        }
        ui.add_space(8.0);
        widgets::hline(ui);
        ui.add_space(10.0);

        if st.history.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(20.0);
                ui.label(RichText::new("暂无历史记录").size(12.5).color(FAINT_TEXT));
                ui.add_space(20.0);
            });
        } else {
            let records = st.history.clone();
            for record in &records {
                history_record_card(ui, record, &mut copy_request);
                ui.add_space(8.0);
            }
        }
    });

    if let Some(text) = copy_request {
        st.copy_text(&text);
    }
}

// ==================== Help page ====================

pub fn show_help(ui: &mut Ui, core: &Arc<Core>, st: &mut MainWindowState) {
    let _ = core;
    let mut open_url: Option<String> = None;
    widgets::card(ui, |ui| {
        widgets::section_label(ui, "帮助与支持");
        ui.add_space(8.0);
        for row in EXTERNAL_LINKS.chunks(2) {
            ui.columns(2, |cols| {
                for (i, item) in row.iter().enumerate() {
                    let (glyph, title, subtitle, accent, url) = *item;
                    let (resp, _) = widgets::clickable_card(&mut cols[i], true, |ui| {
                        ui.horizontal(|ui| {
                            let (rect, _) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                            ui.painter()
                                .rect_filled(rect, CornerRadius::same(9), alpha(accent, 26));
                            ui.painter().text(
                                rect.center(),
                                Align2::CENTER_CENTER,
                                glyph,
                                FontId::proportional(13.0),
                                accent,
                            );
                            ui.add_space(4.0);
                            ui.vertical(|ui| {
                                ui.label(RichText::new(title).size(13.0).strong().color(INK));
                                ui.label(RichText::new(subtitle).size(10.5).color(FAINT_TEXT));
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(RichText::new("打开").size(10.5).color(FAINT_TEXT));
                            });
                        });
                    });
                    if resp.clicked() {
                        open_url = Some(url.to_string());
                    }
                }
            });
            ui.add_space(10.0);
        }
    });
    if let Some(url) = open_url {
        if let Err(e) = crate::system::open_url(&url) {
            st.notify_error(format!("打开链接失败: {}", e));
        }
    }
}

// ==================== Modals ====================

pub fn show_modals(ctx: &egui::Context, core: &Arc<Core>, st: &mut MainWindowState) {
    // ----- LLM provider editor -----
    if st.provider_editor.is_some() {
        let mut ed = st.provider_editor.take().unwrap();
        let mut close = false;
        let mut save = false;
        let mut start_test = false;
        let is_new = ed.is_new;
        let title = if is_new { "添加提供商" } else { "编辑提供商" };

        let (_, backdrop) = widgets::modal(ctx, "provider_editor_modal", title, 620.0, |ui| {
            ui.label(
                RichText::new("配置标准的 OpenAI 兼容 API 接口")
                    .size(12.0)
                    .color(FAINT_TEXT),
            );
            ui.add_space(8.0);

            widgets::section_label(ui, "提供商名称");
            if widgets::text_input(
                ui,
                "provider_editor_name",
                &mut ed.provider.name,
                "例如：DeepSeek, OpenAI, 智谱 AI",
                true,
            )
            .changed()
            {
                ed.test_output = None;
            }
            ui.add_space(8.0);

            widgets::section_label(ui, "模型代码 (Model)");
            if widgets::text_input(
                ui,
                "provider_editor_model",
                &mut ed.provider.default_model,
                "如: gpt-4o, deepseek-chat",
                true,
            )
            .changed()
            {
                ed.test_output = None;
            }
            ui.add_space(8.0);

            widgets::section_label(ui, "API 端点 (Endpoint)");
            if widgets::text_input(
                ui,
                "provider_editor_endpoint",
                &mut ed.provider.endpoint,
                "https://api.example.com/v1/chat/completions",
                true,
            )
            .changed()
            {
                ed.test_output = None;
            }
            ui.add_space(8.0);

            ui.columns(2, |cols| {
                cols[0].label(
                    RichText::new("思考强度 (Reasoning Effort)")
                        .size(11.0)
                        .strong()
                        .color(MUTED_TEXT),
                );
                let mut reasoning = ed
                    .provider
                    .reasoning_effort
                    .clone()
                    .filter(|s| !s.trim().is_empty());
                let reasoning_opts = vec![
                    (None, "默认（由模型决定）".to_string()),
                    (Some("none".to_string()), "关闭 (none)".to_string()),
                    (Some("low".to_string()), "低 (low)".to_string()),
                    (Some("medium".to_string()), "中 (medium)".to_string()),
                    (Some("high".to_string()), "高 (high)".to_string()),
                ];
                if widgets::select(
                    &mut cols[0],
                    "provider_editor_reasoning",
                    &mut reasoning,
                    &reasoning_opts,
                    260.0,
                    true,
                ) {
                    ed.provider.reasoning_effort = reasoning;
                }

                cols[1].label(
                    RichText::new("API Key")
                        .size(11.0)
                        .strong()
                        .color(MUTED_TEXT),
                );
                if widgets::api_key_input(
                    &mut cols[1],
                    "provider_editor_key",
                    &mut ed.provider.api_key,
                    &mut ed.show_key,
                    "sk-...",
                    true,
                )
                .changed()
                {
                    ed.test_output = None;
                }
            });
            ui.add_space(8.0);

            widgets::section_label(ui, "自定义请求体 JSON (extra_body，可选)");
            let mut extra_val = ed.provider.extra_body.clone().unwrap_or_default();
            if widgets::text_area(
                ui,
                "provider_editor_extra_body",
                &mut extra_val,
                "{\"thinking\": {\"type\": \"enabled\"}}",
                3,
                true,
                true,
            )
            .changed()
            {
                ed.provider.extra_body = if extra_val.trim().is_empty() {
                    None
                } else {
                    Some(extra_val)
                };
            }
            ui.add_space(10.0);

            widgets::panel_card(ui, |ui| {
                ui.label(RichText::new("连接测试").size(11.5).strong().color(MUTED_TEXT));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let btn = if ed.testing {
                        "测试中..."
                    } else {
                        "测试连接"
                    };
                    if widgets::secondary_button(ui, btn, !ed.testing) {
                        if ed.provider.name.trim().is_empty()
                            || ed.provider.endpoint.trim().is_empty()
                            || ed.provider.api_key.trim().is_empty()
                            || ed.provider.default_model.trim().is_empty()
                        {
                            ed.test_latency_ms = None;
                            ed.test_output = Some(Err(
                                "请填写提供商名称、模型代码、API 端点和 API Key".to_string()
                            ));
                        } else {
                            start_test = true;
                        }
                    }
                    if ed.testing {
                        widgets::spinner(ui, STEEL);
                        ui.label(RichText::new("正在请求模型...").size(11.0).color(MUTED_TEXT));
                    }
                });
                if let Some(out) = &ed.test_output {
                    ui.add_space(6.0);
                    let (ok, msg) = match out {
                        Ok(m) => (true, m.clone()),
                        Err(e) => (false, e.clone()),
                    };
                    Frame::new()
                        .fill(if ok { GREEN_BG } else { RED_BG })
                        .stroke(Stroke::new(1.0, if ok { GREEN_BORDER } else { RED_BORDER }))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                let text = if ok {
                                    format!("连接成功：{}", msg)
                                } else {
                                    format!("连接失败：{}", msg)
                                };
                                ui.add(
                                    Label::new(
                                        RichText::new(text)
                                            .size(11.5)
                                            .color(if ok { GREEN } else { RED }),
                                    )
                                    .wrap(),
                                );
                                if let Some(ms) = ed.test_latency_ms {
                                    widgets::badge(
                                        ui,
                                        &format!("耗时 {}", format_latency(ms)),
                                        if ok { GREEN } else { MUTED_TEXT },
                                        if ok { alpha(GREEN, 18) } else { PANEL },
                                    );
                                }
                            });
                        });
                }
            });

            ui.add_space(14.0);
            let can_save = !ed.provider.name.trim().is_empty()
                && !ed.provider.endpoint.trim().is_empty()
                && !ed.provider.api_key.trim().is_empty();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::primary_button(ui, "保存配置", can_save) {
                    save = true;
                }
                if widgets::secondary_button(ui, "取消", true) {
                    close = true;
                }
            });
        });

        if backdrop {
            close = true;
        }
        if start_test {
            let endpoint = ed.provider.endpoint.clone();
            let key = ed.provider.api_key.clone();
            let model = ed.provider.default_model.clone();
            let reasoning_effort = ed.provider.reasoning_effort.clone();
            let extra_body = ed.provider.extra_body.clone();
            ed.testing = true;
            ed.test_output = None;
            ed.test_latency_ms = None;
            let (tx, rx) = std::sync::mpsc::channel();
            core.rt.spawn(async move {
                let start = Instant::now();
                let res = crate::app::asr::test_llm_provider(
                    endpoint,
                    key,
                    model,
                    reasoning_effort,
                    extra_body,
                )
                .await;
                let ms = start.elapsed().as_millis() as u64;
                let _ = tx.send((res, ms));
            });
            ed.test_rx = Some(rx);
        }
        if save {
            let valid = !ed.provider.name.trim().is_empty()
                && !ed.provider.endpoint.trim().is_empty()
                && !ed.provider.api_key.trim().is_empty();
            if valid {
                ed.provider.name = ed.provider.name.trim().to_string();
                ed.provider.endpoint = ed.provider.endpoint.trim().to_string();
                ed.provider.api_key = ed.provider.api_key.trim().to_string();
                ed.provider.default_model = ed.provider.default_model.trim().to_string();
                ed.provider.reasoning_effort = ed
                    .provider
                    .reasoning_effort
                    .take()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                ed.provider.extra_body = ed
                    .provider
                    .extra_body
                    .take()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                {
                    let shared = &mut st.config.llm_config.shared;
                    let was_empty = shared.providers.is_empty();
                    if let Some(existing) =
                        shared.providers.iter_mut().find(|p| p.id == ed.provider.id)
                    {
                        *existing = ed.provider.clone();
                    } else {
                        shared.providers.push(ed.provider.clone());
                        if was_empty {
                            shared.default_provider_id = ed.provider.id.clone();
                        }
                    }
                }
                st.save_full(core);
                close = true;
            }
        }
        if !close {
            st.provider_editor = Some(ed);
        }
    }

    // ----- Confirm provider deletion -----
    if let Some(id) = st.provider_delete_confirm.clone() {
        let provider_opt = st
            .config
            .llm_config
            .shared
            .providers
            .iter()
            .find(|p| p.id == id)
            .cloned();
        if let Some(provider) = provider_opt {
            let refs: Vec<String> = st
                .config
                .llm_config
                .presets
                .iter()
                .filter(|p| p.provider_id.as_deref() == Some(id.as_str()))
                .map(|p| p.name.clone())
                .collect();
            let is_default = st.config.llm_config.shared.default_provider_id == id;
            let mut confirm = false;
            let mut cancel = false;
            let (_, backdrop) = widgets::modal(ctx, "delete_provider_modal", "删除提供商", 480.0, |ui| {
                ui.add(
                    Label::new(
                        RichText::new(format!("确定要删除提供商 “{}” 吗？", provider.name))
                            .size(13.5)
                            .color(INK),
                    )
                    .wrap(),
                );
                if !refs.is_empty() {
                    ui.add_space(8.0);
                    widgets::banner(
                        ui,
                        Tone::Warning,
                        &format!(
                            "以下预设引用了该提供商，删除后将清除其独立模型配置：{}",
                            refs.join("、")
                        ),
                        false,
                    );
                }
                if is_default {
                    ui.add_space(6.0);
                    ui.add(
                        Label::new(
                            RichText::new("该提供商是默认提供商，删除后将自动切换到列表中的第一个提供商。")
                                .size(11.5)
                                .color(MUTED_TEXT),
                        )
                        .wrap(),
                    );
                }
                ui.add_space(14.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::danger_button(ui, "确认删除", true) {
                        confirm = true;
                    }
                    if widgets::secondary_button(ui, "取消", true) {
                        cancel = true;
                    }
                });
            });
            if backdrop {
                cancel = true;
            }
            if confirm {
                {
                    let shared = &mut st.config.llm_config.shared;
                    shared.providers.retain(|p| p.id != id);
                    if shared.default_provider_id == id {
                        shared.default_provider_id = shared
                            .providers
                            .first()
                            .map(|p| p.id.clone())
                            .unwrap_or_default();
                    }
                    if shared.polishing_provider_id.as_deref() == Some(id.as_str()) {
                        shared.polishing_provider_id = None;
                    }
                    if shared.assistant_provider_id.as_deref() == Some(id.as_str()) {
                        shared.assistant_provider_id = None;
                    }
                    if shared.learning_provider_id.as_deref() == Some(id.as_str()) {
                        shared.learning_provider_id = None;
                    }
                }
                for preset in st.config.llm_config.presets.iter_mut() {
                    if preset.provider_id.as_deref() == Some(id.as_str()) {
                        preset.provider_id = None;
                        preset.model = None;
                    }
                }
                st.provider_delete_confirm = None;
                st.save_full(core);
                st.notify_success("已删除提供商");
            } else if cancel {
                st.provider_delete_confirm = None;
            }
        } else {
            st.provider_delete_confirm = None;
        }
    }

    // ----- Learning settings modal -----
    if st.learning_modal {
        let binding = feature_binding(
            &st.config.llm_config.shared,
            "learning",
            st.config.llm_config.shared.learning_provider_id.as_deref(),
        );
        let mut close = false;
        let mut go_models = false;
        let (_, backdrop) = widgets::modal(ctx, "learning_modal", "自动词库学习配置", 560.0, |ui| {
            Frame::new()
                .fill(alpha(SAGE, 18))
                .stroke(Stroke::new(1.0, alpha(SAGE, 60)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(
                        Label::new(
                            RichText::new(
                                "开启此功能后，AI 将自动分析您的语音输入，识别并提取专业术语、人名和地名，自动添加到您的个人词库中，提高后续识别的准确率。",
                            )
                            .size(12.0)
                            .color(INK),
                        )
                        .wrap(),
                    );
                });
            ui.add_space(10.0);
            widgets::section_label(ui, "LLM 连接配置");
            ui.add_space(4.0);
            widgets::panel_card(ui, |ui| {
                if !binding.has_provider {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("未配置 LLM 服务").size(12.5).color(MUTED_TEXT));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if widgets::link_button(ui, "前往配置", true) {
                                go_models = true;
                            }
                        });
                    });
                } else {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(&binding.provider_name)
                                        .size(13.0)
                                        .strong()
                                        .color(INK),
                                );
                                if binding.follows_default {
                                    widgets::badge(ui, "跟随默认", STEEL, alpha(STEEL, 22));
                                }
                            });
                            ui.label(
                                RichText::new(format!("模型：{}", binding.model))
                                    .size(11.5)
                                    .color(MUTED_TEXT),
                            );
                            ui.label(
                                RichText::new(format!("端点：{}", host_of(&binding.endpoint)))
                                    .size(11.5)
                                    .color(FAINT_TEXT),
                            );
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if widgets::link_button(ui, "更换", true) {
                                go_models = true;
                            }
                        });
                    });
                }
            });
            ui.add_space(14.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::secondary_button(ui, "关闭", true) {
                    close = true;
                }
            });
        });
        if backdrop || go_models {
            close = true;
        }
        if go_models {
            st.page = Page::Models;
        }
        if close {
            st.learning_modal = false;
        }
    }

    // ----- Update modal -----
    if st.update_modal_open {
        let status = st.update.status;
        let info_version = st.update.info.as_ref().map(|i| i.version.clone());
        let notes = st.update.notes.clone();
        let error = st.update.error.clone();
        let progress_frac = st.update_progress_fraction();
        let progress_bytes = st.update.progress_bytes;
        let progress_total = st.update.progress_total;
        let downloading = status == UpdateStatus::Downloading;
        let mut close = false;
        let mut later = false;
        let mut install = false;

        let (_, backdrop) = widgets::modal(ctx, "update_modal", "发现新版本", 620.0, |ui| {
            if let Some(v) = &info_version {
                ui.label(
                    RichText::new(format!("v{} 已发布", v))
                        .size(12.5)
                        .color(MUTED_TEXT),
                );
            }
            ui.add_space(8.0);
            widgets::section_label(ui, "更新内容");
            ui.add_space(3.0);
            widgets::scroll_text_box(
                ui,
                "update_notes_scroll",
                notes.as_deref().unwrap_or("暂无更新说明"),
                260.0,
                false,
                100.0,
            );
            if downloading {
                ui.add_space(10.0);
                if let Some(frac) = progress_frac {
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .desired_height(12.0)
                            .fill(CRAIL)
                            .show_percentage(),
                    );
                    let text = match progress_total {
                        Some(total) => format!(
                            "已下载 {} / {}",
                            format_bytes(progress_bytes),
                            format_bytes(total)
                        ),
                        None => format!("已下载 {}", format_bytes(progress_bytes)),
                    };
                    ui.label(RichText::new(text).size(11.0).color(MUTED_TEXT));
                } else {
                    widgets::banner(ui, Tone::Info, "正在下载更新...", true);
                }
            }
            if status == UpdateStatus::Ready {
                ui.add_space(10.0);
                widgets::banner(ui, Tone::Success, "更新已就绪，正在重启应用", false);
            }
            if let Some(err) = &error {
                ui.add_space(10.0);
                widgets::banner(ui, Tone::Error, err, false);
            }
            ui.add_space(14.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if downloading {
                    "下载中..."
                } else if status == UpdateStatus::Ready {
                    "已就绪"
                } else {
                    "立即更新"
                };
                if widgets::primary_button(
                    ui,
                    label,
                    !downloading && status != UpdateStatus::Ready,
                ) {
                    install = true;
                }
                if widgets::secondary_button(ui, "稍后更新", !downloading) {
                    later = true;
                }
            });
        });
        if backdrop {
            close = true;
        }
        if install {
            st.start_update_install(core);
        }
        if later {
            st.dismiss_update_modal();
        } else if close && status != UpdateStatus::Downloading {
            st.update_modal_open = false;
        }
    }
}

// ==================== Dispatcher ====================

pub fn show_page(ui: &mut Ui, core: &Arc<Core>, st: &mut MainWindowState) {
    match st.page {
        Page::Dashboard => show_dashboard(ui, core, st),
        Page::Asr => show_asr(ui, core, st),
        Page::CustomAsr => show_custom_asr(ui, core, st),
        Page::Models => show_models(ui, core, st),
        Page::Llm => show_llm(ui, core, st),
        Page::Assistant => show_assistant(ui, core, st),
        Page::Hotkeys => show_hotkeys(ui, core, st),
        Page::Dictionary => show_dictionary(ui, core, st),
        Page::Preferences => show_preferences(ui, core, st),
        Page::History => show_history(ui, core, st),
        Page::Help => show_help(ui, core, st),
    }
}