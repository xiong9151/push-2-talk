//! Application core: replaces the old 6000-line Tauri `lib.rs` orchestration.
//!
//! All backend services (audio, ASR, pipelines, assistant, learning, dictionary,
//! mute manager) are owned by `Core`. The UI talks to it through plain Rust
//! methods and receives asynchronous updates via `events: EventBus`.

pub mod asr;
pub mod assistant;
pub mod dictation;
pub mod dictionary;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Instant;

use tokio::task::JoinHandle;

use crate::asr::{
    DoubaoASRClient, DoubaoImeRealtimeSession, DoubaoRealtimeSession, QwenASRClient,
    RealtimeSession, SenseVoiceClient,
};
use crate::assistant_processor::AssistantProcessor;
use crate::audio_mute_manager::AudioMuteManager;
use crate::audio_recorder::AudioRecorder;
use crate::audio_utils::AudioProcessConfig;
use crate::beep_player;
use crate::config::{
    AsrProvider, AppConfig, AsrLanguageMode, LlmConfig, TriggerMode,
};
use crate::events::{AppEvent, EventBus};
use crate::hotkey_service::HotkeyService;
use crate::llm_post_processor::LlmPostProcessor;
use crate::streaming_recorder::StreamingRecorder;
use crate::text_inserter::TextInserter;
use crate::types::{ConversationTurn, PromptMode, TranscriptionResultItem};
use crate::usage_stats::UsageStats;
use crate::win32_input;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Idle,
    Recording,
    Processing,
}

#[derive(Debug, Default)]
pub struct RecordingState {
    pub phase: Phase,
    pub generation: u64,
    pub trigger_mode: Option<TriggerMode>,
    /// Started by the release-lock shortcut (F2)
    pub release_mode: bool,
    /// Locked recording UI (release-lock)
    pub locked: bool,
    pub target_hwnd: Option<isize>,
    pub started_at: Option<Instant>,
    /// Whether this recording is using realtime streaming ASR
    pub used_realtime: bool,
    /// ASR provider captured when the recording started
    pub provider: Option<AsrProvider>,
}

/// Runtime snapshot derived from `AppConfig` (rebuilt whenever config changes).
pub struct RuntimeState {
    pub use_realtime: bool,
    pub provider: AsrProvider,
    pub fallback_provider: Option<AsrProvider>,
    pub enable_fallback: bool,
    pub enable_post_process: bool,
    pub enable_dictionary_enhancement: bool,
    pub dictionary_words: Vec<String>,
    pub tnl_enabled: bool,
    pub post_processor: Option<LlmPostProcessor>,
    pub assistant_processor: Option<AssistantProcessor>,
    pub qwen_client: Option<QwenASRClient>,
    pub doubao_client: Option<DoubaoASRClient>,
    pub sensevoice_client: Option<SenseVoiceClient>,
    pub enable_live_transcript: bool,
    pub enable_result_selection: bool,
    pub enable_audio_debug: bool,
    pub enable_mute_other_apps: bool,
    pub theme: String,
    pub llm_config: LlmConfig,
}

/// Pending multi-result selection context (lives while the overlay shows candidates).
pub struct SelectionContext {
    pub generation: u64,
    pub target_hwnd: Option<isize>,
    pub asr_text: String,
    pub tnl_text: String,
    pub tnl_changed: bool,
    pub candidate_changed: bool,
    pub asr_time_ms: u64,
    pub candidate_llm_time_ms: Option<u64>,
    pub recording_ms: u64,
    pub started_at: Instant,
    pub selected: bool,
    pub items: Vec<TranscriptionResultItem>,
    pub tnl_diagnostics: Option<crate::tnl::TnlDiagnostics>,
    /// Polishing wall time once all preset tasks completed (None while in progress)
    pub polish_elapsed_ms: Option<u64>,
    /// Multi-preset metadata / processing context (empty for single-result selection)
    pub multi_presets: Vec<crate::config::LlmPreset>,
    pub processor: Option<crate::llm_post_processor::LlmPostProcessor>,
    pub dictionary_words: Vec<String>,
    pub enable_post_process: bool,
    pub enable_dictionary_enhancement: bool,
}

pub struct ConversationSession {
    pub id: String,
    pub turns: Vec<ConversationTurn>,
    pub system_prompt_mode: PromptMode,
    pub target_hwnd: Option<isize>,
    pub created_at: Instant,
}

/// Lightweight config patch (mirrors old `patch_config_fields`).
#[derive(Debug, Default, Clone)]
pub struct ConfigFieldPatch {
    pub learning_enabled: Option<bool>,
    pub theme: Option<String>,
    pub enable_mute_other_apps: Option<bool>,
    pub set_close_action: bool,
    pub close_action: Option<String>,
    pub enable_live_transcript: Option<bool>,
    pub enable_audio_debug: Option<bool>,
    pub noise_reduction_strength: Option<u8>,
    pub enable_aec: Option<bool>,
    pub enable_result_selection: Option<bool>,
}

