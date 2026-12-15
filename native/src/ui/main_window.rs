//! Native main window: state, event handling, layout (sidebar/top bar), history,
//! updater and hotkey capture. Page content lives in `pages.rs`.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Frame, Layout, Margin, RichText, ScrollArea, Sense,
    Stroke, Ui, Vec2,
};
use serde::{Deserialize, Serialize};

use crate::app::{ConfigFieldPatch, Core};
use crate::config::{
    AppConfig, CustomAsrProvider, DualHotkeyConfig, HotkeyKey, HotkeyMode, LlmProvider,
    AsrProvider,
};
use crate::events::AppEvent;
use crate::tnl::TnlDiagnostics;
use crate::types::TranscriptionResult;
use crate::ui::{pages, theme, widgets};
use crate::ui::theme::{
    alpha, CRAIL, FAINT_TEXT, GREEN, GREEN_BORDER, INK, MUTED_TEXT, PANEL, PAPER, RED, RED_BORDER,
    SAGE, SAND, STEEL, STONE_DARK, WHITE,
};
use crate::usage_stats::UsageStats;
use crate::updater::UpdateInfo;

// ==================== Pages ====================

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Dashboard,
    Asr,
    CustomAsr,
    Models,
    Llm,
    Assistant,
    Hotkeys,
    Dictionary,
    Preferences,
    Help,
    History,
}

impl Page {
    pub fn label(self) -> &'static str {
        match self {
            Page::Dashboard => "主页看板",
            Page::Asr => "语音识别引擎",
            Page::CustomAsr => "自定义 ASR",
            Page::Models => "LLM 模型配置",
            Page::Llm => "语句润色",
            Page::Assistant => "AI 助手",
            Page::Hotkeys => "快捷键",
            Page::Dictionary => "词库",
            Page::Preferences => "偏好设置",
            Page::Help => "帮助与支持",
            Page::History => "历史记录",
        }
    }

    fn short(self) -> &'static str {
        match self {
            Page::Dashboard => "主",
            Page::Asr => "音",
            Page::CustomAsr => "自",
            Page::Models => "模",
            Page::Llm => "润",
            Page::Assistant => "助",
            Page::Hotkeys => "键",
            Page::Dictionary => "词",
            Page::Preferences => "偏",
            Page::Help => "帮",
            Page::History => "史",
        }
    }

    pub fn max_width(self) -> f32 {
        match self {
            Page::Models | Page::Llm => 1020.0,
            _ => 840.0,
        }
    }
}

// ==================== Supporting state ====================

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum UiStatus {
    Idle,
    Running,
    Recording,
    Transcribing,
    Polishing,
    AssistantProcessing,
}

#[derive(Clone, Copy)]
pub enum SyncStatus {
    Idle,
    Syncing,
    Success(Instant),
    Error(Instant),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Success,
    Error,
    Info,
}

