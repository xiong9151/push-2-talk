//! Custom ASR provider implementation (HTTP + OpenAI-Realtime-style WebSocket).
//!
//! Rewrite of the old inline `transcribe_with_custom_asr` in `lib.rs`:
//! - `sample_rate` is honored (WAV audio is resampled to the configured rate)
//! - `response_format` controls response parsing (json / verbose_json / text / srt / vtt)
//! - `modes` is honored: HTTP requests and a Realtime WebSocket client are both implemented
//! - auth_type (api-key / bearer / custom_header) and custom_config JSON merging are shared
//!   by both transports and by the "测试" button.

use anyhow::{anyhow, bail, Result};
use base64::{engine::general_purpose, Engine as _};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, http, Message},
    MaybeTlsStream, WebSocketStream,
};
use tokio::time::timeout;

use crate::config::{CustomAsrAuthType, CustomAsrMode, CustomAsrProvider};

const REALTIME_RESULT_TIMEOUT_SECS: u64 = 15;

// ============================================================================
// Response parsing
// ============================================================================

/// Extract transcript text from common JSON response shapes.
pub fn extract_custom_asr_text(value: &Value) -> Option<String> {
    let candidates = [
        value.pointer("/choices/0/message/content"),
        value.pointer("/choices/0/delta/content"),
        value.pointer("/text"),
        value.pointer("/result/text"),
        value.pointer("/data/text"),
    ];
    for c in candidates {
        if let Some(s) = c.and_then(|v| v.as_str()) {
            if !s.is_empty() {
                return Some(s.to_string());
            }
        }
    }
    // verbose_json / Whisper-style segments
    if let Some(segments) = value.get("segments").and_then(|v| v.as_array()) {
        let joined: String = segments
            .iter()
            .filter_map(|seg| seg.get("text").and_then(|v| v.as_str()))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !joined.is_empty() {
            return Some(joined);
        }
    }
    None
}

fn parse_subtitle_text(body: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    for raw_line in body.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.eq_ignore_ascii_case("WEBVTT") || line.starts_with("NOTE") {
            continue;
        }
        if line.contains("-->") {
            continue;
        }
        if line.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        parts.push(line.to_string());
    }
    parts.join(" ")
}

/// Parse a custom ASR response body according to `response_format`.
pub fn parse_custom_asr_response(body: &str, response_format: &str) -> Result<String> {
    let fmt = response_format.trim().to_ascii_lowercase();
    match fmt.as_str() {
        "text" | "plain" => {
            let t = body.trim();
            if t.is_empty() {
                bail!("未识别到有效语音");
            }
            Ok(t.to_string())
        }
        "srt" | "vtt" => {
            let t = parse_subtitle_text(body);
            if t.is_empty() {
                bail!("未识别到有效语音");
            }
            Ok(t)
        }
        "json" | "verbose_json" | "" => {
            let value: Value = serde_json::from_str(body)
                .map_err(|e| anyhow!("解析响应 JSON 失败: {}", e))?;
            extract_custom_asr_text(&value)
                .ok_or_else(|| anyhow!("无法从响应中提取文本，请检查响应格式设置"))
        }
        other => bail!("不支持的响应格式: {}", other),
    }
}

// ============================================================================
// Audio resampling
// ============================================================================

