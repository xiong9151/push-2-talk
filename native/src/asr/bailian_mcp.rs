//! 阿里云百炼「自研 AIGC MCP」语音识别客户端。
//!
//! 直接按 MCP Streamable HTTP 协议调用
//! `https://dashscope.aliyuncs.com/api/v1/mcps/SpeechGenerateText/mcp`
//! 的 `bailian_speech_to_text` 工具，不经过大模型：
//! initialize -> notifications/initialized -> tools/call。
//!
//! 该 MCP 工具只接受公网 http(s) 音频 URL，因此识别前会把本地 WAV 压缩为 Ogg Opus
//! （无 Opus 特性时回退原始 WAV），用同一个百炼 API Key 上传到 DashScope Files 接口取得
//! 临时签名 URL 交给 MCP，识别完成后立即删除该文件；不再依赖第三方匿名文件托管。

use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use futures_util::StreamExt;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use reqwest::Response;
use serde_json::{json, Value};

use crate::config::CustomAsrProvider;

const MCP_TOOL_NAME: &str = "bailian_speech_to_text";
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";
const DASHSCOPE_FILES_PATH: &str = "/api/v1/files";
const DASHSCOPE_PURPOSE: &str = "file-extract";
const MAX_RESPONSE_PREVIEW: usize = 300;

fn preview(text: &str) -> String {
    let t = text.trim();
    if t.chars().count() <= MAX_RESPONSE_PREVIEW {
        t.to_string()
    } else {
        let s: String = t.chars().take(MAX_RESPONSE_PREVIEW).collect();
        format!("{}...", s)
    }
}

fn http_client(timeout_secs: u64) -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("PushToTalk/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(timeout_secs))
        .connect_timeout(Duration::from_secs(10))
        .pool_idle_timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(10)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

// ============================================================================
// JSON-RPC over Streamable HTTP
// ============================================================================

fn find_rpc_response(value: &Value, expected_id: u64) -> Option<Value> {
    match value {
        Value::Array(arr) => arr.iter().find_map(|v| find_rpc_response(v, expected_id)),
        Value::Object(_) => {
            let id_matches = value
                .get("id")
                .and_then(|id| {
                    id.as_u64()
                        .or_else(|| id.as_str().and_then(|s| s.parse::<u64>().ok()))
                })
                == Some(expected_id);
            if id_matches && (value.get("result").is_some() || value.get("error").is_some()) {
                Some(value.clone())
            } else {
                None
            }
        }
        _ => None,
    }
}

fn rpc_response_to_result(response: &Value) -> Result<Value> {
    if let Some(error) = response.get("error") {
        let code = error
            .get("code")
            .map(|c| c.to_string())
            .unwrap_or_else(|| "unknown".to_string());
        let message = error
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("未知错误");
        bail!("百炼 MCP 错误 ({}): {}", code, message);
    }
    response
        .get("result")
        .cloned()
        .ok_or_else(|| anyhow!("百炼 MCP 响应缺少 result 字段"))
}

fn parse_rpc_json_text(text: &str, expected_id: u64) -> Result<Option<Value>> {
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        if let Some(response) = find_rpc_response(&value, expected_id) {
            return Some(rpc_response_to_result(&response)).transpose();
        }
    }
    Ok(None)
}

fn parse_sse_event(data_lines: &[String], expected_id: u64) -> Option<Result<Value>> {
    if data_lines.is_empty() {
        return None;
    }
    let data = data_lines.join("\n");
    let value: Value = serde_json::from_str(&data).ok()?;
    let response = find_rpc_response(&value, expected_id)?;
    Some(rpc_response_to_result(&response))
}

fn parse_all_sse_events(text: &str, expected_id: u64) -> Result<Value> {
    let mut data_lines: Vec<String> = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if let Some(res) = parse_sse_event(&data_lines, expected_id) {
                return res;
            }
            data_lines.clear();
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
        }
    }
    if let Some(res) = parse_sse_event(&data_lines, expected_id) {
        return res;
    }
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        if let Some(response) = find_rpc_response(&value, expected_id) {
            return rpc_response_to_result(&response);
        }
    }
    bail!("无法解析百炼 MCP 响应: {}", preview(text))
}