pub struct Toast {
    pub text: String,
    pub kind: ToastKind,
    pub until: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum UpdateStatus {
    Idle,
    Checking,
    Available,
    Downloading,
    Ready,
    Error,
}

pub struct UpdateState {
    pub status: UpdateStatus,
    pub info: Option<UpdateInfo>,
    pub notes: Option<String>,
    pub error: Option<String>,
    pub progress_bytes: u64,
    pub progress_total: Option<u64>,
}

impl Default for UpdateState {
    fn default() -> Self {
        Self {
            status: UpdateStatus::Idle,
            info: None,
            notes: None,
            error: None,
            progress_bytes: 0,
            progress_total: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HotkeyTarget {
    Dictation,
    Assistant,
    Release,
}

impl HotkeyTarget {
    pub fn label(self) -> &'static str {
        match self {
            HotkeyTarget::Dictation => "语音听写",
            HotkeyTarget::Assistant => "AI 助手",
            HotkeyTarget::Release => "短按开关录音",
        }
    }
}

pub struct HotkeyCapture {
    pub target: HotkeyTarget,
    pub pressed: Vec<HotkeyKey>,
    pub down_prev: Vec<HotkeyKey>,
    pub started_at: Instant,
    pub prev_active: bool,
}

pub struct ProviderEditor {
    pub provider: LlmProvider,
    pub is_new: bool,
    pub show_key: bool,
    pub testing: bool,
    pub test_rx: Option<Receiver<(Result<String, String>, u64)>>,
    pub test_output: Option<Result<String, String>>,
    pub test_latency_ms: Option<u64>,
}

impl ProviderEditor {
    pub fn new(provider: LlmProvider, is_new: bool) -> Self {
        Self {
            provider,
            is_new,
            show_key: false,
            testing: false,
            test_rx: None,
            test_output: None,
            test_latency_ms: None,
        }
    }
}

pub struct CustomAsrDraft {
    /// None = adding a new provider; Some(i) = editing existing provider at index i.
    pub index: Option<usize>,
    pub provider: CustomAsrProvider,
    pub show_key: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DictFilter {
    All,
    Manual,
    Auto,
}

pub struct DictEditing {
    pub old: String,
    pub new: String,
}

// ==================== History ====================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryRecord {
    pub id: String,
    pub timestamp: i64,
    #[serde(default)]
    pub original_text: String,
    #[serde(default)]
    pub polished_text: Option<String>,
    #[serde(default)]
    pub error_message: Option<String>,
    #[serde(default)]
    pub selected_text: Option<String>,
    #[serde(default)]
    pub preset_name: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub asr_time_ms: u64,
    #[serde(default)]
    pub llm_time_ms: Option<u64>,
    #[serde(default)]
    pub total_time_ms: u64,
    #[serde(default)]
    pub success: bool,
    #[serde(default)]
    pub tnl_diagnostics: Option<TnlDiagnostics>,
}

impl HistoryRecord {
    pub fn tnl_applied_count(&self) -> usize {
        match &self.tnl_diagnostics {
            Some(d) => d
                .candidates
                .iter()
                .filter(|c| {
                    matches!(
                        c.decision,
                        crate::tnl::TnlCandidateDecision::AppliedLocal
                            | crate::tnl::TnlCandidateDecision::AppliedLlm
                    )
                })
                .count(),
            None => 0,
        }
    }

    pub fn copy_text(&self) -> String {
        self.polished_text
            .clone()
            .or_else(|| {
                if self.original_text.is_empty() {
                    None
                } else {
                    Some(self.original_text.clone())
                }
            })
            .or_else(|| self.error_message.clone())
            .unwrap_or_default()
    }
}

fn history_dir() -> PathBuf {
    dirs::config_dir()
        .map(|d| d.join("PushToTalk"))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn history_path() -> PathBuf {
    history_dir().join("history.json")
}

fn load_history() -> Vec<HistoryRecord> {
    let path = history_path();
    let Ok(content) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut records: Vec<HistoryRecord> = serde_json::from_str(&content).unwrap_or_default();
    records.truncate(50);
    records
}

pub fn save_history(records: &[HistoryRecord]) {
    let dir = history_dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!("创建历史记录目录失败: {}", e);
        return;
    }
    let trimmed: Vec<&HistoryRecord> = records.iter().take(50).collect();
    let Ok(content) = serde_json::to_string_pretty(&trimmed) else {
        tracing::warn!("序列化历史记录失败");
        return;
    };
    let tmp_path = dir.join("history.json.tmp");
    let final_path = dir.join("history.json");
    // Write the full new content to a temp file first; never touch the old file on write failure.
    if let Err(e) = std::fs::write(&tmp_path, &content) {
        tracing::warn!("写入历史记录临时文件失败: {}", e);
        return;
    }
    if std::fs::rename(&tmp_path, &final_path).is_ok() {
        return;
    }
    // Windows fallback: remove old file only after the temp file has been written successfully.
    if final_path.exists() {
        if let Err(e) = std::fs::remove_file(&final_path) {
            tracing::warn!("移除旧历史记录文件失败: {}", e);
            let _ = std::fs::remove_file(&tmp_path);
            return;
        }
    }
    if let Err(e) = std::fs::rename(&tmp_path, &final_path) {
        tracing::warn!("替换历史记录文件失败: {}", e);
        let _ = std::fs::remove_file(&tmp_path);
    }
}

// ==================== Main state ====================

pub struct MainWindowState {
    pub page: Page,
    pub sidebar_collapsed: bool,
    pub config: AppConfig,
    pub synced_version: u64,
    pub dirty: bool,
    pub dirty_since: Option<Instant>,

    pub status: UiStatus,
    pub recording_started_at: Option<Instant>,
    pub live_transcript: String,
    pub last_result: Option<TranscriptionResult>,
    pub error_banner: Option<String>,

    pub sync_status: SyncStatus,
    pub saved_toast_until: Option<Instant>,
    pub copy_toast_until: Option<Instant>,
    pub toast: Option<Toast>,

    pub history: Vec<HistoryRecord>,
    pub dict_entries: Vec<String>,
    pub builtin_domains: Vec<(String, Vec<String>)>,
    pub stats: UsageStats,

    // updater
    pub update: UpdateState,
    pub update_modal_open: bool,
    pub update_progress: Arc<Mutex<(u64, Option<u64>)>>,
    pub update_check_rx: Option<Receiver<Result<Option<(UpdateInfo, Option<String>)>, String>>>,
    pub update_install_rx: Option<Receiver<Result<(), String>>>,

    // hotkeys
    pub hotkey_capture: Option<HotkeyCapture>,
    pub hotkey_error: Option<(String, Instant)>,

    // dictionary
    pub dict_tab_builtin: bool,
    pub dict_filter: DictFilter,
    pub dict_new_word: String,
    pub dict_selected: HashSet<String>,
    pub dict_editing: Option<DictEditing>,
    pub dict_edit_focus: bool,
    pub dict_error: Option<(String, Instant)>,
    pub builtin_error: Option<(String, Instant)>,

    // custom ASR
    pub custom_draft: Option<CustomAsrDraft>,
    pub custom_expanded: Option<usize>,
    pub custom_testing: Option<usize>,
    pub custom_test_rx: Option<Receiver<(usize, Result<String, String>)>>,

    // llm/models
    pub focus_preset: Option<String>,
    pub asr_show_key: bool,
    pub provider_editor: Option<ProviderEditor>,
    pub provider_delete_confirm: Option<String>,

    // preferences
    pub autostart: bool,
    pub learning_modal: bool,
    pub audio_diag_running: bool,
    pub audio_diag_result: Option<Result<String, String>>,
    pub audio_diag_rx: Option<Receiver<Result<String, String>>>,

    // deferred refresh flags (set from events, serviced with Core access)
    pending_dict_refresh: bool,
    pending_builtin_refresh: bool,
    pending_stats_refresh: bool,
}

impl MainWindowState {
    pub fn new(core: &Arc<Core>) -> Self {
        let config = core.config_snapshot();
        let running = core.is_running();
        let dict_entries = core.dictionary_entries();
        let builtin_domains = core.builtin_domains();
        let stats = core.usage_stats_snapshot();
        let autostart = crate::system::get_autostart().unwrap_or(false);

        Self {
            page: Page::Dashboard,
            sidebar_collapsed: false,
            synced_version: core.config_version.load(Ordering::SeqCst),
            config,
            dirty: false,
            dirty_since: None,
            status: if running { UiStatus::Running } else { UiStatus::Idle },
            recording_started_at: None,
            live_transcript: String::new(),
            last_result: None,
            error_banner: None,
            sync_status: SyncStatus::Idle,
            saved_toast_until: None,
            copy_toast_until: None,
            toast: None,
            history: load_history(),
            dict_entries,
            builtin_domains,
            stats,
            update: UpdateState::default(),
            update_modal_open: false,
            update_progress: Arc::new(Mutex::new((0, None))),
            update_check_rx: None,
            update_install_rx: None,
            hotkey_capture: None,
            hotkey_error: None,
            dict_tab_builtin: false,
            dict_filter: DictFilter::All,
            dict_new_word: String::new(),
            dict_selected: HashSet::new(),
            dict_editing: None,
            dict_edit_focus: false,
            dict_error: None,
            builtin_error: None,
            custom_draft: None,
            custom_expanded: None,
            custom_testing: None,
            custom_test_rx: None,
            focus_preset: None,
            asr_show_key: false,
            provider_editor: None,
            provider_delete_confirm: None,
            autostart,
            learning_modal: false,
            audio_diag_running: false,
            audio_diag_result: None,
            audio_diag_rx: None,
            pending_dict_refresh: false,
            pending_builtin_refresh: false,
            pending_stats_refresh: false,
        }
    }

    // ==================== notifications / feedback ====================

    pub fn notify_success(&mut self, msg: impl Into<String>) {
        self.toast = Some(Toast {
            text: msg.into(),
            kind: ToastKind::Success,
            until: Instant::now() + Duration::from_secs(5),
        });
    }

    pub fn notify_error(&mut self, msg: impl Into<String>) {
        self.toast = Some(Toast {
            text: msg.into(),
            kind: ToastKind::Error,
            until: Instant::now() + Duration::from_secs(5),
        });
    }

    pub fn notify_info(&mut self, msg: impl Into<String>) {
        self.toast = Some(Toast {
            text: msg.into(),
            kind: ToastKind::Info,
            until: Instant::now() + Duration::from_secs(4),
        });
    }

    pub fn set_copy_toast(&mut self) {
        self.copy_toast_until = Some(Instant::now() + Duration::from_secs(2));
    }

    pub fn copy_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        match crate::clipboard_manager::copy_to_clipboard(text) {
            Ok(()) => self.set_copy_toast(),
            Err(e) => self.notify_error(format!("复制失败: {}", e)),
        }
    }

    pub fn set_saved_ok(&mut self) {
        let now = Instant::now();
        self.sync_status = SyncStatus::Success(now);
        self.saved_toast_until = Some(now + Duration::from_secs(3));
    }

    pub fn is_config_locked(&self, core: &Core) -> bool {
        matches!(
            self.status,
            UiStatus::Recording
                | UiStatus::Transcribing
                | UiStatus::Polishing
                | UiStatus::AssistantProcessing
        ) || core.is_busy()
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
        self.dirty_since = Some(Instant::now());
    }

    // ==================== config save ====================

    pub fn save_full(&mut self, core: &Arc<Core>) -> bool {
        let cfg = self.config.clone();
        match core.save_config(cfg) {
            Ok(()) => {
                self.config = core.config_snapshot();
                self.synced_version = core.config_version.load(Ordering::SeqCst);
                self.dirty = false;
                self.dirty_since = None;
                self.sync_status = SyncStatus::Success(Instant::now());
                self.saved_toast_until = Some(Instant::now() + Duration::from_secs(3));
                true
            }
            Err(e) => {
                self.sync_status = SyncStatus::Error(Instant::now());
                self.notify_error(format!("配置保存失败: {}", e));
                false
            }
        }
    }

    pub fn patch_fields(&mut self, core: &Arc<Core>, patch: ConfigFieldPatch) -> bool {
        self.sync_status = SyncStatus::Syncing;
        match core.patch_config_fields(patch) {
            Ok(()) => {
                self.config = core.config_snapshot();
                self.synced_version = core.config_version.load(Ordering::SeqCst);
                self.dirty = false;
                self.dirty_since = None;
                let now = Instant::now();
                self.sync_status = SyncStatus::Success(now);
                self.saved_toast_until = Some(now + Duration::from_secs(3));
                true
            }
            Err(e) => {
                self.sync_status = SyncStatus::Error(Instant::now());
                self.notify_error(format!("配置保存失败: {}", e));
                false
            }
        }
    }

    // ==================== event handling ====================

    pub fn handle_event(&mut self, event: &AppEvent) {
        match event {
            AppEvent::AudioLevel(_) => {}
            AppEvent::RecordingStarted => {
                self.status = UiStatus::Recording;
                self.recording_started_at = Some(Instant::now());
                self.live_transcript.clear();
                self.error_banner = None;
            }
            AppEvent::RecordingLocked => {
                self.status = UiStatus::Recording;
                if self.recording_started_at.is_none() {
                    self.recording_started_at = Some(Instant::now());
                }
                self.error_banner = None;
            }
            AppEvent::RecordingStopped => {
                self.status = UiStatus::Transcribing;
            }
            AppEvent::Transcribing => {
                self.status = UiStatus::Transcribing;
            }
            AppEvent::PostProcessing(kind) => {
                self.status = if *kind == "assistant" {
                    UiStatus::AssistantProcessing
                } else {
                    UiStatus::Polishing
                };
            }
            AppEvent::LiveTranscript(text) => {
                self.live_transcript = text.clone();
            }
            AppEvent::TranscriptionComplete(result) => {
                self.status = UiStatus::Running;
                self.live_transcript.clear();
                self.error_banner = None;
                self.last_result = Some(result.clone());
                let record = self.build_success_record(result);
                self.history.insert(0, record);
                self.history.truncate(50);
                save_history(&self.history);
                self.pending_stats_refresh = true;
            }
            AppEvent::Error(msg) => {
                self.status = UiStatus::Running;
                self.live_transcript.clear();
                self.error_banner = Some(msg.clone());
                let record = self.build_failure_record(msg);
                self.history.insert(0, record);
                self.history.truncate(50);
                save_history(&self.history);
                self.pending_stats_refresh = true;
            }
            AppEvent::TranscriptionCancelled => {
                self.status = UiStatus::Running;
                self.live_transcript.clear();
                self.error_banner = None;
                self.last_result = None;
            }
            AppEvent::PolishingFailed(msg) => {
                // Core 已生成完整提示（含"已显示原文"或"可重试"语义），这里直接展示
                let preview = widgets::truncate_chars(msg, 80);
                self.notify_error(preview);
            }
            AppEvent::DictionaryUpdated => {
                self.pending_dict_refresh = true;
            }
            AppEvent::BuiltinDictionaryUpdated { .. } => {
                self.pending_builtin_refresh = true;
                self.pending_dict_refresh = true;
            }
            AppEvent::UsageStatsUpdated => {
                self.pending_stats_refresh = true;
            }
            AppEvent::ConfigUpdated => {
                self.pending_dict_refresh = true;
            }
            AppEvent::OverlayHide
            | AppEvent::HideResultPanel
            | AppEvent::TranscriptionResults(_)
            | AppEvent::PresetProgress(_)
            | AppEvent::VocabularyLearningSuggestion(_)
            | AppEvent::AssistantTurnPending(_)
            | AppEvent::AssistantTurnComplete(_)
            | AppEvent::AssistantTurnError(_)
            | AppEvent::AssistantConversationCleared => {}
        }
    }

    fn build_success_record(&self, result: &TranscriptionResult) -> HistoryRecord {
        let mode_is_assistant = result.mode.as_deref() == Some("assistant");
        let has_original = result.original_text.is_some();
        let preset_name = if !mode_is_assistant && has_original {
            let names: Vec<String> = self
                .config
                .llm_config
                .presets
                .iter()
                .filter(|p| p.selected_for_display)
                .map(|p| p.name.clone())
                .collect();
            Some(if names.is_empty() {
                if self.config.enable_dictionary_enhancement {
                    "词库增强".to_string()
                } else {
                    "文本规范化".to_string()
                }
            } else {
                names.join(" / ")
            })
        } else {
            None
        };
        HistoryRecord {
            id: new_short_id(),
            timestamp: chrono::Local::now().timestamp_millis(),
            original_text: result
                .original_text
                .clone()
                .unwrap_or_else(|| result.text.clone()),
            polished_text: if has_original {
                Some(result.text.clone())
            } else {
                None
            },
            error_message: None,
            selected_text: result.selected_text.clone(),
            preset_name,
            mode: result.mode.clone(),
            asr_time_ms: result.asr_time_ms,
            llm_time_ms: result.llm_time_ms,
            total_time_ms: result.total_time_ms,
            success: true,
            tnl_diagnostics: result.tnl_diagnostics.clone(),
        }
    }

    fn build_failure_record(&self, msg: &str) -> HistoryRecord {
        HistoryRecord {
            id: new_short_id(),
            timestamp: chrono::Local::now().timestamp_millis(),
            original_text: String::new(),
            polished_text: None,
            error_message: Some(msg.to_string()),
            selected_text: None,
            preset_name: None,
            mode: None,
            asr_time_ms: 0,
            llm_time_ms: None,
            total_time_ms: 0,
            success: false,
            tnl_diagnostics: None,
        }
    }

    // ==================== per-frame tick ====================

    fn tick(&mut self, ctx: &egui::Context, core: &Arc<Core>) {
        // Sync service status when no transient state is active.
        if core.is_running() {
            if self.status == UiStatus::Idle {
                self.status = UiStatus::Running;
            }
        } else if matches!(self.status, UiStatus::Idle | UiStatus::Running) {
            self.status = UiStatus::Idle;
        }

        // External config change (e.g. tray): reload local editable copy when clean.
        let ver = core.config_version.load(Ordering::SeqCst);
        if ver != self.synced_version && !self.dirty {
            self.config = core.config_snapshot();
            self.synced_version = ver;
            self.pending_dict_refresh = true;
            self.pending_builtin_refresh = true;
        }

        if self.pending_dict_refresh {
            self.pending_dict_refresh = false;
            self.dict_entries = core.dictionary_entries();
            let entries: HashSet<&String> = self.dict_entries.iter().collect();
            let _ = entries;
        }
        if self.pending_builtin_refresh {
            self.pending_builtin_refresh = false;
            self.builtin_domains = core.builtin_domains();
        }
        if self.pending_stats_refresh {
            self.pending_stats_refresh = false;
            self.stats = core.usage_stats_snapshot();
        }

        // Debounced save for text edits.
        if self.dirty {
            let due = self
                .dirty_since
                .map(|t| t.elapsed() >= Duration::from_millis(800))
                .unwrap_or(false);
            if due && !self.is_config_locked(core) {
                self.save_full(core);
            }
        }

        // Expire transient UI state.
        let now = Instant::now();
        if let Some((_, at)) = &self.hotkey_error {
            if now.duration_since(*at) > Duration::from_secs(3) {
                self.hotkey_error = None;
            }
        }
        if let Some((_, at)) = &self.dict_error {
            if now.duration_since(*at) > Duration::from_secs(2) {
                self.dict_error = None;
            }
        }
        if let Some((_, at)) = &self.builtin_error {
            if now.duration_since(*at) > Duration::from_secs(2) {
                self.builtin_error = None;
            }
        }
        if let Some(until) = self.toast.as_ref().map(|t| t.until) {
            if now >= until {
                self.toast = None;
            }
        }

        self.poll_async(core);
        self.poll_update();
        self.poll_hotkey_capture(core);

        // Keep the UI ticking for timers, toasts and hotkey capture.
        if self.hotkey_capture.is_some() {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else {
            let active_timer = matches!(self.status, UiStatus::Recording)
                || self.dirty
                || self.toast.is_some()
                || self.saved_toast_until.is_some()
                || self.copy_toast_until.is_some()
                || matches!(
                    self.update.status,
                    UpdateStatus::Checking | UpdateStatus::Downloading | UpdateStatus::Available
                );
            ctx.request_repaint_after(Duration::from_millis(if active_timer { 200 } else { 1000 }));
        }
    }

    fn poll_async(&mut self, _core: &Arc<Core>) {
        // LLM provider connection test
        let mut provider_result: Option<(Result<String, String>, u64)> = None;
        if let Some(ed) = &self.provider_editor {
            if let Some(rx) = &ed.test_rx {
                match rx.try_recv() {
                    Ok(v) => provider_result = Some(v),
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        provider_result = Some((Err("测试任务已结束".to_string()), 0));
                    }
                }
            }
        }
        if let Some((res, ms)) = provider_result {
            if let Some(ed) = &mut self.provider_editor {
                ed.test_rx = None;
                ed.testing = false;
                ed.test_latency_ms = Some(ms);
                ed.test_output = Some(res);
            }
        }

        // Custom ASR test
        let mut custom_result: Option<(usize, Result<String, String>)> = None;
        if let Some(rx) = &self.custom_test_rx {
            match rx.try_recv() {
                Ok(v) => custom_result = Some(v),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    if let Some(i) = self.custom_testing {
                        custom_result = Some((i, Err("测试任务已结束".to_string())));
                    }
                }
            }
        }
        if let Some((idx, res)) = custom_result {
            self.custom_test_rx = None;
            self.custom_testing = None;
            match res {
                Ok(text) => self.notify_success(format!("测试成功！识别结果：{}", text)),
                Err(e) => self.notify_error(format!("测试失败：{}", e)),
            }
            let _ = idx;
        }

        // Audio diagnostics
        let mut diag_result: Option<Result<String, String>> = None;
        if let Some(rx) = &self.audio_diag_rx {
            match rx.try_recv() {
                Ok(v) => diag_result = Some(v),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    diag_result = Some(Err("录音诊断任务已结束".to_string()));
                }
            }
        }
        if let Some(res) = diag_result {
            self.audio_diag_rx = None;
            self.audio_diag_running = false;
            if let Err(e) = &res {
                self.notify_error(format!("录音诊断失败：{}", e));
            }
            self.audio_diag_result = Some(res);
        }
    }

