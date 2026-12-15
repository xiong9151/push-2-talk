// 流式音频录制模块
// 支持边录音边发送 PCM 数据块到 WebSocket
//
// 重写修复：
// - 所有采样格式（F32/I16/U16）都走同一套处理管线（AEC → 音频级别 → AGC → VAD → RNNoise）
// - VAD 移到 AGC 之后，避免低电平麦克风的语音在增益前被丢弃
// - stop_streaming 会 flush 末尾不足一个块的 pending 样本（旧实现会丢掉最后 ~200ms）
// - 去掉失效的 data_written 轮询同步：直接 drop 流再 flush 尾部

use anyhow::Result;
use cpal::Stream;
use crossbeam_channel::{bounded, Receiver, Sender};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::Instant;

use crate::audio_utils::{
    apply_agc, calculate_audio_level, emit_audio_level, is_voice_active, validate_audio,
    AudioProcessConfig, NoiseReducer,
};
use crate::events::EventBus;

// API 要求的目标采样率
const TARGET_SAMPLE_RATE: u32 = 16000;
// 每个音频块的样本数（0.2秒 @ 16kHz = 3200 样本）
const CHUNK_SAMPLES: usize = 3200;
// VAD 拖尾块数：3块 * 0.2s = 0.6秒拖尾，平衡防吞字和响应速度
const HANGOVER_CHUNKS: usize = 3;

/// 流式音频录制器
/// 边录音边输出 PCM 数据块，同时保留完整音频用于备用方案
pub struct StreamingRecorder {
    device_sample_rate: u32,
    channels: u16,
    is_recording: Arc<AtomicBool>,
    stream: Option<Stream>,
    // 用于流式输出的通道
    chunk_sender: Option<Sender<Vec<i16>>>,
    // 累积的完整音频数据（用于备用方案）
    full_audio_data: Arc<Mutex<Vec<f32>>>,
    // 尚未凑满一个块的样本
    pending_samples: Arc<Mutex<Vec<f32>>>,
    // AGC 增益状态
    agc_gain: Arc<Mutex<f32>>,
    // RNNoise 降噪器（通过 Arc<Mutex> 供回调使用）
    noise_reducer: Arc<Mutex<Option<NoiseReducer>>>,
    // SpeexDSP AEC 处理器（仅在 enable_aec 时初始化）
    #[cfg(feature = "aec")]
    aec_state: Arc<Mutex<Option<crate::aec::processor::AecProcessor>>>,
    // 远端（扬声器环回）音频块通道：loopback 回调 push，mic 回调 pull
    #[cfg(feature = "aec")]
    far_end_rx: Arc<Mutex<Option<Arc<Receiver<Vec<f32>>>>>>,
    // loopback 捕获流（保持存活）
    #[cfg(feature = "aec")]
    loopback_stream: Arc<Mutex<Option<Stream>>>,
}

/// 音频回调共享处理上下文
struct StreamContext {
    is_recording: Arc<AtomicBool>,
    full_audio_data: Arc<Mutex<Vec<f32>>>,
    pending_samples: Arc<Mutex<Vec<f32>>>,
    agc_gain: Arc<Mutex<f32>>,
    vad_hangover: Arc<Mutex<usize>>,
    noise_reducer: Arc<Mutex<Option<NoiseReducer>>>,
    chunk_sender: Sender<Vec<i16>>,
    bus: Option<EventBus>,
    device_sample_rate: u32,
    channels: u16,
    last_emit_time: Mutex<Instant>,
    #[cfg(feature = "aec")]
    aec_state: Arc<Mutex<Option<crate::aec::processor::AecProcessor>>>,
    #[cfg(feature = "aec")]
    far_end_rx: Arc<Mutex<Option<Arc<Receiver<Vec<f32>>>>>>,
    #[cfg(feature = "aec")]
    aec_frame_size: usize,
}

