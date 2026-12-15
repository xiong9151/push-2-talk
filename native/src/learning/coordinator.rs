// 学习流程协调器
//
// 功能：整合观察流程的入口点
// 流程：文本成功插入后触发 → 等待观察期 → 验证 → Diff 分析 → LLM 判断 → 发送建议

use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::task::JoinHandle;
use tokio::time::{sleep, Duration};
use uuid::Uuid;

use crate::config::{LearningConfig, ResolvedLlmClientConfig};
use crate::dictionary_utils::{extract_word, normalize_word};
use crate::events::{AppEvent, EventBus};
use crate::learning::diff_analyzer::{analyze_diff, merge_word_level_diffs};
use crate::learning::llm_judge::LlmJudge;
use crate::learning::validator::is_asr_text_present;

struct ActiveObservation {
    token: u64,
    cancel: Arc<AtomicBool>,
    abort: tokio::task::AbortHandle,
}

lazy_static::lazy_static! {
    /// 按目标窗口记录当前观察任务。新观察替换旧观察：先取消并 abort 旧任务，
    /// 清理时只有在 token 仍匹配时才移除，避免旧任务清理掉新任务的记录。
    static ref ACTIVE_OBSERVATIONS: Arc<Mutex<HashMap<isize, ActiveObservation>>> =
        Arc::new(Mutex::new(HashMap::new()));
}

static NEXT_OBSERVATION_TOKEN: AtomicU64 = AtomicU64::new(1);

/// 扩展上下文的最大字符数（防止 CJK 文本导致上下文膨胀）
const MAX_CONTEXT_CHARS: usize = 256;

/// 扩展上下文时前后各取的词数
const CONTEXT_WORDS_BEFORE: usize = 10;
const CONTEXT_WORDS_AFTER: usize = 10;

/// 学习建议事件 payload
#[derive(Debug, Clone, Serialize)]
pub struct LearningSuggestion {
    pub id: String,
    pub word: String,
    pub original: String,
    pub corrected: String,
    pub context: String,
    pub category: String,
    pub reason: String,
}

/// 观察任务所需的运行时上下文快照（避免在后台任务中读取磁盘配置）
#[derive(Clone)]
pub struct LearningRuntimeContext {
    pub config: LearningConfig,
    pub resolved_llm: ResolvedLlmClientConfig,
    /// 当前个人词库词条（"word" 或 "word|auto"）
    pub dictionary: Vec<String>,
    /// 本次会话中被用户忽略的建议词（规范化后），不再提示
    pub dismissed_words: Arc<Mutex<HashSet<String>>>,
}