pub struct Core {
    pub events: EventBus,
    pub rt: tokio::runtime::Handle,
    pub config: Mutex<AppConfig>,
    pub config_op: Mutex<()>,
    pub config_version: AtomicU64,
    pub runtime: Mutex<RuntimeState>,
    pub running: AtomicBool,
    pub hotkey_service: Arc<HotkeyService>,
    pub hotkey_dirty: AtomicBool,
    pub generation: AtomicU64,
    pub cancel_generation: Arc<AtomicU64>,
    pub rec_state: Mutex<RecordingState>,
    pub active_task: Mutex<Option<tokio::task::AbortHandle>>,
    pub start_task: Mutex<Option<tokio::task::AbortHandle>>,
    pub audio_recorder: Mutex<Option<AudioRecorder>>,
    pub streaming_recorder: Mutex<Option<StreamingRecorder>>,
    pub qwen_session: Arc<tokio::sync::Mutex<Option<RealtimeSession>>>,
    pub doubao_session: Arc<tokio::sync::Mutex<Option<DoubaoRealtimeSession>>>,
    pub doubao_ime_session: Arc<tokio::sync::Mutex<Option<DoubaoImeRealtimeSession>>>,
    pub custom_session: Arc<tokio::sync::Mutex<Option<crate::asr::custom::CustomRealtimeSession>>>,
    pub audio_sender: Mutex<Option<JoinHandle<()>>>,
    pub live_task: Mutex<Option<JoinHandle<()>>>,
    pub mute_task: Mutex<Option<JoinHandle<()>>>,
    pub lock_timer_task: Mutex<Option<JoinHandle<()>>>,
    pub assistant_processing: AtomicBool,
    pub conversation: Mutex<Option<ConversationSession>>,
    pub selection: Mutex<Option<SelectionContext>>,
    pub learning_dismissed: Arc<Mutex<HashSet<String>>>,
    pub pending_suggestions: Mutex<HashMap<String, String>>,
    pub usage_stats: Mutex<UsageStats>,
    pub builtin_hotwords_raw: Mutex<String>,
    pub mute_manager: Mutex<Option<Arc<AudioMuteManager>>>,
    pub text_inserter: Mutex<Option<TextInserter>>,
    /// Last recorded WAV (for debug playback in overlay)
    pub recorded_audio: Mutex<Option<Vec<u8>>>,
    /// Weak self reference used by hotkey callbacks
    self_ref: OnceLock<Weak<Core>>,
}

impl Core {
    pub fn new(
        rt: tokio::runtime::Handle,
        events: EventBus,
        mut config: AppConfig,
        usage_stats: UsageStats,
        builtin_hotwords_raw: String,
    ) -> Arc<Self> {
        config.normalize();
        let runtime = build_runtime(&config, &builtin_hotwords_raw);
        Arc::new_cyclic(|weak| {
            let self_ref = OnceLock::new();
            let _ = self_ref.set(weak.clone());
            Core {
            events,
            rt,
            config: Mutex::new(config),
            config_op: Mutex::new(()),
            config_version: AtomicU64::new(1),
            runtime: Mutex::new(runtime),
            running: AtomicBool::new(false),
            hotkey_service: Arc::new(HotkeyService::new()),
            hotkey_dirty: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            cancel_generation: Arc::new(AtomicU64::new(u64::MAX)),
            rec_state: Mutex::new(RecordingState::default()),
            active_task: Mutex::new(None),
            start_task: Mutex::new(None),
            audio_recorder: Mutex::new(None),
            streaming_recorder: Mutex::new(None),
            qwen_session: Arc::new(tokio::sync::Mutex::new(None)),
            doubao_session: Arc::new(tokio::sync::Mutex::new(None)),
            doubao_ime_session: Arc::new(tokio::sync::Mutex::new(None)),
            custom_session: Arc::new(tokio::sync::Mutex::new(None)),
            audio_sender: Mutex::new(None),
            live_task: Mutex::new(None),
            mute_task: Mutex::new(None),
            lock_timer_task: Mutex::new(None),
            assistant_processing: AtomicBool::new(false),
            conversation: Mutex::new(None),
            selection: Mutex::new(None),
            learning_dismissed: Arc::new(Mutex::new(HashSet::new())),
            pending_suggestions: Mutex::new(HashMap::new()),
            usage_stats: Mutex::new(usage_stats),
            builtin_hotwords_raw: Mutex::new(builtin_hotwords_raw),
            mute_manager: Mutex::new(None),
            text_inserter: Mutex::new(None),
            recorded_audio: Mutex::new(None),
            self_ref,
            }
        })
    }

    // ==================== config ====================