    // ==================== updater ====================

    pub fn update_available(&self) -> bool {
        matches!(self.update.status, UpdateStatus::Available)
    }

    pub fn update_progress_fraction(&self) -> Option<f32> {
        let total = self.update.progress_total?;
        if total == 0 {
            return None;
        }
        Some((self.update.progress_bytes as f32 / total as f32).clamp(0.0, 1.0))
    }

    pub fn start_update_check(&mut self, core: &Arc<Core>) {
        if matches!(self.update.status, UpdateStatus::Checking | UpdateStatus::Downloading) {
            return;
        }
        self.update.status = UpdateStatus::Checking;
        self.update.error = None;
        let (tx, rx) = std::sync::mpsc::channel();
        let version = env!("CARGO_PKG_VERSION").to_string();
        core.rt.spawn(async move {
            let result = match crate::updater::check_for_update(&version).await {
                Ok(Some(info)) => {
                    let notes = crate::updater::fetch_aggregated_release_notes(
                        &version,
                        &info.version,
                        info.body.as_deref(),
                    )
                    .await
                    .or_else(|| info.notes.clone())
                    .or_else(|| info.body.clone());
                    Ok(Some((info, notes)))
                }
                Ok(None) => Ok(None),
                Err(e) => Err(e),
            };
            let _ = tx.send(result);
        });
        self.update_check_rx = Some(rx);
    }

