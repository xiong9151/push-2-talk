// Windows 系统集成模块
//
// 提供纯 Win32 / Windows 原生实现：
// - 系统托盘（tray-icon + muda 菜单）
// - 单实例互斥量 + 唤醒已有窗口
// - 开机自启动（HKCU\...\Run 注册表）
// - 使用默认浏览器打开链接（ShellExecuteW）
// - 显示器工作区与 DPI 缩放（支持多显示器）
//
// 本文件仅面向 Windows 10/11，不做跨平台抽象。

use std::io;
use std::path::Path;
use std::sync::{Once, OnceLock};

use crossbeam_channel::{unbounded, Receiver, Sender};
use tray_icon::menu::{
    CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{
    Icon as TrayIconImage, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder,
    TrayIconEvent,
};

use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
use winreg::RegKey;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, HWND, POINT, ERROR_ALREADY_EXISTS};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
    MONITORINFO,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{GetScaleFactorForMonitor, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetCursorPos, GetWindowLongW, IsIconic, SetForegroundWindow, SetWindowLongW,
    SetWindowPos, ShowWindow, GWL_STYLE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, WS_BORDER, WS_CAPTION,
    WS_DLGFRAME, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};

#[link(name = "dwmapi")]
extern "system" {
    fn DwmSetWindowAttribute(
        hwnd: isize,
        dw_attribute: u32,
        pv_attribute: *const core::ffi::c_void,
        cb_attribute: u32,
    ) -> i32;
}

/// 去掉浮窗（overlay / notification / result panel）的原生窗口边框与 DWM 圆角/描边。
///
/// eframe 的透明子 viewport 虽然设置了 `with_decorations(false)`，但 Windows 上仍会
/// 保留窗口样式里的边框/标题栏位或 DWM 的 1px 描边，在透明区域外形成一圈方形边框。
/// 这里直接清理 WS_CAPTION/WS_BORDER/WS_THICKFRAME 等样式并关闭 DWM 边框渲染。
pub fn strip_floating_window_frame(title: &str) {
    let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let Ok(hwnd) = FindWindowW(PCWSTR::null(), PCWSTR(wide.as_ptr())) else {
            return;
        };
        if hwnd.0.is_null() {
            return;
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        let remove = (WS_CAPTION.0
            | WS_BORDER.0
            | WS_DLGFRAME.0
            | WS_THICKFRAME.0
            | WS_SYSMENU.0
            | WS_MINIMIZEBOX.0
            | WS_MAXIMIZEBOX.0) as i32;
        let new_style = (style & !remove) | WS_POPUP.0 as i32;
        if new_style != style {
            SetWindowLongW(hwnd, GWL_STYLE, new_style);
            let _ = SetWindowPos(
                hwnd,
                HWND(std::ptr::null_mut()),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
        // DWMWA_NCRENDERING_POLICY = 2, DWMNCRP_DISABLED = 1
        let ncrender: u32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd.0 as isize,
            2,
            &ncrender as *const u32 as *const core::ffi::c_void,
            4,
        );
        // DWMWA_WINDOW_CORNER_PREFERENCE = 33, DWMWCP_DONOTROUND = 1
        let corner: u32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd.0 as isize,
            33,
            &corner as *const u32 as *const core::ffi::c_void,
            4,
        );
        // DWMWA_BORDER_COLOR = 34, DWMWA_COLOR_NONE = 0xFFFFFFFE
        let border: u32 = 0xFFFF_FFFE;
        let _ = DwmSetWindowAttribute(
            hwnd.0 as isize,
            34,
            &border as *const u32 as *const core::ffi::c_void,
            4,
        );
    }
}

use crate::config::AsrProvider;

// ============================================================================
// 系统托盘
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
pub enum TrayAction {
    ShowWindow,
    Quit,
    TogglePostProcess,
    ToggleDictionaryEnhancement,
    SwitchAsr(AsrProvider),
}

// `AsrProvider` 仅派生 PartialEq（未派生 Eq），这里为 TrayAction 手动补齐 Eq，
// 保持对外要求的 `PartialEq + Eq` 接口而无需改动 config.rs。
impl Eq for TrayAction {}

