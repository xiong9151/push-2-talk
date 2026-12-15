//! Dictionary operations, builtin hotword parsing/updates, usage stats helpers,
//! debug audio diagnostics and audio playback (replacing old Tauri commands).

use std::collections::HashSet;
use std::sync::Arc;

use anyhow::Result;

use crate::app::Core;
use crate::audio_recorder::{AudioDiagnostics, AudioRecorder};
use crate::beep_player;
use crate::builtin_dictionary_updater;
use crate::config::AppConfig;
use crate::dictionary_utils::{entries_to_words, extract_word, remove_entries, upsert_entry};
use crate::events::AppEvent;

/// Parse the hotwords text format: `【Domain】:[word1,word2,...]`.
pub fn parse_builtin_domains(raw: &str) -> Vec<(String, Vec<String>)> {
    let mut domains: Vec<(String, Vec<String>)> = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix('【') else {
            continue;
        };
        let Some((domain, words_part)) = rest.split_once("】:[") else {
            continue;
        };
        let Some(words_str) = words_part.strip_suffix(']') else {
            continue;
        };
        let domain = domain.trim().to_string();
        if domain.is_empty() {
            continue;
        }
        let mut seen = HashSet::new();
        let words: Vec<String> = words_str
            .split(',')
            .map(|w| w.trim().to_string())
            .filter(|w| !w.is_empty() && seen.insert(w.clone()))
            .collect();
        domains.push((domain, words));
    }
    domains
}

/// Build the runtime dictionary: personal words + words from selected builtin domains.
pub fn runtime_dictionary_words(config: &AppConfig, builtin_hotwords_raw: &str) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut words: Vec<String> = Vec::new();
    for w in entries_to_words(&config.dictionary) {
        let w = w.trim().to_string();
        if !w.is_empty() && seen.insert(w.clone()) {
            words.push(w);
        }
    }
    if !config.builtin_dictionary_domains.is_empty() {
        let parsed = parse_builtin_domains(builtin_hotwords_raw);
        for domain in config.builtin_dictionary_domains.iter().take(5) {
            if let Some((_, domain_words)) = parsed.iter().find(|(d, _)| d == domain.trim()) {
                for w in domain_words {
                    if seen.insert(w.clone()) {
                        words.push(w.clone());
                    }
                }
            }
        }
    }
    words
}

impl Core {
    pub fn dictionary_entries(&self) -> Vec<String> {
        self.config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dictionary
            .clone()
    }

    /// Add or update a dictionary word. Validates the word so it cannot corrupt
    /// the `word|auto` storage format.
    pub fn add_learned_word(&self, word: &str, source: &str) -> Result<(), String> {
        let word = word.trim();
        if word.is_empty() {
            return Err("词条不能为空".to_string());
        }
        if word.contains('|') || word.contains('\n') || word.contains('\r') {
            return Err("词条不能包含 '|' 或换行符".to_string());
        }
        if !matches!(source, "manual" | "auto") {
            return Err(format!("未知词条来源: {}", source));
        }
        let _op = self.config_op.lock().unwrap_or_else(|e| e.into_inner());
        let mut cfg = self.config_snapshot();
        upsert_entry(&mut cfg.dictionary, word, source);
        cfg.normalize();
        cfg.validate().map_err(|e| e.to_string())?;
        cfg.save().map_err(|e| format!("保存配置失败: {}", e))?;
        // remove from dismissed since the user explicitly added it
        self.learning_dismissed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(word);
        self.install_config(cfg, false);
        self.events.emit(AppEvent::DictionaryUpdated);
        Ok(())
    }

    pub fn delete_dictionary_entries(&self, words: &[String]) -> Result<(), String> {
        if words.is_empty() {
            return Ok(());
        }
        let _op = self.config_op.lock().unwrap_or_else(|e| e.into_inner());
        let mut cfg = self.config_snapshot();
        remove_entries(&mut cfg.dictionary, words);
        cfg.normalize();
        cfg.validate().map_err(|e| e.to_string())?;
        cfg.save().map_err(|e| format!("保存配置失败: {}", e))?;
        self.install_config(cfg, false);
        self.events.emit(AppEvent::DictionaryUpdated);
        Ok(())
    }

    /// Replace a dictionary entry atomically in one save (old UI did delete+add).
    pub fn rename_dictionary_entry(&self, old_word: &str, new_word: &str) -> Result<(), String> {
        let new_word = new_word.trim();
        if new_word.is_empty() {
            return Err("词条不能为空".to_string());
        }
        if new_word.contains('|') || new_word.contains('\n') || new_word.contains('\r') {
            return Err("词条不能包含 '|' 或换行符".to_string());
        }
        let _op = self.config_op.lock().unwrap_or_else(|e| e.into_inner());
        let mut cfg = self.config_snapshot();
        let old_trim = old_word.trim();
        if old_trim != new_word
            && cfg
                .dictionary
                .iter()
                .any(|e| extract_word(e) == new_word)
        {
            return Err("该词条已存在".to_string());
        }
        let Some(idx) = cfg
            .dictionary
            .iter()
            .position(|e| extract_word(e) == old_trim)
        else {
            return Err("未找到要编辑的词条".to_string());
        };
        let source = if cfg.dictionary[idx].contains("|auto") {
            "auto"
        } else {
            "manual"
        };
        cfg.dictionary.remove(idx);
        upsert_entry(&mut cfg.dictionary, new_word, source);
        cfg.normalize();
        cfg.validate().map_err(|e| e.to_string())?;
        cfg.save().map_err(|e| format!("保存配置失败: {}", e))?;
        self.install_config(cfg, false);
        self.events.emit(AppEvent::DictionaryUpdated);
        Ok(())
    }

