//! AI assistant mode: new conversations, follow-up turns (voice and text),
//! conversation result panel actions.
//!
//! Unified insertion: like dictation, assistant output is inserted with
//! Win32 SendInput Unicode (never overwrites the user's clipboard). On focus
//! restore failure the text is copied to the clipboard instead.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::app::Core;
use crate::assistant_processor::format_conversation_for_copy;
use crate::clipboard_manager;
use crate::events::AppEvent;
use crate::types::{
    ConversationStatePayload, ConversationTurn, ConversationTurnPayload, PromptMode,
    TranscriptionResult, TurnCompletePayload, TurnErrorPayload, TurnPendingPayload,
};
use crate::win32_input;

/// RAII guard clearing `assistant_processing` even on panic/early return.
struct AssistantGuard<'a>(&'a std::sync::atomic::AtomicBool);
impl Drop for AssistantGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl Core {
    pub(crate) async fn handle_assistant_asr(
        self: &Arc<Self>,
        gen: u64,
        asr_result: Result<String>,
        asr_time_ms: u64,
        target_hwnd: Option<isize>,
        selected_text: Option<String>,
        recording_ms: u64,
    ) {
        if self
            .assistant_processing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            tracing::warn!("AI 助手: 已有处理在进行中，忽略并行触发");
            self.events.emit(AppEvent::OverlayHide);
            self.finish_processing(gen);
            return;
        }
        let _guard = AssistantGuard(&self.assistant_processing);

        let raw_text = match asr_result {
            Ok(t) if !t.trim().is_empty() => t,
            Ok(_) => {
                self.events
                    .emit(AppEvent::Error("AI 助手处理失败: 未识别到有效语音".to_string()));
                self.events.emit(AppEvent::OverlayHide);
                self.finish_processing(gen);
                return;
            }
            Err(e) => {
                let msg = e.to_string();
                if msg.contains("录音过短或无声音")
                    || msg.contains("音频数据为空")
                    || msg.contains("没有录制到音频数据")
                {
                    self.events.emit(AppEvent::OverlayHide);
                    self.events.emit(AppEvent::TranscriptionCancelled);
                    self.finish_processing(gen);
                } else {
                    self.events.emit(AppEvent::Error(
                        crate::app::sanitize_error_text(&format!("AI 助手处理失败: {}", msg)),
                    ));
                    self.events.emit(AppEvent::OverlayHide);
                    self.finish_processing(gen);
                }
                return;
            }
        };

        let (processor, dict_words, tnl_enabled) = {
            let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            (
                rt.assistant_processor.clone(),
                rt.dictionary_words.clone(),
                rt.tnl_enabled,
            )
        };
        let Some(processor) = processor else {
            self.events.emit(AppEvent::Error(
                "AI 助手模式需要配置 LLM，请先在设置中配置 AI 助手 API".to_string(),
            ));
            self.events.emit(AppEvent::OverlayHide);
            self.finish_processing(gen);
            return;
        };

        // TNL normalization of the instruction
        let instruction = if tnl_enabled {
            let engine = crate::tnl::TnlEngine::new(dict_words);
            let r = engine.normalize(&raw_text);
            if r.changed {
                tracing::info!("AI助手 TNL: {} → {}", raw_text, r.text);
            }
            r.text
        } else {
            raw_text
        };

        self.events.emit(AppEvent::OverlayHide);
        self.record_usage_stats(recording_ms, recognized_char_count(&instruction));

        let session_snapshot = {
            let lock = self.conversation.lock().unwrap_or_else(|e| e.into_inner());
            lock.as_ref()
                .map(|s| (s.id.clone(), s.turns.clone(), s.system_prompt_mode.clone()))
        };