/// 启动学习观察流程
///
/// 只在文本成功插入后调用。异步执行，不阻塞主流程。
pub fn start_learning_observation(
    events: EventBus,
    asr_text: String,
    target_hwnd: isize,
    ctx: LearningRuntimeContext,
) -> JoinHandle<()> {
    let observation_id = Uuid::new_v4().to_string();
    let baseline_hash = format!("{:x}", md5::compute(&asr_text));

    tracing::info!(
        "Learning: 启动新观察任务 [id={}, hwnd={}, baseline_hash={}, baseline_len={}]",
        &observation_id[..8],
        target_hwnd,
        &baseline_hash[..8],
        asr_text.len()
    );

    if !ctx.config.enabled {
        tracing::debug!("Learning [{}]: 功能未启用，跳过", &observation_id[..8]);
        return tokio::spawn(async {});
    }

    let baseline = asr_text.trim().to_string();
    if baseline.is_empty() {
        tracing::debug!("Learning [{}]: 插入文本为空，跳过", &observation_id[..8]);
        return tokio::spawn(async {});
    }

    if ctx.resolved_llm.api_key.trim().is_empty() {
        tracing::debug!("Learning [{}]: LLM API Key 未配置，跳过", &observation_id[..8]);
        return tokio::spawn(async {});
    }

    // 预计算词库集合（规范化比对）
    let dictionary_word_set: HashSet<String> = ctx
        .dictionary
        .iter()
        .map(|entry| normalize_word(extract_word(entry)))
        .filter(|w| !w.is_empty())
        .collect();

    let token = NEXT_OBSERVATION_TOKEN.fetch_add(1, Ordering::SeqCst);
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let cancel_flag_clone = Arc::clone(&cancel_flag);

    let handle = tokio::spawn(async move {
        struct CleanupGuard {
            hwnd: isize,
            token: u64,
        }
        impl Drop for CleanupGuard {
            fn drop(&mut self) {
                let mut active = ACTIVE_OBSERVATIONS.lock().unwrap_or_else(|e| e.into_inner());
                if active
                    .get(&self.hwnd)
                    .is_some_and(|entry| entry.token == self.token)
                {
                    active.remove(&self.hwnd);
                    tracing::debug!("Learning: 任务完成，已从活跃观察中移除 hwnd={}", self.hwnd);
                }
            }
        }
        let _cleanup = CleanupGuard {
            hwnd: target_hwnd,
            token,
        };

        let duration = Duration::from_secs(ctx.config.observation_duration_secs.max(1));
        let start_time = Instant::now();
        tracing::info!(
            "Learning [{}]: 开始观察期 {}s",
            &observation_id[..8],
            duration.as_secs()
        );

        let corrected = match observe_correction_text(
            &observation_id,
            duration,
            target_hwnd,
            cancel_flag_clone.clone(),
        )
        .await
        {
            Some(text) => text,
            None => {
                tracing::info!(
                    "Learning [{}]: 无法获取修正文本或已取消，跳过 (实际耗时: {}ms)",
                    &observation_id[..8],
                    start_time.elapsed().as_millis()
                );
                return;
            }
        };

        if cancel_flag_clone.load(Ordering::SeqCst) {
            tracing::info!("Learning [{}]: 任务已取消，跳过后续分析", &observation_id[..8]);
            return;
        }

        let elapsed_ms = start_time.elapsed().as_millis();
        tracing::info!(
            "Learning [{}]: 观察期结束 (实际耗时: {}ms)",
            &observation_id[..8],
            elapsed_ms
        );

        if !is_asr_text_present(&corrected, &baseline, 0.5) {
            tracing::info!(
                "Learning [{}]: 文本验证失败（相似度不足），跳过",
                &observation_id[..8]
            );
            return;
        }

        let corrected_for_diff = extract_diff_window(&corrected, &baseline, 120);
        let char_diffs = analyze_diff(&baseline, &corrected_for_diff);
        if char_diffs.is_empty() {
            tracing::info!(
                "Learning [{}]: 无有效差异（文本完全相同），跳过",
                &observation_id[..8]
            );
            return;
        }

        let diffs = merge_word_level_diffs(char_diffs, &baseline, &corrected_for_diff);
        tracing::info!(
            "Learning [{}]: 合并后剩余 {} 个词级差异",
            &observation_id[..8],
            diffs.len()
        );

        let judge = LlmJudge::from_resolved(&ctx.resolved_llm);

        for diff in diffs {
            if cancel_flag_clone.load(Ordering::SeqCst) {
                tracing::info!("Learning [{}]: 任务已取消，停止分析", &observation_id[..8]);
                return;
            }

            let candidate = diff.corrected_segment.trim();
            if candidate.is_empty() {
                continue;
            }

            // 只学习“改错”：跳过纯插入
            if diff.original_segment.trim().is_empty() {
                continue;
            }

            // 过滤单字母修正（避免噪声）
            if is_single_letter_noise(&diff.original_segment, &diff.corrected_segment) {
                continue;
            }

            let extended_context = extract_extended_context(
                &corrected_for_diff,
                diff.curr_start,
                diff.curr_end,
                CONTEXT_WORDS_BEFORE,
                CONTEXT_WORDS_AFTER,
            );

            let result = match judge
                .judge(
                    &diff.original_segment,
                    &diff.corrected_segment,
                    &extended_context,
                )
                .await
            {
                Ok(result) => result,
                Err(e) => {
                    tracing::warn!("Learning [{}]: LLM 判断失败: {}", &observation_id[..8], e);
                    continue;
                }
            };

            if !result.should_learn {
                continue;
            }

            let word = if result.word.trim().is_empty() {
                candidate.to_string()
            } else {
                result.word.clone()
            };

            if word.trim().is_empty() {
                continue;
            }

            let normalized_word = normalize_word(&word);
            if dictionary_word_set.contains(&normalized_word) {
                tracing::info!(
                    "Learning [{}]: 词汇 \"{}\" 已存在于词库，跳过通知",
                    &observation_id[..8],
                    normalized_word
                );
                continue;
            }
            if ctx
                .dismissed_words
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&normalized_word)
            {
                tracing::info!(
                    "Learning [{}]: 词汇 \"{}\" 已被忽略，跳过通知",
                    &observation_id[..8],
                    normalized_word
                );
                continue;
            }
            if cancel_flag_clone.load(Ordering::SeqCst) {
                return;
            }

            let suggestion_id = Uuid::new_v4().to_string();
            let suggestion = LearningSuggestion {
                id: suggestion_id,
                word: normalized_word.clone(),
                original: diff.original_segment.clone(),
                corrected: diff.corrected_segment.clone(),
                context: diff.context.clone(),
                category: result.category,
                reason: result.reason,
            };

            tracing::info!(
                "Learning [{}]: 发送学习建议到前端 - 词汇: \"{}\", 分类: \"{}\"",
                &observation_id[..8],
                normalized_word,
                suggestion.category,
            );
            events.emit(AppEvent::VocabularyLearningSuggestion(suggestion));
        }

        tracing::info!(
            "Learning [{}]: 学习流程结束 (总耗时: {}ms)",
            &observation_id[..8],
            start_time.elapsed().as_millis()
        );
    });

    // 先替换同一窗口的旧任务：取消 + abort，避免两个观察并发
    let abort = handle.abort_handle();
    {
        let mut active = ACTIVE_OBSERVATIONS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = active.remove(&target_hwnd) {
            old.cancel.store(true, Ordering::SeqCst);
            old.abort.abort();
            tracing::info!(
                "Learning: 取消同一窗口的旧观察任务 [hwnd={}]",
                target_hwnd
            );
        }
        active.insert(
            target_hwnd,
            ActiveObservation {
                token,
                cancel: cancel_flag,
                abort,
            },
        );
    }

    handle
}

