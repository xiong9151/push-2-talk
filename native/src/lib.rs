//! PushToTalk — pure Rust rewrite.
//!
//! The crate is split into:
//! - `config`: persisted configuration schema, defaults, validation, migration
//! - `audio_*` / `aec` / `asr` / `pipeline` / `learning` / `tnl`: core runtime modules
//! - `app`: orchestration (state machine, event bus) replacing the old `lib.rs` + Tauri IPC
//! - `ui`: native egui interface replacing the React frontend

pub mod aec;
pub mod app;
pub mod asr;
pub mod assistant_processor;
pub mod audio_mute_manager;
pub mod audio_recorder;
pub mod audio_utils;
pub mod beep_player;
pub mod builtin_dictionary_updater;
pub mod clipboard_manager;
pub mod config;
pub mod dictionary_utils;
pub mod events;
pub mod hotkey_service;
pub mod learning;
pub mod llm_post_processor;
pub mod openai_client;
pub mod pipeline;
pub mod rnnoise_ffi;
pub mod streaming_recorder;
pub mod system;
pub mod text_inserter;
pub mod tnl;
pub mod types;
pub mod uia_text_reader;
pub mod ui;
pub mod updater;
pub mod usage_stats;
pub mod win32_input;

pub use types::{ConversationTurn, PromptMode};