/// 增量读取 SSE 流，收到匹配的 JSON-RPC 响应后立刻返回（不等待服务端关闭连接）。
async fn read_sse_response(response: Response, expected_id: u64) -> Result<Value> {
    let mut stream = response.bytes_stream();
    let mut line_buf: Vec<u8> = Vec::new();
    let mut data_lines: Vec<String> = Vec::new();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| anyhow!("读取百炼 MCP SSE 响应失败: {}", e))?;
        line_buf.extend_from_slice(&chunk);
        while let Some(pos) = line_buf.iter().position(|&b| b == b'\n') {
            let mut line_bytes: Vec<u8> = line_buf.drain(..=pos).collect();
            line_bytes.pop(); // '\n'
            if line_bytes.last() == Some(&b'\r') {
                line_bytes.pop();
            }
            let line = String::from_utf8_lossy(&line_bytes).to_string();
            if line.is_empty() {
                if let Some(res) = parse_sse_event(&data_lines, expected_id) {
                    return res;
                }
                data_lines.clear();
            } else if let Some(rest) = line.strip_prefix("data:") {
                data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
            }
        }
    }

    if !line_buf.is_empty() {
        let line = String::from_utf8_lossy(&line_buf).to_string();
        if let Some(rest) = line.trim_end_matches('\r').strip_prefix("data:") {
            data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
        }
    }
    if let Some(res) = parse_sse_event(&data_lines, expected_id) {
        return res;
    }
    bail!("百炼 MCP SSE 流已结束但未收到响应 (id={})", expected_id)
}

async fn read_rpc_response(response: Response, expected_id: u64) -> Result<Value> {
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if content_type.contains("text/event-stream") {
        return read_sse_response(response, expected_id).await;
    }
    let text = response
        .text()
        .await
        .map_err(|e| anyhow!("读取百炼 MCP 响应失败: {}", e))?;
    if let Some(res) = parse_rpc_json_text(&text, expected_id)? {
        return Ok(res);
    }
    parse_all_sse_events(&text, expected_id)
}

struct McpSession {
    client: reqwest::Client,
    url: String,
    api_key: String,
    session_id: Option<String>,
    protocol_version: Option<String>,
    next_id: u64,
}

impl McpSession {
    async fn connect(url: &str, api_key: &str) -> Result<Self> {
        let mut session = Self {
            client: http_client(90),
            url: url.to_string(),
            api_key: api_key.to_string(),
            session_id: None,
            protocol_version: None,
            next_id: 1,
        };

        let id = session.alloc_id();
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": {
                "protocolVersion": DEFAULT_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {
                    "name": "PushToTalk",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        });
        let response = session.post(&body).await?;
        let status = response.status();
        let session_id = response
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            bail!(
                "百炼 MCP 初始化失败 (HTTP {}): {}",
                status.as_u16(),
                preview(&text)
            );
        }
        let result = read_rpc_response(response, id).await?;
        let protocol_version = result
            .get("protocolVersion")
            .and_then(|v| v.as_str())
            .unwrap_or(DEFAULT_PROTOCOL_VERSION)
            .to_string();
        session.session_id = session_id;
        session.protocol_version = Some(protocol_version);

        session
            .notify(
                "notifications/initialized",
                None,
                "百炼 MCP 初始化通知失败",
            )
            .await?;
        Ok(session)
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    async fn post(&self, body: &Value) -> Result<Response> {
        let mut req = self
            .client
            .post(&self.url)
            .header(AUTHORIZATION, format!("Bearer {}", self.api_key))
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json, text/event-stream")
            .json(body);
        if let Some(sid) = &self.session_id {
            req = req.header("mcp-session-id", sid.as_str());
        }
        if let Some(version) = &self.protocol_version {
            req = req.header("mcp-protocol-version", version.as_str());
        }
        req.send()
            .await
            .map_err(|e| anyhow!("百炼 MCP 请求失败: {}", e))
    }

    async fn notify(
        &self,
        method: &str,
        params: Option<Value>,
        context: &str,
    ) -> Result<()> {
        let mut body = json!({
            "jsonrpc": "2.0",
            "method": method,
        });
        if let Some(params) = params {
            body["params"] = params;
        }
        let response = self.post(&body).await?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            bail!(
                "{} (HTTP {}): {}",
                context,
                status.as_u16(),
                preview(&text)
            );
        }
        Ok(())
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.alloc_id();
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let response = self.post(&body).await?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            bail!(
                "百炼 MCP 请求失败 (HTTP {}): {}",
                status.as_u16(),
                preview(&text)
            );
        }
        read_rpc_response(response, id).await
    }

    async fn call_speech_to_text(&mut self, file_url: &str) -> Result<String> {
        let result = self
            .request(
                "tools/call",
                json!({
                    "name": MCP_TOOL_NAME,
                    "arguments": { "file_urls": [file_url] }
                }),
            )
            .await?;
        extract_transcript_from_tool_result(&result)
    }
}