    pub fn start_update_install(&mut self, core: &Arc<Core>) {
        if matches!(self.update.status, UpdateStatus::Downloading | UpdateStatus::Checking) {
            return;
        }
        let Some(info_ref) = self.update.info.as_ref() else {
            return;
        };
        let info = UpdateInfo {
            version: info_ref.version.clone(),
            body: info_ref.body.clone(),
            notes: info_ref.notes.clone(),
            download_url: info_ref.download_url.clone(),
            signature: info_ref.signature.clone(),
        };
        self.update.status = UpdateStatus::Downloading;
        self.update.error = None;
        self.update.progress_bytes = 0;
        self.update.progress_total = None;
        if let Ok(mut g) = self.update_progress.lock() {
            *g = (0, None);
        }
        self.update_modal_open = true;

        let progress = Arc::clone(&self.update_progress);
        let (tx, rx) = std::sync::mpsc::channel();
        core.rt.spawn(async move {
            let cb = Arc::new(move |downloaded: u64, total: Option<u64>| {
                if let Ok(mut g) = progress.lock() {
                    *g = (downloaded, total);
                }
            });
            let res = crate::updater::download_and_install(&info, cb).await;
            let _ = tx.send(res);
        });
        self.update_install_rx = Some(rx);
    }

    pub fn dismiss_update_modal(&mut self) {
        if matches!(self.update.status, UpdateStatus::Downloading) {
            return;
        }
        self.update_modal_open = false;
        if matches!(self.update.status, UpdateStatus::Available | UpdateStatus::Error) {
            self.update.status = UpdateStatus::Idle;
            self.update.info = None;
            self.update.notes = None;
            self.update.error = None;
        }
    }

