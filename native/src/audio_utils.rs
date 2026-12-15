// 音频处理通用工具模块
// 提供音频级别计算、事件发送等共享功能

use anyhow::Result;
use crate::events::{AppEvent, EventBus};

use crate::rnnoise_ffi;

/// 计算音频样本的 RMS 音量级别（0.0 到 1.0）
/// 优化：使用平方根压缩代替对数压缩，保留更大的动态范围
pub fn calculate_audio_level(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }

    // 计算 RMS (Root Mean Square)
    let sum: f64 = samples.iter().map(|&s| (s as f64).powi(2)).sum();
    let rms = (sum / samples.len() as f64).sqrt() as f32;

    // 将 RMS 值映射到 0.0-1.0 范围
    // 语音通常在 0.01-0.3 RMS 范围内，使用 8.0 增益使其更敏感
    let normalized = (rms * 8.0).min(1.0);

    // 使用平方根压缩（比对数更温和，保留更大动态范围）
    // 0.1 → 0.316, 0.5 → 0.707, 1.0 → 1.0
    normalized.sqrt().max(0.0).min(1.0)
}

/// 发送音频级别事件到前端
pub fn emit_audio_level(bus: &EventBus, level: f32) {
    bus.emit(AppEvent::AudioLevel(level));
}

/// 计算原始 RMS（不带归一化）
pub fn calculate_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|&s| (s as f64).powi(2)).sum();
    (sum / samples.len() as f64).sqrt() as f32
}

/// AGC：自动增益控制（带平滑处理）
/// current_gain: 当前增益状态，用于平滑过渡
///
/// # Known Limitations
/// - FIXME: tanh 后置会限制峰值，即使 gain 正确也可能达不到 TARGET_RMS。
///   缺少闭环反馈：未测量输出 RMS 并与目标对比来调整增益。
///   改进方向：在 tanh 后测量输出 RMS，通过 PI 控制器迭代调整 gain 值。
/// - 底噪阈值附近迟滞：当前使用 hysteresis zone 平滑过渡（见下文 NOISE_FLOOR 处理），
///   gain 在 1.0x 与 5.0x 之间不再突发跳变。
pub fn apply_agc(samples: &mut [f32], current_gain: &mut f32) {
    const TARGET_RMS: f32 = 0.10; // 目标 RMS，平衡小声音放大
    const MAX_GAIN: f32 = 5.0; // 最大增益，平衡微弱声音和抗噪能力
    const MIN_GAIN: f32 = 0.1; // 允许大幅衰减，压住大嗓门
    const NOISE_FLOOR: f32 = 0.003; // 底噪阈值，平衡灵敏度和抗噪能力

    let rms = calculate_rms(samples);

    // 噪声阈值附近迟滞：避免 gain 在 1.0x 与 MAX_GAIN 之间突发跳变
    // - 深底噪 (rms < NOISE_FLOOR * 0.9)：重置 gain 为 1.0，跳过 AGC
    // - 过渡区 (rms < NOISE_FLOOR * 1.1)：保持上次 gain，静默期不衰减
    // - 正常语音：执行完整 AGC 计算
    if rms < NOISE_FLOOR * 0.9 {
        // 深底噪：直接重置 gain 并返回，避免后续突发增益跳变
        *current_gain = 1.0;
        return;
    }
    if rms < NOISE_FLOOR * 1.1 {
        // 过渡迟滞区：保持当前 gain，但不出峰值
        // 这样从底噪进入语音时 gain 不会从 1.0 跳到满值
        // 从语音回到底噪时 gain 不会瞬间归零
        for s in samples.iter_mut() {
            *s = (*s * *current_gain).tanh();
        }
        return;
    }

    // 计算目标增益
    let target_gain = (TARGET_RMS / rms).clamp(MIN_GAIN, MAX_GAIN);

    // 增益平滑：Attack 快（防爆音），Release 慢（防呼吸效应）
    let alpha = if target_gain < *current_gain {
        0.5
    } else {
        0.1
    };
    *current_gain = *current_gain * (1.0 - alpha) + target_gain * alpha;

    for s in samples.iter_mut() {
        *s = (*s * *current_gain).tanh();
    }
}

/// VAD：基于 RMS 阈值判断是否有语音
pub fn is_voice_active(samples: &[f32]) -> bool {
    const THRESHOLD: f32 = 0.003; // 与 NOISE_FLOOR 对齐，平衡灵敏度和抗噪能力
    calculate_rms(samples) > THRESHOLD
}

// ============================================================================
// 无效音频检测
// ============================================================================