/// 观察修正文本
///
/// 每500ms检测一次文本变化，使用墙钟时间控制观察期时长，返回最后一次成功获取的文本
///
/// # 焦点检查
/// 每次读取前检查目标窗口是否仍在前台，如果用户已切换窗口则跳过读取
///
/// # 优雅取消
/// 当 cancel_flag 被设置为 true 时，立即结束观察期，但返回已获取的文本（如有）
/// 这样旧任务可以继续执行 diff/LLM 流程，不会丢失学习机会
///
/// # 参数
/// * `observation_id` - 观察任务ID（用于日志关联）
/// * `duration` - 观察期时长
/// * `target_hwnd` - 目标窗口句柄
/// * `cancel_flag` - 优雅取消标志
///
/// # 返回值
/// * `Some(String)` - 成功获取修正后的文本
/// * `None` - 获取失败（窗口无效、UIA 不支持等）
async fn observe_correction_text(
    observation_id: &str,
    duration: Duration,
    target_hwnd: isize,
    cancel_flag: Arc<AtomicBool>,
) -> Option<String> {
    // 降低轮询频率：100ms → 500ms，减少线程风暴
    let check_interval = Duration::from_millis(500);
    let deadline = Instant::now() + duration;

    tracing::info!(
        "Learning [{}]: 开始监控文本变化，每{}ms检测一次，墙钟时间限制{}s",
        &observation_id[..8],
        check_interval.as_millis(),
        duration.as_secs()
    );

    let mut last_text: Option<String> = None;
    let mut focus_lost_count = 0;
    let mut check_count = 0;
    let mut ended_due_to_focus_loss = false;
    const MAX_FOCUS_LOST_COUNT: usize = 3; // 连续 3 次失焦后提前结束

    // 使用墙钟时间控制循环
    while Instant::now() < deadline {
        // 检查取消标志：任务被新观察替换后直接放弃
        if cancel_flag.load(Ordering::SeqCst) {
            tracing::info!(
                "Learning [{}]: 收到取消信号，终止观察",
                &observation_id[..8]
            );
            return None;
        }

        sleep(check_interval).await;
        check_count += 1;

        // 焦点检查：如果目标窗口已失去焦点，跳过本次读取
        let current_fg = crate::win32_input::get_foreground_window();
        if current_fg != Some(target_hwnd) {
            focus_lost_count += 1;
            tracing::debug!(
                "Learning [{}]: 第{}次检测跳过（目标窗口已失焦，连续{}次）",
                &observation_id[..8],
                check_count,
                focus_lost_count
            );

            // 连续多次失焦，提前结束观察期
            if focus_lost_count >= MAX_FOCUS_LOST_COUNT {
                tracing::info!(
                    "Learning [{}]: 连续{}次失焦，提前结束观察期",
                    &observation_id[..8],
                    focus_lost_count
                );
                ended_due_to_focus_loss = true;
                break;
            }
            continue;
        }

        // 焦点在目标窗口，重置计数
        focus_lost_count = 0;

        // 在同步上下文中调用 UIA 读取（带超时保护）
        let uia_start = Instant::now();
        let text = tokio::task::spawn_blocking(move || get_text_via_uia(target_hwnd))
            .await
            .ok()
            .flatten();
        let uia_elapsed = uia_start.elapsed();

        // 记录 UIA 读取耗时（用于诊断）
        if uia_elapsed.as_millis() > 200 {
            tracing::debug!(
                "Learning [{}]: UIA 读取耗时较长: {}ms",
                &observation_id[..8],
                uia_elapsed.as_millis()
            );
        }

        if let Some(content) = text {
            if !content.trim().is_empty() {
                tracing::debug!(
                    "Learning [{}]: 第{}次检测成功，文本长度: {}，内容: \"{}\"",
                    &observation_id[..8],
                    check_count,
                    content.len(),
                    truncate_text(&content, 50)
                );
                last_text = Some(content);
            }
        }
    }

    // Debug 级别输出实际文本内容
    if ended_due_to_focus_loss {
        // 数据可靠性较差：窗口失焦意味着后续读取可能不可靠。
        // 但如果在失焦前已成功读取到文本，仍可返回 last_text，避免学习功能过于脆弱。
        tracing::info!(
            "Learning [{}]: 因失焦提前结束（检测次数: {}）",
            &observation_id[..8],
            check_count
        );
        if last_text.is_none() {
            tracing::info!(
                "Learning [{}]: 因失焦提前结束且未曾成功读取文本，放弃本次学习",
                &observation_id[..8]
            );
            return None;
        }
    }

    match &last_text {
        Some(text) => {
            tracing::debug!(
                "Learning [{}]: 观察期结束，最终文本（长度: {}）: \"{}\"",
                &observation_id[..8],
                text.len(),
                truncate_text(text, 100)
            );
            tracing::info!(
                "Learning [{}]: 观察期结束，已获取文本（长度: {}，检测次数: {}）",
                &observation_id[..8],
                text.len(),
                check_count
            );
        }
        None => {
            tracing::info!(
                "Learning [{}]: 观察期结束，未获取到文本（检测次数: {}）",
                &observation_id[..8],
                check_count
            );
        }
    }

    last_text
}