/// Resample 16-bit mono WAV bytes to `target_rate` (linear interpolation).
/// Returns the original bytes when the rate already matches or target_rate == 0.
pub fn resample_wav_linear(wav: &[u8], target_rate: u32) -> Result<Vec<u8>> {
    if target_rate == 0 {
        return Ok(wav.to_vec());
    }
    let mut reader = hound::WavReader::new(std::io::Cursor::new(wav))?;
    let spec = reader.spec();
    if spec.sample_rate == target_rate {
        return Ok(wav.to_vec());
    }

    let channels = spec.channels.max(1) as usize;
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Int => {
            let scale = match spec.bits_per_sample {
                16 => 32768.0_f32,
                24 => 8_388_608.0_f32,
                32 => 2_147_483_648.0_f32,
                bits => (1u64 << (bits.saturating_sub(1).min(30))) as f32,
            };
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 / scale))
                .collect::<std::result::Result<Vec<_>, _>>()?
        }
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<std::result::Result<Vec<_>, _>>()?,
    };

    let mono: Vec<f32> = if channels == 1 {
        samples
    } else {
        samples
            .chunks(channels)
            .map(|frame| frame.iter().sum::<f32>() / channels as f32)
            .collect()
    };
    if mono.is_empty() {
        bail!("音频数据为空");
    }

    let ratio = spec.sample_rate as f64 / target_rate as f64;
    let out_len = ((mono.len() as f64) / ratio).round().max(1.0) as usize;
    let mut resampled = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src = i as f64 * ratio;
        let lo = src.floor() as usize;
        let hi = (lo + 1).min(mono.len().saturating_sub(1));
        let frac = src - lo as f64;
        let v = mono[lo.min(mono.len() - 1)] as f64 * (1.0 - frac) + mono[hi] as f64 * frac;
        resampled.push(v.clamp(-1.0, 1.0) as f32);
    }

    let out_spec = hound::WavSpec {
        channels: 1,
        sample_rate: target_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut out = Vec::new();
    {
        let mut writer = hound::WavWriter::new(std::io::Cursor::new(&mut out), out_spec)?;
        for sample in resampled {
            let amp = (sample * 32768.0).clamp(-32768.0, 32767.0) as i16;
            writer.write_sample(amp)?;
        }
        writer.finalize()?;
    }
    Ok(out)
}

/// Linear resampler for intra-stream PCM16 chunks (16k → configured rate).
pub fn resample_i16_linear(input: &[i16], from_rate: u32, to_rate: u32) -> Vec<i16> {
    if from_rate == to_rate || input.is_empty() {
        return input.to_vec();
    }
    let ratio = from_rate as f64 / to_rate as f64;
    let out_len = ((input.len() as f64) / ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src = i as f64 * ratio;
        let lo = src.floor() as usize;
        let hi = (lo + 1).min(input.len() - 1);
        let frac = src - lo as f64;
        let lo = lo.min(input.len() - 1);
        let v = input[lo] as f64 * (1.0 - frac) + input[hi] as f64 * frac;
        out.push(v.clamp(i16::MIN as f64, i16::MAX as f64) as i16);
    }
    out
}

// ============================================================================
// HTTP transcription
// ============================================================================

fn apply_auth_header(
    mut req: reqwest::RequestBuilder,
    config: &CustomAsrProvider,
) -> reqwest::RequestBuilder {
    req = match config.auth_type {
        CustomAsrAuthType::ApiKey => req.header("api-key", &config.api_key),
        CustomAsrAuthType::Bearer => {
            req.header("Authorization", format!("Bearer {}", config.api_key))
        }
        CustomAsrAuthType::CustomHeader => {
            let header_name = if config.auth_header_name.trim().is_empty() {
                "Authorization"
            } else {
                config.auth_header_name.trim()
            };
            req.header(header_name, &config.api_key)
        }
    };
    req
}

fn insert_auth_header_ws(
    headers: &mut http::HeaderMap,
    config: &CustomAsrProvider,
) -> Result<()> {
    let name = match config.auth_type {
        CustomAsrAuthType::ApiKey => "api-key".to_string(),
        CustomAsrAuthType::Bearer => "Authorization".to_string(),
        CustomAsrAuthType::CustomHeader => {
            if config.auth_header_name.trim().is_empty() {
                "Authorization".to_string()
            } else {
                config.auth_header_name.trim().to_string()
            }
        }
    };
    let value = match config.auth_type {
        CustomAsrAuthType::Bearer => format!("Bearer {}", config.api_key),
        _ => config.api_key.clone(),
    };
    let header_name = http::HeaderName::from_bytes(name.as_bytes())
        .map_err(|e| anyhow!("无效的自定义认证头名称 '{}': {}", name, e))?;
    let header_value = http::HeaderValue::from_str(&value)
        .map_err(|e| anyhow!("无效的认证头取值: {}", e))?;
    headers.insert(header_name, header_value);
    Ok(())
}