const MENU_ID_SHOW_WINDOW: &str = "show_window";
const MENU_ID_TOGGLE_POST: &str = "toggle_post";
const MENU_ID_TOGGLE_DICT: &str = "toggle_dict";
const MENU_ID_ASR_QWEN: &str = "asr_qwen";
const MENU_ID_ASR_DOUBAO: &str = "asr_doubao";
const MENU_ID_ASR_DOUBAO_IME: &str = "asr_doubao_ime";
const MENU_ID_QUIT: &str = "quit";

/// 全局托盘动作通道。
///
/// tray-icon / muda 的事件处理器是进程级一次性注册（OnceCell），因此使用全局
/// 通道 + 一次性处理器；`Tray` 持有 Receiver 的克隆，即使托盘被重建也能继续工作。
static TRAY_CHANNEL: OnceLock<(Sender<TrayAction>, Receiver<TrayAction>)> = OnceLock::new();

fn tray_channel() -> &'static (Sender<TrayAction>, Receiver<TrayAction>) {
    TRAY_CHANNEL.get_or_init(|| unbounded())
}

fn tray_action_for_menu_id(id: &str) -> Option<TrayAction> {
    match id {
        MENU_ID_SHOW_WINDOW => Some(TrayAction::ShowWindow),
        MENU_ID_TOGGLE_POST => Some(TrayAction::TogglePostProcess),
        MENU_ID_TOGGLE_DICT => Some(TrayAction::ToggleDictionaryEnhancement),
        MENU_ID_ASR_QWEN => Some(TrayAction::SwitchAsr(AsrProvider::Qwen)),
        MENU_ID_ASR_DOUBAO => Some(TrayAction::SwitchAsr(AsrProvider::Doubao)),
        MENU_ID_ASR_DOUBAO_IME => Some(TrayAction::SwitchAsr(AsrProvider::DoubaoIme)),
        MENU_ID_QUIT => Some(TrayAction::Quit),
        _ => None,
    }
}

fn ensure_tray_event_handlers() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // 菜单项点击
        MenuEvent::set_event_handler(Some(|event: MenuEvent| {
            if let Some(action) = tray_action_for_menu_id(event.id.as_ref()) {
                let _ = tray_channel().0.send(action);
            }
        }));

        // 托盘图标左键抬起 -> 显示主窗口（右键弹出菜单由 tray-icon 处理）
        TrayIconEvent::set_event_handler(Some(|event: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let _ = tray_channel().0.send(TrayAction::ShowWindow);
            }
        }));
    });
}

pub struct Tray {
    pub actions: Receiver<TrayAction>,
    /// 保持托盘图标存活（Drop 时自动移除托盘图标）。
    _tray_icon: TrayIcon,
    /// 保持根菜单存活（tray-icon 内部持有其克隆）。
    _menu: Menu,
    post_item: CheckMenuItem,
    dictionary_item: CheckMenuItem,
    qwen_item: CheckMenuItem,
    doubao_item: CheckMenuItem,
    doubao_ime_item: CheckMenuItem,
}