// ============================================================================
// 结果解析
// ============================================================================

fn extract_transcript_from_tool_result(result: &Value) -> Result<String> {
    let is_error = result
        .get("isError")
        .or_else(|| result.get("is_error"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let joined_text = result
        .get("content")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("text").and_then(|t| t.as_str()))
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();

    if is_error {
        let detail = if joined_text.trim().is_empty() {
            "未知错误".to_string()
        } else {
            preview(&joined_text)
        };
        bail!("百炼 MCP 工具返回错误: {}", detail);
    }

    let payload = if !joined_text.trim().is_empty() {
        serde_json::from_str::<Value>(&joined_text).map_err(|e| {
            anyhow!(
                "解析百炼 MCP 工具结果失败: {} (原始内容: {})",
                e,
                preview(&joined_text)
            )
        })?
    } else if let Some(structured) = result.get("structuredContent") {
        structured.clone()
    } else {
        bail!("百炼 MCP 未返回识别结果");
    };

    extract_transcript_from_payload(&payload)
}

fn extract_transcript_from_payload(payload: &Value) -> Result<String> {
    let Some(results) = payload.get("results").and_then(|v| v.as_array()) else {
        bail!("百炼 MCP 结果缺少 results 数组: {}", preview(&payload.to_string()));
    };
    let texts: Vec<&str> = results
        .iter()
        .filter_map(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .collect();
    if texts.is_empty() {
        bail!("未识别到有效语音");
    }
    let joined = texts
        .iter()
        .map(|s| s.strip_suffix('\n').unwrap_or(s))
        .collect::<Vec<_>>()
        .join("\n");
    let trimmed = joined.trim();
    if trimmed.is_empty() {
        bail!("未识别到有效语音");
    }
    Ok(trimmed.to_string())
}

// ============================================================================
// 临时音频托管（DashScope Files API，同一百炼 API Key）
// ============================================================================

struct UploadedAudio {
    file_id: String,
    public_url: String,
}

/// 识别结束后在后台删除百炼临时文件；即使识别任务被取消，Drop 也会触发清理。
struct TempUploadedFile {
    client: reqwest::Client,
    files_url: String,
    api_key: String,
    file_id: String,
}

impl Drop for TempUploadedFile {
    fn drop(&mut self) {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let client = self.client.clone();
            let files_url = self.files_url.clone();
            let api_key = self.api_key.clone();
            let file_id = self.file_id.clone();
            handle.spawn(async move {
                delete_dashscope_file(&client, &files_url, &api_key, &file_id).await;
            });
        } else {
            tracing::warn!("无 Tokio 运行上下文，跳过删除百炼临时文件: {}", self.file_id);
        }
    }
}

struct PreparedAudio {
    bytes: Vec<u8>,
    file_name: &'static str,
    content_type: &'static str,
}

fn truncate_for_log(s: &str) -> String {
    preview(s)
}

/// 从 MCP 端点推导同源的 Files API 地址（如 https://dashscope.aliyuncs.com/api/v1/files）。
fn files_api_url(mcp_endpoint: &str) -> Result<String> {
    let mut url = reqwest::Url::parse(mcp_endpoint.trim())
        .map_err(|e| anyhow!("百炼 MCP 端点 URL 无效: {}", e))?;
    url.set_path(DASHSCOPE_FILES_PATH);
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.to_string())
}

