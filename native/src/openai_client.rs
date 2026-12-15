// src-tauri/src/openai_client.rs
//
// 通用 OpenAI 兼容 API 客户端
//
// 提供统一的 LLM 调用接口，支持所有 OpenAI 兼容的 API 服务
// （如 OpenAI、智谱 GLM、DeepSeek、通义千问等）

use anyhow::Result;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::time::Duration;

// ============================================================================
// 消息类型定义
// ============================================================================

/// LLM 消息角色
#[derive(Debug, Clone)]
pub enum Role {
    System,
    User,
    Assistant,
}

impl Role {
    pub fn as_str(&self) -> &'static str {
        match self {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
        }
    }
}

/// LLM 消息
#[derive(Debug, Clone)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
        }
    }
}

// ============================================================================
// 聊天选项
// ============================================================================

/// 聊天请求参数
#[derive(Debug, Clone)]
pub struct ChatOptions {
    /// 最大生成 token 数
    pub max_tokens: u32,
    /// 温度参数（0.0-1.0，越低越确定）
    /// 使用 f64 避免浮点精度问题（f32 的 0.3 会变成 0.30000001192092896）
    pub temperature: f64,
}

impl Default for ChatOptions {
    fn default() -> Self {
        Self {
            max_tokens: 1024,
            temperature: 0.3,
        }
    }
}

impl ChatOptions {
    /// 用于文本润色的参数（低温度，高确定性）
    pub fn for_polishing() -> Self {
        Self {
            max_tokens: 2048, // 使用与 Smart Command 相同的值，避免 API 兼容性问题
            temperature: 0.7,
        }
    }

    /// 用于智能指令的参数（稍高温度，更灵活）
    pub fn for_smart_command() -> Self {
        Self {
            max_tokens: 2048,
            temperature: 0.5,
        }
    }

    /// 用于 TNL 候选仲裁的参数（短 JSON、低温度）
    pub fn for_candidate_arbitration() -> Self {
        Self {
            max_tokens: 256,
            temperature: 0.1,
        }
    }
}

// ============================================================================
// 客户端配置
// ============================================================================

/// OpenAI 兼容 API 客户端配置
#[derive(Clone, Serialize, Deserialize)]
pub struct OpenAiClientConfig {
    /// API 端点 (如 https://api.openai.com/v1/chat/completions)
    pub endpoint: String,
    /// API Key
    pub api_key: String,
    /// 模型名称 (如 gpt-4, glm-4-flash)
    pub model: String,
    /// 请求超时秒数（默认 30 秒）
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// 思考强度（reasoning_effort）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// 自定义请求体 JSON（附加到请求体中的额外字段）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_body: Option<String>,
}

/// 对 API Key 进行脱敏处理，仅保留前几个字符和长度提示
fn mask_api_key(key: &str) -> String {
    let char_count = key.chars().count();
    if char_count <= 6 {
        // 极短的 key，全部掩码
        "***".to_string()
    } else {
        let prefix: String = key.chars().take(4).collect();
        format!("{}... (len={})", prefix, char_count)
    }
}

impl fmt::Debug for OpenAiClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiClientConfig")
            .field("endpoint", &self.endpoint)
            .field("api_key", &mask_api_key(&self.api_key))
            .field("model", &self.model)
            .field("timeout_secs", &self.timeout_secs)
            .field("reasoning_effort", &self.reasoning_effort)
            .field("extra_body", &self.extra_body)
            .finish()
    }
}

impl OpenAiClientConfig {
    pub fn new(
        endpoint: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            endpoint: endpoint.into(),
            api_key: api_key.into(),
            model: model.into(),
            timeout_secs: None,
            reasoning_effort: None,
            extra_body: None,
        }
    }

    /// Set reasoning_effort
    pub fn with_reasoning_effort(mut self, effort: Option<String>) -> Self {
        self.reasoning_effort = effort;
        self
    }

    /// Set extra_body JSON
    pub fn with_extra_body(mut self, json: Option<String>) -> Self {
        self.extra_body = json;
        self
    }

    /// 设置自定义请求超时
    pub fn with_timeout_secs(mut self, secs: u64) -> Self {
        self.timeout_secs = Some(secs);
        self
    }
}