    fn poll_update(&mut self) {
        if matches!(self.update.status, UpdateStatus::Downloading) {
            if let Ok(g) = self.update_progress.lock() {
                self.update.progress_bytes = g.0;
                self.update.progress_total = g.1;
            }
        }

        let mut check_res: Option<Result<Option<(UpdateInfo, Option<String>)>, String>> = None;
        let mut check_disconnected = false;
        if let Some(rx) = &self.update_check_rx {
            match rx.try_recv() {
                Ok(r) => check_res = Some(r),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => check_disconnected = true,
            }
        }
        if let Some(res) = check_res {
            self.update_check_rx = None;
            self.on_update_check_result(res);
        } else if check_disconnected {
            self.update_check_rx = None;
            self.update.status = UpdateStatus::Error;
            let msg = "检查更新失败：更新任务意外结束".to_string();
            self.update.error = Some(msg.clone());
            self.notify_error(msg);
        }

        let mut install_res: Option<Result<(), String>> = None;
        let mut install_disconnected = false;
        if let Some(rx) = &self.update_install_rx {
            match rx.try_recv() {
                Ok(r) => install_res = Some(r),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => install_disconnected = true,
            }
        }
        if let Some(res) = install_res {
            self.update_install_rx = None;
            self.on_update_install_result(res);
        } else if install_disconnected {
            self.update_install_rx = None;
            let msg = "更新安装失败：下载任务意外结束".to_string();
            self.update.status = UpdateStatus::Available;
            self.update.error = Some(msg.clone());
            self.notify_error(msg);
        }
    }

    fn on_update_check_result(&mut self, res: Result<Option<(UpdateInfo, Option<String>)>, String>) {
        match res {
            Ok(Some((info, notes))) => {
                self.update.status = UpdateStatus::Available;
                self.update.info = Some(info);
                self.update.notes = notes;
                self.update.error = None;
                self.update_modal_open = true;
            }
            Ok(None) => {
                self.update.status = UpdateStatus::Idle;
                self.update.info = None;
                self.update.notes = None;
                self.update.error = None;
                self.notify_success("当前已是最新版本");
            }
            Err(e) => {
                let msg = classify_update_error(&e);
                self.update.status = UpdateStatus::Error;
                self.update.error = Some(msg.clone());
                self.notify_error(msg);
            }
        }
    }

    fn on_update_install_result(&mut self, res: Result<(), String>) {
        match res {
            Ok(()) => {
                self.update.status = UpdateStatus::Ready;
                self.update.error = None;
                self.notify_success("更新已就绪，正在重启应用");
            }
            Err(e) => {
                let msg = classify_update_error(&e);
                self.update.status = if self.update.info.is_some() {
                    UpdateStatus::Available
                } else {
                    UpdateStatus::Error
                };
                self.update.error = Some(msg.clone());
                self.notify_error(msg);
            }
        }
    }

    // ==================== hotkeys ====================

    pub fn start_hotkey_capture(&mut self, core: &Arc<Core>, target: HotkeyTarget) {
        if self.hotkey_capture.is_some() || self.is_config_locked(core) {
            return;
        }
        let prev_active = core.hotkey_service_active();
        if prev_active {
            let _ = core.set_hotkey_service_active(false);
        }
        self.hotkey_error = None;
        self.hotkey_capture = Some(HotkeyCapture {
            target,
            pressed: Vec::new(),
            down_prev: Vec::new(),
            started_at: Instant::now(),
            prev_active,
        });
    }

    pub fn cancel_hotkey_capture(&mut self, core: &Arc<Core>) {
        if let Some(cap) = self.hotkey_capture.take() {
            if cap.prev_active && core.is_running() {
                let _ = core.set_hotkey_service_active(true);
            }
        }
    }

    pub fn apply_hotkey_reset(&mut self, core: &Arc<Core>, target: HotkeyTarget) {
        let mut candidate = self.config.dual_hotkey_config.clone();
        match target {
            HotkeyTarget::Dictation => {
                candidate.dictation.keys = vec![HotkeyKey::ControlLeft, HotkeyKey::MetaLeft];
                candidate.dictation.mode = HotkeyMode::Press;
            }
            HotkeyTarget::Assistant => {
                candidate.assistant.keys = vec![HotkeyKey::AltLeft, HotkeyKey::Space];
                candidate.assistant.mode = HotkeyMode::Press;
            }
            HotkeyTarget::Release => {
                candidate.dictation.release_mode_keys = Some(vec![HotkeyKey::F2]);
                candidate.dictation.mode = HotkeyMode::Press;
            }
        }
        self.commit_hotkeys(core, candidate, None);
    }

    fn poll_hotkey_capture(&mut self, core: &Arc<Core>) {
        let finalize = {
            let Some(cap) = self.hotkey_capture.as_mut() else {
                return;
            };
            if cap.started_at.elapsed() < Duration::from_millis(60) {
                return;
            }
            let current: Vec<HotkeyKey> = all_hotkey_keys()
                .into_iter()
                .filter(|(_, vk)| vk_down(*vk))
                .map(|(k, _)| k)
                .collect();
            for k in &current {
                if !cap.pressed.contains(k) {
                    cap.pressed.push(k.clone());
                }
            }
            let released = cap.down_prev.iter().any(|k| !current.contains(k));
            cap.down_prev = current;
            if released && !cap.pressed.is_empty() {
                Some((cap.target, cap.pressed.clone(), cap.prev_active))
            } else {
                None
            }
        };
        if let Some((target, keys, prev_active)) = finalize {
            self.finish_hotkey_capture(core, target, keys, prev_active);
        }
    }

    fn finish_hotkey_capture(
        &mut self,
        core: &Arc<Core>,
        target: HotkeyTarget,
        keys: Vec<HotkeyKey>,
        prev_active: bool,
    ) {
        self.hotkey_capture = None;
        if keys.is_empty() {
            self.hotkey_error = Some(("热键配置不能为空".to_string(), Instant::now()));
            if prev_active && core.is_running() {
                let _ = core.set_hotkey_service_active(true);
            }
            return;
        }
        let mut candidate = self.config.dual_hotkey_config.clone();
        match target {
            HotkeyTarget::Dictation => {
                candidate.dictation.keys = keys;
                candidate.dictation.mode = HotkeyMode::Press;
                candidate.dictation.enable_release_lock = false;
            }
            HotkeyTarget::Assistant => {
                candidate.assistant.keys = keys;
                candidate.assistant.mode = HotkeyMode::Press;
            }
            HotkeyTarget::Release => {
                candidate.dictation.release_mode_keys = Some(keys);
                candidate.dictation.mode = HotkeyMode::Press;
            }
        }
        self.commit_hotkeys(core, candidate, Some(prev_active));
    }