/// Send one HTTP transcription request to a custom ASR provider.
pub async fn transcribe_http(config: &CustomAsrProvider, audio_data: &[u8]) -> Result<String> {
    if config.endpoint.trim().is_empty() {
        bail!("自定义 ASR 端点不能为空");
    }
    if config.model_id.trim().is_empty() {
        bail!("自定义 ASR 模型 ID 不能为空");
    }
    if config.sample_rate != 0 && config.sample_rate != 16000 {
        // WAV 内部自带采样率；按配置重采样后再 base64 上传
        match resample_wav_linear(audio_data, config.sample_rate) {
            Ok(resampled) => {
                return transcribe_http_with_audio(config, &resampled).await;
            }
            Err(e) => {
                tracing::warn!(
                    "自定义 ASR: 重采样到 {}Hz 失败 ({}), 使用原始音频",
                    config.sample_rate,
                    e
                );
            }
        }
    }
    transcribe_http_with_audio(config, audio_data).await
}

async fn transcribe_http_with_audio(
    config: &CustomAsrProvider,
    audio_data: &[u8],
) -> Result<String> {
    if config
        .modes
        .iter()
        .any(|m| matches!(m, CustomAsrMode::BailianMcp))
    {
        return crate::asr::bailian_mcp::transcribe(config, audio_data).await;
    }
    if is_deepseek_asr_endpoint(&config.endpoint) {
        return transcribe_deepseek_asr_http(config, audio_data).await;
    }
    let audio_base64 = general_purpose::STANDARD.encode(audio_data);
    let mut body = serde_json::json!({
        "model": config.model_id,
        "messages": [
            {
                "role": "user",
                "content": [
                    {
                        "type": "input_audio",
                        "input_audio": {
                            "data": format!("data:audio/wav;base64,{}", audio_base64)
                        }
                    }
                ]
            }
        ],
        "asr_options": {
            "language": config.language
        }
    });
    if !config.custom_config.trim().is_empty() {
        let custom: Value = serde_json::from_str(&config.custom_config)
            .map_err(|e| anyhow!("自定义配置 JSON 解析失败: {}", e))?;
        if let Some(obj) = custom.as_object() {
            for (k, v) in obj {
                body[k] = v.clone();
            }
        }
    }

    let client = crate::asr::utils::create_http_client();
    let req = apply_auth_header(client.post(&config.endpoint).json(&body), config);
    let response = req.send().await.map_err(|e| anyhow!("请求失败: {}", e))?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|e| anyhow!("读取响应失败: {}", e))?;
    if !status.is_success() {
        bail!("API 返回错误 ({}): {}", status.as_u16(), text);
    }
    parse_custom_asr_response(&text, &config.response_format)
}

/// DeepSeek 官方语音识别接口为 `POST /v1/tools/asr`，使用 `multipart/form-data`
/// 的 `file` 字段上传音频（16-bit PCM WAV 或 Ogg Opus），不接受 Chat Completions
/// 的 `input_audio` JSON 请求体，也没有 model / language 参数。
fn is_deepseek_asr_endpoint(endpoint: &str) -> bool {
    let path = endpoint.trim().split('?').next().unwrap_or("");
    path.trim_end_matches('/')
        .to_ascii_lowercase()
        .ends_with("/tools/asr")
}

async fn transcribe_deepseek_asr_http(
    config: &CustomAsrProvider,
    audio_data: &[u8],
) -> Result<String> {
    const MAX_BYTES: usize = 8 * 1024 * 1024;
    if audio_data.len() > MAX_BYTES {
        bail!("音频文件超过 DeepSeek ASR 8 MiB 上限");
    }
    let part = reqwest::multipart::Part::bytes(audio_data.to_vec())
        .file_name("speech.wav")
        .mime_str("audio/wav")
        .map_err(|e| anyhow!("构造音频上传失败: {}", e))?;
    let form = reqwest::multipart::Form::new().part("file", part);
    let client = crate::asr::utils::create_http_client();
    let req = apply_auth_header(client.post(&config.endpoint).multipart(form), config);
    let response = req.send().await.map_err(|e| anyhow!("请求失败: {}", e))?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|e| anyhow!("读取响应失败: {}", e))?;
    if !status.is_success() {
        bail!("API 返回错误 ({}): {}", status.as_u16(), text);
    }
    parse_custom_asr_response(&text, &config.response_format)
}

// ============================================================================
// Realtime WebSocket (OpenAI Realtime-compatible event protocol)
// ============================================================================

