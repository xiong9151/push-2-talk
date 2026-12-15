// Windows Audio Session API (WASAPI) 集成
// 用于在录音时自动静音其他应用程序

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(target_os = "windows")]
use windows::core::Interface;
#[cfg(target_os = "windows")]
use windows::Win32::Media::Audio::{
    eMultimedia, eRender, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator,
    ISimpleAudioVolume, MMDeviceEnumerator,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};

/// RAII Guard for COM initialization
/// 确保 CoUninitialize 在作用域结束时被调用
/// 仅在 CoInitializeEx 返回 S_OK 时才调用 CoUninitialize
#[cfg(target_os = "windows")]
struct ComGuard {
    should_uninit: bool,
}

#[cfg(target_os = "windows")]
impl ComGuard {
    /// 初始化 COM（多线程模式）
    ///
    /// # 错误处理
    /// - 如果 COM 已在此线程初始化（返回 S_FALSE 或 RPC_E_CHANGED_MODE），
    ///   不调用 CoUninitialize，避免破坏线程的 COM 引用计数
    fn new() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };

        // S_OK (0x00000000): COM 由本调用成功初始化，需要调用 CoUninitialize
        // S_FALSE (0x00000001): COM 已在此线程初始化，不增长引用计数，不应调用 CoUninitialize
        // RPC_E_CHANGED_MODE (0x80010106): COM 已初始化但模式不匹配，不应调用 CoUninitialize
        if hr.0 == 0 {
            return Self {
                should_uninit: true,
            };
        }

        // 其他情况：COM 已初始化，不应调用 CoUninitialize
        Self {
            should_uninit: false,
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// 看门狗检查间隔（毫秒）
const WATCHDOG_INTERVAL_MS: u64 = 1000;

/// 录音会话超时时间（秒）
/// 如果录音持续超过这个时间，看门狗会强制重置状态并恢复音量
/// 这是防止"全静音卡死"的核弹级兜底机制
const SESSION_TIMEOUT_SECS: u64 = 180; // 3 分钟

/// 根据会话标识生成唯一 key。
/// 当 `GetSessionInstanceIdentifier` 不可用或返回空字符串时，退化为 `pid#index`。
fn session_key_from_identifier(identifier: Option<&str>, pid: u32, index: i32) -> String {
    match identifier {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => format!("{}#{}", pid, index),
    }
}

/// 判断某个音频会话是否应该被静音（纯逻辑，便于单元测试）。
/// 跳过自己、系统声音（PID 0）以及已跟踪的会话 key。
fn should_mute_session(pid: u32, key: &str, own_pid: u32, tracked: &HashSet<String>) -> bool {
    pid != 0 && pid != own_pid && !tracked.contains(key)
}

/// 从全局跟踪集合中删除僵尸 key（已不在系统中的会话），返回删除数量。
fn cleanup_zombie_keys(
    tracked: &mut HashSet<String>,
    zombies: &HashSet<String>,
) -> usize {
    let mut removed = 0;
    for key in zombies {
        if tracked.remove(key) {
            removed += 1;
        }
    }
    removed
}

/// 从 IAudioSessionControl2 获取会话唯一标识。
/// `GetSessionInstanceIdentifier` 返回由 COM 分配的 PWSTR，读取后需用 CoTaskMemFree 释放。
#[cfg(target_os = "windows")]
fn session_key(control2: &IAudioSessionControl2, pid: u32, index: i32) -> String {
    unsafe {
        match control2.GetSessionInstanceIdentifier() {
            Ok(pwstr) if !pwstr.is_null() => {
                let raw = pwstr.0;
                let mut len = 0usize;
                while *raw.add(len) != 0 {
                    len += 1;
                }
                let identifier = String::from_utf16_lossy(std::slice::from_raw_parts(raw, len));
                CoTaskMemFree(Some(raw as *const std::ffi::c_void));
                session_key_from_identifier(Some(identifier.as_str()), pid, index)
            }
            _ => session_key_from_identifier(None, pid, index),
        }
    }
}

/// 音频静音管理器
/// 负责在录音时静音其他应用，录音结束后恢复
/// 使用看门狗机制确保即使出现异常也能恢复静音状态
///
/// 安全机制：
/// 1. 引用计数：跟踪活跃会话数，只有归零时才触发恢复
/// 2. 超时强制重置：录音超过 3 分钟自动强制恢复（防止计数器锁死）
/// 3. 僵尸会话清理：自动清理已关闭应用的会话 key
/// 4. 中断检测：恢复过程中检测新会话，及时中止
pub struct AudioMuteManager {
    /// 当前进程 ID（避免静音自己）
    own_process_id: u32,
    /// 存储被我们静音的 Session 唯一 key（同一进程可能有多个音频会话）
    muted_keys: Arc<Mutex<HashSet<String>>>,
    /// 是否启用静音功能
    enabled: Arc<AtomicBool>,
    /// 当前活跃的录音会话计数（用于看门狗判断）
    active_sessions: Arc<AtomicU32>,
    /// 记录最后一次开始录音的时间，用于超时强制重置
    last_session_start: Arc<Mutex<Option<Instant>>>,
    /// 看门狗线程是否应该停止
    watchdog_stop: Arc<AtomicBool>,
    /// 看门狗线程句柄
    watchdog_handle: Option<thread::JoinHandle<()>>,
}

impl AudioMuteManager {
    /// 创建新的音频静音管理器
    pub fn new(enabled: bool) -> Self {
        let own_process_id = std::process::id();
        tracing::info!(
            "AudioMuteManager created, own_pid: {}, enabled: {}",
            own_process_id,
            enabled
        );

        let muted_keys = Arc::new(Mutex::new(HashSet::new()));
        let enabled_flag = Arc::new(AtomicBool::new(enabled));
        let active_sessions = Arc::new(AtomicU32::new(0));
        let last_session_start = Arc::new(Mutex::new(None));
        let watchdog_stop = Arc::new(AtomicBool::new(false));

        // 启动看门狗线程
        let watchdog_handle = Self::start_watchdog(
            Arc::clone(&muted_keys),
            Arc::clone(&enabled_flag),
            Arc::clone(&active_sessions),
            Arc::clone(&last_session_start),
            Arc::clone(&watchdog_stop),
            own_process_id,
        );

        Self {
            own_process_id,
            muted_keys,
            enabled: enabled_flag,
            active_sessions,
            last_session_start,
            watchdog_stop,
            watchdog_handle: Some(watchdog_handle),
        }
    }

    /// 启动看门狗线程
    /// 定期检查：
    /// 1. 如果没有活跃录音会话但有应用被静音，则自动恢复
    /// 2. 如果录音会话超时（>3分钟），强制重置状态并恢复音量（核弹级兜底）
    fn start_watchdog(
        muted_keys: Arc<Mutex<HashSet<String>>>,
        enabled: Arc<AtomicBool>,
        active_sessions: Arc<AtomicU32>,
        last_session_start: Arc<Mutex<Option<Instant>>>,
        stop_flag: Arc<AtomicBool>,
        own_process_id: u32,
    ) -> thread::JoinHandle<()> {
        thread::spawn(move || {
            tracing::info!("AudioMuteManager watchdog started");

            while !stop_flag.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(WATCHDOG_INTERVAL_MS));

                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }

                // 如果功能未启用：不再静音新会话，但若仍有被静音的应用则强制恢复
                // （例如禁用时恢复因设备繁忙失败，这里持续兜底重试）
                if !enabled.load(Ordering::Relaxed) {
                    let has_muted = {
                        let keys = muted_keys.lock().unwrap_or_else(|e| e.into_inner());
                        !keys.is_empty()
                    };
                    if has_muted {
                        tracing::warn!(
                            "Watchdog detected muted apps while disabled, force restoring..."
                        );
                        if let Err(e) = Self::restore_volumes_internal(
                            &muted_keys,
                            &active_sessions,
                            own_process_id,
                            false,
                        ) {
                            tracing::warn!("Watchdog disabled-state restore failed: {}", e);
                        }
                    }
                    continue;
                }

                let current_sessions = active_sessions.load(Ordering::Relaxed);

                // === 安全保险：超时强制重置 ===
                // 如果 sessions > 0 但持续时间超过 SESSION_TIMEOUT_SECS（防止程序逻辑卡死导致永远静音）
                let is_timeout = {
                    let start_opt = last_session_start.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(start) = *start_opt {
                        start.elapsed().as_secs() > SESSION_TIMEOUT_SECS
                    } else {
                        false
                    }
                };

                if is_timeout && current_sessions > 0 {
                    tracing::error!(
                        "⚠️ CRITICAL: Recording session timed out (>{}s). Forcing volume restore!",
                        SESSION_TIMEOUT_SECS
                    );
                    // 强制归零计数器
                    active_sessions.store(0, Ordering::Relaxed);
                    // 清除计时器
                    *last_session_start.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    // 继续执行下面的恢复逻辑
                }

                // === 正常的恢复检查 ===
                // 重新读取 active_sessions（因为上面可能刚刚重置了）
                if active_sessions.load(Ordering::Relaxed) == 0 {
                    let has_muted = {
                        let keys = muted_keys.lock().unwrap_or_else(|e| e.into_inner());
                        !keys.is_empty()
                    };

                    if has_muted {
                        tracing::warn!(
                            "Watchdog detected muted apps without active session, restoring..."
                        );
                        if let Err(e) = Self::restore_volumes_internal(
                            &muted_keys,
                            &active_sessions,
                            own_process_id,
                            true,
                        ) {
                            tracing::error!("Watchdog failed to restore volumes: {}", e);
                        }
                    }
                }
            }

            tracing::info!("AudioMuteManager watchdog stopped");
        })
    }

    /// 设置是否启用静音功能
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
        tracing::info!("AudioMuteManager enabled: {}", enabled);

        // 如果禁用，立即强制恢复所有静音的应用
        // 注意：此时可能仍在录音（active_sessions > 0），因此不能中断检测，必须使用 force 模式
        if !enabled {
            if let Err(e) = Self::restore_volumes_internal(
                &self.muted_keys,
                &self.active_sessions,
                self.own_process_id,
                false,
            ) {
                tracing::warn!("Failed to restore volumes when disabling: {}", e);
            }
        }
    }

    /// 检查是否启用
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// 开始录音会话（增加活跃计数）
    /// 只有从 0 变 1 时才重置计时器，代表一轮新的录音开始
    pub fn begin_session(&self) {
        let prev = self.active_sessions.fetch_add(1, Ordering::Relaxed);
        if prev == 0 {
            // 从 0 变 1，开始新的一轮录音，记录开始时间
            *self.last_session_start.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        }
        tracing::debug!("AudioMuteManager session started, active: {}", prev + 1);
    }

    /// 结束录音会话（减少活跃计数）
    /// 使用 fetch_update (CAS) 防止下溢，确保计数器不会变成 u32::MAX
    /// 计数器归零时清除开始时间
    pub fn end_session(&self) {
        let result = self
            .active_sessions
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |x| {
                if x > 0 {
                    Some(x - 1)
                } else {
                    None
                }
            });

        match result {
            Ok(prev) => {
                if prev == 1 {
                    // 从 1 变 0，本轮录音结束，清除计时器
                    *self.last_session_start.lock().unwrap_or_else(|e| e.into_inner()) = None;
                }
                tracing::debug!("AudioMuteManager session ended, active: {}", prev - 1);
            }
            Err(_) => {
                // 计数器已经是 0，不执行减法，记录警告
                tracing::warn!("AudioMuteManager end_session called but active_sessions already 0, ignoring to prevent underflow");
            }
        }
    }

    /// 静音所有其他音频应用
    /// 返回成功静音的应用数量
    /// 注意：不再清空之前的记录，新静音的应用会累加到列表中
    #[cfg(target_os = "windows")]
    pub fn mute_other_apps(&self) -> Result<usize, String> {
        if !self.is_enabled() {
            tracing::debug!("AudioMuteManager is disabled, skipping mute");
            return Ok(0);
        }

        unsafe {
            // 初始化 COM，使用 Multithreaded 模式以适应 Tauri 线程池
            // ComGuard::new() 仅在 S_OK 时调用 CoUninitialize，避免破坏线程 COM 引用计数
            let _com_guard = ComGuard::new();

            // 获取设备枚举器
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .map_err(|e| format!("Failed to create device enumerator: {}", e))?;

            // 获取默认音频输出设备
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eMultimedia)
                .map_err(|e| format!("Failed to get default endpoint: {}", e))?;

            // 获取音频会话管理器
            let session_manager: IAudioSessionManager2 = device
                .Activate(CLSCTX_ALL, None)
                .map_err(|e| format!("Failed to activate session manager: {}", e))?;

            // 获取会话枚举器
            let session_enumerator = session_manager
                .GetSessionEnumerator()
                .map_err(|e| format!("Failed to get session enumerator: {}", e))?;

            let count = session_enumerator
                .GetCount()
                .map_err(|e| format!("Failed to get session count: {}", e))?;

            let mut muted_count = 0;
            let mut muted_map = self.muted_keys.lock().unwrap_or_else(|e| e.into_inner());

            // 不再清空，改为累加模式

            tracing::debug!("Found {} audio sessions", count);

            for i in 0..count {
                if let Ok(control) = session_enumerator.GetSession(i) {
                    // 获取 IAudioSessionControl2 以访问进程信息
                    let control2: IAudioSessionControl2 = match control.cast() {
                        Ok(c) => c,
                        Err(_) => continue,
                    };

                    let pid = control2.GetProcessId().unwrap_or(0);

                    // 1/2/3. 跳过自己、系统声音 (PID 0) 以及已跟踪的会话 key
                    // （以 session key 去重：同一进程可能有多个音频会话，例如浏览器）
                    let key = session_key(&control2, pid, i);
                    if !should_mute_session(pid, &key, self.own_process_id, &muted_map) {
                        if pid == self.own_process_id {
                            tracing::debug!("Skipping own process (pid: {})", pid);
                        } else if pid == 0 {
                            tracing::debug!("Skipping system sounds (pid: 0)");
                        } else {
                            tracing::debug!(
                                "Already in muted list, skipping (pid: {}, key: {})",
                                pid,
                                key
                            );
                        }
                        continue;
                    }

                    // 获取音量控制接口
                    if let Ok(volume) = control.cast::<ISimpleAudioVolume>() {
                        if let Ok(is_muted) = volume.GetMute() {
                            // 4. 只静音当前未静音的应用
                            if !is_muted.as_bool() {
                                if volume.SetMute(true, std::ptr::null()).is_ok() {
                                    muted_map.insert(key.clone());
                                    muted_count += 1;
                                    tracing::debug!("Muted session (pid: {}, key: {})", pid, key);
                                }
                            } else {
                                tracing::debug!(
                                    "Session already muted externally, skipping (pid: {}, key: {})",
                                    pid,
                                    key
                                );
                            }
                        }
                    }
                }
            }

            tracing::info!(
                "Muted {} audio applications (total tracked: {})",
                muted_count,
                muted_map.len()
            );
            Ok(muted_count)
        }
    }

    /// 恢复之前被静音的应用
    /// 返回成功恢复的应用数量
    #[cfg(target_os = "windows")]
    pub fn restore_volumes(&self) -> Result<usize, String> {
        // 正常恢复：如果恢复过程中又开始新的录音，立即中止（让残留会话在下次恢复时处理）
        Self::restore_volumes_internal(
            &self.muted_keys,
            &self.active_sessions,
            self.own_process_id,
            true,
        )
    }

    /// 内部恢复实现（供看门狗、禁用与 Drop 使用）
    ///
    /// 安全机制：
    /// 1. 按会话 key 恢复，恢复成功一个从列表删除一个（同一进程的多个会话互不影响）
    /// 2. 中断检测：`abort_on_new_session == true` 时，如果恢复过程中用户又开始录音，立即停止恢复
    /// 3. 僵尸进程清理：自动清理已关闭应用的会话 key，防止看门狗空转
    #[cfg(target_os = "windows")]
    fn restore_volumes_internal(
        muted_keys: &Arc<Mutex<HashSet<String>>>,
        active_sessions: &Arc<AtomicU32>,
        _own_process_id: u32,
        abort_on_new_session: bool,
    ) -> Result<usize, String> {
        // 先快速检查是否有需要恢复的应用（避免不必要的 COM 初始化）
        let has_pending = {
            let muted_map = muted_keys.lock().unwrap_or_else(|e| e.into_inner());
            !muted_map.is_empty()
        };

        if !has_pending {
            tracing::debug!("No muted applications to restore");
            return Ok(0);
        }

        unsafe {
            // COM 初始化必须在锁定 muted_keys 之前完成，确保锁顺序一致：
            //   mute_other_apps:      COM init → muted_keys lock
            //   restore_volumes_internal: COM init → muted_keys lock  ← 保持一致
            // 避免死锁：一个线程持有 muted_keys 锁并等待 COM 初始化，
            // 另一个线程完成了 COM 初始化并等待 muted_keys 锁。
            let _com_guard = ComGuard::new();

            // 获取快照，放入 pending_keys 用于跟踪僵尸会话
            let mut pending_keys: HashSet<String> = {
                let muted_map = muted_keys.lock().unwrap_or_else(|e| e.into_inner());
                muted_map.iter().cloned().collect()
            };

            if pending_keys.is_empty() {
                tracing::debug!("No muted applications to restore");
                return Ok(0);
            }

            tracing::debug!("Restoring {} muted audio sessions", pending_keys.len());

            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .map_err(|e| format!("Failed to create device enumerator: {}", e))?;

            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eMultimedia)
                .map_err(|e| format!("Failed to get default endpoint: {}", e))?;

            let session_manager: IAudioSessionManager2 = device
                .Activate(CLSCTX_ALL, None)
                .map_err(|e| format!("Failed to activate session manager: {}", e))?;

            let session_enumerator = session_manager
                .GetSessionEnumerator()
                .map_err(|e| format!("Failed to get session enumerator: {}", e))?;

            let count = session_enumerator.GetCount().unwrap_or(0);

            let mut restored_count = 0;

            for i in 0..count {
                // === 中断检测 ===
                // 如果在恢复过程中用户又按下了录音键，立即停止恢复
                // 这样残留的 muted_keys 会在 mute_other_apps 中被跳过，保持静音（正确行为）
                // 禁用静音或 Drop 时使用 force 模式（false），即使仍在录音也必须全部恢复
                if abort_on_new_session && active_sessions.load(Ordering::Relaxed) > 0 {
                    tracing::info!(
                        "New session started during restore, aborting restore operation"
                    );
                    return Ok(restored_count);
                }

                if let Ok(control) = session_enumerator.GetSession(i) {
                    let control2: IAudioSessionControl2 = match control.cast() {
                        Ok(c) => c,
                        Err(_) => continue,
                    };

                    let pid = control2.GetProcessId().unwrap_or(0);
                    let key = session_key(&control2, pid, i);

                    // 如果这个会话 key 在我们的待处理列表里
                    if pending_keys.contains(&key) {
                        // 无论恢复成功与否，都说明这个会话还存在
                        // 从 pending_keys 中移除（剩下的就是僵尸会话）
                        pending_keys.remove(&key);

                        if let Ok(volume) = control.cast::<ISimpleAudioVolume>() {
                            if volume.SetMute(false, std::ptr::null()).is_ok() {
                                // 恢复成功后，立即从全局列表中删除
                                {
                                    let mut muted_map =
                                        muted_keys.lock().unwrap_or_else(|e| e.into_inner());
                                    muted_map.remove(&key);
                                }
                                restored_count += 1;
                                tracing::debug!("Restored audio session (pid: {}, key: {})", pid, key);
                            } else {
                                // 恢复失败：保留在全局列表中，由后续恢复/看门狗重试
                                tracing::warn!(
                                    "Failed to unmute audio session (pid: {}, key: {}), will retry",
                                    pid,
                                    key
                                );
                            }
                        }
                    }
                }
            }

            // === 僵尸会话清理 ===
            // 循环结束后，pending_keys 里剩下的就是"在 muted_keys 里，但没在系统活跃会话里找到"的 key
            // 说明这些会话已经结束。必须从全局集合里删掉它们，否则看门狗会死循环空转。
            if !pending_keys.is_empty() {
                let mut muted_map = muted_keys.lock().unwrap_or_else(|e| e.into_inner());
                let removed = cleanup_zombie_keys(&mut muted_map, &pending_keys);
                drop(muted_map);
                tracing::info!("Cleaned up {} zombie audio sessions", removed);
            }

            tracing::info!("Restored {} audio applications", restored_count);
            Ok(restored_count)
        }
    }
}