impl Tray {
    /// 创建托盘图标与菜单。
    ///
    /// **必须**在 UI 主线程（winit/eframe 事件循环内，例如 `eframe::App::new`）调用：
    /// tray-icon 在 Windows 上会创建一个隐藏消息窗口，依赖该线程的消息循环来派发
    /// 菜单/点击事件。eframe 默认在主线程运行 winit 事件循环并泵消息，满足要求。
    pub fn new() -> Result<Self, String> {
        ensure_tray_event_handlers();

        // 初始勾选状态尽量与磁盘配置一致；读取失败时退回默认配置。
        let cfg = crate::config::AppConfig::load()
            .map(|(cfg, _migrated)| cfg)
            .unwrap_or_else(|_| crate::config::AppConfig::new());
        let post_enabled = cfg.enable_llm_post_process;
        let dict_enabled = cfg.enable_dictionary_enhancement;
        let active_provider = cfg.asr_config.selection.active_provider.clone();

        let menu = Menu::new();

        let show_item = MenuItem::with_id(MENU_ID_SHOW_WINDOW, "显示主窗口", true, None);
        let post_item =
            CheckMenuItem::with_id(MENU_ID_TOGGLE_POST, "切换语句润色", true, post_enabled, None);
        let dictionary_item = CheckMenuItem::with_id(
            MENU_ID_TOGGLE_DICT,
            "切换词库增强",
            true,
            dict_enabled,
            None,
        );

        let asr_submenu = Submenu::with_id("asr_engine", "ASR 引擎", true);
        let qwen_item = CheckMenuItem::with_id(
            MENU_ID_ASR_QWEN,
            "Qwen",
            true,
            active_provider == AsrProvider::Qwen,
            None,
        );
        let doubao_item = CheckMenuItem::with_id(
            MENU_ID_ASR_DOUBAO,
            "豆包",
            true,
            active_provider == AsrProvider::Doubao,
            None,
        );
        let doubao_ime_item = CheckMenuItem::with_id(
            MENU_ID_ASR_DOUBAO_IME,
            "豆包输入法",
            true,
            active_provider == AsrProvider::DoubaoIme,
            None,
        );
        asr_submenu
            .append(&qwen_item)
            .map_err(|e| format!("构建 ASR 子菜单失败: {e}"))?;
        asr_submenu
            .append(&doubao_item)
            .map_err(|e| format!("构建 ASR 子菜单失败: {e}"))?;
        asr_submenu
            .append(&doubao_ime_item)
            .map_err(|e| format!("构建 ASR 子菜单失败: {e}"))?;

        let quit_item = MenuItem::with_id(MENU_ID_QUIT, "退出", true, None);

        menu.append(&show_item)
            .map_err(|e| format!("构建托盘菜单失败: {e}"))?;
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|e| format!("构建托盘菜单失败: {e}"))?;
        menu.append(&post_item)
            .map_err(|e| format!("构建托盘菜单失败: {e}"))?;
        menu.append(&dictionary_item)
            .map_err(|e| format!("构建托盘菜单失败: {e}"))?;
        menu.append(&asr_submenu)
            .map_err(|e| format!("构建托盘菜单失败: {e}"))?;
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|e| format!("构建托盘菜单失败: {e}"))?;
        menu.append(&quit_item)
            .map_err(|e| format!("构建托盘菜单失败: {e}"))?;

        let icon_bytes: &[u8] = include_bytes!("../icons/32x32.png");
        let decoded = image::load_from_memory(icon_bytes)
            .map_err(|e| format!("解析托盘图标失败: {e}"))?;
        let rgba = decoded.to_rgba8();
        let (width, height) = rgba.dimensions();
        let icon = TrayIconImage::from_rgba(rgba.into_raw(), width, height)
            .map_err(|e| format!("创建托盘图标失败: {e}"))?;

        let tray_icon = TrayIconBuilder::new()
            .with_tooltip("PushToTalk")
            .with_icon(icon)
            .with_menu(Box::new(menu.clone()))
            // 左键点击用于显示主窗口；右键点击弹出菜单
            .with_menu_on_left_click(false)
            .with_menu_on_right_click(true)
            .build()
            .map_err(|e| format!("创建系统托盘失败: {e}"))?;

        Ok(Self {
            actions: tray_channel().1.clone(),
            _tray_icon: tray_icon,
            _menu: menu,
            post_item,
            dictionary_item,
            qwen_item,
            doubao_item,
            doubao_ime_item,
        })
    }

    /// 根据配置同步菜单勾选状态。
    pub fn sync_state(
        &self,
        post_process_enabled: bool,
        dict_enhancement_enabled: bool,
        provider: &AsrProvider,
    ) {
        self.post_item.set_checked(post_process_enabled);
        self.dictionary_item.set_checked(dict_enhancement_enabled);
        self.qwen_item.set_checked(*provider == AsrProvider::Qwen);
        self.doubao_item.set_checked(*provider == AsrProvider::Doubao);
        self.doubao_ime_item
            .set_checked(*provider == AsrProvider::DoubaoIme);
    }
}

// ============================================================================
// 单实例
// ============================================================================