/// 从 corrected 中截取 baseline 附近的一段窗口，用于 diff。
///
/// - 如果能精确找到 baseline 子串：以其为中心截取前后 `context_chars` 个字符
/// - 找不到时：退化为截取 corrected 的末尾窗口（常见输入场景：插入发生在光标附近/末尾）
fn extract_diff_window(corrected: &str, baseline: &str, context_chars: usize) -> String {
    let corrected_trimmed = corrected.trim();
    if corrected_trimmed.is_empty() {
        return String::new();
    }

    let baseline_trimmed = baseline.trim();
    let corrected_chars: Vec<char> = corrected_trimmed.chars().collect();
    let baseline_char_len = baseline_trimmed.chars().count();

    // 优先：精确定位 baseline（注意 find 返回 byte index）
    if !baseline_trimmed.is_empty() {
        if let Some(byte_idx) = corrected_trimmed.find(baseline_trimmed) {
            let start_char = corrected_trimmed[..byte_idx].chars().count();
            let end_char = (start_char + baseline_char_len).min(corrected_chars.len());
            let win_start = start_char.saturating_sub(context_chars);
            let win_end = (end_char + context_chars).min(corrected_chars.len());
            return corrected_chars[win_start..win_end].iter().collect();
        }
    }

    // 退化：截取末尾窗口，尽量避免把整个输入框历史内容纳入 diff
    let win_len = (baseline_char_len + context_chars.saturating_mul(2)).max(160);
    if corrected_chars.len() <= win_len {
        corrected_trimmed.to_string()
    } else {
        corrected_chars[corrected_chars.len() - win_len..]
            .iter()
            .collect()
    }
}