type WsSink = futures_util::stream::SplitSink<
    WebSocketStream<MaybeTlsStream<TcpStream>>,
    Message,
>;

enum RtCommand {
    Audio(Vec<i16>),
    Commit,
    Close,
}

/// Live custom ASR WebSocket session.
pub struct CustomRealtimeSession {
    sender: mpsc::Sender<RtCommand>,
    result_receiver: mpsc::Receiver<Result<String>>,
    /// Live partial transcript updates (optional)
    pub live_transcript_rx: Option<mpsc::Receiver<String>>,
    task_handles: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for CustomRealtimeSession {
    fn drop(&mut self) {
        for handle in self.task_handles.drain(..) {
            handle.abort();
        }
    }
}

impl CustomRealtimeSession {
    pub async fn send_audio_chunk(&mut self, pcm_data: &[i16]) -> Result<()> {
        self.sender
            .send(RtCommand::Audio(pcm_data.to_vec()))
            .await
            .map_err(|_| anyhow!("发送音频块失败：通道已关闭"))
    }

    pub async fn finish_audio(&mut self) -> Result<()> {
        self.sender
            .send(RtCommand::Commit)
            .await
            .map_err(|_| anyhow!("发送结束标志失败：通道已关闭"))
    }

    pub async fn wait_for_result(&mut self) -> Result<String> {
        match timeout(
            Duration::from_secs(REALTIME_RESULT_TIMEOUT_SECS),
            self.result_receiver.recv(),
        )
        .await
        {
            Ok(Some(result)) => result,
            Ok(None) => Err(anyhow!("等待结果失败：通道已关闭")),
            Err(_) => Err(anyhow!(
                "转录超时：{}秒内未收到结果",
                REALTIME_RESULT_TIMEOUT_SECS
            )),
        }
    }

    pub async fn close(&self) -> Result<()> {
        let _ = self.sender.send(RtCommand::Close).await;
        Ok(())
    }
}

pub struct CustomRealtimeClient {
    provider: CustomAsrProvider,
}

impl CustomRealtimeClient {
    pub fn new(provider: CustomAsrProvider) -> Self {
        Self { provider }
    }

    fn realtime_url(endpoint: &str) -> Result<String> {
        let e = endpoint.trim();
        if e.is_empty() {
            bail!("自定义 ASR 实时端点不能为空");
        }
        if e.starts_with("wss://") || e.starts_with("ws://") {
            Ok(e.to_string())
        } else if let Some(rest) = e.strip_prefix("https://") {
            Ok(format!("wss://{}", rest))
        } else if let Some(rest) = e.strip_prefix("http://") {
            Ok(format!("ws://{}", rest))
        } else {
            bail!("自定义 ASR 实时端点必须以 ws:// 或 wss:// 开头");
        }
    }

    pub async fn start_session(&self) -> Result<CustomRealtimeSession> {
        let url = Self::realtime_url(&self.provider.endpoint)?;
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|e| anyhow!("构建 WebSocket 请求失败: {}", e))?;
        insert_auth_header_ws(request.headers_mut(), &self.provider)?;

        let (ws, _) = connect_async(request)
            .await
            .map_err(|e| anyhow!("WebSocket 连接失败: {}", e))?;
        let (mut write, mut read) = ws.split();

        let target_rate = if self.provider.sample_rate == 0 {
            16000
        } else {
            self.provider.sample_rate
        };

        // OpenAI-Realtime-compatible session configuration
        let session_update = serde_json::json!({
            "type": "session.update",
            "session": {
                "model": self.provider.model_id,
                "modalities": ["text"],
                "input_audio_format": "pcm16",
                "sample_rate": target_rate,
                "language": self.provider.language,
                "input_audio_transcription": {
                    "model": self.provider.model_id,
                    "language": self.provider.language
                },
                "turn_detection": serde_json::Value::Null
            }
        });
        write
            .send(Message::Text(session_update.to_string()))
            .await
            .map_err(|e| anyhow!("发送 session.update 失败: {}", e))?;

        let (cmd_tx, mut cmd_rx) = mpsc::channel::<RtCommand>(100);
        let (result_tx, result_rx) = mpsc::channel::<Result<String>>(1);
        let (live_tx, live_rx) = mpsc::channel::<String>(32);