// ============================================================================
// 请求参数辅助
// ============================================================================

/// 将思考强度写入请求体。
///
/// 许多推理模型（如本地 NewAPI 上的 Qwen3-8B）不识别
/// `reasoning_effort="none"`：实测仍会生成 `reasoning_content`。
/// 这类模型关闭思考需要 `enable_thinking: false` 或
/// `thinking: {"type": "disabled"}`。选择“关闭 (none)”时同时带上
/// 这两个参数（并保留 `reasoning_effort` 兼容原生支持 none 的提供商）；
/// 随后的 `extra_body` 合并可以覆盖这些默认字段。
fn apply_reasoning_effort(request_body: &mut Value, effort: Option<&str>) {
    let Some(effort) = effort.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    request_body["reasoning_effort"] = Value::String(effort.to_string());
    if effort.eq_ignore_ascii_case("none") {
        request_body["enable_thinking"] = Value::Bool(false);
        request_body["thinking"] = serde_json::json!({"type": "disabled"});
    }
}

// ============================================================================
// OpenAI 客户端
// ============================================================================

/// 通用 OpenAI 兼容 API 客户端
///
/// 支持所有 OpenAI 兼容的 API 服务，提供统一的聊天接口
#[derive(Clone)]
pub struct OpenAiClient {
    config: OpenAiClientConfig,
    client: Client,
}

impl OpenAiClient {
    /// 创建新的客户端实例
    pub fn new(config: OpenAiClientConfig) -> Self {
        let timeout_secs = config.timeout_secs.unwrap_or(30);
        let client = Client::builder()
            .timeout(Duration::from_secs(timeout_secs))
            .connect_timeout(Duration::from_secs(5))
            .pool_idle_timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(10)
            .build()
            .unwrap_or_else(|_| Client::new());

        Self { config, client }
    }

    /// 通用聊天方法
    ///
    /// 支持自定义 system prompt 和用户消息
    ///
    /// # Arguments
    /// * `messages` - 消息列表（通常是 system + user）
    /// * `options` - 聊天参数
    ///
    /// # Example
    /// ```ignore
    /// let messages = vec![
    ///     Message::system("你是一个有帮助的助手"),
    ///     Message::user("你好"),
    /// ];
    /// let response = client.chat(&messages, ChatOptions::default()).await?;
    /// ```
    pub async fn chat(&self, messages: &[Message], options: ChatOptions) -> Result<String> {
        if messages.is_empty() {
            return Ok(String::new());
        }

        // 构建 OpenAI 兼容格式的消息
        let messages_json: Vec<Value> = messages
            .iter()
            .map(|m| {
                serde_json::json!({
                    "role": m.role.as_str(),
                    "content": m.content
                })
            })
            .collect();

        let mut request_body = serde_json::json!({
            "model": self.config.model,
            "messages": messages_json,
            "max_tokens": options.max_tokens,
            "temperature": options.temperature
        });

        // 添加 reasoning_effort（如果配置了）
        apply_reasoning_effort(&mut request_body, self.config.reasoning_effort.as_deref());

        // 合并自定义请求体 JSON
        if let Some(ref extra) = self.config.extra_body {
            if !extra.trim().is_empty() {
                if let Ok(extra_json) = serde_json::from_str::<Value>(extra) {
                    if let Some(obj) = extra_json.as_object() {
                        for (k, v) in obj {
                            request_body[k] = v.clone();
                        }
                    }
                }
            }
        }

        // 打印完整请求信息用于调试（消息内容已脱敏）
        tracing::info!(
            "[DEBUG] OpenAI 请求: endpoint={}, model={}, api_key_len={}, max_tokens={}, temperature={}",
            self.config.endpoint,
            self.config.model,
            self.config.api_key.len(),
            options.max_tokens,
            options.temperature
        );
        // 记录请求体元数据，但脱敏消息内容，避免用户文本和 API Key 泄露到日志
        let message_count = request_body["messages"].as_array().map(|a| a.len()).unwrap_or(0);
        let total_chars: usize = request_body["messages"]
            .as_array()
            .map(|msgs| {
                msgs.iter()
                    .filter_map(|m| m["content"].as_str())
                    .map(|c| c.len())
                    .sum()
            })
            .unwrap_or(0);
        tracing::info!(
            "[DEBUG] 请求体: {} 条消息, {} 字符 (内容已脱敏), model={}, extra_fields={}",
            message_count,
            total_chars,
            self.config.model,
            {
                let keys: Vec<&str> = request_body
                    .as_object()
                    .map(|obj| obj.keys().filter(|k| *k != "messages" && *k != "model").map(|s| s.as_str()).collect())
                    .unwrap_or_default();
                keys.join(", ")
            }
        );

        let response = self
            .client
            .post(&self.config.endpoint)
            .header("Authorization", format!("Bearer {}", self.config.api_key))
            .header("Content-Type", "application/json")
            .json(&request_body)
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_else(|e| {
                tracing::warn!("Failed to read error response body: {}", e);
                String::new()
            });
            anyhow::bail!("OpenAI API 请求失败 ({}): {}", status, body);
        }