    fn commit_hotkeys(
        &mut self,
        core: &Arc<Core>,
        candidate: DualHotkeyConfig,
        prev_active: Option<bool>,
    ) -> bool {
        let restore = |core: &Arc<Core>| {
            if let Some(prev) = prev_active {
                if core.is_running() {
                    if prev {
                        let _ = core.set_hotkey_service_active(true);
                    } else {
                        let _ = core.set_hotkey_service_active(false);
                    }
                }
            }
        };

        if let Err(e) = candidate.validate() {
            let msg = format_hotkey_validation_error(&e);
            self.hotkey_error = Some((msg.clone(), Instant::now()));
            restore(core);
            return false;
        }

        let mut cfg = self.config.clone();
        cfg.dual_hotkey_config = candidate;
        match core.save_config(cfg) {
            Ok(()) => {
                self.config = core.config_snapshot();
                self.synced_version = core.config_version.load(Ordering::SeqCst);
                self.dirty = false;
                self.dirty_since = None;
                self.hotkey_error = None;
                self.set_saved_ok();
                restore(core);
                true
            }
            Err(e) => {
                let msg = format!("保存热键配置失败: {}", e);
                self.hotkey_error = Some((msg.clone(), Instant::now()));
                self.notify_error(msg);
                restore(core);
                false
            }
        }
    }

    // ==================== layout ====================

    pub fn show(&mut self, ui: &mut Ui, core: &Arc<Core>) {
        let ctx = ui.ctx().clone();
        theme::install(&ctx);
        self.tick(&ctx, core);

        let collapsed = self.sidebar_collapsed;
        let sidebar_width = if collapsed { 72.0 } else { 240.0 };
        egui::Panel::left("ptt_sidebar")
            .exact_size(sidebar_width)
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(PANEL)
                    .inner_margin(Margin::symmetric(if collapsed { 8 } else { 12 }, 14)),
            )
            .show(ui, |ui| {
                self.sidebar_ui(ui);
            });

        if self.page == Page::Dashboard {
            egui::Panel::right("ptt_right_panel")
                .exact_size(320.0)
                .resizable(false)
                .frame(
                    Frame::new()
                        .fill(PAPER)
                        .inner_margin(Margin::symmetric(16, 14)),
                )
                .show(ui, |ui| {
                    pages::show_right_panel(ui, core, self);
                });
        }

        if self.page != Page::Hotkeys && self.hotkey_capture.is_some() {
            self.cancel_hotkey_capture(core);
        }