        if let Some((session_id, history, prompt_mode)) = session_snapshot {
            // ===== follow-up path =====
            self.events
                .emit(AppEvent::AssistantTurnPending(TurnPendingPayload {
                    user_instruction: instruction.clone(),
                    selected_text: selected_text.clone(),
                    has_selection: selected_text.is_some(),
                }));
            self.events.emit(AppEvent::PostProcessing("assistant"));
            let llm_start = Instant::now();
            let result = processor
                .process_followup(
                    &history,
                    &instruction,
                    selected_text.as_deref(),
                    &prompt_mode,
                )
                .await;
            let llm_time_ms = llm_start.elapsed().as_millis() as u64;
            match result {
                Ok(response) => {
                    let turn = ConversationTurn {
                        user_instruction: instruction,
                        selected_text: selected_text.clone(),
                        assistant_response: response,
                        asr_time_ms,
                        llm_time_ms,
                    };
                    let still_alive = {
                        let mut lock = self.conversation.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(ref mut session) = *lock {
                            if session.id == session_id {
                                session.turns.push(turn.clone());
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    };
                    if !still_alive {
                        tracing::warn!("AI 助手: 追问完成但会话已关闭，丢弃结果");
                    } else {
                        self.events
                            .emit(AppEvent::AssistantTurnComplete(TurnCompletePayload {
                                session_id,
                                turn: ConversationTurnPayload::from(&turn),
                                is_followup: true,
                            }));
                    }
                }
                Err(e) => {
                    tracing::error!("AI 助手追问失败: {}", e);
                    self.events
                        .emit(AppEvent::AssistantTurnError(TurnErrorPayload {
                            session_id,
                            error_message: crate::app::sanitize_error_text(&e.to_string()),
                        }));
                }
            }
        } else {
            // ===== new conversation path =====
            let prompt_mode = if selected_text.is_some() {
                PromptMode::TextProcessing
            } else {
                PromptMode::QA
            };
            self.events.emit(AppEvent::PostProcessing("assistant"));
            let llm_start = Instant::now();
            let result = match selected_text.as_deref() {
                Some(ctx) if !ctx.trim().is_empty() => {
                    processor.process_with_context(&instruction, ctx).await
                }
                _ => processor.process(&instruction).await,
            };
            let llm_time_ms = llm_start.elapsed().as_millis() as u64;
            match result {
                Ok(response) => {
                    let turn = ConversationTurn {
                        user_instruction: instruction,
                        selected_text,
                        assistant_response: response,
                        asr_time_ms,
                        llm_time_ms,
                    };
                    let session_id = uuid::Uuid::new_v4().to_string();
                    let old_session = {
                        let mut lock =
                            self.conversation.lock().unwrap_or_else(|e| e.into_inner());
                        let old = lock.take();
                        *lock = Some(super::ConversationSession {
                            id: session_id.clone(),
                            turns: vec![turn.clone()],
                            system_prompt_mode: prompt_mode,
                            target_hwnd,
                            created_at: Instant::now(),
                        });
                        old
                    };
                    if let Some(old) = old_session {
                        tracing::warn!("AI 助手: 新会话覆盖了旧会话 (id={})", old.id);
                        self.emit_conversation_history(&old, false);
                    }
                    self.events
                        .emit(AppEvent::AssistantTurnComplete(TurnCompletePayload {
                            session_id,
                            turn: ConversationTurnPayload::from(&turn),
                            is_followup: false,
                        }));
                }
                Err(e) => {
                    tracing::error!("AI 助手处理失败: {}", e);
                    self.events.emit(AppEvent::Error(
                        crate::app::sanitize_error_text(&format!("AI 助手处理失败: {}", e)),
                    ));
                }
            }
        }
        self.finish_processing(gen);
    }

    fn emit_conversation_history(&self, session: &super::ConversationSession, inserted: bool) {
        if session.turns.is_empty() {
            return;
        }
        let formatted = format_conversation_for_copy(&session.turns);
        let total_asr: u64 = session.turns.iter().map(|t| t.asr_time_ms).sum();
        let total_llm: u64 = session.turns.iter().map(|t| t.llm_time_ms).sum();
        let first = &session.turns[0];
        let result = TranscriptionResult {
            text: formatted,
            original_text: Some(first.user_instruction.clone()),
            selected_text: first.selected_text.clone(),
            asr_time_ms: total_asr,
            llm_time_ms: Some(total_llm),
            total_time_ms: total_asr + total_llm,
            mode: Some("assistant".to_string()),
            inserted: Some(inserted),
            tnl_diagnostics: None,
        };
        self.events.emit(AppEvent::TranscriptionComplete(result));
    }

    // ==================== result panel commands ====================

    pub fn get_conversation_state(&self) -> Option<ConversationStatePayload> {
        let lock = self.conversation.lock().unwrap_or_else(|e| e.into_inner());
        lock.as_ref().map(|session| ConversationStatePayload {
            session_id: session.id.clone(),
            turns: session
                .turns
                .iter()
                .map(ConversationTurnPayload::from)
                .collect(),
        })
    }

    pub fn copy_latest_reply(&self) -> Result<(), String> {
        let lock = self.conversation.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref session) = *lock {
            if let Some(last) = session.turns.last() {
                clipboard_manager::copy_to_clipboard(&last.assistant_response)
                    .map_err(|e| format!("复制到剪贴板失败: {}", e))?;
            }
        }
        Ok(())
    }