impl StreamContext {
    /// 处理一次设备回调（输入为交错排列的 f32 样本，范围 -1.0..1.0）
    fn process(&self, input_f32: &[f32]) {
        if !self.is_recording.load(Ordering::Acquire) {
            return;
        }

        // 保存原始数据用于备用方案
        self.full_audio_data
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(input_f32);

        // 转单声道 + 降采样到 16kHz
        let mono = StreamingRecorder::to_mono(input_f32, self.channels);
        let mut resampled =
            StreamingRecorder::resample(&mono, self.device_sample_rate, TARGET_SAMPLE_RATE);

        // === AEC 回声消除（在 AGC/VAD/RNNoise 之前）===
        #[cfg(feature = "aec")]
        {
            if let Some(ref rx_opt) = *self.far_end_rx.lock().unwrap_or_else(|e| e.into_inner()) {
                if let Some(ref mut aec) = *self
                    .aec_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                {
                    let mut far_accum: Vec<f32> = Vec::with_capacity(self.aec_frame_size);
                    crate::aec::run_aec_realtime(
                        aec,
                        &mut resampled,
                        rx_opt,
                        &mut far_accum,
                        self.aec_frame_size,
                    );
                }
            }
        }

        // 基于时间的音频级别发送（目标 ~30Hz，每 33ms 发送一次）
        if let Some(ref bus) = self.bus {
            let mut last_emit = self
                .last_emit_time
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if last_emit.elapsed().as_millis() >= 33 {
                let level = calculate_audio_level(&resampled);
                emit_audio_level(bus, level);
                *last_emit = Instant::now();
            }
        }

        // 累积样本并按块发送
        let mut pending = self
            .pending_samples
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending.extend(resampled);

        while pending.len() >= CHUNK_SAMPLES {
            let mut chunk: Vec<f32> = pending.drain(..CHUNK_SAMPLES).collect();
            // 释放 pending 锁，避免长时间持锁阻塞 stop_streaming
            drop(pending);

            // AGC（带平滑处理）先于 VAD，让低电平语音进入阈值
            {
                let mut gain = self.agc_gain.lock().unwrap_or_else(|e| e.into_inner());
                apply_agc(&mut chunk, &mut gain);
            }

            // VAD 判断（在 AGC 之后）
            let is_active = is_voice_active(&chunk);
            let mut hangover = self
                .vad_hangover
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if is_active {
                *hangover = HANGOVER_CHUNKS;
            } else if *hangover > 0 {
                *hangover -= 1;
            }
            if !is_active && *hangover == 0 {
                // 静音且拖尾结束，丢弃前先衰减增益
                let mut gain = self.agc_gain.lock().unwrap_or_else(|e| e.into_inner());
                *gain = *gain * 0.5 + 0.5;
                drop(gain);
                pending = self
                    .pending_samples
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                continue;
            }
            drop(hangover);

            // RNNoise 降噪处理（所有采样格式统一生效）
            {
                let mut reducer = self
                    .noise_reducer
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(ref mut reducer) = *reducer {
                    let denoised = reducer.process(&chunk);
                    let copy_len = chunk.len().min(denoised.len());
                    chunk[..copy_len].copy_from_slice(&denoised[..copy_len]);
                }
            }

            let chunk_i16 = StreamingRecorder::f32_to_i16(&chunk);
            if self.chunk_sender.try_send(chunk_i16).is_err() {
                tracing::warn!("音频块通道已满，丢弃块");
            }

            pending = self
                .pending_samples
                .lock()
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl StreamingRecorder {
    pub fn new() -> Result<Self> {
        Ok(Self {
            device_sample_rate: 48000,
            channels: 1,
            is_recording: Arc::new(AtomicBool::new(false)),
            stream: None,
            chunk_sender: None,
            full_audio_data: Arc::new(Mutex::new(Vec::new())),
            pending_samples: Arc::new(Mutex::new(Vec::new())),
            agc_gain: Arc::new(Mutex::new(1.0)),
            noise_reducer: Arc::new(Mutex::new(None)),
            #[cfg(feature = "aec")]
            aec_state: Arc::new(Mutex::new(None)),
            #[cfg(feature = "aec")]
            far_end_rx: Arc::new(Mutex::new(None)),
            #[cfg(feature = "aec")]
            loopback_stream: Arc::new(Mutex::new(None)),
        })
    }

    /// 将音频从设备采样率降采样到目标采样率 (16kHz)
    fn resample(input: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
        if from_rate == to_rate {
            return input.to_vec();
        }

        let ratio = from_rate as f64 / to_rate as f64;
        let output_len = (input.len() as f64 / ratio) as usize;
        let mut output = Vec::with_capacity(output_len);

        for i in 0..output_len {
            let src_idx = i as f64 * ratio;
            let idx_floor = src_idx.floor() as usize;
            let idx_ceil = (idx_floor + 1).min(input.len().saturating_sub(1));
            let frac = src_idx - idx_floor as f64;

            if idx_floor < input.len() {
                let sample = input[idx_floor] as f64 * (1.0 - frac)
                    + input.get(idx_ceil).copied().unwrap_or(0.0) as f64 * frac;
                output.push(sample as f32);
            }
        }

        output
    }

    /// 将多声道音频转换为单声道
    fn to_mono(input: &[f32], channels: u16) -> Vec<f32> {
        if channels == 1 {
            return input.to_vec();
        }

        let channels = channels as usize;
        let output_len = input.len() / channels;
        let mut output = Vec::with_capacity(output_len);

        for i in 0..output_len {
            let mut sum = 0.0f32;
            for ch in 0..channels {
                sum += input[i * channels + ch];
            }
            output.push(sum / channels as f32);
        }

        output
    }

    /// 将 f32 样本转换为 i16
    fn f32_to_i16(samples: &[f32]) -> Vec<i16> {
        samples
            .iter()
            .map(|&s| (s * i16::MAX as f32).clamp(i16::MIN as f32, i16::MAX as f32) as i16)
            .collect()
    }

    /// 音频处理配置设置（RNNoise 降噪 + AEC）
    pub fn set_audio_processing_config(&mut self, config: &AudioProcessConfig) {
        let mut reducer = self.noise_reducer.lock().unwrap_or_else(|e| e.into_inner());
        if config.noise_reduction_strength > 0 {
            *reducer = Some(NoiseReducer::new(config.noise_reduction_strength as f32 / 100.0));
        } else {
            *reducer = None;
        }
        tracing::info!(
            "降噪配置已更新: strength={}",
            config.noise_reduction_strength
        );

        #[cfg(feature = "aec")]
        {
            use crate::aec::processor::AecProcessor;
            let mut aec = self.aec_state.lock().unwrap_or_else(|e| e.into_inner());
            if config.enable_aec {
                *aec = Some(AecProcessor::new());
                tracing::info!(
                    "AEC 已启用: frame_size={}, filter_length={}",
                    crate::aec::AEC_FRAME_SIZE,
                    crate::aec::AEC_FILTER_LENGTH
                );
            } else if aec.is_some() {
                aec.take();
            }
        }
    }

    /// 启动流式录音，返回音频块接收通道
    /// bus 用于发送音频级别事件到前端
    pub fn start_streaming(&mut self, bus: Option<EventBus>) -> Result<Receiver<Vec<i16>>> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

        tracing::info!("开始流式录音...");

        // 清空之前的数据
        self.full_audio_data
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.pending_samples
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        *self.agc_gain.lock().unwrap_or_else(|e| e.into_inner()) = 1.0;
        self.is_recording.store(true, Ordering::Release);
        // 重置降噪/AEC 内部状态，避免跨录音残留
        if let Some(ref mut reducer) = *self.noise_reducer.lock().unwrap_or_else(|e| e.into_inner()) {
            reducer.reset();
        }
        #[cfg(feature = "aec")]
        if let Some(ref mut aec) = *self.aec_state.lock().unwrap_or_else(|e| e.into_inner()) {
            aec.reset();
        }

        // 创建音频块通道（缓冲 500 个块，约 100 秒，远超任何 ASR 超时）
        let (chunk_tx, chunk_rx) = bounded::<Vec<i16>>(500);
        self.chunk_sender = Some(chunk_tx.clone());

        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| anyhow::anyhow!("没有找到默认音频输入设备"))?;

        let supported_config = device
            .default_input_config()
            .map_err(|e| anyhow::anyhow!("无法获取默认音频配置: {}", e))?;

        let config = supported_config.config();
        self.device_sample_rate = config.sample_rate.0;
        self.channels = config.channels;

        tracing::info!(
            "流式录音配置: 采样率={}Hz, 声道={}, 目标采样率={}Hz, 块大小={}样本",
            self.device_sample_rate,
            self.channels,
            TARGET_SAMPLE_RATE,
            CHUNK_SAMPLES
        );

        let ctx = Arc::new(StreamContext {
            is_recording: Arc::clone(&self.is_recording),
            full_audio_data: Arc::clone(&self.full_audio_data),
            pending_samples: Arc::clone(&self.pending_samples),
            agc_gain: Arc::clone(&self.agc_gain),
            vad_hangover: Arc::new(Mutex::new(0)),
            noise_reducer: Arc::clone(&self.noise_reducer),
            chunk_sender: chunk_tx,
            bus,
            device_sample_rate: self.device_sample_rate,
            channels: self.channels,
            last_emit_time: Mutex::new(Instant::now()),
            #[cfg(feature = "aec")]
            aec_state: Arc::clone(&self.aec_state),
            #[cfg(feature = "aec")]
            far_end_rx: Arc::clone(&self.far_end_rx),
            #[cfg(feature = "aec")]
            aec_frame_size: crate::aec::AEC_FRAME_SIZE,
        });

        let err_fn = |err| tracing::error!("录音流错误: {}", err);

        let stream = match supported_config.sample_format() {
            cpal::SampleFormat::F32 => {
                let ctx = Arc::clone(&ctx);
                device.build_input_stream(
                    &config,
                    move |data: &[f32], _: &cpal::InputCallbackInfo| ctx.process(data),
                    err_fn,
                    None,
                )?
            }
            cpal::SampleFormat::I16 => {
                let ctx = Arc::clone(&ctx);
                device.build_input_stream(
                    &config,
                    move |data: &[i16], _: &cpal::InputCallbackInfo| {
                        let f32_data: Vec<f32> =
                            data.iter().map(|&s| s as f32 / i16::MAX as f32).collect();
                        ctx.process(&f32_data);
                    },
                    err_fn,
                    None,
                )?
            }
            cpal::SampleFormat::U16 => {
                let ctx = Arc::clone(&ctx);
                device.build_input_stream(
                    &config,
                    move |data: &[u16], _: &cpal::InputCallbackInfo| {
                        let f32_data: Vec<f32> = data
                            .iter()
                            .map(|&s| (s as f32 - 32768.0) / 32768.0)
                            .collect();
                        ctx.process(&f32_data);
                    },
                    err_fn,
                    None,
                )?
            }
            _ => {
                self.is_recording.store(false, Ordering::Release);
                return Err(anyhow::anyhow!("不支持的采样格式"));
            }
        };

        // === 启动 loopback 环回采集（AEC 远端参考信号）===
        #[cfg(feature = "aec")]
        {
            let aec_active = self
                .aec_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some();
            if aec_active {
                let (far_tx, far_rx) = bounded::<Vec<f32>>(500);
                match crate::aec::start_loopback_capture(move |chunk| {
                    let _ = far_tx.try_send(chunk);
                }) {
                    Ok(lb_stream) => {
                        *self
                            .loopback_stream
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) = Some(lb_stream);
                        *self.far_end_rx.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(Arc::new(far_rx));
                        tracing::info!("AEC loopback 环回采集已启动");
                    }
                    Err(e) => {
                        tracing::warn!(
                            "启动 loopback 环回采集失败，AEC 将以静音参考运行（no-op）: {}",
                            e
                        );
                    }
                }
            }
        }

        if let Err(e) = stream.play() {
            self.is_recording.store(false, Ordering::Release);
            self.chunk_sender = None;
            return Err(e.into());
        }
        self.stream = Some(stream);

        tracing::info!("流式录音已启动");
        Ok(chunk_rx)
    }

