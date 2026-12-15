//! HTTP ASR dispatch, custom ASR provider requests and provider connectivity tests.
//!
//! Rewritten from the old `lib.rs` helpers:
//! - single implementation shared by production transcription and the "测试" button
//!   (old `test_custom_asr` duplicated the request/parse logic and drifted)
//! - empty transcripts are treated as failures so the fallback provider can run
//!   (user decision: "先走备用，仍然空就提示错误")
//! - custom ASR no longer returns raw response JSON as if it were transcript text
//! - respects system proxy (no forced `.no_proxy()`)

use anyhow::Result;
use serde_json::Value;

use crate::asr::{
    transcribe_doubao_sensevoice_race, transcribe_with_fallback_clients, DoubaoASRClient,
    QwenASRClient, SenseVoiceClient,
};
use crate::config::{
    normalize_chat_completions_endpoint, AppConfig, AsrProvider, CustomAsrProvider,
};
use crate::openai_client::{ChatOptions, Message, OpenAiClient, OpenAiClientConfig};

/// Transcribe WAV audio using the configured HTTP providers / fallback strategy.
pub async fn transcribe_http(
    config: &AppConfig,
    qwen: Option<QwenASRClient>,
    doubao: Option<DoubaoASRClient>,
    sensevoice: Option<SenseVoiceClient>,
    audio_data: &[u8],
) -> Result<String> {
    let active = config.asr_config.selection.active_provider.clone();
    let enable_fallback = config.asr_config.selection.enable_fallback;
    let fallback = if enable_fallback {
        config.asr_config.selection.fallback_provider.clone()
    } else {
        None
    };

    if enable_fallback {
        match (active.clone(), fallback.clone()) {
            (AsrProvider::Qwen, Some(AsrProvider::SiliconFlow)) => {
                if let (Some(q), Some(s)) = (&qwen, &sensevoice) {
                    tracing::info!("HTTP: 使用千问+SenseVoice并行竞速");
                    let res =
                        transcribe_with_fallback_clients(q.clone(), s.clone(), audio_data.to_vec())
                            .await;
                    return ensure_non_empty(res);
                }
            }
            (AsrProvider::Doubao, Some(AsrProvider::SiliconFlow)) => {
                if let (Some(d), Some(s)) = (&doubao, &sensevoice) {
                    tracing::info!("HTTP: 使用豆包+SenseVoice并行竞速");
                    let res =
                        transcribe_doubao_sensevoice_race(d.clone(), s.clone(), audio_data.to_vec())
                            .await;
                    return ensure_non_empty(res);
                }
            }
            _ => {}
        }
    }

    let primary = transcribe_provider(
        &active,
        config,
        false,
        qwen.as_ref(),
        doubao.as_ref(),
        sensevoice.as_ref(),
        audio_data,
    )
    .await;
    let primary = ensure_non_empty(primary);

    if primary.is_ok() || !enable_fallback {
        return primary;
    }

    let Some(fb) = fallback else {
        return primary;
    };
    tracing::warn!(
        "HTTP: 主提供商 {:?} 失败/为空 ({}), 尝试备用 {:?}",
        active,
        primary.as_ref().err().map(|e| e.to_string()).unwrap_or_default(),
        fb
    );
    let fallback_res = transcribe_provider(
        &fb,
        config,
        true,
        qwen.as_ref(),
        doubao.as_ref(),
        sensevoice.as_ref(),
        audio_data,
    )
    .await;
    let fallback_res = ensure_non_empty(fallback_res);
    match (primary, fallback_res) {
        (_, Ok(text)) => Ok(text),
        (Ok(text), _) => Ok(text),
        (Err(primary_err), Err(fallback_err)) => Err(anyhow::anyhow!(
            "主提供商失败: {}；备用提供商失败: {}",
            primary_err,
            fallback_err
        )),
    }
}

fn ensure_non_empty(result: Result<String>) -> Result<String> {
    match result {
        Ok(text) if text.trim().is_empty() => Err(anyhow::anyhow!("未识别到有效语音")),
        other => other,
    }
}

