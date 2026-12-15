//! Dictation recording lifecycle: start capture (HTTP or realtime), stop and
//! run ASR + pipeline, insert text, and handle multi-result selection.
//!
//! Fixes vs the old `lib.rs`:
//! - generation/lock state is only mutated after re-entry guards pass
//! - F2 lock is set synchronously on start (no start/stop race leaving stuck lock)
//! - cancel aborts the active task, stops sessions, resets hotkey/mute state
//! - empty ASR result tries fallback provider, then reports an error
//! - result selection stores one context; double-confirm can't insert twice
//! - learning observation starts only after successful insertion

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use tokio::task::JoinHandle;

use crate::app::asr::transcribe_http;
use crate::app::{Core, Phase, SelectionContext};
use crate::clipboard_manager;
use crate::config::AsrProvider;
use crate::events::{AppEvent, EventBus};
use crate::pipeline::focus;
use crate::pipeline::{polish_single, prepare_text};
use crate::types::{PresetProgressEvent, TranscriptionResult, TranscriptionResultItem};
use crate::win32_input;

use super::doubao_ime_credentials_from_config;

fn is_audio_skip_error(msg: &str) -> bool {
    msg.contains("录音过短或无声音")
        || msg.contains("音频数据为空")
        || msg.contains("没有录制到音频数据")
}

fn bridge_chunks(
    chunk_rx: crossbeam_channel::Receiver<Vec<i16>>,
) -> tokio::sync::mpsc::UnboundedReceiver<Vec<i16>> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        while let Ok(chunk) = chunk_rx.recv() {
            if tx.send(chunk).is_err() {
                break;
            }
        }
    });
    rx
}

fn drain_chunks(chunk_rx: crossbeam_channel::Receiver<Vec<i16>>) {
    std::thread::spawn(move || {
        while chunk_rx.recv().is_ok() {}
    });
}

impl Core {
    // ==================== start recording ====================

    pub(crate) async fn start_recording_task(
        self: &Arc<Self>,
        gen: u64,
        _mode: crate::config::TriggerMode,
        is_release: bool,
    ) {
        let cfg = self.config_snapshot();
        let (use_realtime, provider, dictionary_words, enable_live) = {
            let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            (
                rt.use_realtime,
                rt.provider.clone(),
                rt.dictionary_words.clone(),
                rt.enable_live_transcript,
            )
        };
        {
            let mut st = self.rec_state.lock().unwrap_or_else(|e| e.into_inner());
            if st.generation != gen || st.phase != Phase::Recording {
                return;
            }
            st.used_realtime = use_realtime;
            st.provider = Some(provider.clone());
        }

        let start_result = if use_realtime {
            self.start_realtime_recording(gen, &cfg, &provider, &dictionary_words, enable_live)
                .await
        } else {
            self.start_http_recording(gen).await
        };

        if let Err(e) = start_result {
            if self.is_generation_current(gen) {
                self.fail_with_error(format!("录音失败: {}", e));
            }
            return;
        }

        let still_recording = {
            let st = self.rec_state.lock().unwrap_or_else(|e| e.into_inner());
            st.generation == gen && st.phase == Phase::Recording
        };
        if !still_recording {
            // 停止/取消流程（或新一轮录音）会负责停止对应的音频设备；
            // 这里不能盲目 stop_audio_quietly，否则可能与 process_recording
            // 的停止操作重复，甚至停掉刚开始的新一轮录音。
            return;
        }
        if is_release {
            self.events.emit(AppEvent::RecordingLocked);
        }
    }

    async fn start_http_recording(&self, gen: u64) -> std::result::Result<(), String> {
        let mut guard = self.audio_recorder.lock().unwrap_or_else(|e| e.into_inner());
        // 在持有录音器锁后再检查代际/阶段：与 cancel/stop 串行化，避免
        // 停止流程已经执行完后旧启动任务又把音频流打开。
        let still_wanted = {
            let st = self.rec_state.lock().unwrap_or_else(|e| e.into_inner());
            st.generation == gen && st.phase == Phase::Recording
        };
        if !still_wanted {
            return Ok(());
        }
        let rec = guard.as_mut().ok_or_else(|| "录音器未初始化".to_string())?;
        if rec.is_recording() {
            let _ = rec.stop_recording_to_memory();
        }
        rec.start_recording(Some(self.events.clone()))
            .map_err(|e| e.to_string())
    }

    async fn start_realtime_recording(
        self: &Arc<Self>,
        _gen: u64,
        cfg: &crate::config::AppConfig,
        provider: &AsrProvider,
        dictionary_words: &[String],
        enable_live: bool,
    ) -> std::result::Result<(), String> {
        // stop previous sender / live forwarder
        self.abort_audio_forwarders();

        let chunk_rx = {
            let mut guard = self
                .streaming_recorder
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let rec = guard
                .as_mut()
                .ok_or_else(|| "流式录音器未初始化".to_string())?;
            if rec.is_recording() {
                let _ = rec.stop_streaming();
            }
            rec.start_streaming(Some(self.events.clone()))
                .map_err(|e| e.to_string())?
        };

        match provider {
            AsrProvider::Doubao => {
                self.start_doubao_realtime(cfg, dictionary_words, chunk_rx)
                    .await
            }
            AsrProvider::DoubaoIme => {
                self.start_ime_realtime(cfg, chunk_rx).await
            }
            AsrProvider::Custom => self.start_custom_realtime(cfg, chunk_rx).await,
            AsrProvider::SiliconFlow => {
                // Should not enter realtime for these; keep recording for HTTP fallback.
                drain_chunks(chunk_rx);
                Ok(())
            }
            _ => {
                self.start_qwen_realtime(cfg, dictionary_words, enable_live, chunk_rx)
                    .await
            }
        }
    }