fn extract_uploaded_file_id(body: &str) -> Result<String> {
    let value: Value = serde_json::from_str(body)
        .map_err(|e| anyhow!("解析百炼文件上传响应失败: {}", e))?;
    if let Some(file_id) = value
        .pointer("/data/uploaded_files/0/file_id")
        .and_then(|v| v.as_str())
    {
        return Ok(file_id.to_string());
    }
    if let Some(failed) = value.get("data").and_then(|d| d.get("failed_uploads")).and_then(|v| v.as_array()) {
        if !failed.is_empty() {
            bail!("百炼文件上传失败: {}", preview(&failed[0].to_string()));
        }
    }
    bail!("百炼文件上传响应缺少 file_id: {}", preview(body))
}

fn extract_file_public_url(body: &str) -> Result<String> {
    let value: Value = serde_json::from_str(body)
        .map_err(|e| anyhow!("解析百炼文件信息响应失败: {}", e))?;
    let url = value
        .pointer("/data/url")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("百炼文件信息缺少 url: {}", preview(body)))?;
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        bail!("百炼返回的文件地址不是 HTTP(S): {}", preview(url));
    }
    Ok(url.to_string())
}

/// 上传前把音频压成 Ogg Opus（24 kbps 单声道）：
/// 百炼 MCP 拉取音频的耗时几乎与文件大小成正比，13 秒 16 kHz WAV 约 420 KB 会被压到约 35 KB，
/// 实测 `tools/call` 从 28 秒降到 4 秒左右，识别结果一致。
fn prepare_audio_for_upload(audio_data: &[u8]) -> Result<PreparedAudio> {
    #[cfg(feature = "doubao-ime")]
    match encode_ogg_opus(audio_data) {
        Ok(bytes) => {
            return Ok(PreparedAudio {
                bytes,
                file_name: "speech.opus",
                content_type: "audio/ogg",
            });
        }
        Err(e) => {
            tracing::warn!("百炼 MCP: Ogg Opus 压缩失败 ({}), 回退上传原始 WAV", e);
        }
    }
    Ok(PreparedAudio {
        bytes: audio_data.to_vec(),
        file_name: "speech.wav",
        content_type: "audio/wav",
    })
}