        egui::CentralPanel::default()
            .frame(Frame::new().fill(PAPER).inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                self.central_ui(ui, core);
            });

        pages::show_modals(&ctx, core, self);
        self.draw_toasts(&ctx);
    }

    fn sidebar_ui(&mut self, ui: &mut Ui) {
        let collapsed = self.sidebar_collapsed;
        let current = self.page;
        let mut new_page: Option<Page> = None;
        let update_dot = self.update_available();
        let mut toggle_collapse = false;

        // 保留底部“收起侧栏”按钮高度，其余导航放进可滚动区域，
        // 避免小屏/高缩放时“偏好设置、帮助、历史”被窗口底部裁掉。
        let nav_max_height = (ui.available_height() - 42.0).max(120.0);
        ScrollArea::vertical()
            .id_salt("ptt_sidebar_scroll")
            .auto_shrink([false, false])
            .max_height(nav_max_height)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());

                // Brand
                ui.add_space(2.0);
                if collapsed {
                    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(40.0), Sense::hover());
                    let tile = egui::Rect::from_center_size(rect.center(), Vec2::splat(34.0));
                    ui.painter().rect_filled(tile, CornerRadius::same(10), CRAIL);
                    ui.painter().text(
                        tile.center(),
                        Align2::CENTER_CENTER,
                        "P",
                        FontId::proportional(17.0),
                        WHITE,
                    );
                    resp.on_hover_text("PushToTalk");
                } else {
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                        ui.painter().rect_filled(rect, CornerRadius::same(10), CRAIL);
                        ui.painter().text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            "P",
                            FontId::proportional(17.0),
                            WHITE,
                        );
                        ui.vertical(|ui| {
                            ui.add_space(1.0);
                            ui.label(RichText::new("PushToTalk").size(15.5).strong().color(INK));
                            ui.label(RichText::new("语音输入助手").size(10.5).color(FAINT_TEXT));
                        });
                    });
                }
                ui.add_space(14.0);

                if nav_item(ui, Page::Dashboard, current == Page::Dashboard, collapsed, false) {
                    new_page = Some(Page::Dashboard);
                }

                if !collapsed {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.add_space(4.0);
                        ui.label(RichText::new("配置中心").size(10.5).strong().color(FAINT_TEXT));
                    });
                    ui.add_space(2.0);
                } else {
                    ui.add_space(8.0);
                }
                for page in [
                    Page::Asr,
                    Page::CustomAsr,
                    Page::Models,
                    Page::Llm,
                    Page::Assistant,
                    Page::Hotkeys,
                    Page::Dictionary,
                ] {
                    if nav_item(ui, page, current == page, collapsed, false) {
                        new_page = Some(page);
                    }
                }

                ui.add_space(if collapsed { 8.0 } else { 10.0 });
                if !collapsed {
                    ui.horizontal(|ui| {
                        ui.add_space(4.0);
                        ui.label(RichText::new("偏好").size(10.5).strong().color(FAINT_TEXT));
                    });
                    ui.add_space(2.0);
                }
                for page in [Page::Preferences, Page::Help] {
                    let dot = page == Page::Preferences && update_dot;
                    if nav_item(ui, page, current == page, collapsed, dot) {
                        new_page = Some(page);
                    }
                }

                ui.add_space(if collapsed { 8.0 } else { 10.0 });
                if !collapsed {
                    ui.horizontal(|ui| {
                        ui.add_space(4.0);
                        ui.label(RichText::new("记录").size(10.5).strong().color(FAINT_TEXT));
                    });
                    ui.add_space(2.0);
                }
                if nav_item(ui, Page::History, current == Page::History, collapsed, false) {
                    new_page = Some(Page::History);
                }
            });

        ui.add_space(4.0);
        let label = if collapsed { "展开" } else { "‹ 收起侧栏" };
        let button = egui::Button::new(RichText::new(label).size(12.0).color(MUTED_TEXT))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0, SAND))
            .corner_radius(CornerRadius::same(8))
            .min_size(Vec2::new(ui.available_width(), 30.0));
        if ui.add(button).clicked() {
            toggle_collapse = true;
        }

        if let Some(p) = new_page {
            self.page = p;
        }
        if toggle_collapse {
            self.sidebar_collapsed = !self.sidebar_collapsed;
        }
    }

    fn central_ui(&mut self, ui: &mut Ui, core: &Arc<Core>) {
        self.top_bar_ui(ui);
        // Thin separator under the top bar.
        let w = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 1.0), Sense::hover());
        ui.painter().rect_filled(rect, CornerRadius::ZERO, SAND);

        let page = self.page;
        ScrollArea::vertical()
            .id_salt("ptt_main_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let avail = ui.available_width();
                // 两侧至少保留 24pt 内边距，避免卡片贴住侧栏/窗口边缘被裁切
                let padded = (avail - 48.0).max(0.0);
                let content_w = padded.min(page.max_width());
                let side = ((avail - content_w) * 0.5).max(0.0);
                ui.horizontal_top(|ui| {
                    ui.add_space(side);
                    ui.vertical(|ui| {
                        ui.set_width(content_w);
                        ui.set_max_width(content_w);
                        ui.add_space(16.0);
                        if let Some(err) = self.error_banner.clone() {
                            if widgets::error_banner_with_close(ui, &err) {
                                self.error_banner = None;
                            }
                            ui.add_space(12.0);
                        }
                        pages::show_page(ui, core, self);
                        ui.add_space(28.0);
                    });
                });
            });
    }

    fn top_bar_ui(&self, ui: &mut Ui) {
        let notice = self.resolve_global_notice();
        Frame::new()
            .fill(PAPER)
            .inner_margin(Margin::symmetric(20, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if let Some((tone, text, loading)) = notice {
                    widgets::banner(ui, tone, &text, loading);
                    ui.add_space(4.0);
                }
                ui.horizontal(|ui| {
                    // Status pill
                    let (label, accent) = match self.status {
                        UiStatus::Recording => {
                            let elapsed = self
                                .recording_started_at
                                .map(|t| t.elapsed().as_secs())
                                .unwrap_or(0);
                            (
                                format!("正在录音 {}:{:02}", elapsed / 60, elapsed % 60),
                                CRAIL,
                            )
                        }
                        UiStatus::Transcribing => ("语音识别中...".to_string(), STEEL),
                        UiStatus::Polishing => ("文本润色中...".to_string(), STEEL),
                        UiStatus::AssistantProcessing => ("AI 助手处理中...".to_string(), STEEL),
                        UiStatus::Running => ("运行中".to_string(), SAGE),
                        UiStatus::Idle => ("已停止".to_string(), STONE_DARK),
                    };
                    Frame::new()
                        .fill(alpha(accent, 26))
                        .stroke(Stroke::new(1.0, alpha(accent, 70)))
                        .corner_radius(CornerRadius::same(18))
                        .inner_margin(Margin::symmetric(12, 5))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let (rect, _) =
                                    ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                                ui.painter().circle_filled(rect.center(), 4.0, accent);
                                ui.label(RichText::new(label).size(13.0).color(accent).strong());
                            });
                        });

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let stats = &self.stats;
                        stat_pill(ui, "识别", &widgets::format_number(stats.total_recognized_chars), STEEL);
                        stat_pill(ui, "条数", &widgets::format_number(stats.total_recording_count), SAGE);
                        stat_pill(
                            ui,
                            "时长",
                            &format!("{}min", stats.total_recording_ms / 60000),
                            CRAIL,
                        );
                    });
                });
            });
    }

    fn resolve_global_notice(&self) -> Option<(widgets::Tone, String, bool)> {
        let now = Instant::now();
        match self.sync_status {
            SyncStatus::Syncing => {
                return Some((widgets::Tone::Info, "正在保存配置".to_string(), true));
            }
            SyncStatus::Success(t) if now.duration_since(t) < Duration::from_millis(1500) => {
                return Some((widgets::Tone::Success, "配置已同步".to_string(), false));
            }
            SyncStatus::Error(t) if now.duration_since(t) < Duration::from_millis(2000) => {
                return Some((
                    widgets::Tone::Error,
                    "配置保存失败，请稍后重试".to_string(),
                    false,
                ));
            }
            _ => {}
        }
        match self.update.status {
            UpdateStatus::Checking => {
                Some((widgets::Tone::Info, "正在检查更新".to_string(), true))
            }
            UpdateStatus::Downloading => {
                let text = if let Some(frac) = self.update_progress_fraction() {
                    format!("正在下载更新 {:.0}%", frac * 100.0)
                } else {
                    "正在下载更新...".to_string()
                };
                Some((widgets::Tone::Info, text, true))
            }
            UpdateStatus::Ready => Some((
                widgets::Tone::Success,
                "更新已就绪，正在重启应用".to_string(),
                false,
            )),
            UpdateStatus::Available => Some((
                widgets::Tone::Warning,
                "发现新版本，可前往偏好设置更新".to_string(),
                false,
            )),
            _ => None,
        }
    }

    fn draw_toasts(&self, ctx: &egui::Context) {
        let now = Instant::now();
        if let Some(until) = self.saved_toast_until {
            if now < until {
                widgets::toast_pill(
                    ctx,
                    "ptt_saved_toast",
                    Align2::CENTER_TOP,
                    [0.0, 14.0],
                    "✓ 配置已保存成功",
                    INK,
                    WHITE,
                    Stroke::new(1.0, SAND),
                );
            }
        }
        if let Some(until) = self.copy_toast_until {
            if now < until {
                widgets::toast_pill(
                    ctx,
                    "ptt_copy_toast",
                    Align2::CENTER_BOTTOM,
                    [0.0, -26.0],
                    "已复制到剪贴板",
                    WHITE,
                    INK,
                    Stroke::NONE,
                );
            }
        }
        if let Some(toast) = &self.toast {
            if now < toast.until {
                let (fg, bg, stroke) = match toast.kind {
                    ToastKind::Success => (GREEN, WHITE, Stroke::new(1.0, GREEN_BORDER)),
                    ToastKind::Error => (RED, WHITE, Stroke::new(1.0, RED_BORDER)),
                    ToastKind::Info => (INK, WHITE, Stroke::new(1.0, SAND)),
                };
                widgets::toast_pill(
                    ctx,
                    "ptt_smart_toast",
                    Align2::RIGHT_BOTTOM,
                    [-18.0, -18.0],
                    &toast.text,
                    fg,
                    bg,
                    stroke,
                );
            }
        }
    }
}

// ==================== Sidebar nav item ====================