    /// 停止流式录音，返回完整的音频数据（WAV 格式，用于备用方案）
    pub fn stop_streaming(&mut self) -> Result<Vec<u8>> {
        use hound::{WavSpec, WavWriter};
        use std::io::Cursor;

        tracing::info!("停止流式录音...");

        // 1. 通知音频回调停止，并 drop 流以等待回调线程退出
        self.is_recording.store(false, Ordering::Release);
        self.stream = None;

        // 2. 把末尾不足一个块的 pending 样本 flush 到通道（修复尾部丢字）
        let tail: Vec<f32> = self
            .pending_samples
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
        if let Some(sender) = self.chunk_sender.take() {
            if !tail.is_empty() {
                let mut chunk = tail;
                {
                    let mut gain = self.agc_gain.lock().unwrap_or_else(|e| e.into_inner());
                    apply_agc(&mut chunk, &mut gain);
                }
                {
                    let mut reducer = self
                        .noise_reducer
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if let Some(ref mut reducer) = *reducer {
                        let denoised = reducer.process(&chunk);
                        let copy_len = chunk.len().min(denoised.len());
                        chunk[..copy_len].copy_from_slice(&denoised[..copy_len]);
                    }
                }
                let _ = sender.try_send(Self::f32_to_i16(&chunk));
            }
            // drop sender 关闭通道，发送端消费者会收到 disconnect
        }

        // 停止 loopback 环回采集流（AEC 远端）
        #[cfg(feature = "aec")]
        {
            *self
                .loopback_stream
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            *self.far_end_rx.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }

        // 获取完整音频数据
        let raw_audio = self
            .full_audio_data
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();

        if raw_audio.is_empty() {
            return Err(anyhow::anyhow!("没有录制到音频数据"));
        }

        // 转换为单声道并降采样到 16kHz
        let mono_audio = Self::to_mono(&raw_audio, self.channels);
        let resampled_audio =
            Self::resample(&mono_audio, self.device_sample_rate, TARGET_SAMPLE_RATE);

        // 写入 WAV 格式
        let spec = WavSpec {
            channels: 1,
            sample_rate: TARGET_SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };

        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = WavWriter::new(&mut cursor, spec)?;
            for &sample in resampled_audio.iter() {
                let amplitude =
                    (sample * i16::MAX as f32).clamp(i16::MIN as f32, i16::MAX as f32) as i16;
                writer.write_sample(amplitude)?;
            }
            writer.finalize()?;
        }

        let wav_data = cursor.into_inner();
        tracing::info!("流式录音停止，完整音频: {} bytes", wav_data.len());

        // 验证音频有效性（过滤误触和静音）
        validate_audio(&wav_data)?;

        Ok(wav_data)
    }

    /// 检查是否正在录音
    pub fn is_recording(&self) -> bool {
        self.is_recording.load(Ordering::Acquire)
    }
}

// Windows WASAPI 的 cpal Stream 可安全跨线程 Drop。
unsafe impl Send for StreamingRecorder {}
unsafe impl Sync for StreamingRecorder {}