#[cfg(feature = "doubao-ime")]
fn encode_ogg_opus(audio_data: &[u8]) -> Result<Vec<u8>> {
    const TARGET_RATE: u32 = 16_000;
    const FRAME_SAMPLES: usize = 320; // 20 ms @ 16 kHz
    const GRANULE_PER_FRAME: u64 = 960; // Ogg Opus granule 固定按 48 kHz 计数
    const PACKETS_PER_PAGE: usize = 25;

    let mut reader = hound::WavReader::new(std::io::Cursor::new(audio_data))?;
    let spec = reader.spec();
    let channels = spec.channels.max(1) as usize;
    let samples: Vec<i16> = match spec.sample_format {
        hound::SampleFormat::Int => match spec.bits_per_sample {
            16 => reader.samples::<i16>().collect::<std::result::Result<Vec<_>, _>>()?,
            24 | 32 => reader
                .samples::<i32>()
                .map(|s| s.map(|v| (v >> (spec.bits_per_sample - 16)) as i16))
                .collect::<std::result::Result<Vec<_>, _>>()?,
            other => bail!("不支持的 WAV 位深: {} bit", other),
        },
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .map(|s| s.map(|v| (v.clamp(-1.0, 1.0) * 32767.0) as i16))
            .collect::<std::result::Result<Vec<_>, _>>()?,
    };

    let mono: Vec<i16> = if channels == 1 {
        samples
    } else {
        samples
            .chunks(channels)
            .map(|frame| {
                let sum: i32 = frame.iter().map(|&v| v as i32).sum();
                (sum / channels as i32) as i16
            })
            .collect()
    };
    let pcm = crate::asr::custom::resample_i16_linear(&mono, spec.sample_rate, TARGET_RATE);
    if pcm.is_empty() {
        bail!("音频数据为空");
    }

    let mut encoder = opus::Encoder::new(
        TARGET_RATE,
        opus::Channels::Mono,
        opus::Application::Voip,
    )
    .map_err(|e| anyhow!("Opus 编码器初始化失败: {}", e))?;
    let _ = encoder.set_bitrate(opus::Bitrate::Bits(24_000));

    let mut packets: Vec<Vec<u8>> = Vec::new();
    let mut out_buf = vec![0u8; 4000];
    for chunk in pcm.chunks(FRAME_SAMPLES) {
        let mut frame = [0i16; FRAME_SAMPLES];
        frame[..chunk.len()].copy_from_slice(chunk);
        let n = encoder
            .encode(&frame, &mut out_buf)
            .map_err(|e| anyhow!("Opus 编码失败: {}", e))?;
        if n == 0 {
            bail!("Opus 编码返回空数据");
        }
        packets.push(out_buf[..n].to_vec());
    }
    if packets.is_empty() {
        bail!("音频数据为空");
    }

    // OpusHead：版本 1、单声道、无 pre-skip、输入采样率 16 kHz、无增益、映射族 0
    let mut head = Vec::with_capacity(19);
    head.extend_from_slice(b"OpusHead");
    head.push(1);
    head.push(1);
    head.extend_from_slice(&0u16.to_le_bytes());
    head.extend_from_slice(&TARGET_RATE.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes());
    head.push(0);

    let vendor = b"PushToTalk";
    let mut tags = Vec::new();
    tags.extend_from_slice(b"OpusTags");
    tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    tags.extend_from_slice(vendor);
    tags.extend_from_slice(&0u32.to_le_bytes());

    let serial = uuid::Uuid::new_v4().as_u64_pair().0 as u32;
    let mut writer = ogg::writing::PacketWriter::new(Vec::new());
    writer.write_packet(
        head.into_boxed_slice(),
        serial,
        ogg::writing::PacketWriteEndInfo::EndPage,
        0,
    )?;
    writer.write_packet(
        tags.into_boxed_slice(),
        serial,
        ogg::writing::PacketWriteEndInfo::EndPage,
        0,
    )?;
    let total_packets = packets.len();
    let mut granule: u64 = 0;
    for (idx, packet) in packets.into_iter().enumerate() {
        granule += GRANULE_PER_FRAME;
        let end_info = if idx + 1 == total_packets {
            ogg::writing::PacketWriteEndInfo::EndStream
        } else if (idx + 1) % PACKETS_PER_PAGE == 0 {
            ogg::writing::PacketWriteEndInfo::EndPage
        } else {
            ogg::writing::PacketWriteEndInfo::NormalPacket
        };
        writer.write_packet(packet.into_boxed_slice(), serial, end_info, granule)?;
    }
    Ok(writer.into_inner())
}

