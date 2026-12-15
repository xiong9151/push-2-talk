//! Native egui interface hosting four native windows:
//! - main configuration window (root eframe viewport)
//! - overlay (recording pill / results list, transparent + always-on-top)
//! - vocabulary-learning notification stack
//! - assistant result panel

pub mod floating;
pub mod main_window;
pub mod markdown;
pub mod pages;
pub mod theme;
pub mod widgets;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::Receiver;
use egui::{Pos2, ViewportBuilder, ViewportCommand, ViewportId};

use crate::app::Core;
use crate::events::AppEvent;
use crate::system::{self, MonitorArea, Tray, TrayAction};

const OVERLAY_SIZE: [f32; 2] = [400.0, 320.0];
const NOTIFICATION_SIZE: [f32; 2] = [360.0, 600.0];
const RESULT_PANEL_SIZE: [f32; 2] = [520.0, 620.0];

pub fn run_app(
    core: Arc<Core>,
    events_rx: Receiver<AppEvent>,
    start_minimized: bool,
    startup_error: Option<String>,
) -> eframe::Result {
    // Cap the initial window to the primary monitor's work area so small / scaled
    // displays don't clip the bottom of the sidebar or the preferences page.
    let mut initial_size = [1200.0f32, 800.0f32];
    if let Some(area) = system::primary_monitor_work_area() {
        let scale = if area.scale_factor > 0.0 {
            area.scale_factor
        } else {
            1.0
        };
        let logical_w = area.width as f32 / scale;
        let logical_h = area.height as f32 / scale;
        initial_size[0] = initial_size[0].min((logical_w - 24.0).max(800.0));
        initial_size[1] = initial_size[1].min((logical_h - 24.0).max(600.0));
    }
    let mut viewport = ViewportBuilder::default()
        .with_title("PushToTalk")
        .with_inner_size(initial_size)
        .with_min_inner_size([800.0, 600.0])
        .with_app_id("com.pushtotalk.desktop")
        // 根窗口也声明透明：eframe/glow 会用根窗口的 transparent 设置创建 ALPHA GL 配置；
        // 若根窗口不透明，子 viewport（overlay/notification/result panel）即使设置了
        // with_transparent(true) 也拿不到带 alpha 的表面，透明区域会渲染成黑色面板。
        // 主窗口内容本身由不透明面板铺满，所以外观不受影响。
        .with_transparent(true);
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(icon);
    }
    if start_minimized {
        viewport = viewport.with_visible(false);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "PushToTalk",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            theme::install(&ctx);
            let wake_ctx = ctx.clone();
            core.events
                .set_waker(Arc::new(move || wake_ctx.request_repaint()));

            let tray = match Tray::new() {
                Ok(tray) => Some(tray),
                Err(e) => {
                    tracing::warn!("创建系统托盘失败: {}", e);
                    None
                }
            };
            if let Some(ref tray) = tray {
                sync_tray(tray, &core);
            }
            Ok(Box::new(PushToTalkApp::new(
                core,
                events_rx,
                tray,
                start_minimized,
                startup_error,
            )))
        }),
    )
}

fn load_app_icon() -> Option<egui::IconData> {
    let bytes = include_bytes!("../../icons/32x32.png");
    let image = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = image.dimensions();
    Some(egui::IconData {
        rgba: image.into_raw(),
        width,
        height,
    })
}

fn sync_tray(tray: &Tray, core: &Core) {
    let cfg = core.config_snapshot();
    tray.sync_state(
        cfg.enable_llm_post_process,
        cfg.enable_dictionary_enhancement,
        &cfg.asr_config.selection.active_provider,
    );
}

fn logical_rect(area: MonitorArea) -> egui::Rect {
    let scale = if area.scale_factor > 0.0 {
        area.scale_factor
    } else {
        1.0
    };
    let x = area.x as f32 / scale;
    let y = area.y as f32 / scale;
    let w = area.width as f32 / scale;
    let h = area.height as f32 / scale;
    egui::Rect::from_min_size(Pos2::new(x, y), egui::vec2(w, h))
}