    pub fn config_snapshot(&self) -> AppConfig {
        self.config.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn runtime_theme(&self) -> String {
        self.runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .theme
            .clone()
    }

    /// Validate, normalize, persist and hot-apply a complete config replacement.
    pub fn save_config(&self, mut new_config: AppConfig) -> Result<(), String> {
        let _op = self.config_op.lock().unwrap_or_else(|e| e.into_inner());
        new_config.normalize();
        new_config.validate().map_err(|e| e.to_string())?;
        new_config.save().map_err(|e| format!("保存配置失败: {}", e))?;
        self.install_config(new_config, false);
        Ok(())
    }

    /// Apply a lightweight field patch (save + hot apply).
    pub fn patch_config_fields(&self, patch: ConfigFieldPatch) -> Result<(), String> {
        let _op = self.config_op.lock().unwrap_or_else(|e| e.into_inner());
        let mut cfg = self.config.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(v) = patch.learning_enabled {
            cfg.learning_config.enabled = v;
        }
        if let Some(t) = patch.theme {
            let t = t.trim();
            if matches!(t, "light" | "dark") {
                cfg.theme = t.to_string();
            }
        }
        if let Some(v) = patch.enable_mute_other_apps {
            cfg.enable_mute_other_apps = v;
        }
        if patch.set_close_action {
            cfg.close_action = patch.close_action.clone();
        }
        if let Some(v) = patch.enable_live_transcript {
            cfg.enable_live_transcript = v;
        }
        if let Some(v) = patch.enable_audio_debug {
            cfg.enable_audio_debug = v;
        }
        if let Some(v) = patch.noise_reduction_strength {
            cfg.noise_reduction_strength = v.min(100);
        }
        if let Some(v) = patch.enable_aec {
            cfg.enable_aec = v;
        }
        if let Some(v) = patch.enable_result_selection {
            cfg.enable_result_selection = v;
        }
        cfg.normalize();
        cfg.validate().map_err(|e| e.to_string())?;
        cfg.save().map_err(|e| format!("保存配置失败: {}", e))?;
        self.install_config(cfg, false);
        Ok(())
    }

    /// Install a new config into memory + runtime, optionally persisting silently.
    pub fn install_config(&self, cfg: AppConfig, persist: bool) {
        let audio_cfg = AudioProcessConfig {
            noise_reduction_strength: cfg.noise_reduction_strength,
            enable_aec: cfg.enable_aec,
        };
        let hotkeys_changed = {
            let old = self.config.lock().unwrap_or_else(|e| e.into_inner());
            old.dual_hotkey_config != cfg.dual_hotkey_config
        };
        let runtime = build_runtime(&cfg, &self.builtin_hotwords_raw.lock().unwrap_or_else(|e| e.into_inner()));
        {
            let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            *rt = runtime;
            // keep list for learning etc.
        }
        if persist {
            if let Err(e) = cfg.save() {
                tracing::warn!("配置持久化失败: {}", e);
            }
        }
        *self.config.lock().unwrap_or_else(|e| e.into_inner()) = cfg.clone();
        self.config_version.fetch_add(1, Ordering::SeqCst);

        // live-update audio processing config on existing recorders
        if let Some(rec) = self
            .streaming_recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            rec.set_audio_processing_config(&audio_cfg);
        }
        if let Some(rec) = self
            .audio_recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            rec.set_audio_processing_config(&audio_cfg);
        }