async fn upload_audio_to_dashscope(
    client: &reqwest::Client,
    files_url: &str,
    api_key: &str,
    audio: &PreparedAudio,
) -> Result<UploadedAudio> {
    let part = reqwest::multipart::Part::bytes(audio.bytes.clone())
        .file_name(audio.file_name.to_string())
        .mime_str(audio.content_type)
        .map_err(|e| anyhow!("构造音频上传失败: {}", e))?;
    let form = reqwest::multipart::Form::new()
        .text("purpose", DASHSCOPE_PURPOSE)
        .part("file", part);
    let resp = client
        .post(files_url)
        .header(AUTHORIZATION, format!("Bearer {}", api_key))
        .header("X-DashScope-OssResourceResolve", "enable")
        .multipart(form)
        .send()
        .await
        .map_err(|e| anyhow!("上传音频到百炼文件接口失败: {}", e))?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        bail!(
            "上传音频到百炼文件接口失败 (HTTP {}): {}",
            status.as_u16(),
            truncate_for_log(&body)
        );
    }
    let file_id = extract_uploaded_file_id(&body)?;

    // 查询文件信息拿到带签名的临时公网 URL，交给 MCP 拉取。
    let meta_url = format!("{}/{}", files_url.trim_end_matches('/'), file_id);
    let meta_resp = client
        .get(&meta_url)
        .header(AUTHORIZATION, format!("Bearer {}", api_key))
        .header("X-DashScope-OssResourceResolve", "enable")
        .send()
        .await
        .map_err(|e| anyhow!("查询百炼文件地址失败: {}", e))?;
    let status = meta_resp.status();
    let body = meta_resp.text().await.unwrap_or_default();
    if !status.is_success() {
        // 查询失败时尽量清理已上传文件。
        delete_dashscope_file(client, files_url, api_key, &file_id).await;
        bail!(
            "查询百炼文件地址失败 (HTTP {}): {}",
            status.as_u16(),
            truncate_for_log(&body)
        );
    }
    let public_url = match extract_file_public_url(&body) {
        Ok(url) => url,
        Err(e) => {
            delete_dashscope_file(client, files_url, api_key, &file_id).await;
            return Err(e);
        }
    };

    Ok(UploadedAudio {
        file_id,
        public_url,
    })
}

async fn delete_dashscope_file(
    client: &reqwest::Client,
    files_url: &str,
    api_key: &str,
    file_id: &str,
) {
    let url = format!("{}/{}", files_url.trim_end_matches('/'), file_id);
    let result = tokio::time::timeout(Duration::from_secs(8), async {
        let resp = client
            .delete(&url)
            .header(AUTHORIZATION, format!("Bearer {}", api_key))
            .header("X-DashScope-OssResourceResolve", "enable")
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("HTTP {}: {}", status.as_u16(), preview(&text)));
        }
        Ok::<(), anyhow::Error>(())
    })
    .await;
    match result {
        Ok(Ok(())) => tracing::info!("已删除百炼临时音频文件: {}", file_id),
        Ok(Err(e)) => tracing::warn!("删除百炼临时音频文件失败 ({}): {}", file_id, e),
        Err(_) => tracing::warn!("删除百炼临时音频文件超时: {}", file_id),
    }
}

// ============================================================================
// 入口
// ============================================================================