/// 确保在 AudioMuteManager 销毁时恢复所有被静音的应用并停止看门狗
impl Drop for AudioMuteManager {
    fn drop(&mut self) {
        tracing::debug!("AudioMuteManager dropping...");

        // 停止看门狗线程
        self.watchdog_stop.store(true, Ordering::Relaxed);

        // 强制恢复所有静音的应用（即使仍有活跃会话计数也要恢复）
        if let Err(e) = Self::restore_volumes_internal(
            &self.muted_keys,
            &self.active_sessions,
            self.own_process_id,
            false,
        ) {
            tracing::warn!("Failed to restore volumes on drop: {}", e);
        }

        // 等待看门狗线程结束（最多等待2秒）
        if let Some(handle) = self.watchdog_handle.take() {
            // 将 join 放入独立线程，避免当前线程无限阻塞
            // 看门狗线程在 stop_flag 置位后会在下一次循环退出，无需阻塞等待
            thread::spawn(move || {
                if let Err(e) = handle.join() {
                    tracing::warn!("Watchdog thread panicked: {:?}", e);
                }
            });
        }

        tracing::debug!("AudioMuteManager dropped");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_session_key_uses_identifier_when_present() {
        assert_eq!(
            session_key_from_identifier(Some("session-abc"), 123, 4),
            "session-abc"
        );
    }

    #[test]
    fn test_session_key_falls_back_when_missing_or_empty() {
        assert_eq!(session_key_from_identifier(None, 123, 4), "123#4");
        assert_eq!(session_key_from_identifier(Some(""), 123, 4), "123#4");
    }

    #[test]
    fn test_should_mute_session_skips_self_system_and_tracked() {
        let mut tracked = HashSet::new();
        tracked.insert("pid1-session-a".to_string());

        // 自己 / 系统声音 / 已跟踪会话均跳过
        assert!(!should_mute_session(10, "own", 10, &tracked));
        assert!(!should_mute_session(0, "sys", 10, &tracked));
        assert!(!should_mute_session(
            20,
            "pid1-session-a",
            10,
            &tracked
        ));
        // 同一 PID 的新会话（不同 key）应被静音
        assert!(should_mute_session(20, "pid1-session-b", 10, &tracked));
    }

    #[test]
    fn test_multiple_sessions_same_pid_are_tracked_independently() {
        let mut tracked = HashSet::new();
        tracked.insert("pid1-session-a".to_string());
        assert!(should_mute_session(100, "pid1-session-b", 999, &tracked));
        tracked.insert("pid1-session-b".to_string());
        assert_eq!(tracked.len(), 2);
        assert!(!should_mute_session(100, "pid1-session-b", 999, &tracked));
    }

    #[test]
    fn test_cleanup_zombie_keys_removes_only_unseen() {
        let mut tracked = HashSet::new();
        tracked.insert("alive-1".to_string());
        tracked.insert("alive-2".to_string());
        tracked.insert("zombie-1".to_string());
        tracked.insert("zombie-2".to_string());

        let mut zombies = HashSet::new();
        zombies.insert("zombie-1".to_string());
        zombies.insert("zombie-2".to_string());
        zombies.insert("not-in-tracked".to_string());

        assert_eq!(cleanup_zombie_keys(&mut tracked, &zombies), 2);
        assert!(tracked.contains("alive-1"));
        assert!(tracked.contains("alive-2"));
        assert!(!tracked.contains("zombie-1"));
        assert!(!tracked.contains("zombie-2"));
    }
}