        let body = response.text().await?;
        if body.is_empty() {
            anyhow::bail!("OpenAI API 返回空响应体");
        }
        let payload: Value = serde_json::from_str(&body).map_err(|e| {
            anyhow::anyhow!(
                "OpenAI API 返回非 JSON 响应: {} (前100字符: {})",
                e,
                body.chars().take(100).collect::<String>()
            )
        })?;

        // 解析 OpenAI 格式的响应
        let content = payload["choices"]
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|choice| choice["message"]["content"].as_str())
            .ok_or_else(|| anyhow::anyhow!("OpenAI API 返回格式不可解析: {:?}", payload))?;

        Ok(content.trim().to_string())
    }

    /// 简化的单轮对话方法
    ///
    /// 适用于简单的问答场景
    pub async fn chat_simple(
        &self,
        system_prompt: &str,
        user_message: &str,
        options: ChatOptions,
    ) -> Result<String> {
        let messages = vec![Message::system(system_prompt), Message::user(user_message)];
        self.chat(&messages, options).await
    }
}

// ============================================================================
// 测试
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_message_creation() {
        let sys = Message::system("test system");
        assert!(matches!(sys.role, Role::System));
        assert_eq!(sys.content, "test system");

        let user = Message::user("test user");
        assert!(matches!(user.role, Role::User));
        assert_eq!(user.content, "test user");
    }

    #[test]
    fn test_chat_options() {
        let default = ChatOptions::default();
        assert_eq!(default.max_tokens, 1024);
        assert_eq!(default.temperature, 0.3);

        let polishing = ChatOptions::for_polishing();
        assert_eq!(polishing.max_tokens, 2048);
        assert_eq!(polishing.temperature, 0.7);

        let smart = ChatOptions::for_smart_command();
        assert_eq!(smart.max_tokens, 2048);
        assert_eq!(smart.temperature, 0.5);

        let arbitration = ChatOptions::for_candidate_arbitration();
        assert_eq!(arbitration.max_tokens, 256);
        assert_eq!(arbitration.temperature, 0.1);
    }

    #[test]
    fn test_config_creation() {
        let config = OpenAiClientConfig::new(
            "https://api.example.com/v1/chat/completions",
            "sk-xxx",
            "gpt-4",
        );
        assert_eq!(
            config.endpoint,
            "https://api.example.com/v1/chat/completions"
        );
        assert_eq!(config.api_key, "sk-xxx");
        assert_eq!(config.model, "gpt-4");
    }

    #[test]
    fn test_reasoning_effort_none_disables_thinking() {
        let mut body = serde_json::json!({});
        apply_reasoning_effort(&mut body, Some("none"));
        assert_eq!(body["reasoning_effort"], "none");
        assert_eq!(body["enable_thinking"], false);
        assert_eq!(body["thinking"]["type"], "disabled");

        let mut low = serde_json::json!({});
        apply_reasoning_effort(&mut low, Some("low"));
        assert_eq!(low["reasoning_effort"], "low");
        assert!(low.get("enable_thinking").is_none());
        assert!(low.get("thinking").is_none());

        let mut empty = serde_json::json!({});
        apply_reasoning_effort(&mut empty, Some("  "));
        assert!(empty.get("reasoning_effort").is_none());
    }
}