pub struct SingleInstanceGuard {
    handle: HANDLE,
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

const SINGLE_INSTANCE_MUTEX_NAME: &str = "Local\\PushToTalkSingleInstance";
const MAIN_WINDOW_TITLE: &str = "PushToTalk";

fn to_wide_null(value: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(value)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// 尝试获取单实例锁。
///
/// - 第一个实例：返回 `Ok(guard)`，guard 存活期间持有互斥量（Drop 时自动关闭句柄）。
/// - 已有实例：尝试恢复/唤起标题为 "PushToTalk" 的主窗口并置前，然后返回
///   `Err("already_running")`。
pub fn try_acquire_single_instance() -> Result<SingleInstanceGuard, String> {
    let name = to_wide_null(SINGLE_INSTANCE_MUTEX_NAME);
    let result = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) };
    // 必须在其他 Win32 调用前立即读取 GetLastError
    let last_error = unsafe { GetLastError() };
    let handle = result.map_err(|e| format!("创建单实例互斥量失败: {e}"))?;

    if last_error == ERROR_ALREADY_EXISTS {
        // 关闭本进程获得的重复句柄，不影响已有实例持有的互斥量
        unsafe {
            let _ = CloseHandle(handle);
        }
        focus_existing_main_window();
        return Err("already_running".to_string());
    }

    Ok(SingleInstanceGuard { handle })
}

fn focus_existing_main_window() {
    let title = to_wide_null(MAIN_WINDOW_TITLE);
    unsafe {
        if let Ok(hwnd) = FindWindowW(PCWSTR::null(), PCWSTR(title.as_ptr())) {
            if !hwnd.is_invalid() {
                if IsIconic(hwnd).0 != 0 {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                } else {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                }
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }
}

// ============================================================================
// 开机自启动（注册表）
// ============================================================================

const AUTOSTART_RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const AUTOSTART_VALUE_NAME: &str = "PushToTalk";

fn autostart_command(exe: &Path) -> String {
    format!("\"{}\" --minimized", exe.display())
}

/// 设置/取消开机自启动：HKCU\Software\Microsoft\Windows\CurrentVersion\Run
/// 值名 "PushToTalk" = "\"<current_exe>\" --minimized"
pub fn set_autostart(enabled: bool) -> Result<(), String> {
    if enabled {
        let exe = std::env::current_exe().map_err(|e| format!("获取当前程序路径失败: {e}"))?;
        let value = autostart_command(&exe);
        let (key, _disposition) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(AUTOSTART_RUN_KEY)
            .map_err(|e| format!("打开自启动注册表项失败: {e}"))?;
        key.set_value(AUTOSTART_VALUE_NAME, &value)
            .map_err(|e| format!("写入开机自启动设置失败: {e}"))?;
        Ok(())
    } else {
        let key = match RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(AUTOSTART_RUN_KEY, KEY_READ | KEY_WRITE)
        {
            Ok(key) => key,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("打开自启动注册表项失败: {e}")),
        };
        match key.delete_value(AUTOSTART_VALUE_NAME) {
            Ok(()) => Ok(()),
            Err(e)
                if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(2) =>
            {
                // 值本就不存在，视为成功
                Ok(())
            }
            Err(e) => Err(format!("删除开机自启动设置失败: {e}")),
        }
    }
}

pub fn get_autostart() -> Result<bool, String> {
    let key = match RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(AUTOSTART_RUN_KEY, KEY_READ)
    {
        Ok(key) => key,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("打开自启动注册表项失败: {e}")),
    };
    match key.get_value::<String, _>(AUTOSTART_VALUE_NAME) {
        Ok(value) => Ok(!value.trim().is_empty()),
        Err(e) if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(2) => Ok(false),
        Err(e) => Err(format!("读取开机自启动设置失败: {e}")),
    }
}

// ============================================================================
// 打开 URL / 路径
// ============================================================================