    async fn start_qwen_realtime(
        self: &Arc<Self>,
        cfg: &crate::config::AppConfig,
        dictionary_words: &[String],
        enable_live: bool,
        chunk_rx: crossbeam_channel::Receiver<Vec<i16>>,
    ) -> std::result::Result<(), String> {
        {
            let mut old = self.qwen_session.lock().await;
            if let Some(session) = old.take() {
                let _ = session.close().await;
            }
        }
        let api_key = cfg.asr_config.credentials.qwen_api_key.clone();
        if api_key.trim().is_empty() {
            tracing::warn!("千问 API Key 未配置，跳过实时会话，将使用 HTTP 备用");
            drain_chunks(chunk_rx);
            return Ok(());
        }
        let client = crate::asr::QwenRealtimeClient::new(
            api_key,
            dictionary_words.to_vec(),
            cfg.asr_config.language_mode,
        );
        match client.start_session().await {
            Ok(mut session) => {
                tracing::info!("千问 WebSocket 连接已建立");
                if enable_live {
                    if let Some(mut rx) = session.live_transcript_rx.take() {
                        let events = self.events.clone();
                        let handle = self.rt.spawn(async move {
                            while let Some(partial) = rx.recv().await {
                                events.emit(AppEvent::LiveTranscript(partial));
                            }
                        });
                        *self.live_task.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
                    }
                }
                *self.qwen_session.lock().await = Some(session);
                let handle = self.spawn_qwen_sender(chunk_rx);
                *self
                    .audio_sender
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(handle);
                Ok(())
            }
            Err(e) => {
                tracing::warn!("建立千问 WebSocket 失败: {}，保留录音用于 HTTP 备用", e);
                drain_chunks(chunk_rx);
                Ok(())
            }
        }
    }

    async fn start_doubao_realtime(
        self: &Arc<Self>,
        cfg: &crate::config::AppConfig,
        dictionary_words: &[String],
        chunk_rx: crossbeam_channel::Receiver<Vec<i16>>,
    ) -> std::result::Result<(), String> {
        {
            let mut old = self.doubao_session.lock().await;
            if let Some(mut session) = old.take() {
                let _ = session.finish_audio().await;
            }
        }
        let app_id = cfg.asr_config.credentials.doubao_app_id.clone();
        let token = cfg.asr_config.credentials.doubao_access_token.clone();
        if app_id.trim().is_empty() || token.trim().is_empty() {
            tracing::warn!("豆包凭证缺失，跳过实时会话，将使用 HTTP 备用");
            drain_chunks(chunk_rx);
            return Ok(());
        }
        let client = crate::asr::realtime::DoubaoRealtimeClient::new(
            app_id,
            token,
            dictionary_words.to_vec(),
            cfg.asr_config.language_mode,
        );
        match client.start_session().await {
            Ok(session) => {
                tracing::info!("豆包 WebSocket 连接已建立");
                *self.doubao_session.lock().await = Some(session);
                let handle = self.spawn_doubao_sender(chunk_rx);
                *self
                    .audio_sender
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(handle);
                Ok(())
            }
            Err(e) => {
                tracing::warn!("建立豆包 WebSocket 失败: {}，保留录音用于 HTTP 备用", e);
                drain_chunks(chunk_rx);
                Ok(())
            }
        }
    }

    async fn start_ime_realtime(
        self: &Arc<Self>,
        cfg: &crate::config::AppConfig,
        chunk_rx: crossbeam_channel::Receiver<Vec<i16>>,
    ) -> std::result::Result<(), String> {
        {
            let mut old = self.doubao_ime_session.lock().await;
            if let Some(mut session) = old.take() {
                let _ = session.finish_audio().await;
            }
        }
        let saved = doubao_ime_credentials_from_config(cfg);
        let had_credentials = saved.is_some();
        let mut client = if let Some(creds) = saved.clone() {
            tracing::info!(
                "豆包输入法 ASR: 使用已保存凭据 (device_id={})",
                creds.device_id
            );
            crate::asr::DoubaoImeRealtimeClient::with_credentials(
                reqwest::Client::new(),
                crate::asr::DoubaoImeClientConfig::default(),
                creds,
            )
        } else {
            tracing::info!("豆包输入法 ASR: 无已保存凭据，将自动注册设备");
            crate::asr::DoubaoImeRealtimeClient::new(
                reqwest::Client::new(),
                crate::asr::DoubaoImeClientConfig::default(),
            )
        };

        let mut session_result = client.start_session().await;
        if session_result.is_err() && had_credentials {
            if let Some(err_text) = session_result.as_ref().err().map(|e| e.to_string()) {
                let normalized = err_text.to_lowercase();
                let should_refresh = normalized.contains("taskfailed")
                    || normalized.contains("sessionfailed")
                    || normalized.contains("token")
                    || normalized.contains("auth")
                    || normalized.contains("401")
                    || normalized.contains("403");
                if should_refresh {
                    tracing::warn!(
                        "豆包输入法凭据可能失效，清除后重试。原始错误: {}",
                        err_text
                    );
                    self.update_ime_credentials_config(None);
                    client = crate::asr::DoubaoImeRealtimeClient::new(
                        reqwest::Client::new(),
                        crate::asr::DoubaoImeClientConfig::default(),
                    );
                    session_result = client.start_session().await;
                }
            }
        }

        match session_result {
            Ok(session) => {
                tracing::info!("豆包输入法 WebSocket 连接已建立");
                if let Some(new_creds) = client.credentials().cloned() {
                    let changed = match &saved {
                        None => true,
                        Some(old) => {
                            old.device_id != new_creds.device_id
                                || old.token != new_creds.token
                                || old.cdid != new_creds.cdid
                        }
                    };
                    if changed {
                        self.update_ime_credentials_config(Some(&new_creds));
                    }
                }
                *self.doubao_ime_session.lock().await = Some(session);
                let handle = self.spawn_ime_sender(chunk_rx);
                *self
                    .audio_sender
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(handle);
                Ok(())
            }
            Err(e) => {
                tracing::warn!("建立豆包输入法 WebSocket 失败: {}，保留录音用于备用", e);
                drain_chunks(chunk_rx);
                Ok(())
            }
        }
    }