/// 判断是否为单字母噪声修正
///
/// 过滤掉单个 ASCII 字母的修正（如 "o"→"a"、""→"e"），这些通常是字符级 diff 的副产品
/// 注意：只过滤 ASCII 英文字母，不过滤中文字符（中文单字修正可能是人名等有意义的修正）
///
/// # 参数
/// * `original` - 原文片段
/// * `corrected` - 修正片段
///
/// # 返回值
/// * `true` - 是单字母噪声，应该过滤
/// * `false` - 不是噪声，应该保留
fn is_single_letter_noise(original: &str, corrected: &str) -> bool {
    let orig_trimmed = original.trim();
    let corr_trimmed = corrected.trim();

    // 使用 chars().count() 获取字符数量（非字节长度）
    // 这对于多字节字符（如中文）很重要：中文字符 len() 返回 3，chars().count() 返回 1
    let corr_char_count = corr_trimmed.chars().count();
    let orig_char_count = orig_trimmed.chars().count();

    // 如果修正后是单个 ASCII 字母（且原文也是单个 ASCII 字母或为空），则视为噪声
    // 使用 is_ascii_alphabetic() 而非 is_alphabetic()，避免错误过滤中文单字修正
    if corr_char_count == 1 && corr_trimmed.chars().next().expect("string should not be empty").is_ascii_alphabetic() {
        if orig_trimmed.is_empty()
            || (orig_char_count == 1 && orig_trimmed.chars().next().expect("string should not be empty").is_ascii_alphabetic())
        {
            return true;
        }
    }

    false
}

/// 通过 UI Automation 获取目标窗口文本
///
/// 仅使用 UIA 方案，不会抢占焦点
///
/// # 参数
/// * `target_hwnd` - 目标窗口句柄
///
/// # 返回值
/// * `Some(String)` - 成功读取的文本
/// * `None` - 读取失败（窗口无效、UIA 不支持等）
fn get_text_via_uia(target_hwnd: isize) -> Option<String> {
    // 检查窗口是否有效
    if !crate::win32_input::is_window_valid(target_hwnd) {
        tracing::debug!("Learning: 目标窗口已无效");
        return None;
    }

    // 使用 UI Automation 读取文本（无干扰方案）
    match crate::uia_text_reader::get_focused_window_text(target_hwnd) {
        Ok(text) if !text.trim().is_empty() => {
            tracing::debug!("Learning: UIA 成功读取文本（长度: {}）", text.len());
            Some(text)
        }
        Ok(_) => {
            tracing::debug!("Learning: UIA 返回空文本");
            None
        }
        Err(e) => {
            tracing::debug!("Learning: UIA 读取失败: {}", e);
            None
        }
    }
}