fn to_wide_os(value: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    value
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// 通过 ShellExecuteW 使用系统默认程序打开 URL（或本地路径）。
pub fn open_url(url: &str) -> Result<(), String> {
    let operation = to_wide_null("open");
    let target = to_wide_os(std::ffi::OsStr::new(url));
    let result = unsafe {
        ShellExecuteW(
            HWND::default(),
            PCWSTR(operation.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = result.0 as isize;
    if code <= 32 {
        Err(format!("打开链接失败 (ShellExecuteW 错误码 {code})"))
    } else {
        Ok(())
    }
}

// ============================================================================
// 显示器工作区
// ============================================================================

#[derive(Debug, Clone, Copy)]
pub struct MonitorArea {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub scale_factor: f32,
}

fn monitor_scale_factor(hmon: HMONITOR) -> f32 {
    let mut dpi_x = 0u32;
    let mut dpi_y = 0u32;
    if unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_ok()
        && dpi_x > 0
    {
        return dpi_x as f32 / 96.0;
    }
    // 部分环境下 GetDpiForMonitor 可能失败（例如 DPI 感知设置差异），回退到 Shell API
    if let Ok(scale) = unsafe { GetScaleFactorForMonitor(hmon) } {
        if scale.0 > 0 {
            return scale.0 as f32 / 100.0;
        }
    }
    1.0
}

fn monitor_work_area(hmon: HMONITOR) -> Option<MonitorArea> {
    if hmon.is_invalid() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut info) }.0 == 0 {
        return None;
    }
    let rc = info.rcWork;
    Some(MonitorArea {
        x: rc.left,
        y: rc.top,
        width: rc.right - rc.left,
        height: rc.bottom - rc.top,
        scale_factor: monitor_scale_factor(hmon),
    })
}

/// 光标所在显示器的工作区（排除任务栏），物理像素 + DPI 缩放系数。
pub fn cursor_monitor_work_area() -> Option<MonitorArea> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }.ok()?;
    let hmon = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    monitor_work_area(hmon)
}

/// 主显示器的工作区（回退方案）。
pub fn primary_monitor_work_area() -> Option<MonitorArea> {
    let hmon = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    monitor_work_area(hmon)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autostart_command_formats_quoted_exe_with_minimized_flag() {
        let exe = Path::new(r"C:\Program Files\PushToTalk\push-to-talk.exe");
        assert_eq!(
            autostart_command(exe),
            r#""C:\Program Files\PushToTalk\push-to-talk.exe" --minimized"#
        );
    }

    #[test]
    fn tray_menu_ids_map_to_expected_actions() {
        assert_eq!(
            tray_action_for_menu_id("show_window"),
            Some(TrayAction::ShowWindow)
        );
        assert_eq!(
            tray_action_for_menu_id("toggle_post"),
            Some(TrayAction::TogglePostProcess)
        );
        assert_eq!(
            tray_action_for_menu_id("toggle_dict"),
            Some(TrayAction::ToggleDictionaryEnhancement)
        );
        assert_eq!(
            tray_action_for_menu_id("asr_qwen"),
            Some(TrayAction::SwitchAsr(AsrProvider::Qwen))
        );
        assert_eq!(
            tray_action_for_menu_id("asr_doubao"),
            Some(TrayAction::SwitchAsr(AsrProvider::Doubao))
        );
        assert_eq!(
            tray_action_for_menu_id("asr_doubao_ime"),
            Some(TrayAction::SwitchAsr(AsrProvider::DoubaoIme))
        );
        assert_eq!(tray_action_for_menu_id("quit"), Some(TrayAction::Quit));
        assert_eq!(tray_action_for_menu_id("unknown"), None);
    }

    #[test]
    fn tray_action_equality_works_for_asr_providers() {
        assert_eq!(
            TrayAction::SwitchAsr(AsrProvider::Qwen),
            TrayAction::SwitchAsr(AsrProvider::Qwen)
        );
        assert_ne!(
            TrayAction::SwitchAsr(AsrProvider::Qwen),
            TrayAction::SwitchAsr(AsrProvider::Doubao)
        );
    }

    #[test]
    fn wide_strings_are_null_terminated() {
        let wide = to_wide_null("PushToTalk");
        assert_eq!(wide.last().copied(), Some(0));
        assert_eq!(
            String::from_utf16_lossy(&wide[..wide.len() - 1]),
            "PushToTalk"
        );
    }
}