        // live-update mute manager
        if let Some(manager) = self
            .mute_manager
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            manager.set_enabled(cfg.enable_mute_other_apps);
        }

        // hotkey config changes only apply while idle
        if hotkeys_changed {
            self.hotkey_dirty.store(true, Ordering::SeqCst);
            let phase = self.rec_state.lock().unwrap_or_else(|e| e.into_inner()).phase;
            if self.running.load(Ordering::SeqCst) && phase == Phase::Idle {
                self.maybe_reapply_hotkeys();
            }
        }
        self.events.emit(AppEvent::ConfigUpdated);
    }

    fn maybe_reapply_hotkeys(&self) {
        if !self.hotkey_dirty.swap(false, Ordering::SeqCst) {
            return;
        }
        let cfg = self
            .config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dual_hotkey_config
            .clone();
        if let Err(e) = self.hotkey_service.activate_dual(
            cfg,
            self.make_start_cb(),
            self.make_stop_cb(),
        ) {
            tracing::error!("重新应用热键配置失败: {}", e);
        }
    }

    // ==================== service lifecycle ====================

    pub fn start_service(self: &Arc<Self>) -> Result<(), String> {
        if self.running.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let cfg = self.config_snapshot();
        let audio_cfg = AudioProcessConfig {
            noise_reduction_strength: cfg.noise_reduction_strength,
            enable_aec: cfg.enable_aec,
        };

        // init recorders on demand
        {
            let mut guard = self
                .streaming_recorder
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                match StreamingRecorder::new() {
                    Ok(mut rec) => {
                        rec.set_audio_processing_config(&audio_cfg);
                        *guard = Some(rec);
                    }
                    Err(e) => tracing::error!("初始化流式录音器失败: {}", e),
                }
            }
        }
        {
            let mut guard = self
                .audio_recorder
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                match AudioRecorder::new() {
                    Ok(mut rec) => {
                        rec.set_audio_processing_config(&audio_cfg);
                        *guard = Some(rec);
                    }
                    Err(e) => tracing::error!("初始化录音器失败: {}", e),
                }
            }
        }
        {
            let mut guard = self.text_inserter.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                *guard = TextInserter::new().ok();
            }
        }
        {
            let mut guard = self.mute_manager.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                *guard = Some(Arc::new(AudioMuteManager::new(cfg.enable_mute_other_apps)));
            } else if let Some(ref m) = *guard {
                m.set_enabled(cfg.enable_mute_other_apps);
            }
        }

        if let Err(e) = self.hotkey_service.activate_dual(
            cfg.dual_hotkey_config.clone(),
            self.make_start_cb(),
            self.make_stop_cb(),
        ) {
            self.running.store(false, Ordering::SeqCst);
            return Err(format!("启动快捷键监听失败: {}", e));
        }
        tracing::info!("服务已启动");
        Ok(())
    }

    pub fn stop_service(&self) {
        if !self.running.swap(false, Ordering::SeqCst) {
            return;
        }
        self.hotkey_service.deactivate();
        self.cancel_current(true);
        // drop recorders to release the audio device
        *self.audio_recorder.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self
            .streaming_recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        tracing::info!("服务已停止");
    }

    pub fn restart_service(self: &Arc<Self>) -> Result<(), String> {
        self.stop_service();
        self.start_service()
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    fn make_start_cb(&self) -> impl Fn(TriggerMode, bool) + Send + Sync + 'static {
        let weak = self.self_ref.get().cloned().expect("self_ref initialized");
        move |mode, is_release| {
            if let Some(core) = weak.upgrade() {
                core.handle_hotkey_start(mode, is_release);
            }
        }
    }

    fn make_stop_cb(&self) -> impl Fn(TriggerMode, bool) + Send + Sync + 'static {
        let weak = self.self_ref.get().cloned().expect("self_ref initialized");
        move |mode, is_release| {
            if let Some(core) = weak.upgrade() {
                core.handle_hotkey_stop(mode, is_release);
            }
        }
    }

    // ==================== recording state helpers ====================

    pub fn phase(&self) -> Phase {
        self.rec_state.lock().unwrap_or_else(|e| e.into_inner()).phase
    }

    pub fn is_busy(&self) -> bool {
        self.phase() != Phase::Idle
            || self.assistant_processing.load(Ordering::SeqCst)
            || self
                .selection
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
    }

    pub fn is_locked(&self) -> bool {
        self.rec_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .locked
    }

    pub fn current_target_hwnd(&self) -> Option<isize> {
        self.rec_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .target_hwnd
    }

    pub fn active_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub fn is_generation_current(&self, gen: u64) -> bool {
        self.generation.load(Ordering::SeqCst) == gen
    }

    pub fn handle_hotkey_start(self: &Arc<Self>, mode: TriggerMode, is_release: bool) {
        if !self.running.load(Ordering::SeqCst) {
            return;
        }
        {
            let st = self.rec_state.lock().unwrap_or_else(|e| e.into_inner());
            if st.phase == Phase::Recording {
                return;
            }
        }
        // New press while previous result is still being processed: last press wins.
        {
            let phase = self.phase();
            if phase == Phase::Processing {
                tracing::info!("新一轮录音开始，放弃上一轮处理中的结果");
                self.abort_active_processing();
            }
        }
        // discard pending result selection
        self.discard_selection();

        let gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let foreground = win32_input::get_foreground_window();
        let target_hwnd =
            foreground.filter(|h| win32_input::is_valid_insertion_target(*h));
        if foreground.is_some() && target_hwnd.is_none() {
            tracing::info!("当前前台窗口不可作为插入目标（桌面/任务栏/本程序窗口），结果将复制到剪贴板");
        }

        {
            let mut st = self.rec_state.lock().unwrap_or_else(|e| e.into_inner());
            if st.phase != Phase::Idle {
                return;
            }
            st.phase = Phase::Recording;
            st.generation = gen;
            st.trigger_mode = Some(mode);
            st.release_mode = is_release;
            st.locked = is_release;
            st.target_hwnd = target_hwnd;
            st.started_at = Some(Instant::now());
        }
        self.cancel_generation.store(u64::MAX, Ordering::Release);

        beep_player::play_start_beep();

        // Mute other apps: begin_session synchronously (avoids old stop-before-start race),
        // blocking COM work runs off the hotkey polling thread.
        if let Some(manager) = self
            .mute_manager
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            manager.begin_session();
            let core = Arc::clone(self);
            let handle = self.rt.spawn(async move {
                let _ = tokio::task::spawn_blocking(move || {
                    if core.is_generation_current(gen) {
                        if let Err(e) = manager.mute_other_apps() {
                            tracing::warn!("静音其他应用失败: {}", e);
                        }
                    }
                })
                .await;
            });
            *self.mute_task.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        }

        self.events.emit(AppEvent::RecordingStarted);

        // 60s auto-cancel for locked (release-mode) recordings.
        if is_release {
            if let Some(old) = self
                .lock_timer_task
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
            {
                old.abort();
            }
            let core = Arc::clone(self);
            let handle = self.rt.spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                let still_locked = {
                    let st = core.rec_state.lock().unwrap_or_else(|e| e.into_inner());
                    st.phase == Phase::Recording && st.locked && st.generation == gen
                };
                if still_locked {
                    tracing::info!("锁定录音超过 60 秒，自动取消");
                    core.cancel_current(true);
                }
            });
            *self
                .lock_timer_task
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(handle);
        }

        let core = Arc::clone(self);
        let start_handle = self.rt.spawn(async move {
            core.start_recording_task(gen, mode, is_release).await;
        });
        *self.start_task.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(start_handle.abort_handle());
    }

    pub fn handle_hotkey_stop(self: &Arc<Self>, mode: TriggerMode, is_release: bool) {
        self.stop_recording_internal(mode, is_release);
    }

    /// Shared stop path for hotkey release, toggle second press, F2 and overlay finish button.
    fn stop_recording_internal(self: &Arc<Self>, mode: TriggerMode, is_release: bool) {
        let target_hwnd;
        let gen;
        {
            let mut st = self.rec_state.lock().unwrap_or_else(|e| e.into_inner());
            if st.phase != Phase::Recording {
                return;
            }
            if let Some(m) = st.trigger_mode {
                if m != mode {
                    return;
                }
            }
            st.phase = Phase::Processing;
            st.locked = false;
            gen = st.generation;
            target_hwnd = st.target_hwnd;
        }
        if let Some(t) = self
            .lock_timer_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            t.abort();
        }
        // 如果录音初始化还在进行（如刚按下 F2 立刻再按），中止初始化任务，
        // 由后续处理流程清理已启动的录音设备/会话（修复快速连按导致的状态竞争）
        if let Some(abort) = self
            .start_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            abort.abort();
        }
        beep_player::play_stop_beep();
        self.events.emit(AppEvent::RecordingStopped);

        let core = Arc::clone(self);
        let handle = self.rt.spawn(async move {
            core.process_recording(gen, mode, is_release, target_hwnd).await;
        });
        *self.active_task.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle.abort_handle());
    }

    /// UI "完成" button / finish command.
    pub fn finish_locked_recording(self: &Arc<Self>) -> Result<(), String> {
        let st = self.rec_state.lock().unwrap_or_else(|e| e.into_inner());
        let ok = st.phase == Phase::Recording
            && st.locked
            && st.trigger_mode == Some(TriggerMode::Dictation);
        drop(st);
        if !ok {
            return Err("未处于锁定录音状态".to_string());
        }
        self.hotkey_service.reset_state();
        self.stop_recording_internal(TriggerMode::Dictation, true);
        Ok(())
    }

    /// Cancel current recording / in-flight processing, resetting all state.
    /// If a result selection is pending it is dismissed.
    pub fn cancel_current(&self, emit_cancelled: bool) {
        let was_busy = {
            let mut st = self.rec_state.lock().unwrap_or_else(|e| e.into_inner());
            let busy = st.phase != Phase::Idle
                || self
                    .selection
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some();
            st.phase = Phase::Idle;
            st.locked = false;
            st.trigger_mode = None;
            st.release_mode = false;
            st.target_hwnd = None;
            st.started_at = None;
            st.generation = 0;
            busy
        };

        // invalidate everything currently running
        self.generation.fetch_add(1, Ordering::SeqCst);
        let current = self.generation.load(Ordering::SeqCst);
        self.cancel_generation.store(current, Ordering::Release);

        if let Some(abort) = self
            .active_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            abort.abort();
        }
        if let Some(abort) = self
            .start_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            abort.abort();
        }
        for slot in [&self.audio_sender, &self.live_task, &self.lock_timer_task] {
            if let Some(h) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                h.abort();
            }
        }
        self.assistant_processing.store(false, Ordering::SeqCst);
        *self.selection.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.conversation.lock().unwrap_or_else(|e| e.into_inner()) = None;

        // stop audio hardware
        if let Some(rec) = self
            .streaming_recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            if rec.is_recording() {
                let _ = rec.stop_streaming();
            }
        }
        if let Some(rec) = self
            .audio_recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            if rec.is_recording() {
                let _ = rec.stop_recording_to_memory();
            }
        }

        self.finish_mute_session();

        // close realtime sessions asynchronously; a new recording will also
        // take and close any stale session before starting.
        {
            let qwen = Arc::clone(&self.qwen_session);
            let doubao = Arc::clone(&self.doubao_session);
            let ime = Arc::clone(&self.doubao_ime_session);
            let custom = Arc::clone(&self.custom_session);
            self.rt.spawn(async move {
                if let Some(session) = qwen.lock().await.take() {
                    let _ = session.close().await;
                }
                if let Some(mut session) = doubao.lock().await.take() {
                    let _ = session.finish_audio().await;
                }
                if let Some(mut session) = ime.lock().await.take() {
                    let _ = session.finish_audio().await;
                }
                if let Some(mut session) = custom.lock().await.take() {
                    let _ = session.finish_audio().await;
                }
            });
        }
        self.hotkey_service.reset_state();
        self.events.emit(AppEvent::OverlayHide);
        if emit_cancelled && was_busy {
            self.events.emit(AppEvent::TranscriptionCancelled);
        }
        // apply deferred hotkey changes now that we're idle
        self.maybe_reapply_hotkeys();
    }

    pub fn cancel_transcription(&self) {
        self.cancel_current(true);
    }

    /// Cancel pending preset generation (used when user selects a result early).
    pub fn cancel_pending_presets(&self) {
        let gen = self.generation.load(Ordering::Acquire);
        self.cancel_generation.store(gen, Ordering::Release);
    }

    fn abort_active_processing(&self) {
        if let Some(abort) = self
            .active_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            abort.abort();
        }
        self.generation.fetch_add(1, Ordering::SeqCst);
        let cur = self.generation.load(Ordering::SeqCst);
        self.cancel_generation.store(cur, Ordering::Release);
        self.assistant_processing.store(false, Ordering::SeqCst);
        *self.selection.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let mut st = self.rec_state.lock().unwrap_or_else(|e| e.into_inner());
        st.phase = Phase::Idle;
        st.locked = false;
        st.trigger_mode = None;
        st.release_mode = false;
        st.target_hwnd = None;
        st.started_at = None;
        st.generation = 0;
        st.used_realtime = false;
        st.provider = None;
    }

    fn discard_selection(&self) {
        let had = self
            .selection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .is_some();
        if had {
            let gen = self.generation.load(Ordering::SeqCst);
            self.cancel_generation.store(gen, Ordering::Release);
        }
    }

    /// Reset phase to Idle after processing completes (only if same generation).
    pub(crate) fn finish_processing(&self, gen: u64) {
        let mut st = self.rec_state.lock().unwrap_or_else(|e| e.into_inner());
        if st.phase == Phase::Processing && st.generation == gen {
            st.phase = Phase::Idle;
            st.locked = false;
            st.trigger_mode = None;
            st.release_mode = false;
            st.target_hwnd = None;
            st.started_at = None;
        }
        drop(st);
        self.maybe_reapply_hotkeys();
    }

    pub(crate) async fn finish_mute_session_async(&self) {
        // ensure start mute task finished before restoring
        let handle = self.mute_task.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = handle {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(800), h).await;
        }
        let manager = self
            .mute_manager
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(manager) = manager {
            manager.end_session();
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(e) = manager.restore_volumes() {
                    tracing::warn!("恢复其他应用音量失败: {}", e);
                }
            })
            .await;
        }
    }

    fn finish_mute_session(&self) {
        let manager = self
            .mute_manager
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let handle = self.mute_task.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.rt.spawn(async move {
            if let Some(h) = handle {
                let _ = tokio::time::timeout(std::time::Duration::from_millis(800), h).await;
            }
            if let Some(manager) = manager {
                manager.end_session();
                let _ = tokio::task::spawn_blocking(move || {
                    if let Err(e) = manager.restore_volumes() {
                        tracing::warn!("恢复其他应用音量失败: {}", e);
                    }
                })
                .await;
            }
        });
    }

    // ==================== hotkey service controls ====================

    pub fn hotkey_service_active(&self) -> bool {
        self.hotkey_service.is_service_active()
    }

    pub fn set_hotkey_service_active(&self, active: bool) -> Result<(), String> {
        if active {
            if !self.running.load(Ordering::SeqCst) {
                return Err("服务未启动".to_string());
            }
            self.hotkey_service.resume();
        } else {
            self.hotkey_service.deactivate();
        }
        Ok(())
    }

    pub fn reset_hotkey_state(&self) {
        self.hotkey_service.reset_state();
        self.hotkey_service.resume();
    }

    pub fn hotkey_debug_info(&self) -> String {
        self.hotkey_service.get_debug_info()
    }

    // ==================== usage stats ====================

    pub fn usage_stats_snapshot(&self) -> UsageStats {
        self.usage_stats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn record_usage_stats(&self, recording_ms: u64, recognized_chars: u64) {
        let mut stats = self
            .usage_stats
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Err(e) = stats.update_and_save(recording_ms, recognized_chars) {
            tracing::error!("更新统计数据失败: {}", e);
        }
        drop(stats);
        self.events.emit(AppEvent::UsageStatsUpdated);
    }

    // ==================== learning helpers ====================

    pub fn start_learning_for_text(&self, text: String, hwnd: isize) {
        let cfg = self.config_snapshot();
        if !cfg.learning_config.enabled || text.trim().is_empty() {
            return;
        }
        if !win32_input::is_window_valid(hwnd) {
            return;
        }
        let resolved = cfg.learning_config.resolve_llm(&cfg.llm_config.shared);
        if resolved.api_key.trim().is_empty() {
            return;
        }
        let ctx = crate::learning::coordinator::LearningRuntimeContext {
            config: cfg.learning_config.clone(),
            resolved_llm: resolved,
            dictionary: cfg.dictionary.clone(),
            dismissed_words: Arc::clone(&self.learning_dismissed),
        };
        let _ = crate::learning::coordinator::start_learning_observation(
            self.events.clone(),
            text,
            hwnd,
            ctx,
        );
    }

    /// Track a learning suggestion so dismiss can blacklist its word for this session.
    pub fn note_learning_suggestion(&self, id: String, word: String) {
        self.pending_suggestions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, word);
    }

    /// Dismiss a learning suggestion and remember the word for this session
    /// (old implementation was a no-op, so dismissed words kept reappearing).
    pub fn dismiss_learning_suggestion(&self, id: &str) {
        let word = self
            .pending_suggestions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        if let Some(word) = word {
            self.learning_dismissed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(word);
        }
        // Existing observation tasks hold a snapshot of the dismissed set; keep it
        // simple by storing into a shared set instead when new observations start.
    }

    // ==================== tray helpers ====================

    pub fn toggle_post_process(&self) -> Result<bool, String> {
        let _op = self.config_op.lock().unwrap_or_else(|e| e.into_inner());
        let mut cfg = self.config_snapshot();
        cfg.enable_llm_post_process = !cfg.enable_llm_post_process;
        cfg.normalize();
        cfg.validate().map_err(|e| e.to_string())?;
        cfg.save().map_err(|e| e.to_string())?;
        let v = cfg.enable_llm_post_process;
        self.install_config(cfg, false);
        Ok(v)
    }

    pub fn toggle_dictionary_enhancement(&self) -> Result<bool, String> {
        let _op = self.config_op.lock().unwrap_or_else(|e| e.into_inner());
        let mut cfg = self.config_snapshot();
        cfg.enable_dictionary_enhancement = !cfg.enable_dictionary_enhancement;
        cfg.normalize();
        cfg.validate().map_err(|e| e.to_string())?;
        cfg.save().map_err(|e| e.to_string())?;
        let v = cfg.enable_dictionary_enhancement;
        self.install_config(cfg, false);
        Ok(v)
    }

    pub fn switch_asr_provider_from_tray(&self, provider: AsrProvider) -> Result<(), String> {
        let mut cfg = self.config_snapshot();
        cfg.asr_config.selection.active_provider = provider;
        self.save_config(cfg)
    }

    /// Append builtin dictionary raw and refresh; used by background updater.
    pub fn apply_builtin_hotwords(&self, raw: String) {
        *self.builtin_hotwords_raw.lock().unwrap_or_else(|e| e.into_inner()) = raw;
        let cfg = self.config_snapshot();
        let runtime = build_runtime(&cfg, &self.builtin_hotwords_raw.lock().unwrap_or_else(|e| e.into_inner()));
        *self.runtime.lock().unwrap_or_else(|e| e.into_inner()) = runtime;
    }

    pub fn builtin_domains_raw(&self) -> String {
        self.builtin_hotwords_raw
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn recording_elapsed_ms(&self) -> u64 {
        let st = self.rec_state.lock().unwrap_or_else(|e| e.into_inner());
        st.started_at
            .map(|t| t.elapsed().as_millis() as u64)
            .unwrap_or(0)
    }

    /// Wake the UI and emit a user-facing error, then reset transient state.
    pub(crate) fn fail_with_error(&self, msg: impl Into<String>) {
        let msg = sanitize_error_text(&msg.into());
        tracing::error!("{}", msg);
        self.events.emit(AppEvent::Error(msg));
        self.cancel_current(false);
    }
}

