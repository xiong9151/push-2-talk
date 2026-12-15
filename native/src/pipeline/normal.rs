// 普通模式处理管道
//
// 处理流程：ASR结果 → TNL 规范化 → 候选仲裁 → 可选 LLM 润色
//
// 重写后管道只负责"文本变换"本身（prepare + polish），不再执行插入、隐藏窗口、
// 学习观察等副作用；多预设渐进式结果由编排层（app::dictation）负责。

use anyhow::Result;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::types::{PipelineResult, TranscriptionMode, TranscriptionResultItem};
use crate::config::{LlmConfig, LlmPreset};
use crate::events::{AppEvent, EventBus};
use crate::llm_post_processor::LlmPostProcessor;
use crate::tnl::{TnlCandidateDecision, TnlDiagnostics, TnlEngine};

const CANDIDATE_ARBITRATION_TIMEOUT_MS: u64 = 800;

/// 经过 TNL / 候选仲裁后的准备结果
#[derive(Debug, Clone)]
pub struct PreparedText {
    pub asr_text: String,
    pub text: String,
    pub tnl_changed: bool,
    pub candidate_changed: bool,
    pub tnl_diagnostics: Option<TnlDiagnostics>,
    pub candidate_llm_time_ms: Option<u64>,
}

/// 单次 LLM 处理结果
pub struct PolishSingleOutcome {
    pub primary_text: String,
    pub items: Vec<TranscriptionResultItem>,
    pub primary_preset_name: Option<String>,
    pub llm_time_ms: Option<u64>,
    /// 是否实际调用了 LLM（无论成功与否）
    pub attempted: bool,
    /// 是否有成功的润色结果
    pub succeeded: bool,
}

/// TNL 规范化 + 可选候选仲裁
pub async fn prepare_text(
    post_processor: Option<&LlmPostProcessor>,
    dictionary: Vec<String>,
    enable_dictionary_enhancement: bool,
    tnl_enabled: bool,
    asr_text: String,
) -> PreparedText {
    // 1. TNL 技术规范化
    let (text, tnl_changed, tnl_diagnostics) = if tnl_enabled {
        let engine = TnlEngine::new(dictionary.clone());
        let tnl_result = engine.normalize(&asr_text);
        if tnl_result.changed {
            tracing::info!(
                "NormalPipeline: TNL 规范化: {} → {} (耗时: {}us, 替换: {})",
                asr_text,
                tnl_result.text,
                tnl_result.elapsed_us,
                tnl_result.applied.len()
            );
        }
        (tnl_result.text, tnl_result.changed, tnl_result.diagnostics)
    } else {
        (asr_text.clone(), false, None)
    };

    // 2. 候选仲裁（可选）
    let pre_arbitration_text = text.clone();
    let (text, tnl_diagnostics, candidate_llm_time_ms) = maybe_arbitrate_candidates(
        post_processor.cloned(),
        enable_dictionary_enhancement,
        text,
        tnl_diagnostics,
    )
    .await;
    let candidate_changed = text != pre_arbitration_text;

    PreparedText {
        asr_text,
        text,
        tnl_changed,
        candidate_changed,
        tnl_diagnostics,
        candidate_llm_time_ms,
    }
}

async fn maybe_arbitrate_candidates(
    processor: Option<LlmPostProcessor>,
    enable_dictionary_enhancement: bool,
    text: String,
    diagnostics: Option<TnlDiagnostics>,
) -> (String, Option<TnlDiagnostics>, Option<u64>) {
    let Some(mut diagnostics) = diagnostics else {
        return (text, None, None);
    };
    if !diagnostics.has_pending_llm() {
        return (text, Some(diagnostics), None);
    }
    if !enable_dictionary_enhancement {
        diagnostics.mark_pending_skipped(
            TnlCandidateDecision::SkippedDisabled,
            "dictionary_enhancement_disabled",
            None,
        );
        return (text, Some(diagnostics), None);
    }
    let Some(processor) = processor else {
        diagnostics.mark_pending_skipped(
            TnlCandidateDecision::SkippedNoProcessor,
            "llm_not_configured",
            None,
        );
        return (text, Some(diagnostics), None);
    };

    let fallback_diagnostics = diagnostics.clone();
    let arbitration = tokio::time::timeout(
        Duration::from_millis(CANDIDATE_ARBITRATION_TIMEOUT_MS),
        processor.arbitrate_tnl_candidates(&text, diagnostics),
    )
    .await;
    match arbitration {
        Ok(Ok(result)) => (result.text, Some(result.diagnostics), Some(result.elapsed_ms)),
        Ok(Err(_)) => {
            let mut d = fallback_diagnostics;
            d.mark_pending_skipped(TnlCandidateDecision::SkippedError, "arbitration_error", None);
            (text, Some(d), None)
        }
        Err(_) => {
            let mut d = fallback_diagnostics;
            d.mark_pending_skipped(
                TnlCandidateDecision::SkippedTimeout,
                "arbitration_timeout",
                Some(CANDIDATE_ARBITRATION_TIMEOUT_MS),
            );
            (text, Some(d), Some(CANDIDATE_ARBITRATION_TIMEOUT_MS))
        }
    }
}