/// 无效音频检测阈值
const MIN_AUDIO_DURATION_SAMPLES: usize = 8000; // 0.5秒 @ 16kHz
const MIN_AUDIO_RMS: f32 = 0.02; // 静音阈值（需高于麦克风底噪）

/// 解析 WAV 文件头，找到 PCM 数据在文件中的偏移量（字节位置）和 chunk 大小
///
/// 不依赖固定的 44 字节偏移量，支持包含 fact 等扩展 Chunk 的 WAV 文件。
fn find_wav_data_offset(wav_data: &[u8]) -> Result<(usize, usize)> {
    if wav_data.len() < 12 {
        return Err(anyhow::anyhow!("WAV 数据过短"));
    }
    if &wav_data[0..4] != b"RIFF" || &wav_data[8..12] != b"WAVE" {
        return Err(anyhow::anyhow!("无效的 WAV 文件头"));
    }

    // 校验 RIFF chunk 总大小（第 4-7 字节，文件长度 - 8），约束遍历范围
    let riff_size = u32::from_le_bytes([
        wav_data[4],
        wav_data[5],
        wav_data[6],
        wav_data[7],
    ]) as usize;
    let end = (riff_size + 8).min(wav_data.len());

    // 从 "WAVE" 之后开始遍历 Chunk
    let mut offset = 12;
    while offset + 8 <= end {
        let chunk_id = &wav_data[offset..offset + 4];
        let chunk_size = u32::from_le_bytes([
            wav_data[offset + 4],
            wav_data[offset + 5],
            wav_data[offset + 6],
            wav_data[offset + 7],
        ]) as usize;

        // 校验 chunk 内容不超出缓冲区边界，防止恶意超大 chunk_size 导致越界
        if offset + 8 + chunk_size > wav_data.len() {
            return Err(anyhow::anyhow!("WAV chunk 超出文件边界"));
        }

        if chunk_id == b"data" {
            // data chunk 内容从 chunk_id(4) + chunk_size(4) 后开始
            return Ok((offset + 8, chunk_size));
        }

        // 跳到下一个 Chunk（每个 Chunk 按偶数字节对齐）
        offset += 8 + chunk_size;
        if chunk_size % 2 != 0 {
            offset += 1;
        }
    }

    Err(anyhow::anyhow!("未在 WAV 文件中找到 data chunk"))
}

/// 验证音频数据是否有效（WAV 格式）
///
/// 检测条件：
/// - 时长 >= 0.5 秒：直接通过
/// - 时长 < 0.5 秒 且 RMS < 0.02（静音）：跳过（用户误触）
/// - 时长 < 0.5 秒 但 RMS >= 0.02（有声音）：继续转写
///
/// 返回 Ok(()) 表示有效，Err 表示无效（包含原因）
pub fn validate_audio(audio_data: &[u8]) -> Result<()> {
    // 检查1：非空
    if audio_data.is_empty() {
        return Err(anyhow::anyhow!("音频数据为空"));
    }

    // 检查2：解析 WAV 头找到实际 data chunk 偏移量和大小（支持扩展 WAV header）
    let (data_offset, chunk_size) = find_wav_data_offset(audio_data)?;
    let pcm_data = &audio_data[data_offset..data_offset + chunk_size];
    let samples: Vec<i16> = pcm_data
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect();

    // 检查3：时长足够则直接通过
    if samples.len() >= MIN_AUDIO_DURATION_SAMPLES {
        return Ok(());
    }

    // 检查4：时长不足时检查音量（RMS）
    if samples.is_empty() {
        return Err(anyhow::anyhow!("音频数据为空"));
    }

    let sum_squares: f64 = samples.iter().map(|&s| (s as f64 / 32768.0).powi(2)).sum();
    let rms = (sum_squares / samples.len() as f64).sqrt() as f32;

    if rms < MIN_AUDIO_RMS {
        tracing::info!(
            "音频过短且静音 ({} 采样点, RMS={:.4})，跳过转写",
            samples.len(),
            rms
        );
        return Err(anyhow::anyhow!("录音过短或无声音，已跳过"));
    }

    // 虽然时长短，但有声音，继续转写
    tracing::info!(
        "音频较短但有声音 ({} 采样点, RMS={:.4})，继续转写",
        samples.len(),
        rms
    );
    Ok(())
}

/// RNNoise 降噪器
/// 使用 vendored RNNoise C 库（通过 cc 编译 + Rust FFI）进行音频降噪
/// 处理 48kHz 音频，帧大小 480 样本 (10ms)
pub struct NoiseReducer {
    state: *mut rnnoise_ffi::DenoiseState,
    /// 降噪强度: 0.0 = 关闭, 1.0 = 最大降噪
    strength: f32,
}