/// 通过阿里云百炼 MCP（`SpeechGenerateText / bailian_speech_to_text`）识别音频。
pub async fn transcribe(config: &CustomAsrProvider, audio_data: &[u8]) -> Result<String> {
    if config.endpoint.trim().is_empty() {
        bail!("百炼 MCP 端点 URL 不能为空");
    }
    let api_key = config.api_key.trim();
    if api_key.is_empty() {
        bail!("阿里云百炼 MCP API Key 未配置（请到自定义 ASR 编辑填写百炼 sk- API Key）");
    }
    if audio_data.is_empty() {
        bail!("没有录制到音频数据");
    }

    let files_url = files_api_url(config.endpoint.trim())?;
    let prepared = prepare_audio_for_upload(audio_data)?;

    // MCP 初始化与音频上传互不依赖，并行执行以隐藏握手耗时。
    let upload_client = http_client(90);
    let connect_fut = McpSession::connect(config.endpoint.trim(), api_key);
    let upload_fut =
        upload_audio_to_dashscope(&upload_client, &files_url, api_key, &prepared);
    let (connect_res, upload_res) = tokio::join!(connect_fut, upload_fut);

    let mut session = match connect_res {
        Ok(session) => session,
        Err(e) => {
            // 握手失败但音频已上传时，立即清理，避免留下临时文件。
            if let Ok(uploaded) = upload_res {
                delete_dashscope_file(&upload_client, &files_url, api_key, &uploaded.file_id)
                    .await;
            }
            return Err(e);
        }
    };
    let uploaded = upload_res?;
    let _cleanup = TempUploadedFile {
        client: upload_client,
        files_url,
        api_key: api_key.to_string(),
        file_id: uploaded.file_id,
    };

    session.call_speech_to_text(&uploaded.public_url).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_result(text: &str, is_error: bool) -> Value {
        json!({
            "content": [{ "type": "text", "text": text }],
            "isError": is_error
        })
    }

    #[test]
    fn parses_plain_json_rpc_response() {
        let body = r#"{"jsonrpc":"2.0","id":3,"result":{"ok":true}}"#;
        let result = parse_rpc_json_text(body, 3).unwrap().unwrap();
        assert_eq!(result["ok"], true);
    }

    #[test]
    fn parses_sse_rpc_response() {
        let body = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"content\":[]}}\n\n";
        let result = parse_all_sse_events(body, 3).unwrap();
        assert!(result["content"].is_array());
    }

    #[test]
    fn reports_json_rpc_error() {
        let body = r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32000,"message":"boom"}}"#;
        let err = parse_rpc_json_text(body, 3).unwrap_err().to_string();
        assert!(err.contains("boom"));
    }

    #[test]
    fn parses_bailian_asr_result() {
        let result = tool_result(r#"{"request_id":"req-1","results":["你好，世界。"]}"#, false);
        let text = extract_transcript_from_tool_result(&result).unwrap();
        assert_eq!(text, "你好，世界。");
    }

    #[test]
    fn joins_multiple_asr_result_segments() {
        let payload = json!({ "results": ["第一段\n", "第二段"] });
        let text = extract_transcript_from_payload(&payload).unwrap();
        assert_eq!(text, "第一段\n第二段");
    }

    #[test]
    fn empty_results_is_an_error_for_fallback() {
        let result = tool_result(r#"{"request_id":"req-1","results":[]}"#, false);
        let err = extract_transcript_from_tool_result(&result).unwrap_err().to_string();
        assert!(err.contains("未识别到有效语音"));
    }

    #[test]
    fn tool_level_error_is_surfaced() {
        let result = tool_result("audio fetch failed", true);
        let err = extract_transcript_from_tool_result(&result).unwrap_err().to_string();
        assert!(err.contains("audio fetch failed"));
    }

    #[test]
    fn parses_dashscope_upload_and_file_url() {
        let upload = r#"{"data":{"uploaded_files":[{"name":"speech.opus","file_id":"fid-1"}],"failed_uploads":[]}}"#;
        assert_eq!(extract_uploaded_file_id(upload).unwrap(), "fid-1");
        let meta = r#"{"data":{"file_id":"fid-1","url":"https://example.oss/x?Expires=1"}}"#;
        assert_eq!(extract_file_public_url(meta).unwrap(), "https://example.oss/x?Expires=1");
    }

    #[test]
    fn derives_files_api_url_from_mcp_endpoint() {
        let url = files_api_url("https://dashscope.aliyuncs.com/api/v1/mcps/SpeechGenerateText/mcp").unwrap();
        assert_eq!(url, "https://dashscope.aliyuncs.com/api/v1/files");
    }

    #[cfg(feature = "doubao-ime")]
    #[test]
    fn encodes_wav_to_compact_ogg_opus() {
        let wav = include_bytes!("../../resources/test_asr.wav");
        let opus = encode_ogg_opus(wav).unwrap();
        assert!(opus.starts_with(b"OggS"));
        assert!(opus.windows(8).any(|w| w == b"OpusHead"));
        assert!(opus.len() < 80_000, "opus too large: {}", opus.len());
        assert!(opus.len() < wav.len() / 5);
    }
}