/// 单次 LLM 润色（当前激活预设），无多预设并行。
pub async fn polish_single(
    events: &EventBus,
    processor: &LlmPostProcessor,
    text: &str,
    dictionary: &[String],
    enable_post_process: bool,
    enable_dictionary_enhancement: bool,
    llm_config: Option<&LlmConfig>,
) -> PolishSingleOutcome {
    events.emit(AppEvent::PostProcessing("polishing"));
    let wall_start = Instant::now();

    let presets: Vec<LlmPreset> = llm_config
        .map(|c| c.presets.clone())
        .unwrap_or_default();
    let active_id = llm_config
        .map(|c| c.active_preset_id.as_str())
        .unwrap_or("");
    let active = presets
        .iter()
        .find(|p| p.id == active_id)
        .or_else(|| presets.first());

    let result = match active {
        Some(preset) => {
            processor
                .polish_with_preset(
                    text,
                    dictionary,
                    enable_post_process,
                    enable_dictionary_enhancement,
                    preset,
                )
                .await
        }
        None => {
            processor
                .polish_transcript(
                    text,
                    dictionary,
                    enable_post_process,
                    enable_dictionary_enhancement,
                )
                .await
        }
    };

    match result {
        Ok(polished) if !polished.trim().is_empty() => {
            let label = active
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "处理结果".to_string());
            let item_id = active
                .map(|p| format!("preset-{}", p.id))
                .unwrap_or_else(|| "default".to_string());
            PolishSingleOutcome {
                primary_text: polished.clone(),
                items: vec![TranscriptionResultItem {
                    id: item_id,
                    label,
                    text: polished,
                }],
                primary_preset_name: active.map(|p| p.name.clone()),
                llm_time_ms: Some(wall_start.elapsed().as_millis() as u64),
                attempted: true,
                succeeded: true,
            }
        }
        Ok(_) => {
            tracing::warn!("LLM 后处理返回空文本，使用原文");
            events.emit(AppEvent::PolishingFailed(
                "润色返回空结果，已显示原文".to_string(),
            ));
            PolishSingleOutcome {
                primary_text: text.to_string(),
                items: Vec::new(),
                primary_preset_name: None,
                llm_time_ms: Some(wall_start.elapsed().as_millis() as u64),
                attempted: true,
                succeeded: false,
            }
        }
        Err(e) => {
            tracing::warn!("LLM 后处理失败，使用原文: {}", e);
            events.emit(AppEvent::PolishingFailed(
                "润色服务暂时不可用，已显示原文".to_string(),
            ));
            PolishSingleOutcome {
                primary_text: text.to_string(),
                items: Vec::new(),
                primary_preset_name: None,
                llm_time_ms: Some(wall_start.elapsed().as_millis() as u64),
                attempted: true,
                succeeded: false,
            }
        }
    }
}

/// 普通模式处理管道输入参数
pub struct NormalPipelineParams<'a> {
    pub events: &'a EventBus,
    pub post_processor: Option<LlmPostProcessor>,
    pub enable_post_process: bool,
    pub dictionary: Vec<String>,
    pub enable_dictionary_enhancement: bool,
    pub asr_result: Result<String>,
    pub asr_time_ms: u64,
    pub tnl_enabled: bool,
    pub llm_config: Option<&'a LlmConfig>,
    pub enable_result_selection: bool,
    pub cancel_gen: Arc<AtomicU64>,
    pub gen_counter: Arc<AtomicU64>,
    pub preset_gen: u64,
}

/// 普通模式处理管道输出
pub struct NormalPipelineOutput {
    pub result: PipelineResult,
    pub items: Vec<TranscriptionResultItem>,
    pub show_selection: bool,
    pub primary_preset_name: Option<String>,
}

/// 普通模式处理管道（单结果路径的便捷封装；多结果选择由编排层处理）
pub struct NormalPipeline;

impl NormalPipeline {
    pub fn new() -> Self {
        Self
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn process(&self, p: NormalPipelineParams<'_>) -> Result<NormalPipelineOutput> {
        let NormalPipelineParams {
            events,
            post_processor,
            enable_post_process,
            dictionary,
            enable_dictionary_enhancement,
            asr_result,
            asr_time_ms,
            tnl_enabled,
            llm_config,
            enable_result_selection: _,
            cancel_gen: _,
            gen_counter: _,
            preset_gen: _,
        } = p;

        let asr_text = asr_result?;
        if asr_text.trim().is_empty() {
            anyhow::bail!("未识别到有效语音");
        }
        let prepared = prepare_text(
            post_processor.as_ref(),
            dictionary.clone(),
            enable_dictionary_enhancement,
            tnl_enabled,
            asr_text,
        )
        .await;

        let llm_wanted = enable_post_process || enable_dictionary_enhancement;
        let (primary_text, polish_items, primary_preset_name, polish_llm_ms) =
            match (llm_wanted, post_processor) {
                (true, Some(processor)) => {
                    let out = polish_single(
                        events,
                        &processor,
                        &prepared.text,
                        &dictionary,
                        enable_post_process,
                        enable_dictionary_enhancement,
                        llm_config,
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

        let history_original = if primary_text != prepared.text {
            Some(prepared.text.clone())
        } else if prepared.tnl_changed || prepared.candidate_changed {
            Some(prepared.asr_text.clone())
        } else {
            None
        };
        let mut items = vec![TranscriptionResultItem {
            id: "original".to_string(),
            label: "原始文本".to_string(),
            text: prepared.text.clone(),
        }];
        items.extend(polish_items);

        let llm_time_ms = match (prepared.candidate_llm_time_ms, polish_llm_ms) {
            (Some(a), Some(b)) => Some(a + b),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let mut result = PipelineResult::success(
            primary_text,
            history_original,
            None,
            asr_time_ms,
            llm_time_ms,
            TranscriptionMode::Normal,
            false,
        );
        result.tnl_diagnostics = prepared.tnl_diagnostics;
        Ok(NormalPipelineOutput {
            result,
            items,
            show_selection: false,
            primary_preset_name,
        })
    }
}

impl Default for NormalPipeline {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pipeline_creation() {
        let _pipeline = NormalPipeline::new();
    }
}