struct PushToTalkApp {
    core: Arc<Core>,
    events_rx: Receiver<AppEvent>,
    main: main_window::MainWindowState,
    overlay: floating::OverlayState,
    notification: floating::NotificationState,
    result_panel: floating::ResultPanelState,
    tray: Option<Tray>,
    quitting: bool,
    main_hidden: bool,
    pending_startup_error: Option<String>,
    last_config_version: u64,
    overlay_was_visible: bool,
    overlay_focus_frames: u8,
    overlay_pos: Option<Pos2>,
    notification_was_visible: bool,
    notification_fix_frames: u8,
    notification_pos: Option<Pos2>,
    result_panel_was_visible: bool,
    result_panel_fix_frames: u8,
    result_panel_pos: Option<Pos2>,
}

impl PushToTalkApp {
    fn new(
        core: Arc<Core>,
        events_rx: Receiver<AppEvent>,
        tray: Option<Tray>,
        start_minimized: bool,
        startup_error: Option<String>,
    ) -> Self {
        Self {
            main: main_window::MainWindowState::new(&core),
            core,
            events_rx,
            overlay: floating::OverlayState::new(),
            notification: floating::NotificationState::new(),
            result_panel: floating::ResultPanelState::new(),
            tray,
            quitting: false,
            main_hidden: start_minimized,
            pending_startup_error: startup_error,
            last_config_version: 0,
            overlay_was_visible: false,
            overlay_focus_frames: 0,
            overlay_pos: None,
            notification_was_visible: false,
            notification_fix_frames: 0,
            notification_pos: None,
            result_panel_was_visible: false,
            result_panel_fix_frames: 0,
            result_panel_pos: None,
        }
    }

    fn pump(&mut self, ctx: &egui::Context) {
        // Startup service error -> show in main banner
        if let Some(error) = self.pending_startup_error.take() {
            let ev = AppEvent::Error(error);
            self.dispatch_event(&ev, ctx);
        }

        // Intercept root window close: honor close_action ("close" quits, otherwise hide to tray)
        if ctx.input(|i| i.viewport().close_requested()) {
            if self.quitting {
                return;
            }
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            let action = self
                .core
                .config_snapshot()
                .close_action
                .unwrap_or_else(|| "minimize".to_string());
            if action == "close" {
                self.quit(ctx);
            } else {
                self.hide_main(ctx);
            }
        }

        // Drain backend events
        while let Ok(event) = self.events_rx.try_recv() {
            self.dispatch_event(&event, ctx);
        }

        // Tray actions
        let mut actions = Vec::new();
        if let Some(tray) = &self.tray {
            while let Ok(action) = tray.actions.try_recv() {
                actions.push(action);
            }
        }
        for action in actions {
            match action {
                TrayAction::ShowWindow => self.show_main(ctx),
                TrayAction::Quit => self.quit(ctx),
                TrayAction::TogglePostProcess => {
                    if let Err(e) = self.core.toggle_post_process() {
                        self.core.events.emit(AppEvent::Error(e));
                    }
                }
                TrayAction::ToggleDictionaryEnhancement => {
                    if let Err(e) = self.core.toggle_dictionary_enhancement() {
                        self.core.events.emit(AppEvent::Error(e));
                    }
                }
                TrayAction::SwitchAsr(provider) => {
                    if let Err(e) = self.core.switch_asr_provider_from_tray(provider) {
                        self.core.events.emit(AppEvent::Error(e));
                    }
                }
            }
        }

        // Keep tray menu check marks in sync with config changes
        let version = self.core.config_version.load(Ordering::SeqCst);
        if version != self.last_config_version {
            self.last_config_version = version;
            if let Some(tray) = &self.tray {
                sync_tray(tray, &self.core);
            }
        }

        // Keep rendering passes alive while the main window is hidden to tray,
        // so floating overlay/notification/result-panel viewports still paint.
        if self.main_hidden {
            ctx.send_viewport_cmd(ViewportCommand::RequestPaintWhileHidden);
        }

        // Poll timer for tray events & hidden-window wakeups (250ms is cheap).
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    fn dispatch_event(&mut self, event: &AppEvent, ctx: &egui::Context) {
        if let AppEvent::VocabularyLearningSuggestion(s) = event {
            self.core
                .note_learning_suggestion(s.id.clone(), s.word.clone());
        }
        if let AppEvent::Error(msg) = event {
            tracing::warn!("界面错误提示: {}", msg);
        }
        // When overlay/panels become visible while main is hidden, egui still needs
        // paint passes; RequestPaintWhileHidden is set in hide_main.
        self.main.handle_event(event);
        self.overlay.handle_event(event, &self.core);
        self.notification.handle_event(event, &self.core);
        self.result_panel.handle_event(event, &self.core);
        let _ = ctx;
        self.last_config_version = self.core.config_version.load(Ordering::SeqCst);
        if let Some(tray) = &self.tray {
            sync_tray(tray, &self.core);
        }
    }

    fn hide_main(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        ctx.send_viewport_cmd(ViewportCommand::RequestPaintWhileHidden);
        self.main_hidden = true;
    }

    fn show_main(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        self.main_hidden = false;
    }

    fn quit(&mut self, ctx: &egui::Context) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        self.core.stop_service();
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    fn compute_overlay_pos(&self) -> Pos2 {
        let area = system::cursor_monitor_work_area()
            .or_else(system::primary_monitor_work_area);
        let rect = area.map(logical_rect).unwrap_or_else(|| {
            egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(1920.0, 1080.0))
        });
        // Capsule is drawn near the bottom of the 400x320 overlay viewport.
        Pos2::new(
            rect.center().x - OVERLAY_SIZE[0] / 2.0,
            (rect.bottom() - OVERLAY_SIZE[1] - 20.0).max(rect.top()),
        )
    }