    async fn start_custom_realtime(
        self: &Arc<Self>,
        cfg: &crate::config::AppConfig,
        chunk_rx: crossbeam_channel::Receiver<Vec<i16>>,
    ) -> std::result::Result<(), String> {
        {
            let mut old = self.custom_session.lock().await;
            if let Some(session) = old.take() {
                let _ = session.close().await;
            }
        }
        let name = cfg.asr_config.selection.active_custom_asr_name.trim();
        let Some(provider) = cfg
            .custom_asr_providers
            .iter()
            .find(|p| p.enabled && p.name == name)
        else {
            tracing::warn!("未找到自定义 ASR 提供商 '{}'，跳过实时会话", name);
            drain_chunks(chunk_rx);
            return Ok(());
        };
        let client = crate::asr::CustomRealtimeClient::new(provider.clone());
        match client.start_session().await {
            Ok(mut session) => {
                tracing::info!("自定义 ASR WebSocket 连接已建立: {}", provider.name);
                let enable_live = {
                    let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                    rt.enable_live_transcript
                };
                if enable_live {
                    if let Some(mut rx) = session.live_transcript_rx.take() {
                        let events = self.events.clone();
                        let handle = self.rt.spawn(async move {
                            while let Some(partial) = rx.recv().await {
                                events.emit(AppEvent::LiveTranscript(partial));
                            }
                        });
                        *self.live_task.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
                    }
                }
                *self.custom_session.lock().await = Some(session);
                let handle = self.spawn_custom_sender(chunk_rx);
                *self
                    .audio_sender
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(handle);
                Ok(())
            }
            Err(e) => {
                tracing::warn!("建立自定义 ASR WebSocket 失败: {}，保留录音用于 HTTP 备用", e);
                drain_chunks(chunk_rx);
                Ok(())
            }
        }
    }

    fn spawn_custom_sender(
        self: &Arc<Self>,
        chunk_rx: crossbeam_channel::Receiver<Vec<i16>>,
    ) -> JoinHandle<()> {
        let mut rx = bridge_chunks(chunk_rx);
        let core = Arc::clone(self);
        self.rt.spawn(async move {
            while let Some(chunk) = rx.recv().await {
                let mut guard = core.custom_session.lock().await;
                if let Some(ref mut session) = *guard {
                    if let Err(e) = session.send_audio_chunk(&chunk).await {
                        tracing::error!("自定义 ASR 发送音频块失败: {}", e);
                        break;
                    }
                } else {
                    break;
                }
            }
        })
    }

    fn update_ime_credentials_config(&self, creds: Option<&crate::asr::DoubaoImeCredentials>) {
        let _op = self.config_op.lock().unwrap_or_else(|e| e.into_inner());
        let mut cfg = self.config_snapshot();
        let c = &mut cfg.asr_config.credentials;
        match creds {
            Some(cr) => {
                c.doubao_ime_device_id = cr.device_id.clone();
                c.doubao_ime_token = cr.token.clone();
                c.doubao_ime_cdid = cr.cdid.clone();
            }
            None => {
                c.doubao_ime_device_id.clear();
                c.doubao_ime_token.clear();
                c.doubao_ime_cdid.clear();
            }
        }
        if let Err(e) = cfg.save() {
            tracing::warn!("保存豆包输入法凭据失败: {}", e);
        }
        self.install_config(cfg, false);
    }

    fn spawn_qwen_sender(self: &Arc<Self>, chunk_rx: crossbeam_channel::Receiver<Vec<i16>>) -> JoinHandle<()> {
        let mut rx = bridge_chunks(chunk_rx);
        let core = Arc::clone(self);
        self.rt.spawn(async move {
            while let Some(chunk) = rx.recv().await {
                let guard = core.qwen_session.lock().await;
                if let Some(ref session) = *guard {
                    if let Err(e) = session.send_audio_chunk(&chunk).await {
                        tracing::error!("千问发送音频块失败: {}", e);
                        break;
                    }
                } else {
                    break;
                }
            }
        })
    }

    fn spawn_doubao_sender(self: &Arc<Self>, chunk_rx: crossbeam_channel::Receiver<Vec<i16>>) -> JoinHandle<()> {
        let mut rx = bridge_chunks(chunk_rx);
        let core = Arc::clone(self);
        self.rt.spawn(async move {
            while let Some(chunk) = rx.recv().await {
                let mut guard = core.doubao_session.lock().await;
                if let Some(ref mut session) = *guard {
                    if let Err(e) = session.send_audio_chunk(&chunk).await {
                        tracing::error!("豆包发送音频块失败: {}", e);
                        break;
                    }
                } else {
                    break;
                }
            }
        })
    }

    fn spawn_ime_sender(self: &Arc<Self>, chunk_rx: crossbeam_channel::Receiver<Vec<i16>>) -> JoinHandle<()> {
        let mut rx = bridge_chunks(chunk_rx);
        let core = Arc::clone(self);
        self.rt.spawn(async move {
            while let Some(chunk) = rx.recv().await {
                let mut guard = core.doubao_ime_session.lock().await;
                if let Some(ref mut session) = *guard {
                    if let Err(e) = session.send_audio_chunk(&chunk).await {
                        tracing::error!("豆包输入法发送音频块失败: {}", e);
                        break;
                    }
                } else {
                    break;
                }
            }
        })
    }