    pub fn copy_full_conversation(&self) -> Result<(), String> {
        let lock = self.conversation.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref session) = *lock {
            let formatted = format_conversation_for_copy(&session.turns);
            clipboard_manager::copy_to_clipboard(&formatted)
                .map_err(|e| format!("复制到剪贴板失败: {}", e))?;
        }
        Ok(())
    }

    /// Insert the latest assistant reply into the session's original target window
    /// (unified SendInput). Falls back to clipboard when the target window is gone.
    /// Ends the conversation session either way.
    pub async fn paste_latest_reply(self: &Arc<Self>) -> Result<String, String> {
        let session = {
            let mut lock = self.conversation.lock().unwrap_or_else(|e| e.into_inner());
            lock.take()
        }
        .ok_or_else(|| "无待处理的结果".to_string())?;
        let Some(result_text) = session
            .turns
            .last()
            .map(|t| t.assistant_response.clone())
        else {
            // Nothing to paste: keep the session instead of losing it.
            *self.conversation.lock().unwrap_or_else(|e| e.into_inner()) = Some(session);
            return Err("会话中无回复".to_string());
        };

        self.events.emit(AppEvent::HideResultPanel);
        if let Some(hwnd) = session
            .target_hwnd
            .filter(|h| win32_input::is_valid_insertion_target(*h))
        {
            tokio::time::sleep(Duration::from_millis(150)).await;
            let restored = if win32_input::restore_focus_with_verify(hwnd, 3) {
                tokio::time::sleep(Duration::from_millis(150)).await;
                Some(hwnd)
            } else {
                None
            };
            let inserted = self.insert_at_target(&result_text, restored).await;
            if inserted {
                if let Some(hwnd) = restored {
                    self.start_learning_for_text(result_text.clone(), hwnd);
                }
                self.emit_conversation_history(&session, true);
                return Ok("已粘贴".to_string());
            }
            // insert_at_target already copied to clipboard and emitted an error notice
            self.emit_conversation_history(&session, false);
            return Ok("原窗口已关闭或无法恢复焦点，已复制到剪贴板".to_string());
        }

        if let Err(e) = clipboard_manager::copy_to_clipboard(&result_text) {
            // Clipboard failure: restore the session so the user can retry.
            *self.conversation.lock().unwrap_or_else(|e| e.into_inner()) = Some(session);
            return Err(format!("复制到剪贴板失败: {}", e));
        }
        self.emit_conversation_history(&session, false);
        Ok("原窗口已关闭，已复制到剪贴板".to_string())
    }

    /// Dismiss the conversation (records history with inserted=false) and hide panel.
    pub fn dismiss_conversation(&self) {
        let session = {
            let mut lock = self.conversation.lock().unwrap_or_else(|e| e.into_inner());
            lock.take()
        };
        if let Some(session) = session {
            self.emit_conversation_history(&session, false);
        }
        self.events.emit(AppEvent::HideResultPanel);
        self.events.emit(AppEvent::AssistantConversationCleared);
    }

    /// Send a typed follow-up question in the result panel (skips ASR/TNL).
    pub async fn send_text_question(self: &Arc<Self>, text: String) -> Result<(), String> {
        let text = text.trim().to_string();
        if text.is_empty() {
            return Err("输入内容不能为空".to_string());
        }
        let session_snapshot = {
            let lock = self.conversation.lock().unwrap_or_else(|e| e.into_inner());
            lock.as_ref()
                .map(|s| (s.id.clone(), s.turns.clone(), s.system_prompt_mode.clone()))
        }
        .ok_or_else(|| "当前没有活跃的对话会话".to_string())?;
        let (session_id, history, prompt_mode) = session_snapshot;

        let processor = {
            let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            rt.assistant_processor.clone()
        }
        .ok_or_else(|| "AI 助手未配置".to_string())?;

        if self
            .assistant_processing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("正在处理中，请稍候".to_string());
        }
        let _guard = AssistantGuard(&self.assistant_processing);

        self.events
            .emit(AppEvent::AssistantTurnPending(TurnPendingPayload {
                user_instruction: text.clone(),
                selected_text: None,
                has_selection: false,
            }));
        let llm_start = Instant::now();
        let result = processor
            .process_followup(&history, &text, None, &prompt_mode)
            .await;
        let llm_time_ms = llm_start.elapsed().as_millis() as u64;

        match result {
            Ok(response) => {
                let turn = ConversationTurn {
                    user_instruction: text,
                    selected_text: None,
                    assistant_response: response,
                    asr_time_ms: 0,
                    llm_time_ms,
                };
                let still_alive = {
                    let mut lock = self.conversation.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(ref mut session) = *lock {
                        if session.id == session_id {
                            session.turns.push(turn.clone());
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if still_alive {
                    self.events
                        .emit(AppEvent::AssistantTurnComplete(TurnCompletePayload {
                            session_id,
                            turn: ConversationTurnPayload::from(&turn),
                            is_followup: true,
                        }));
                }
            }
            Err(e) => {
                tracing::error!("AI 助手文本追问失败: {}", e);
                self.events
                    .emit(AppEvent::AssistantTurnError(TurnErrorPayload {
                        session_id,
                        error_message: crate::app::sanitize_error_text(&e.to_string()),
                    }));
            }
        }
        Ok(())
    }
}

fn recognized_char_count(text: &str) -> u64 {
    text.chars().filter(|c| !c.is_whitespace()).count() as u64
}