/// 截断文本用于日志显示
///
/// # 参数
/// * `text` - 原始文本
/// * `max_len` - 最大字符数
///
/// # 返回值
/// 截断后的文本，超出部分用 "..." 替代
fn truncate_text(text: &str, max_len: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_len {
        text.to_string()
    } else {
        let truncated: String = chars.iter().take(max_len).collect();
        format!("{}...", truncated)
    }
}

/// 从修正文本中提取修改点前后各 N 个词的上下文
///
/// 用于 LLM 判断短语联动（例如："claude" + "code" → "claude code"）
///
/// # 参数
/// * `corrected` - 修正后的完整文本
/// * `diff_start` - diff 在 corrected 中的起始字符位置
/// * `diff_end` - diff 在 corrected 中的结束字符位置
/// * `words_before` - 前面取多少个词（默认 10）
/// * `words_after` - 后面取多少个词（默认 10）
///
/// # 返回值
/// 扩展后的上下文字符串
fn extract_extended_context(
    corrected: &str,
    diff_start: usize,
    diff_end: usize,
    words_before: usize,
    words_after: usize,
) -> String {
    let chars: Vec<char> = corrected.chars().collect();
    let total_len = chars.len();

    // 边界检查 - 异常情况下使用保守的短上下文
    if diff_start >= total_len || diff_end > total_len || diff_start >= diff_end {
        tracing::warn!(
            "Learning: diff 索引异常 (start={}, end={}, len={}), 退化到短上下文",
            diff_start,
            diff_end,
            total_len
        );
        // 退化到更保守的短上下文（前后各 50 字符）
        let safe_start = diff_start.min(total_len).saturating_sub(50);
        let safe_end = diff_end.min(total_len).saturating_add(50).min(total_len);
        return chars[safe_start..safe_end].iter().collect();
    }

    // 向前扫描，找到 words_before 个词的边界
    let mut start_pos = diff_start;
    let mut word_count = 0;
    let mut in_word = false;

    for i in (0..diff_start).rev() {
        let ch = chars[i];
        let is_word_char = crate::learning::is_word_char(ch);

        if is_word_char {
            if !in_word {
                word_count += 1;
                if word_count > words_before {
                    start_pos = i + 1;
                    break;
                }
                in_word = true;
            }
        } else {
            in_word = false;
        }

        if i == 0 {
            start_pos = 0;
        }
    }

    // 向后扫描，找到 words_after 个词的边界
    let mut end_pos = diff_end;
    word_count = 0;
    in_word = false;

    for i in diff_end..total_len {
        let ch = chars[i];
        let is_word_char = crate::learning::is_word_char(ch);

        if is_word_char {
            if !in_word {
                word_count += 1;
                if word_count > words_after {
                    end_pos = i;
                    break;
                }
                in_word = true;
            }
        } else {
            in_word = false;
        }

        if i == total_len - 1 {
            end_pos = total_len;
        }
    }

    // 截取范围
    let result: String = chars[start_pos..end_pos].iter().collect();

    // 硬上限保护（防止 CJK 无空格文本导致上下文膨胀）
    if result.chars().count() > MAX_CONTEXT_CHARS {
        tracing::warn!(
            "Learning: 上下文过长 ({} 字符), 截断到 {}",
            result.chars().count(),
            MAX_CONTEXT_CHARS
        );
        result.chars().take(MAX_CONTEXT_CHARS).collect()
    } else {
        result
    }
}