fn nav_item(
    ui: &mut Ui,
    page: Page,
    active: bool,
    collapsed: bool,
    dot: bool,
) -> bool {
    let width = ui.available_width();
    let height = 36.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    let hovered = response.hovered();
    let painter = ui.painter();
    if active {
        painter.rect_filled(rect, CornerRadius::same(10), WHITE);
        painter.rect_stroke(
            rect,
            CornerRadius::same(10),
            Stroke::new(1.0, SAND),
            egui::StrokeKind::Inside,
        );
    } else if hovered {
        painter.rect_filled(rect, CornerRadius::same(10), alpha(SAND, 130));
    }

    let tile_size = 24.0;
    let tile_rect = if collapsed {
        egui::Rect::from_center_size(rect.center(), Vec2::splat(tile_size))
    } else {
        egui::Rect::from_min_size(
            egui::pos2(rect.left() + 4.0, rect.center().y - tile_size / 2.0),
            Vec2::splat(tile_size),
        )
    };
    let tile_fill = if active {
        alpha(CRAIL, 46)
    } else {
        alpha(SAND, 150)
    };
    painter.rect_filled(tile_rect, CornerRadius::same(7), tile_fill);
    painter.text(
        tile_rect.center(),
        Align2::CENTER_CENTER,
        page.short(),
        FontId::proportional(11.5),
        if active { CRAIL } else { MUTED_TEXT },
    );
    if !collapsed {
        painter.text(
            egui::pos2(tile_rect.right() + 10.0, rect.center().y),
            Align2::LEFT_CENTER,
            page.label(),
            FontId::proportional(13.0),
            if active { CRAIL } else { INK },
        );
    }
    if dot {
        let c = if collapsed {
            egui::pos2(tile_rect.right() - 1.0, tile_rect.top() + 1.0)
        } else {
            egui::pos2(rect.right() - 13.0, rect.center().y)
        };
        painter.circle_filled(c, 5.0, alpha(RED, 55));
        painter.circle_filled(c, 3.2, RED);
    }
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let response = if collapsed {
        response.on_hover_text(page.label())
    } else {
        response
    };
    response.clicked()
}

fn stat_pill(ui: &mut Ui, label: &str, value: &str, accent: Color32) {
    Frame::new()
        .fill(alpha(accent, 18))
        .stroke(Stroke::new(1.0, alpha(accent, 55)))
        .corner_radius(CornerRadius::same(18))
        .inner_margin(Margin::symmetric(10, 5))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(label).size(10.0).strong().color(FAINT_TEXT));
                ui.label(RichText::new(value).size(12.0).strong().color(INK));
            });
        });
}

// ==================== Helpers ====================

pub fn new_short_id() -> String {
    let s = uuid::Uuid::new_v4().to_string();
    s.chars().take(8).collect()
}

fn format_hotkey_validation_error(e: &anyhow::Error) -> String {
    let msg = e.to_string();
    if msg.contains("必须包含至少一个修饰键") {
        "必须包含修饰键 Ctrl/Alt/Shift/Win 或功能键 F1-F12".to_string()
    } else {
        msg
    }
}

fn classify_update_error(raw: &str) -> String {
    let lower = raw.to_lowercase();
    let detail = if raw.chars().count() > 160 {
        format!("{}…", raw.chars().take(160).collect::<String>())
    } else {
        raw.to_string()
    };
    if lower.contains("timeout") || lower.contains("timed out") || lower.contains("超时") {
        "检查更新超时，请检查网络后重试".to_string()
    } else if lower.contains("network")
        || lower.contains("connection")
        || lower.contains("dns")
        || lower.contains("connect")
        || lower.contains("连接")
        || lower.contains("网络")
    {
        format!("网络连接失败，请检查网络后重试（{}）", detail)
    } else if lower.contains("404") || lower.contains("not found") {
        "未找到更新信息，请稍后重试".to_string()
    } else if lower.contains("cert") || lower.contains("tls") || lower.contains("ssl") {
        "证书验证失败，请检查系统时间或网络环境".to_string()
    } else if lower.contains("signature") || lower.contains("签名") {
        "更新签名验证失败".to_string()
    } else if lower.contains("disk")
        || lower.contains("permission")
        || lower.contains("磁盘")
        || lower.contains("权限")
        || lower.contains("io error")
    {
        "磁盘写入失败，请检查磁盘空间或权限".to_string()
    } else {
        format!("更新失败：{}", detail)
    }
}

// ==================== Windows key state for hotkey capture ====================

#[link(name = "user32")]
extern "system" {
    fn GetAsyncKeyState(vKey: i32) -> i16;
}

fn vk_down(vk: i32) -> bool {
    unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 }
}

fn all_hotkey_keys() -> Vec<(HotkeyKey, i32)> {
    use HotkeyKey::*;
    vec![
        (ControlLeft, 0xA2),
        (ControlRight, 0xA3),
        (ShiftLeft, 0xA0),
        (ShiftRight, 0xA1),
        (AltLeft, 0xA4),
        (AltRight, 0xA5),
        (MetaLeft, 0x5B),
        (MetaRight, 0x5C),
        (KeyA, 0x41),
        (KeyB, 0x42),
        (KeyC, 0x43),
        (KeyD, 0x44),
        (KeyE, 0x45),
        (KeyF, 0x46),
        (KeyG, 0x47),
        (KeyH, 0x48),
        (KeyI, 0x49),
        (KeyJ, 0x4A),
        (KeyK, 0x4B),
        (KeyL, 0x4C),
        (KeyM, 0x4D),
        (KeyN, 0x4E),
        (KeyO, 0x4F),
        (KeyP, 0x50),
        (KeyQ, 0x51),
        (KeyR, 0x52),
        (KeyS, 0x53),
        (KeyT, 0x54),
        (KeyU, 0x55),
        (KeyV, 0x56),
        (KeyW, 0x57),
        (KeyX, 0x58),
        (KeyY, 0x59),
        (KeyZ, 0x5A),
        (Num0, 0x30),
        (Num1, 0x31),
        (Num2, 0x32),
        (Num3, 0x33),
        (Num4, 0x34),
        (Num5, 0x35),
        (Num6, 0x36),
        (Num7, 0x37),
        (Num8, 0x38),
        (Num9, 0x39),
        (F1, 0x70),
        (F2, 0x71),
        (F3, 0x72),
        (F4, 0x73),
        (F5, 0x74),
        (F6, 0x75),
        (F7, 0x76),
        (F8, 0x77),
        (F9, 0x78),
        (F10, 0x79),
        (F11, 0x7A),
        (F12, 0x7B),
        (Space, 0x20),
        (Tab, 0x09),
        (Escape, 0x1B),
        (Return, 0x0D),
        (Backspace, 0x08),
        (Delete, 0x2E),
        (Insert, 0x2D),
        (Up, 0x26),
        (Down, 0x28),
        (Left, 0x25),
        (Right, 0x27),
        (Home, 0x24),
        (End, 0x23),
        (PageUp, 0x21),
        (PageDown, 0x22),
        (CapsLock, 0x14),
    ]
}

// Re-export used in tests / pages
#[allow(dead_code)]
pub fn _provider_is_default(provider: &LlmProvider, cfg: &AppConfig) -> bool {
    cfg.llm_config.shared.default_provider_id == provider.id
}

#[allow(dead_code)]
pub fn _asr_provider_name(p: &AsrProvider) -> &'static str {
    match p {
        AsrProvider::Qwen => "阿里千问",
        AsrProvider::Doubao => "豆包",
        AsrProvider::DoubaoIme => "豆包输入法",
        AsrProvider::SiliconFlow => "硅基移动",
        AsrProvider::Custom => "自定义 ASR",
    }
}