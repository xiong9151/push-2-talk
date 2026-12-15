//! Shared data types used across the backend, pipelines and the UI.
//! These replace the old `lib.rs`-private structs and Tauri JSON payloads.

use serde::{Deserialize, Serialize};

use crate::tnl::TnlDiagnostics;

/// 对话提示词模式（首轮锁定，追问不变）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptMode {
    /// 问答模式（无选中文本时使用）
    QA,
    /// 文本处理模式（有选中文本时使用）
    TextProcessing,
}

/// 单轮对话记录
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationTurn {
    pub user_instruction: String,
    pub selected_text: Option<String>,
    pub assistant_response: String,
    pub asr_time_ms: u64,
    pub llm_time_ms: u64,
}

// ================== 多轮对话事件 Payload ==================

/// 单轮对话的前端 payload
#[derive(Debug, Clone, Serialize)]
pub struct ConversationTurnPayload {
    pub user_instruction: String,
    pub selected_text: Option<String>,
    pub has_selection: bool,
    pub assistant_response: String,
    pub asr_time_ms: u64,
    pub llm_time_ms: u64,
}

impl From<&ConversationTurn> for ConversationTurnPayload {
    fn from(t: &ConversationTurn) -> Self {
        Self {
            user_instruction: t.user_instruction.clone(),
            selected_text: t.selected_text.clone(),
            has_selection: t.selected_text.is_some(),
            assistant_response: t.assistant_response.clone(),
            asr_time_ms: t.asr_time_ms,
            llm_time_ms: t.llm_time_ms,
        }
    }
}

/// 完整会话状态 payload（用于 pull 模式）
#[derive(Debug, Clone, Serialize)]
pub struct ConversationStatePayload {
    pub session_id: String,
    pub turns: Vec<ConversationTurnPayload>,
}

/// 追问录音完成后立即发出（前端显示用户消息 + loading）
#[derive(Debug, Clone, Serialize)]
pub struct TurnPendingPayload {
    pub user_instruction: String,
    pub selected_text: Option<String>,
    pub has_selection: bool,
}

/// 一轮完成事件 payload
#[derive(Debug, Clone, Serialize)]
pub struct TurnCompletePayload {
    pub session_id: String,
    pub turn: ConversationTurnPayload,
    pub is_followup: bool,
}

/// LLM 调用失败事件 payload
#[derive(Debug, Clone, Serialize)]
pub struct TurnErrorPayload {
    pub session_id: String,
    pub error_message: String,
}

/// 转录完成事件的 payload
#[derive(Debug, Clone, Serialize)]
pub struct TranscriptionResult {
    pub text: String,
    /// 原始 ASR 文本（仅开启 LLM 润色或 TNL 改动时有值）
    pub original_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_text: Option<String>,
    pub asr_time_ms: u64,
    pub llm_time_ms: Option<u64>,
    pub total_time_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inserted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tnl_diagnostics: Option<TnlDiagnostics>,
}

/// 多结果选择进度事件
#[derive(Debug, Clone, Serialize)]
pub struct PresetProgressEvent {
    pub index: usize,
    pub name: String,
    /// "processing" | "done" | "error" | "pending" | "cancelled"
    pub status: String,
    pub text: Option<String>,
    pub gen: Option<u64>,
}

/// 多结果选择中的单项
#[derive(Debug, Clone, Serialize)]
pub struct TranscriptionResultItem {
    pub id: String,
    pub label: String,
    pub text: String,
}