        let write: std::sync::Arc<tokio::sync::Mutex<WsSink>> =
            std::sync::Arc::new(tokio::sync::Mutex::new(write));
        let write_clone = std::sync::Arc::clone(&write);
        let writer_handle = tokio::spawn(async move {
            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    RtCommand::Audio(pcm16k) => {
                        let pcm = resample_i16_linear(&pcm16k, 16000, target_rate);
                        let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
                        let encoded = general_purpose::STANDARD.encode(&bytes);
                        let event = serde_json::json!({
                            "type": "input_audio_buffer.append",
                            "audio": encoded
                        });
                        let mut w = write_clone.lock().await;
                        if let Err(e) = w.send(Message::Text(event.to_string())).await {
                            tracing::error!("自定义 ASR 发送音频块失败: {}", e);
                            break;
                        }
                    }
                    RtCommand::Commit => {
                        let event = serde_json::json!({
                            "type": "input_audio_buffer.commit"
                        });
                        let mut w = write_clone.lock().await;
                        if let Err(e) = w.send(Message::Text(event.to_string())).await {
                            tracing::error!("自定义 ASR 发送 commit 失败: {}", e);
                        }
                    }
                    RtCommand::Close => {
                        let mut w = write_clone.lock().await;
                        let _ = w.close().await;
                        break;
                    }
                }
            }
        });

        let reader_handle = tokio::spawn(async move {
            let mut final_text = String::new();
            let result_sent = false;
            loop {
                let msg = match timeout(Duration::from_secs(90), read.next()).await {
                    Ok(Some(msg)) => msg,
                    Ok(None) => break,
                    Err(_) => {
                        if !result_sent {
                            let _ = result_tx
                                .send(Err(anyhow!("WebSocket 接收超时（90秒无事件）")))
                                .await;
                        }
                        return;
                    }
                };
                match msg {
                    Ok(Message::Text(text)) => {
                        let Ok(data) = serde_json::from_str::<Value>(&text) else {
                            continue;
                        };
                        let event_type = data["type"].as_str().unwrap_or("");
                        match event_type {
                            "conversation.item.input_audio_transcription.completed"
                            | "conversation.item.input_audio_transcription.done"
                            | "response.audio_transcript.done"
                            | "response.output_text.done" => {
                                let transcript = data["transcript"]
                                    .as_str()
                                    .or_else(|| data["text"].as_str())
                                    .unwrap_or("");
                                final_text = transcript.to_string();
                                let _ = result_tx.send(Ok(final_text.clone())).await;
                                return;
                            }
                            "response.audio_transcript.delta"
                            | "response.output_text.delta"
                            | "conversation.item.input_audio_transcription.delta" => {
                                if let Some(delta) = data["delta"].as_str() {
                                    final_text.push_str(delta);
                                    let _ = live_tx.try_send(final_text.clone());
                                }
                            }
                            "response.done" => {
                                let _ = result_tx.send(Ok(final_text.clone())).await;
                                return;
                            }
                            "error" => {
                                let error_msg = data["error"]["message"]
                                    .as_str()
                                    .or_else(|| data["message"].as_str())
                                    .unwrap_or("自定义 ASR 服务端错误");
                                let _ = result_tx
                                    .send(Err(anyhow!("自定义 ASR API 错误: {}", error_msg)))
                                    .await;
                                return;
                            }
                            _ => {
                                // Some custom gateways return a simple JSON object with text/transcript.
                                if let Some(t) = data["transcript"]
                                    .as_str()
                                    .or_else(|| data["text"].as_str())
                                    .or_else(|| data["result"]["text"].as_str())
                                {
                                    if !t.trim().is_empty() {
                                        let _ = result_tx.send(Ok(t.to_string())).await;
                                        return;
                                    }
                                }
                            }
                        }
                    }
                    Ok(Message::Binary(bytes)) => {
                        let text = String::from_utf8_lossy(&bytes).to_string();
                        if let Ok(data) = serde_json::from_str::<Value>(&text) {
                            if let Some(t) = data["transcript"]
                                .as_str()
                                .or_else(|| data["text"].as_str())
                            {
                                if !t.trim().is_empty() {
                                    let _ = result_tx.send(Ok(t.to_string())).await;
                                    return;
                                }
                            }
                        } else if !text.trim().is_empty() {
                            let _ = result_tx.send(Ok(text)).await;
                            return;
                        }
                    }
                    Ok(Message::Close(_)) => break,
                    Err(e) => {
                        let _ = result_tx
                            .send(Err(anyhow!("WebSocket 错误: {}", e)))
                            .await;
                        return;
                    }
                    _ => {}
                }
            }
            if !result_sent {
                let _ = result_tx.send(Ok(final_text)).await;
            }
        });

        Ok(CustomRealtimeSession {
            sender: cmd_tx,
            result_receiver: result_rx,
            live_transcript_rx: Some(live_rx),
            task_handles: vec![writer_handle, reader_handle],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json_text_and_verbose_json() {
        let body = r#"{"choices":[{"message":{"content":"你好"}}]}"#;
        assert_eq!(parse_custom_asr_response(body, "json").unwrap(), "你好");
        let verbose = r#"{"text":"","segments":[{"text":"hello"},{"text":"world"}]}"#;
        assert_eq!(
            parse_custom_asr_response(verbose, "verbose_json").unwrap(),
            "hello world"
        );
    }

    #[test]
    fn parses_plain_text_and_subtitles() {
        assert_eq!(parse_custom_asr_response("  hello  ", "text").unwrap(), "hello");
        let srt = "1\n00:00:00,000 --> 00:00:01,000\n你好\n\n2\n00:00:01,000 --> 00:00:02,000\n世界\n";
        assert_eq!(parse_custom_asr_response(srt, "srt").unwrap(), "你好 世界");
        let vtt = "WEBVTT\n\n00:00.000 --> 00:01.000\nHi\n";
        assert_eq!(parse_custom_asr_response(vtt, "vtt").unwrap(), "Hi");
    }

    #[test]
    fn empty_text_response_is_error() {
        assert!(parse_custom_asr_response("   ", "text").is_err());
        assert!(parse_custom_asr_response(r#"{"foo":1}"#, "json").is_err());
    }

    #[test]
    fn resamples_pcm16_length() {
        let input: Vec<i16> = (0..1600).collect();
        let out = resample_i16_linear(&input, 16000, 48000);
        assert_eq!(out.len(), 4800);
        let back = resample_i16_linear(&input, 16000, 8000);
        assert_eq!(back.len(), 800);
    }

    #[test]
    fn resamples_wav_bytes() {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut wav = Vec::new();
        {
            let mut w = hound::WavWriter::new(std::io::Cursor::new(&mut wav), spec).unwrap();
            for i in 0..1600 {
                w.write_sample((i % 1000) as i16).unwrap();
            }
            w.finalize().unwrap();
        }
        let out = resample_wav_linear(&wav, 48000).unwrap();
        let mut r = hound::WavReader::new(std::io::Cursor::new(&out)).unwrap();
        assert_eq!(r.spec().sample_rate, 48000);
        assert_eq!(r.samples::<i16>().count(), 4800);
    }

    #[test]
    fn parses_deepseek_asr_response() {
        let body = r#"{"request_id":"abc","text":"你好世界","duration_ms":1200}"#;
        assert_eq!(parse_custom_asr_response(body, "json").unwrap(), "你好世界");
    }

    #[test]
    fn detects_deepseek_asr_endpoint() {
        assert!(is_deepseek_asr_endpoint("https://api.deepseek.com/v1/tools/asr"));
        assert!(is_deepseek_asr_endpoint("https://api.deepseek.com/v1/tools/asr/?x=1"));
        assert!(!is_deepseek_asr_endpoint("https://token-plan-cn.xiaomimimo.com/v1/chat/completions"));
    }

    #[test]
    fn converts_http_endpoint_to_ws() {
        assert_eq!(
            CustomRealtimeClient::realtime_url("https://example.com/v1/realtime").unwrap(),
            "wss://example.com/v1/realtime"
        );
        assert_eq!(
            CustomRealtimeClient::realtime_url("http://127.0.0.1:8000/rt").unwrap(),
            "ws://127.0.0.1:8000/rt"
        );
        assert!(CustomRealtimeClient::realtime_url("ftp://x").is_err());
    }
}