    fn abort_audio_forwarders(&self) {
        if let Some(h) = self
            .audio_sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            h.abort();
        }
        if let Some(h) = self.live_task.lock().unwrap_or_else(|e| e.into_inner()).take() {
            h.abort();
        }
    }

    // ==================== stop & ASR ====================

    pub(crate) async fn process_recording(
        self: &Arc<Self>,
        gen: u64,
        mode: crate::config::TriggerMode,
        _is_release: bool,
        target_hwnd: Option<isize>,
    ) {
        // AI assistant: capture selected text after the hotkey is fully released.
        let selected_text = if mode == crate::config::TriggerMode::AiAssistant {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if !self.is_generation_current(gen) {
                return;
            }
            tokio::task::spawn_blocking(|| match clipboard_manager::get_selected_text() {
                Ok((guard, text)) => {
                    let captured = text;
                    drop(guard); // restore clipboard immediately
                    captured
                }
                Err(e) => {
                    tracing::warn!("捕获选中文本失败: {}", e);
                    None
                }
            })
            .await
            .ok()
            .flatten()
        } else {
            None
        };
        if !self.is_generation_current(gen) {
            self.finish_processing(gen);
            return;
        }

        self.finish_mute_session_async().await;
        if !self.is_generation_current(gen) {
            self.finish_processing(gen);
            return;
        }
        self.events.emit(AppEvent::Transcribing);

        let recording_ms = self.recording_elapsed_ms();
        let asr_start = Instant::now();
        let (asr_result, audio_data) = self.stop_and_collect_asr(gen).await;
        let asr_time_ms = asr_start.elapsed().as_millis() as u64;
        if let Some(ref data) = audio_data {
            *self.recorded_audio.lock().unwrap_or_else(|e| e.into_inner()) = Some(data.clone());
        }
        if !self.is_generation_current(gen) {
            self.finish_processing(gen);
            return;
        }

        match mode {
            crate::config::TriggerMode::Dictation => {
                self.handle_dictation_asr(gen, asr_result, asr_time_ms, target_hwnd, recording_ms)
                    .await;
            }
            crate::config::TriggerMode::AiAssistant => {
                self.handle_assistant_asr(
                    gen,
                    asr_result,
                    asr_time_ms,
                    target_hwnd,
                    selected_text,
                    recording_ms,
                )
                .await;
            }
        }
    }

    async fn stop_and_collect_asr(
        self: &Arc<Self>,
        gen: u64,
    ) -> (Result<String>, Option<Vec<u8>>) {
        let (used_realtime, provider) = {
            let st = self.rec_state.lock().unwrap_or_else(|e| e.into_inner());
            if st.generation != gen || !self.is_generation_current(gen) {
                return (Err(anyhow::anyhow!("录音已被取消")), None);
            }
            (st.used_realtime, st.provider.clone())
        };

        if used_realtime {
            let audio_data = {
                let mut guard = self
                    .streaming_recorder
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if !self.is_generation_current(gen) {
                    return (Err(anyhow::anyhow!("录音已被取消")), None);
                }
                match guard.as_mut().map(|rec| rec.stop_streaming()) {
                    Some(Ok(data)) => Some(data),
                    Some(Err(e)) => {
                        tracing::warn!("停止流式录音失败: {}", e);
                        None
                    }
                    None => None,
                }
            };

            // wait for audio sender task to finish flushing
            let sender_handle = self
                .audio_sender
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(h) = sender_handle {
                if tokio::time::timeout(Duration::from_secs(3), h).await.is_err() {
                    tracing::warn!("等待音频发送任务超时，已忽略");
                }
            }
            let live_handle = self
                .live_task
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(h) = live_handle {
                h.abort();
            }

            let realtime_result: Result<String> = match provider {
                Some(AsrProvider::Doubao) => {
                    let mut guard = self.doubao_session.lock().await;
                    let mut res = Err(anyhow::anyhow!("没有活跃的豆包会话"));
                    if let Some(ref mut session) = *guard {
                        if let Err(e) = session.finish_audio().await {
                            res = Err(anyhow::anyhow!("豆包发送结束失败: {}", e));
                        } else {
                            res = session.wait_for_result().await;
                        }
                    }
                    *guard = None;
                    res
                }
                Some(AsrProvider::DoubaoIme) => {
                    let mut guard = self.doubao_ime_session.lock().await;
                    let mut res = Err(anyhow::anyhow!("没有活跃的豆包输入法会话"));
                    if let Some(ref mut session) = *guard {
                        if let Err(e) = session.finish_audio().await {
                            res = Err(anyhow::anyhow!("豆包输入法发送结束失败: {}", e));
                        } else {
                            res = session.wait_for_result().await;
                        }
                    }
                    *guard = None;
                    res
                }
                Some(AsrProvider::Custom) => {
                    let mut guard = self.custom_session.lock().await;
                    let mut res = Err(anyhow::anyhow!("没有活跃的自定义 ASR 会话"));
                    if let Some(ref mut session) = *guard {
                        if let Err(e) = session.finish_audio().await {
                            res = Err(anyhow::anyhow!("自定义 ASR 发送结束失败: {}", e));
                        } else {
                            res = session.wait_for_result().await;
                        }
                    }
                    *guard = None;
                    res
                }
                Some(AsrProvider::SiliconFlow) => {
                    Err(anyhow::anyhow!("该提供商不支持实时模式"))
                }
                _ => {
                    let mut guard = self.qwen_session.lock().await;
                    let mut res = Err(anyhow::anyhow!("没有活跃的千问会话"));
                    if let Some(ref mut session) = *guard {
                        let _ = session.commit_audio().await;
                        res = session.wait_for_result().await;
                        let _ = session.close().await;
                    }
                    *guard = None;
                    res
                }
            };

            // Empty realtime result counts as failure -> try HTTP fallback with captured audio.
            let realtime_result = match realtime_result {
                Ok(text) if text.trim().is_empty() => Err(anyhow::anyhow!("未识别到有效语音")),
                other => other,
            };
            match realtime_result {
                Ok(text) => return (Ok(text), audio_data),
                Err(realtime_err) => {
                    let Some(audio) = audio_data else {
                        return (Err(realtime_err), None);
                    };
                    tracing::warn!(
                        "实时 ASR 失败/为空 ({}), 尝试 HTTP 备用转录",
                        realtime_err
                    );
                    let cfg = self.config_snapshot();
                    let (q, d, s) = self.http_clients();
                    let res = transcribe_http(&cfg, q, d, s, &audio).await;
                    if let Err(fb_err) = &res {
                        tracing::warn!("HTTP 备用转录失败: {}", fb_err);
                    }
                    return (res, Some(audio));
                }
            }
        }

        // HTTP mode
        let stop_result = {
            let mut guard = self.audio_recorder.lock().unwrap_or_else(|e| e.into_inner());
            // 新录音开始后旧处理任务可能才走到这里；此时绝不能把新录音停掉。
            if !self.is_generation_current(gen) {
                return (Err(anyhow::anyhow!("录音已被取消")), None);
            }
            match guard.as_mut() {
                Some(rec) if rec.is_recording() => rec.stop_recording_to_memory(),
                Some(_) => Err(anyhow::anyhow!("没有录制到音频数据")),
                None => Err(anyhow::anyhow!("录音器未初始化")),
            }
        };
        match stop_result {
            Ok(audio) => {
                let cfg = self.config_snapshot();
                let (q, d, s) = self.http_clients();
                let res = transcribe_http(&cfg, q, d, s, &audio).await;
                (res, Some(audio))
            }
            Err(e) => (Err(e), None),
        }
    }

    fn http_clients(
        &self,
    ) -> (
        Option<crate::asr::QwenASRClient>,
        Option<crate::asr::DoubaoASRClient>,
        Option<crate::asr::SenseVoiceClient>,
    ) {
        let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        (
            rt.qwen_client.clone(),
            rt.doubao_client.clone(),
            rt.sensevoice_client.clone(),
        )
    }

    // ==================== dictation result processing ====================

    async fn handle_dictation_asr(
        self: &Arc<Self>,
        gen: u64,
        asr_result: Result<String>,
        asr_time_ms: u64,
        target_hwnd: Option<isize>,
        recording_ms: u64,
    ) {
        let (
            post_processor,
            enable_post,
            enable_dict_enh,
            dict_words,
            tnl_enabled,
            llm_config,
            enable_result_selection,
        ) = {
            let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            (
                rt.post_processor.clone(),
                rt.enable_post_process,
                rt.enable_dictionary_enhancement,
                rt.dictionary_words.clone(),
                rt.tnl_enabled,
                rt.llm_config.clone(),
                rt.enable_result_selection,
            )
        };

        let raw_text = match asr_result {
            Ok(t) if !t.trim().is_empty() => t,
            Ok(_) => {
                self.emit_dictation_error(gen, "未识别到有效语音");
                return;
            }
            Err(e) => {
                let msg = e.to_string();
                if is_audio_skip_error(&msg) {
                    tracing::info!("音频已跳过: {}", msg);
                    self.events.emit(AppEvent::OverlayHide);
                    self.events.emit(AppEvent::TranscriptionCancelled);
                    self.finish_processing(gen);
                } else {
                    self.emit_dictation_error(gen, &format!("转录失败: {}", msg));
                }
                return;
            }
        };
        if !self.is_generation_current(gen) {
            self.finish_processing(gen);
            return;
        }

        let llm_wanted = enable_post || enable_dict_enh;
        let selected_presets: Vec<_> = llm_config
            .presets
            .iter()
            .filter(|p| p.selected_for_display)
            .cloned()
            .collect();
        let multi_mode = enable_result_selection
            && enable_post
            && llm_wanted
            && post_processor.is_some()
            && !selected_presets.is_empty();

        if multi_mode {
            self.handle_multi_preset_selection(
                gen,
                raw_text,
                asr_time_ms,
                target_hwnd,
                recording_ms,
                post_processor.unwrap(),
                selected_presets,
                dict_words,
                enable_post,
                enable_dict_enh,
                tnl_enabled,
                llm_config,
            )
            .await;
            return;
        }

        // Single path (with optional candidate selection when result-selection is on
        // but only one LLM result is produced, e.g. dictionary-only enhancement).
        let prepared = prepare_text(
            post_processor.as_ref(),
            dict_words.clone(),
            enable_dict_enh,
            tnl_enabled,
            raw_text,
        )
        .await;
        if !self.is_generation_current(gen) {
            self.finish_processing(gen);
            return;
        }

        let (primary_text, polish_items, primary_preset_name, polish_llm_ms) =
            match (llm_wanted, post_processor) {
                (true, Some(processor)) => {
                    let out = polish_single(
                        &self.events,
                        &processor,
                        &prepared.text,
                        &dict_words,
                        enable_post,
                        enable_dict_enh,
                        Some(&llm_config),
                    )
                    .await;
                    (
                        out.primary_text,
                        out.items,
                        out.primary_preset_name,
                        out.llm_time_ms,
                    )
                }
                _ => (prepared.text.clone(), Vec::new(), None, None),
            };
        let _ = primary_preset_name;

        let mut items = vec![TranscriptionResultItem {
            id: "original".to_string(),
            label: "原始文本".to_string(),
            text: prepared.text.clone(),
        }];
        items.extend(polish_items);

        // Result selection enabled and at least two candidates: show selection UI.
        if enable_result_selection && items.len() > 1 {
            if !self.is_generation_current(gen) {
                self.finish_processing(gen);
                return;
            }
            let sel_ctx = SelectionContext {
                generation: gen,
                target_hwnd,
                asr_text: prepared.asr_text.clone(),
                tnl_text: prepared.text.clone(),
                tnl_changed: prepared.tnl_changed,
                candidate_changed: prepared.candidate_changed,
                asr_time_ms,
                candidate_llm_time_ms: combine_times(prepared.candidate_llm_time_ms, polish_llm_ms),
                recording_ms,
                started_at: Instant::now(),
                selected: false,
                items: items.clone(),
                tnl_diagnostics: prepared.tnl_diagnostics.clone(),
                polish_elapsed_ms: polish_llm_ms,
                multi_presets: Vec::new(),
                processor: None,
                dictionary_words: Vec::new(),
                enable_post_process: false,
                enable_dictionary_enhancement: false,
            };
            *self.selection.lock().unwrap_or_else(|e| e.into_inner()) = Some(sel_ctx);
            self.events.emit(AppEvent::TranscriptionResults(items));
            self.finish_processing(gen);
            return;
        }

        // Auto-insert primary result.
        let history_original = if primary_text != prepared.text {
            Some(prepared.text.clone())
        } else if prepared.tnl_changed || prepared.candidate_changed {
            Some(prepared.asr_text.clone())
        } else {
            None
        };
        let llm_time_ms = combine_times(prepared.candidate_llm_time_ms, polish_llm_ms);

        let restored = focus::hide_overlay_and_restore_focus(&self.events, target_hwnd).await;
        if !self.is_generation_current(gen) {
            self.finish_processing(gen);
            return;
        }
        let inserted = self.insert_at_target(&primary_text, restored).await;
        if !inserted {
            // error already emitted; still emit complete for history
        } else if let Some(hwnd) = restored {
            self.start_learning_for_text(primary_text.clone(), hwnd);
        }

        self.record_usage_stats(recording_ms, recognized_char_count(&primary_text));
        let result = TranscriptionResult {
            text: primary_text,
            original_text: history_original,
            selected_text: None,
            asr_time_ms,
            llm_time_ms,
            total_time_ms: asr_time_ms + llm_time_ms.unwrap_or(0),
            mode: Some("normal".to_string()),
            inserted: Some(inserted),
            tnl_diagnostics: prepared.tnl_diagnostics,
        };
        self.events.emit(AppEvent::TranscriptionComplete(result));
        self.finish_processing(gen);
    }

    fn emit_dictation_error(&self, gen: u64, msg: &str) {
        let msg = crate::app::sanitize_error_text(&format!("{}", msg));
        tracing::error!("{}", msg);
        self.events.emit(AppEvent::Error(msg));
        self.events.emit(AppEvent::OverlayHide);
        self.finish_processing(gen);
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_multi_preset_selection(
        self: &Arc<Self>,
        gen: u64,
        raw_text: String,
        asr_time_ms: u64,
        target_hwnd: Option<isize>,
        recording_ms: u64,
        processor: crate::llm_post_processor::LlmPostProcessor,
        presets: Vec<crate::config::LlmPreset>,
        dict_words: Vec<String>,
        enable_post: bool,
        enable_dict_enh: bool,
        tnl_enabled: bool,
        llm_config: crate::config::LlmConfig,
    ) {
        let prepared = prepare_text(
            Some(&processor),
            dict_words.clone(),
            enable_dict_enh,
            tnl_enabled,
            raw_text,
        )
        .await;
        if !self.is_generation_current(gen) {
            self.finish_processing(gen);
            return;
        }
        let active_id = llm_config.active_preset_id.clone();
        let original_item = TranscriptionResultItem {
            id: "original".to_string(),
            label: "原始文本".to_string(),
            text: prepared.text.clone(),
        };
        {
            let mut sel = self.selection.lock().unwrap_or_else(|e| e.into_inner());
            *sel = Some(SelectionContext {
                generation: gen,
                target_hwnd,
                asr_text: prepared.asr_text.clone(),
                tnl_text: prepared.text.clone(),
                tnl_changed: prepared.tnl_changed,
                candidate_changed: prepared.candidate_changed,
                asr_time_ms,
                candidate_llm_time_ms: prepared.candidate_llm_time_ms,
                recording_ms,
                started_at: Instant::now(),
                selected: false,
                items: vec![original_item.clone()],
                tnl_diagnostics: prepared.tnl_diagnostics.clone(),
                polish_elapsed_ms: None,
                multi_presets: presets.clone(),
                processor: Some(processor.clone()),
                dictionary_words: dict_words.clone(),
                enable_post_process: enable_post,
                enable_dictionary_enhancement: enable_dict_enh,
            });
        }

        self.events.emit(AppEvent::PostProcessing("polishing"));
        self.events
            .emit(AppEvent::PresetProgress(PresetProgressEvent {
                index: 0,
                name: "原始文本".to_string(),
                status: "done".to_string(),
                text: Some(prepared.text.clone()),
                gen: Some(gen),
            }));
        for (i, preset) in presets.iter().enumerate() {
            self.events
                .emit(AppEvent::PresetProgress(PresetProgressEvent {
                    index: i + 1,
                    name: preset.name.clone(),
                    status: "processing".to_string(),
                    text: None,
                    gen: Some(gen),
                }));
        }

        let mut handles = Vec::with_capacity(presets.len());
        for (i, preset) in presets.iter().enumerate() {
            let core = Arc::clone(self);
            let events: EventBus = self.events.clone();
            let cancel = Arc::clone(&self.cancel_generation);
            let processor = processor.clone();
            let pc = preset.clone();
            let text = prepared.text.clone();
            let dict = dict_words.clone();
            handles.push(self.rt.spawn(async move {
                let is_cancelled = || {
                    cancel.load(Ordering::Acquire) == gen
                        || !core.is_generation_current(gen)
                        || core
                            .selection
                            .lock()
                            .ok()
                            .and_then(|g| g.as_ref().map(|s| s.selected))
                            .unwrap_or(true)
                };
                if is_cancelled() {
                    events.emit(AppEvent::PresetProgress(PresetProgressEvent {
                        index: i + 1,
                        name: pc.name.clone(),
                        status: "cancelled".to_string(),
                        text: None,
                        gen: Some(gen),
                    }));
                    return None;
                }
                let result = processor
                    .polish_with_preset(&text, &dict, enable_post, enable_dict_enh, &pc)
                    .await;
                if is_cancelled() {
                    events.emit(AppEvent::PresetProgress(PresetProgressEvent {
                        index: i + 1,
                        name: pc.name.clone(),
                        status: "cancelled".to_string(),
                        text: None,
                        gen: Some(gen),
                    }));
                    return None;
                }
                match &result {
                    Ok(out) if !out.trim().is_empty() => {
                        events.emit(AppEvent::PresetProgress(PresetProgressEvent {
                            index: i + 1,
                            name: pc.name.clone(),
                            status: "done".to_string(),
                            text: Some(out.clone()),
                            gen: Some(gen),
                        }));
                    }
                    Ok(_) => {
                        events.emit(AppEvent::PresetProgress(PresetProgressEvent {
                            index: i + 1,
                            name: pc.name.clone(),
                            status: "error".to_string(),
                            text: None,
                            gen: Some(gen),
                        }));
                    }
                    Err(e) => {
                        tracing::warn!("预设 '{}' 失败: {}", pc.name, e);
                        events.emit(AppEvent::PresetProgress(PresetProgressEvent {
                            index: i + 1,
                            name: pc.name.clone(),
                            status: "error".to_string(),
                            text: None,
                            gen: Some(gen),
                        }));
                    }
                }
                Some((i, pc, result))
            }));
        }

        let mut completed = Vec::new();
        for handle in handles {
            if let Ok(Some(v)) = handle.await {
                completed.push(v);
            }
        }
        completed.sort_by_key(|(i, _, _)| *i);
        let mut successes: Vec<(usize, crate::config::LlmPreset, String)> = Vec::new();
        for (i, preset, res) in completed {
            if let Ok(text) = res {
                if !text.trim().is_empty() {
                    successes.push((i, preset, text));
                }
            }
        }

        // Selection handled early by the user, dismissed, or superseded?
        let (still_pending, already_selected) = {
            let sel = self.selection.lock().unwrap_or_else(|e| e.into_inner());
            (
                sel.as_ref().map(|s| s.generation == gen).unwrap_or(false),
                sel.as_ref().map(|s| s.selected).unwrap_or(true),
            )
        };
        if !still_pending || already_selected || !self.is_generation_current(gen) {
            self.finish_processing(gen);
            return;
        }

        if successes.is_empty() {
            // User decision: keep the selection UI open so failed preset rows can be
            // retried ("有失败的就在对应选项位置加重试按键"); original text remains
            // selectable as row 0. Do NOT auto-insert here.
            self.events.emit(AppEvent::PolishingFailed(
                "润色预设处理失败，可在选项中重试或选择原文".to_string(),
            ));
            self.finish_processing(gen);
            return;
        }

        // Primary result for ordering: active preset first, else first success.
        let mut items = vec![original_item];
        for (i, preset, text) in &successes {
            items.push(TranscriptionResultItem {
                id: format!("preset-{i}"),
                label: preset.name.clone(),
                text: text.clone(),
            });
        }
        let polish_elapsed_ms = {
            let mut sel = self.selection.lock().unwrap_or_else(|e| e.into_inner());
            let elapsed = sel
                .as_ref()
                .map(|c| c.started_at.elapsed().as_millis() as u64)
                .unwrap_or(0);
            if let Some(ctx) = sel.as_mut() {
                ctx.items = items.clone();
                ctx.polish_elapsed_ms = Some(elapsed);
            }
            elapsed
        };
        let _ = (active_id, polish_elapsed_ms);
        self.events.emit(AppEvent::TranscriptionResults(items));
        self.finish_processing(gen);
    }

    /// Retry a failed preset from the selection UI (user decision: failed rows have
    /// a 重试 button). Emits PresetProgress processing → done/error.
    pub fn retry_preset_result(self: &Arc<Self>, index: usize, name: String) {
        if index == 0 {
            return;
        }
        let ctx_info = {
            let sel = self.selection.lock().unwrap_or_else(|e| e.into_inner());
            let Some(ctx) = sel.as_ref() else {
                return;
            };
            if ctx.selected || ctx.multi_presets.is_empty() {
                return;
            }
            let Some(processor) = ctx.processor.clone() else {
                return;
            };
            let preset = ctx
                .multi_presets
                .iter()
                .find(|p| p.name == name)
                .or_else(|| ctx.multi_presets.get(index.saturating_sub(1)))
                .cloned();
            let Some(preset) = preset else {
                return;
            };
            (
                ctx.generation,
                preset,
                processor,
                ctx.tnl_text.clone(),
                ctx.dictionary_words.clone(),
                ctx.enable_post_process,
                ctx.enable_dictionary_enhancement,
            )
        };
        let (gen, preset, processor, text, dict, enable_post, enable_dict_enh) = ctx_info;
        if !self.is_generation_current(gen) {
            return;
        }
        self.events
            .emit(AppEvent::PresetProgress(PresetProgressEvent {
                index,
                name: preset.name.clone(),
                status: "processing".to_string(),
                text: None,
                gen: Some(gen),
            }));
        let core = Arc::clone(self);
        self.rt.spawn(async move {
            let result = processor
                .polish_with_preset(&text, &dict, enable_post, enable_dict_enh, &preset)
                .await;
            let still_valid = {
                let sel = core.selection.lock().unwrap_or_else(|e| e.into_inner());
                sel.as_ref()
                    .is_some_and(|c| c.generation == gen && !c.selected)
            };
            if !still_valid || !core.is_generation_current(gen) {
                return;
            }
            match result {
                Ok(out) if !out.trim().is_empty() => {
                    core.update_selection_item(gen, &preset.name, out.clone());
                    core.events
                        .emit(AppEvent::PresetProgress(PresetProgressEvent {
                            index,
                            name: preset.name,
                            status: "done".to_string(),
                            text: Some(out),
                            gen: Some(gen),
                        }));
                }
                Ok(_) => {
                    core.events
                        .emit(AppEvent::PresetProgress(PresetProgressEvent {
                            index,
                            name: preset.name,
                            status: "error".to_string(),
                            text: None,
                            gen: Some(gen),
                        }));
                }
                Err(e) => {
                    tracing::warn!("重试预设 '{}' 失败: {}", preset.name, e);
                    core.events
                        .emit(AppEvent::PresetProgress(PresetProgressEvent {
                            index,
                            name: preset.name,
                            status: "error".to_string(),
                            text: None,
                            gen: Some(gen),
                        }));
                }
            }
        });
    }

    fn update_selection_item(&self, gen: u64, label: &str, text: String) {
        let mut sel = self.selection.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ctx) = sel.as_mut() else {
            return;
        };
        if ctx.generation != gen {
            return;
        }
        if let Some(item) = ctx.items.iter_mut().find(|it| it.label == label) {
            item.text = text;
        } else {
            ctx.items.push(TranscriptionResultItem {
                id: format!("preset-{}", ctx.items.len()),
                label: label.to_string(),
                text,
            });
        }
    }

    /// Insert text at the target window; if focus can't be restored, do NOT type
    /// into an unknown window — copy to clipboard instead (user decision).
    pub(crate) async fn insert_at_target(&self, text: &str, restored_hwnd: Option<isize>) -> bool {
        if let Some(hwnd) = restored_hwnd {
            if !win32_input::verify_foreground_window(hwnd) {
                tracing::warn!("插入前焦点已不在目标窗口，改为复制到剪贴板");
                self.copy_fallback(text);
                return false;
            }
            let res = {
                let mut guard = self
                    .text_inserter
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if guard.is_none() {
                    match crate::text_inserter::TextInserter::new() {
                        Ok(ins) => *guard = Some(ins),
                        Err(e) => {
                            drop(guard);
                            tracing::error!("初始化文本插入器失败: {}", e);
                            self.copy_fallback(text);
                            return false;
                        }
                    }
                }
                guard.as_mut().expect("initialized").insert_text(text)
            };
            match res {
                Ok(()) => true,
                Err(e) => {
                    tracing::error!("插入文本失败: {}", e);
                    self.copy_fallback(text);
                    false
                }
            }
        } else {
            self.copy_fallback(text);
            false
        }
    }

    fn copy_fallback(&self, text: &str) {
        match clipboard_manager::copy_to_clipboard(text) {
            Ok(()) => {
                self.events.emit(AppEvent::Error(
                    "目标窗口不可用，文本已复制到剪贴板".to_string(),
                ));
            }
            Err(e) => {
                self.events
                    .emit(AppEvent::Error(format!("目标窗口不可用且复制到剪贴板失败: {}", e)));
            }
        }
    }

    // ==================== result selection ====================

    /// Select a candidate from the multi-result overlay. Ignores double confirmation.
    pub async fn select_transcription_result(
        self: &Arc<Self>,
        text: String,
        _label: Option<String>,
    ) -> std::result::Result<(), String> {
        struct Pick {
            generation: u64,
            target_hwnd: Option<isize>,
            asr_text: String,
            tnl_text: String,
            tnl_changed: bool,
            candidate_changed: bool,
            asr_time_ms: u64,
            candidate_llm_time_ms: Option<u64>,
            recording_ms: u64,
            started_at: Instant,
            tnl_diagnostics: Option<crate::tnl::TnlDiagnostics>,
            polish_elapsed_ms: Option<u64>,
        }
        if text.trim().is_empty() {
            return Err("结果文本为空".to_string());
        }
        let pick = {
            let mut sel = self.selection.lock().unwrap_or_else(|e| e.into_inner());
            let Some(ctx) = sel.as_mut() else {
                return Err("没有待选择的结果".to_string());
            };
            if ctx.selected {
                // Old overlay bug: double confirm invoked insertion twice.
                return Ok(());
            }
            ctx.selected = true;
            Pick {
                generation: ctx.generation,
                target_hwnd: ctx.target_hwnd,
                asr_text: ctx.asr_text.clone(),
                tnl_text: ctx.tnl_text.clone(),
                tnl_changed: ctx.tnl_changed,
                candidate_changed: ctx.candidate_changed,
                asr_time_ms: ctx.asr_time_ms,
                candidate_llm_time_ms: ctx.candidate_llm_time_ms,
                recording_ms: ctx.recording_ms,
                started_at: ctx.started_at,
                tnl_diagnostics: ctx.tnl_diagnostics.clone(),
                polish_elapsed_ms: ctx.polish_elapsed_ms,
            }
        };
        // cancel pending preset generation
        self.cancel_generation
            .store(pick.generation, Ordering::Release);

        let restored = focus::hide_overlay_and_restore_focus(&self.events, pick.target_hwnd).await;
        let inserted = self.insert_at_target(&text, restored).await;

        let extra_llm_ms = if text == pick.tnl_text {
            0
        } else {
            pick.polish_elapsed_ms
                .unwrap_or_else(|| pick.started_at.elapsed().as_millis() as u64)
        };
        let llm_time_ms = Some(pick.candidate_llm_time_ms.unwrap_or(0) + extra_llm_ms);
        let original_text = if text != pick.tnl_text {
            Some(pick.tnl_text.clone())
        } else if pick.tnl_changed || pick.candidate_changed {
            Some(pick.asr_text.clone())
        } else {
            None
        };

        if inserted {
            if let Some(hwnd) = restored {
                self.start_learning_for_text(text.clone(), hwnd);
            }
        }
        self.record_usage_stats(pick.recording_ms, recognized_char_count(&text));
        let result = TranscriptionResult {
            text,
            original_text,
            selected_text: None,
            asr_time_ms: pick.asr_time_ms,
            llm_time_ms,
            total_time_ms: pick.asr_time_ms + llm_time_ms.unwrap_or(0),
            mode: Some("normal".to_string()),
            inserted: Some(inserted),
            tnl_diagnostics: pick.tnl_diagnostics,
        };
        self.events.emit(AppEvent::TranscriptionComplete(result));
        *self.selection.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.finish_processing(pick.generation);
        Ok(())
    }

    /// Overlay Esc / dismissal: dismiss selection or cancel current recording.
    pub fn dismiss_overlay(&self) {
        let had_selection = {
            let mut sel = self.selection.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ctx) = sel.take() {
                self.cancel_generation
                    .store(ctx.generation, Ordering::Release);
                true
            } else {
                false
            }
        };
        if had_selection {
            self.events.emit(AppEvent::OverlayHide);
            self.events.emit(AppEvent::TranscriptionCancelled);
            return;
        }
        if self.phase() == Phase::Recording {
            self.cancel_current(true);
        } else {
            self.events.emit(AppEvent::OverlayHide);
        }
    }

    pub fn hide_overlay(&self) {
        self.events.emit(AppEvent::OverlayHide);
    }
}

fn combine_times(first: Option<u64>, second: Option<u64>) -> Option<u64> {
    match (first, second) {
        (Some(a), Some(b)) => Some(a + b),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn recognized_char_count(text: &str) -> u64 {
    text.chars().filter(|c| !c.is_whitespace()).count() as u64
}

