use rodio::{OutputStream, OutputStreamHandle, Sink, Source};
use std::io::Cursor;

// 在编译时嵌入提示音 WAV 文件
const START_BEEP: &[u8] = include_bytes!("../resources/start_beep.wav");
const STOP_BEEP: &[u8] = include_bytes!("../resources/stop_beep.wav");
const NOTIFICATION_SOUND: &[u8] = include_bytes!("../resources/notification.ogg");

// 音量系数 (0.0 - 1.0)
const VOLUME: f32 = 0.2;

/// 预初始化的音频输出句柄（Send + Sync，可安全跨线程使用）
static STREAM_HANDLE: std::sync::OnceLock<OutputStreamHandle> = std::sync::OnceLock::new();

/// 提前初始化音频输出句柄，消除首次按键延迟
pub fn preinit() {
    if STREAM_HANDLE.get().is_some() {
        return;
    }
    if let Ok((stream, handle)) = OutputStream::try_default() {
        Box::leak(Box::new(stream)); // 永久保持音频设备活跃
        let _ = STREAM_HANDLE.set(handle);
    }
}

fn with_handle<F: FnOnce(&OutputStreamHandle)>(f: F) -> Result<(), String> {
    preinit();
    if let Some(handle) = STREAM_HANDLE.get() {
        f(handle);
        Ok(())
    } else {
        // 回退：临时打开输出流
        let (_stream, handle) = OutputStream::try_default()
            .map_err(|e| format!("无法初始化音频输出: {}", e))?;
        f(&handle);
        Ok(())
    }
}

/// 在后台线程中播放内嵌提示音（非阻塞）
fn play_wav(data: &'static [u8], volume: f32) {
    if let Some(handle) = STREAM_HANDLE.get() {
        std::thread::spawn(move || {
            if let Ok(sink) = Sink::try_new(handle) {
                let cursor = Cursor::new(data);
                if let Ok(source) = rodio::Decoder::new(cursor) {
                    sink.append(source.amplify(volume));
                    sink.sleep_until_end();
                }
            }
        });
    }
}

/// 播放提示音（非阻塞）
pub fn play_notification() {
    play_wav(NOTIFICATION_SOUND, VOLUME);
}

/// 播放"开始录音"提示音 — 木琴升调：C5→E5→G5
pub fn play_start_beep() {
    play_wav(START_BEEP, 0.3);
}

/// 播放"停止录音"提示音 — 木琴降调：G5→E5→C5
pub fn play_stop_beep() {
    play_wav(STOP_BEEP, 0.3);
}

/// 播放 WAV 文件（用于录音诊断）
///
/// 同步播放直到音频结束（不再固定 sleep 10 秒，也不会截断长音频）。
/// 在 async 上下文中请使用 `tokio::task::spawn_blocking` 调用。
pub fn play_wav_file(path: &str) -> Result<(), String> {
    use std::fs::File;
    use std::io::BufReader;

    let file = File::open(path).map_err(|e| format!("无法打开音频文件: {}", e))?;
    let source = rodio::Decoder::new(BufReader::new(file))
        .map_err(|e| format!("无法解码音频: {}", e))?;

    with_handle(|handle| {
        if let Ok(sink) = Sink::try_new(handle) {
            sink.append(source);
            sink.sleep_until_end();
        }
    })
}

/// 播放音频缓冲区（f32 格式，16kHz）
/// 用于播放降噪后的音频试听。同步播放直到结束。
pub fn play_audio_buffer(samples: &[f32]) -> Result<(), String> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut wav_data = Vec::new();
    {
        let mut writer =
            hound::WavWriter::new(Cursor::new(&mut wav_data), spec).map_err(|e| e.to_string())?;
        for &sample in samples {
            let amplitude = (sample * 32768.0).clamp(-32768.0, 32767.0) as i16;
            writer.write_sample(amplitude).map_err(|e| e.to_string())?;
        }
        writer.finalize().map_err(|e| e.to_string())?;
    }
    let cursor = Cursor::new(wav_data);
    let source = rodio::Decoder::new(cursor).map_err(|e| e.to_string())?;
    with_handle(|handle| {
        if let Ok(sink) = Sink::try_new(handle) {
            sink.append(source.convert_samples::<f32>());
            sink.sleep_until_end();
        }
    })
}