/// Best-effort sanitization of error text before showing it to the user
/// (masks API keys / bearer tokens; replacement for the old lib.rs helper).
pub fn sanitize_error_text(msg: &str) -> String {
    let mut out = String::with_capacity(msg.len());
    for token in msg.split_whitespace() {
        let masked = if token.starts_with("sk-") && token.len() > 8 {
            format!("sk-***({})", token.len())
        } else if token.len() > 40
            && token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'))
        {
            format!("***({})", token.len())
        } else {
            token.to_string()
        };
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&masked);
    }
    out
}

// ==================== free helpers ====================

pub fn build_runtime(config: &AppConfig, builtin_hotwords_raw: &str) -> RuntimeState {
    let cfg = config;
    let dictionary_words = crate::app::dictionary::runtime_dictionary_words(cfg, builtin_hotwords_raw);

    // determine realtime mode for the active provider
    let provider = cfg.asr_config.selection.active_provider.clone();
    let use_realtime = match provider {
        AsrProvider::DoubaoIme => true,
        AsrProvider::SiliconFlow => false,
        AsrProvider::Custom => {
            // Custom ASR realtime is used when enabled globally AND the selected
            // provider declares Realtime in its `modes` list.
            let name = cfg.asr_config.selection.active_custom_asr_name.trim();
            let supports_realtime = cfg
                .custom_asr_providers
                .iter()
                .find(|p| p.enabled && p.name == name)
                .map(|p| {
                    p.modes
                        .iter()
                        .any(|m| matches!(m, crate::config::CustomAsrMode::Realtime))
                })
                .unwrap_or(false);
            cfg.use_realtime_asr && supports_realtime
        }
        _ => cfg.use_realtime_asr,
    };
    let fallback_provider = if cfg.asr_config.selection.enable_fallback {
        cfg.asr_config.selection.fallback_provider.clone()
    } else {
        None
    };

    let language_mode = cfg.asr_config.language_mode;
    let cred = &cfg.asr_config.credentials;

    let qwen_client = if !cred.qwen_api_key.trim().is_empty() {
        Some(QwenASRClient::new(
            cred.qwen_api_key.clone(),
            dictionary_words.clone(),
            language_mode,
        ))
    } else {
        None
    };
    let doubao_client = if !cred.doubao_app_id.trim().is_empty()
        && !cred.doubao_access_token.trim().is_empty()
    {
        Some(DoubaoASRClient::new(
            cred.doubao_app_id.clone(),
            cred.doubao_access_token.clone(),
            dictionary_words.clone(),
            language_mode,
        ))
    } else {
        None
    };
    let sensevoice_client = if !cred.sensevoice_api_key.trim().is_empty() {
        Some(SenseVoiceClient::new(cred.sensevoice_api_key.clone()))
    } else {
        None
    };

    let enable_post_process = cfg.enable_llm_post_process;
    let enable_dictionary_enhancement = cfg.enable_dictionary_enhancement;
    let post_processor = if enable_post_process || enable_dictionary_enhancement {
        let resolved = cfg.llm_config.resolve_polishing();
        if !resolved.api_key.trim().is_empty()
            && !resolved.endpoint.trim().is_empty()
            && !resolved.model.trim().is_empty()
        {
            Some(LlmPostProcessor::new(cfg.llm_config.clone()))
        } else {
            None
        }
    } else {
        None
    };
    let assistant_processor =
        if cfg.assistant_config.is_valid_with_shared(&cfg.llm_config.shared) {
            Some(AssistantProcessor::new(
                cfg.assistant_config.clone(),
                &cfg.llm_config.shared,
            ))
        } else {
            None
        };

    RuntimeState {
        use_realtime,
        provider,
        fallback_provider,
        enable_fallback: cfg.asr_config.selection.enable_fallback,
        enable_post_process,
        enable_dictionary_enhancement,
        dictionary_words,
        tnl_enabled: cfg.tnl_config.enabled,
        post_processor,
        assistant_processor,
        qwen_client,
        doubao_client,
        sensevoice_client,
        enable_live_transcript: cfg.enable_live_transcript,
        enable_result_selection: cfg.enable_result_selection,
        enable_audio_debug: cfg.enable_audio_debug,
        enable_mute_other_apps: cfg.enable_mute_other_apps,
        theme: cfg.theme.clone(),
        llm_config: cfg.llm_config.clone(),
    }
}

/// Helper to map the configured ASR selection into concrete client picks when
/// running realtime mode (used by dictation start).
pub(crate) fn doubao_ime_credentials_from_config(cfg: &AppConfig) -> Option<crate::asr::DoubaoImeCredentials> {
    let cred = &cfg.asr_config.credentials;
    if !cred.doubao_ime_device_id.is_empty() && !cred.doubao_ime_token.is_empty() {
        Some(crate::asr::DoubaoImeCredentials {
            device_id: cred.doubao_ime_device_id.clone(),
            token: cred.doubao_ime_token.clone(),
            cdid: cred.doubao_ime_cdid.clone(),
            ..Default::default()
        })
    } else {
        None
    }
}

/// Language mode accessor (kept for code that only has config).
pub fn asr_language_mode(cfg: &AppConfig) -> AsrLanguageMode {
    cfg.asr_config.language_mode
}