    pub fn builtin_domains(&self) -> Vec<(String, Vec<String>)> {
        let raw = self.builtin_domains_raw();
        parse_builtin_domains(&raw)
    }

    /// Fetch remote hotwords once (mirrors old `refresh_builtin_dictionary_once`).
    pub async fn refresh_builtin_dictionary_once(self: &Arc<Self>) {
        match builtin_dictionary_updater::fetch_remote_hotwords().await {
            Ok((content, endpoint)) => {
                let current = self.builtin_domains_raw();
                let changed = current.trim() != content.trim();
                if changed {
                    if let Err(e) = builtin_dictionary_updater::save_cache_atomic(&content) {
                        tracing::warn!("保存内置词库缓存失败: {}", e);
                    }
                    self.apply_builtin_hotwords(content.clone());
                }
                self.events.emit(AppEvent::BuiltinDictionaryUpdated {
                    endpoint,
                    changed,
                    size_bytes: content.len(),
                });
            }
            Err(e) => {
                tracing::warn!("刷新内置词库失败: {}", e);
            }
        }
    }

    /// Start the 6-hour background refresh loop (called once at startup).
    pub fn start_builtin_dictionary_updater(self: &Arc<Self>) {
        let core = Arc::clone(self);
        self.rt.spawn(async move {
            core.refresh_builtin_dictionary_once().await;
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(6 * 60 * 60));
            interval.tick().await; // first immediate tick already handled
            loop {
                interval.tick().await;
                core.refresh_builtin_dictionary_once().await;
            }
        });
    }

    // ==================== audio debug & playback ====================

    /// Record 3 seconds with diagnostics and save the WAV to the desktop.
    /// Uses the current audio processing config (old version ignored it).
    pub async fn debug_audio_recording(&self) -> Result<AudioDiagnostics, String> {
        let cfg = self.config_snapshot();
        let mut recorder =
            AudioRecorder::new().map_err(|e| format!("创建录音器失败: {}", e))?;
        recorder.set_audio_processing_config(&crate::audio_utils::AudioProcessConfig {
            noise_reduction_strength: cfg.noise_reduction_strength,
            enable_aec: cfg.enable_aec,
        });
        recorder
            .start_recording(Some(self.events.clone()))
            .map_err(|e| format!("开始录音失败: {}", e))?;

        tokio::time::sleep(std::time::Duration::from_secs(3)).await;

        let (wav_data, diagnostics) = recorder
            .stop_recording_with_diagnostics()
            .map_err(|e| format!("停止录音失败: {}", e))?;

        // Prefer the known-folder Desktop path, fall back to %USERPROFILE%\Desktop / temp
        let desktop = dirs::desktop_dir()
            .or_else(|| {
                std::env::var("USERPROFILE")
                    .ok()
                    .map(|p| std::path::PathBuf::from(p).join("Desktop"))
            })
            .unwrap_or_else(std::env::temp_dir);
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let wav_path = desktop.join(format!("pushtotalk_debug_{}.wav", timestamp));
        std::fs::write(&wav_path, &wav_data)
            .map_err(|e| format!("保存音频文件失败: {}", e))?;
        tracing::info!("录音诊断文件已保存到: {:?}", wav_path);
        Ok(diagnostics)
    }

    /// Play back the last recorded WAV (debug button in overlay).
    pub fn play_recorded_audio(&self) -> Result<String, String> {
        let data = self
            .recorded_audio
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "没有可播放的录音数据".to_string())?;
        let path = std::env::temp_dir().join(format!(
            "pushtotalk_debug_{}.wav",
            std::process::id()
        ));
        std::fs::write(&path, &data).map_err(|e| format!("写入临时文件失败: {}", e))?;
        let path_str = path.to_string_lossy().to_string();
        std::thread::spawn(move || {
            if let Err(e) = beep_player::play_wav_file(&path_str) {
                tracing::error!("播放录音失败: {}", e);
            }
        });
        Ok("正在播放...".to_string())
    }

    /// Play back the last processed (denoised) audio buffer (debug button in overlay).
    pub async fn play_processed_audio(&self) -> Result<String, String> {
        let audio = {
            let guard = self.audio_recorder.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_ref()
                .map(|rec| rec.get_processed_audio())
                .unwrap_or_default()
        };
        if audio.is_empty() {
            return Err("没有可播放的音频数据".to_string());
        }
        let _ = tokio::task::spawn_blocking(move || beep_player::play_audio_buffer(&audio)).await;
        Ok("正在播放...".to_string())
    }
}