unsafe impl Send for NoiseReducer {}

impl NoiseReducer {
    pub fn new(strength: f32) -> Self {
        let state = unsafe { rnnoise_ffi::rnnoise_create(std::ptr::null_mut()) };
        if state.is_null() {
            panic!("rnnoise_create returned null — out of memory?");
        }
        Self {
            state,
            strength: strength.clamp(0.0, 1.0),
        }
    }

    pub fn set_strength(&mut self, strength: f32) {
        self.strength = strength.clamp(0.0, 1.0);
    }

    /// 重置降噪器内部状态（每次新录音开始前调用，避免跨录音状态残留）
    pub fn reset(&mut self) {
        if !self.state.is_null() {
            unsafe { rnnoise_ffi::rnnoise_destroy(self.state); }
        }
        self.state = unsafe { rnnoise_ffi::rnnoise_create(std::ptr::null_mut()) };
        if self.state.is_null() {
            panic!("rnnoise_create returned null — out of memory?");
        }
    }

    /// 对音频块进行降噪处理
    /// input: 16kHz f32 音频块（-1.0~1.0）
    /// output: 降噪后的 16kHz f32 音频块
    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        if self.strength <= 0.0 || input.is_empty() || input.len() < 160 {
            return input.to_vec();
        }

        // RNNoise 官方 demo 在调用 rnnoise_process_frame 前会将
        // PCM 16-bit 样本 (i16: -32768~32767) 直接作为 float 传入。
        // 所以 f32 应在整数域 (-32768~32767)，而不是归一化域 (-1.0~1.0)。
        // FFI 层把 -1.0~1.0 归一化 f32 放大到整数域，处理后再缩回。
        let scale = 32768.0;

        // RNNoise 需要 48kHz，帧大小 480 样本 (10ms)
        // 16kHz → 48kHz：线性插值上采样（1:3）
        let input_48k = Self::resample_linear(input, 16000, 48000);

        // 对齐到 480 帧边界
        let num_frames = input_48k.len() / 480;
        if num_frames == 0 { return input.to_vec(); }

        let mut output = Vec::with_capacity(input.len());

        for fi in 0..num_frames {
            let start = fi * 480;
            let mut frame = [0.0f32; 480];
            frame.copy_from_slice(&input_48k[start..start + 480]);

            // 放大到整数域
            for s in frame.iter_mut() {
                *s *= scale;
            }

            let mut denoised = [0.0f32; 480];
            let _vad = unsafe {
                rnnoise_ffi::rnnoise_process_frame(self.state, denoised.as_mut_ptr(), frame.as_ptr())
            };

            // 按强度混合：strength=1.0 全降噪，strength=0.0 全原始（整数域）
            if self.strength < 1.0 {
                for j in 0..480 {
                    denoised[j] = denoised[j] * self.strength + frame[j] * (1.0 - self.strength);
                }
            }

            // 缩小回 f32 归一化域
            for s in denoised.iter_mut() {
                *s /= scale;
            }

            // 48kHz → 16kHz 降采样（3:1 抽取，取中间值减小 aliasing）
            for j in 0..160 {
                output.push(denoised[j * 3 + 1]);
            }
        }

        // 补齐不足 10ms 帧的尾部样本（原实现直接丢弃尾部）
        let processed = num_frames * 160;
        if input.len() > processed {
            output.extend_from_slice(&input[processed..]);
        }

        output
    }

    /// 线性插值重采样
    fn resample_linear(input: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
        if from_rate == to_rate || input.is_empty() {
            return input.to_vec();
        }
        let ratio = from_rate as f64 / to_rate as f64;
        let out_len = (input.len() as f64 / ratio) as usize;
        let mut out = Vec::with_capacity(out_len);
        for i in 0..out_len {
            let src = i as f64 * ratio;
            let lo = src.floor() as usize;
            let hi = (lo + 1).min(input.len().saturating_sub(1));
            let frac = src - lo as f64;
            if lo < input.len() {
                let s = input[lo] as f64 * (1.0 - frac) + input[hi] as f64 * frac;
                out.push(s as f32);
            }
        }
        out
    }
}

impl Drop for NoiseReducer {
    fn drop(&mut self) {
        if !self.state.is_null() {
            unsafe { rnnoise_ffi::rnnoise_destroy(self.state); }
        }
    }
}

/// 音频处理配置
pub struct AudioProcessConfig {
    pub noise_reduction_strength: u8, // 0-100
    pub enable_aec: bool,
}

impl Default for AudioProcessConfig {
    fn default() -> Self {
        Self {
            noise_reduction_strength: 0,
            enable_aec: false,
        }
    }
}
