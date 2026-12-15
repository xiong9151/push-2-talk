#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! PushToTalk entry point (pure-Rust rewrite).
//!
//! Responsibilities:
//! - initialize logging / single-instance guard / Windows autostart arg (--minimized)
//! - load persisted config (+ migrations) and runtime stats / builtin hotwords
//! - build the shared tokio runtime + Core + typed EventBus
//! - start the background service (hotkeys/audio/etc.) and launch the egui app

use std::sync::Arc;

use push_to_talk::app::Core;
use push_to_talk::builtin_dictionary_updater;
use push_to_talk::config::AppConfig;
use push_to_talk::events::EventBus;
use push_to_talk::usage_stats::UsageStats;

fn main() {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .try_init();

    let args: Vec<String> = std::env::args().collect();
    let start_minimized = args.iter().any(|a| a == "--minimized");
    tracing::info!("PushToTalk {} starting (minimized={})", env!("CARGO_PKG_VERSION"), start_minimized);

    // Single instance: second launch focuses the existing window and exits.
    let _instance_guard = match push_to_talk::system::try_acquire_single_instance() {
        Ok(guard) => Some(guard),
        Err(e) if e == "already_running" => {
            tracing::info!("已有实例在运行，已唤醒现有窗口");
            return;
        }
        Err(e) => {
            tracing::warn!("单实例检查失败（继续启动）: {}", e);
            None
        }
    };

    // Load config (single load+migrate path) and persist migrations once.
    let (mut config, migrated) = match AppConfig::load() {
        Ok(v) => v,
        Err(e) => {
            tracing::error!("加载配置失败，使用默认配置: {}", e);
            (AppConfig::new(), false)
        }
    };
    config.normalize();
    if migrated {
        if let Err(e) = config.save() {
            tracing::warn!("保存迁移后的配置失败: {}", e);
        }
    }

    let usage_stats = UsageStats::load().unwrap_or_else(|e| {
        tracing::warn!("加载统计数据失败，使用默认值: {}", e);
        UsageStats::default()
    });
    let builtin_hotwords_raw = builtin_dictionary_updater::load_builtin_hotwords();
    // Pre-initialize audio output for feedback beeps (removes first-key latency)
    push_to_talk::beep_player::preinit();

    // Backend runtime (kept alive until the UI exits).
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("pushtotalk-rt")
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::error!("创建 tokio runtime 失败: {}", e);
            return;
        }
    };

    let (events, events_rx) = EventBus::new();
    let core: Arc<Core> = Core::new(
        rt.handle().clone(),
        events,
        config,
        usage_stats,
        builtin_hotwords_raw,
    );

    // Start runtime service (hotkeys + audio); errors are shown in the UI banner.
    let startup_error = core.start_service().err();
    if let Some(ref err) = startup_error {
        tracing::error!("启动服务失败: {}", err);
    }
    core.start_builtin_dictionary_updater();

    let result = push_to_talk::ui::run_app(core.clone(), events_rx, start_minimized, startup_error);

    // Graceful shutdown: stop audio/hotkeys, restore muted apps, close sessions.
    core.stop_service();
    if let Err(e) = result {
        tracing::error!("界面运行异常退出: {}", e);
    }
}