    fn compute_notification_pos(&self) -> Pos2 {
        let area = system::cursor_monitor_work_area()
            .or_else(system::primary_monitor_work_area);
        let rect = area.map(logical_rect).unwrap_or_else(|| {
            egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(1920.0, 1080.0))
        });
        Pos2::new(
            rect.center().x - NOTIFICATION_SIZE[0] / 2.0,
            (rect.bottom() - NOTIFICATION_SIZE[1]).max(rect.top()),
        )
    }

    fn compute_result_panel_pos(&self) -> Pos2 {
        let rect = system::primary_monitor_work_area()
            .or_else(system::cursor_monitor_work_area)
            .map(logical_rect)
            .unwrap_or_else(|| egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(1920.0, 1080.0)));
        Pos2::new(
            rect.center().x - RESULT_PANEL_SIZE[0] / 2.0,
            rect.center().y - RESULT_PANEL_SIZE[1] / 2.0,
        )
    }

    fn show_overlay(&mut self, ctx: &egui::Context) {
        let visible = self.overlay.is_visible();
        let just_shown = visible && !self.overlay_was_visible;
        let just_hidden = !visible && self.overlay_was_visible;
        if just_shown {
            self.overlay_pos = Some(self.compute_overlay_pos());
            // 窗口刚显示时 Focus 命令可能早于原生窗口创建完成，连续几帧请求焦点更稳
            self.overlay_focus_frames = 5;
        }
        self.overlay_was_visible = visible;
        // 注意：builder 始终以隐藏状态创建/更新窗口，显示由绘制完成后的
        // ViewportCommand::Visible(true) 控制，避免首次显示时先露出一帧带边框的白色原生窗口。
        let mut builder = ViewportBuilder::default()
            .with_title("PushToTalk Overlay")
            .with_inner_size(OVERLAY_SIZE)
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_resizable(false)
            .with_taskbar(false)
            .with_has_shadow(false)
            .with_visible(false);
        if let Some(pos) = self.overlay_pos {
            builder = builder.with_position(pos);
        }
        let core = Arc::clone(&self.core);
        let overlay = &mut self.overlay;
        let mut focus_frames = self.overlay_focus_frames;
        ctx.show_viewport_immediate(
            ViewportId::from_hash_of("pushtotalk_overlay"),
            builder,
            |ui, _class| {
                if ui.ctx().input(|i| i.viewport().close_requested()) {
                    ui.ctx().send_viewport_cmd(ViewportCommand::CancelClose);
                }
                if visible && just_shown {
                    // 原生窗口在回调前已创建，先在隐藏状态去掉边框/样式，再在绘制后显示
                    system::strip_floating_window_frame("PushToTalk Overlay");
                    ui.ctx().send_viewport_cmd(ViewportCommand::Visible(true));
                    ui.ctx().request_repaint();
                } else if !visible && just_hidden {
                    ui.ctx().send_viewport_cmd(ViewportCommand::Visible(false));
                }
                if visible && focus_frames > 0 {
                    // 让浮窗接收 Enter/Esc/Tab 等键盘操作（目标窗口句柄已在热键按下时保存）
                    system::strip_floating_window_frame("PushToTalk Overlay");
                    ui.ctx().send_viewport_cmd(ViewportCommand::Focus);
                    focus_frames -= 1;
                    ui.ctx().request_repaint();
                }
                if visible {
                    overlay.show(ui, &core);
                }
            },
        );
        self.overlay_focus_frames = focus_frames;
    }

    fn show_notification(&mut self, ctx: &egui::Context) {
        let visible = self.notification.is_visible();
        let just_shown = visible && !self.notification_was_visible;
        let just_hidden = !visible && self.notification_was_visible;
        if just_shown {
            self.notification_pos = Some(self.compute_notification_pos());
            self.notification_fix_frames = 5;
        }
        self.notification_was_visible = visible;
        let mut builder = ViewportBuilder::default()
            .with_title("PushToTalk Notification")
            .with_inner_size(NOTIFICATION_SIZE)
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_resizable(false)
            .with_taskbar(false)
            .with_has_shadow(false)
            .with_visible(false);
        if let Some(pos) = self.notification_pos {
            builder = builder.with_position(pos);
        }
        let core = Arc::clone(&self.core);
        let notification = &mut self.notification;
        let mut fix_frames = self.notification_fix_frames;
        ctx.show_viewport_immediate(
            ViewportId::from_hash_of("pushtotalk_notification"),
            builder,
            |ui, _class| {
                if ui.ctx().input(|i| i.viewport().close_requested()) {
                    ui.ctx().send_viewport_cmd(ViewportCommand::CancelClose);
                }
                if visible && just_shown {
                    system::strip_floating_window_frame("PushToTalk Notification");
                    ui.ctx().send_viewport_cmd(ViewportCommand::Visible(true));
                    ui.ctx().request_repaint();
                } else if !visible && just_hidden {
                    ui.ctx().send_viewport_cmd(ViewportCommand::Visible(false));
                }
                if visible && fix_frames > 0 {
                    system::strip_floating_window_frame("PushToTalk Notification");
                    fix_frames -= 1;
                    ui.ctx().request_repaint();
                }
                if visible {
                    notification.show(ui, &core);
                }
            },
        );
        self.notification_fix_frames = fix_frames;
    }

    fn show_result_panel(&mut self, ctx: &egui::Context) {
        let visible = self.result_panel.is_visible();
        let just_shown = visible && !self.result_panel_was_visible;
        let just_hidden = !visible && self.result_panel_was_visible;
        if just_shown {
            self.result_panel_pos = Some(self.compute_result_panel_pos());
            self.result_panel_fix_frames = 5;
        }
        self.result_panel_was_visible = visible;
        let mut builder = ViewportBuilder::default()
            .with_title("PushToTalk Result")
            .with_inner_size(RESULT_PANEL_SIZE)
            .with_min_inner_size([400.0, 300.0])
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_resizable(true)
            .with_taskbar(false)
            .with_has_shadow(false)
            .with_visible(false);
        if let Some(pos) = self.result_panel_pos {
            builder = builder.with_position(pos);
        }
        let core = Arc::clone(&self.core);
        let result_panel = &mut self.result_panel;
        let mut fix_frames = self.result_panel_fix_frames;
        ctx.show_viewport_immediate(
            ViewportId::from_hash_of("pushtotalk_result_panel"),
            builder,
            |ui, _class| {
                if ui.ctx().input(|i| i.viewport().close_requested()) {
                    ui.ctx().send_viewport_cmd(ViewportCommand::CancelClose);
                }
                if visible && just_shown {
                    system::strip_floating_window_frame("PushToTalk Result");
                    ui.ctx().send_viewport_cmd(ViewportCommand::Visible(true));
                    ui.ctx().request_repaint();
                } else if !visible && just_hidden {
                    ui.ctx().send_viewport_cmd(ViewportCommand::Visible(false));
                }
                if visible && fix_frames > 0 {
                    system::strip_floating_window_frame("PushToTalk Result");
                    fix_frames -= 1;
                    ui.ctx().request_repaint();
                }
                if visible {
                    result_panel.show(ui, &core);
                }
            },
        );
        self.result_panel_fix_frames = fix_frames;
    }
}

impl eframe::App for PushToTalkApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let core = Arc::clone(&self.core);
        self.main.show(ui, &core);
        self.show_overlay(&ctx);
        self.show_notification(&ctx);
        self.show_result_panel(&ctx);
        let _ = self.main_hidden;
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // Transparent clear so overlay/notification/result panel viewports render
        // their own rounded cards without a solid backdrop.
        [0.0, 0.0, 0.0, 0.0]
    }
}