// 焦点管理模块
//
// 提供悬浮窗隐藏和目标窗口焦点恢复功能
// 确保文本能正确输入到用户原本操作的窗口

use std::time::Duration;

use crate::events::{AppEvent, EventBus};
use crate::win32_input;

/// 隐藏悬浮窗并恢复目标窗口焦点。
///
/// 返回实际恢复成功的窗口句柄（`None` 表示目标窗口无效或恢复失败）。
/// 重写后目标窗口固定为触发热键时保存的窗口，不再跟随当前前台窗口。
pub async fn hide_overlay_and_restore_focus(
    events: &EventBus,
    target_hwnd: Option<isize>,
) -> Option<isize> {
    events.emit(AppEvent::OverlayHide);
    tokio::time::sleep(Duration::from_millis(50)).await;

    let mut restored = None;
    match target_hwnd {
        Some(hwnd) => {
            tracing::info!("Pipeline: 恢复目标窗口焦点 (0x{:X})...", hwnd);
            if !win32_input::is_valid_insertion_target(hwnd) {
                tracing::warn!("Pipeline: 目标窗口已无效或不可插入，跳过焦点恢复");
            } else if win32_input::restore_focus_with_verify(hwnd, 3) {
                tracing::info!("Pipeline: 焦点恢复成功");
                restored = Some(hwnd);
            } else {
                tracing::warn!("Pipeline: 焦点恢复失败，粘贴可能不会生效到目标窗口");
            }
        }
        None => tracing::warn!("Pipeline: 没有保存目标窗口句柄，跳过焦点恢复"),
    }

    // 等待焦点稳定
    tokio::time::sleep(Duration::from_millis(100)).await;
    restored
}

/// 验证当前焦点是否在目标窗口
pub fn verify_focus(target_hwnd: Option<isize>) -> bool {
    match target_hwnd {
        Some(hwnd) => win32_input::verify_foreground_window(hwnd),
        None => false,
    }
}