#[allow(clippy::too_many_arguments)]
async fn transcribe_provider(
    provider: &AsrProvider,
    config: &AppConfig,
    is_fallback: bool,
    qwen: Option<&QwenASRClient>,
    doubao: Option<&DoubaoASRClient>,
    sensevoice: Option<&SenseVoiceClient>,
    audio_data: &[u8],
) -> Result<String> {
    match provider {
        AsrProvider::Qwen => match qwen {
            Some(c) => {
                tracing::info!("HTTP: 使用千问 ASR");
                c.transcribe_bytes(audio_data).await
            }
            None => Err(anyhow::anyhow!("千问客户端未初始化")),
        },
        AsrProvider::Doubao => match doubao {
            Some(c) => {
                tracing::info!("HTTP: 使用豆包 ASR");
                c.transcribe_bytes(audio_data).await
            }
            None => Err(anyhow::anyhow!("豆包客户端未初始化")),
        },
        AsrProvider::SiliconFlow => match sensevoice {
            Some(c) => {
                tracing::info!("HTTP: 使用 SenseVoice ASR");
                c.transcribe_bytes(audio_data).await
            }
            None => Err(anyhow::anyhow!("SenseVoice 客户端未初始化")),
        },
        AsrProvider::DoubaoIme => {
            // Doubao IME has no HTTP mode: use the first available HTTP client.
            tracing::info!("HTTP: DoubaoIme 不支持 HTTP，回退到可用的 HTTP 提供商");
            if let Some(c) = qwen {
                c.transcribe_bytes(audio_data).await
            } else if let Some(c) = doubao {
                c.transcribe_bytes(audio_data).await
            } else if let Some(c) = sensevoice {
                c.transcribe_bytes(audio_data).await
            } else {
                Err(anyhow::anyhow!(
                    "豆包输入法不支持 HTTP 模式，且没有可用的 HTTP 提供商"
                ))
            }
        }
        AsrProvider::Custom => {
            let custom_name = if is_fallback {
                config.asr_config.selection.fallback_custom_asr_name.clone()
            } else {
                config.asr_config.selection.active_custom_asr_name.clone()
            };
            let name = custom_name.trim().to_string();
            if name.is_empty() {
                return Err(anyhow::anyhow!("未选择自定义 ASR 提供商"));
            }
            let provider = config
                .custom_asr_providers
                .iter()
                .find(|p| p.enabled && p.name == name)
                .ok_or_else(|| anyhow::anyhow!("未找到已启用的自定义 ASR 提供商 '{}'", name))?;
            tracing::info!("HTTP: 使用自定义 ASR: {}", provider.name);
            transcribe_with_custom_asr(provider, audio_data).await
        }
    }
}

/// Single shared implementation for custom OpenAI-compatible ASR providers
/// (HTTP + configured sample_rate / response_format, see asr::custom).
pub async fn transcribe_with_custom_asr(
    config: &CustomAsrProvider,
    audio_data: &[u8],
) -> Result<String> {
    crate::asr::custom::transcribe_http(config, audio_data).await
}

/// Extract transcript text from known OpenAI-like / generic ASR response shapes.
pub fn extract_custom_asr_text(value: &Value) -> Option<String> {
    crate::asr::custom::extract_custom_asr_text(value)
}

/// Test a custom ASR provider using the bundled test audio (shares production code).
pub async fn test_custom_asr(config: &CustomAsrProvider) -> Result<String, String> {
    const TEST_AUDIO: &[u8] = include_bytes!("../../resources/test_asr.wav");
    transcribe_with_custom_asr(config, TEST_AUDIO)
        .await
        .map_err(|e| e.to_string())
}

/// Test an LLM provider endpoint / key / model.
pub async fn test_llm_provider(
    endpoint: String,
    api_key: String,
    model: String,
    reasoning_effort: Option<String>,
    extra_body: Option<String>,
) -> Result<String, String> {
    let resolved_endpoint = normalize_chat_completions_endpoint(&endpoint);
    if resolved_endpoint.trim().is_empty() {
        return Err("Endpoint 不能为空".to_string());
    }
    if api_key.trim().is_empty() {
        return Err("API Key 不能为空".to_string());
    }
    if model.trim().is_empty() {
        return Err("Model 不能为空".to_string());
    }

    let client = OpenAiClient::new(
        OpenAiClientConfig::new(resolved_endpoint, api_key, model)
            .with_reasoning_effort(reasoning_effort)
            .with_extra_body(extra_body)
            .with_timeout_secs(30),
    );
    let messages = vec![
        Message::system("You are a connectivity test. Reply with: OK"),
        Message::user("OK"),
    ];
    client
        .chat(
            &messages,
            ChatOptions {
                max_tokens: 4,
                temperature: 0.0,
            },
        )
        .await
        .map(|s| s.trim().to_string())
        .map_err(|e| format!("测试请求失败: {e}"))
}