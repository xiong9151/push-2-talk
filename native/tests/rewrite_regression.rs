//! Rewrite regression tests for the pure-Rust PushToTalk rewrite.
//!
//! These tests exercise only hermetic public APIs (no network, audio devices,
//! clipboard, UIA or other system side effects).

use std::path::PathBuf;

use push_to_talk::app::asr::extract_custom_asr_text;
use push_to_talk::app::dictionary::{parse_builtin_domains, runtime_dictionary_words};
use push_to_talk::app::sanitize_error_text;
use push_to_talk::config::{
    normalize_chat_completions_endpoint, AppConfig, DualHotkeyConfig, HotkeyConfig, HotkeyKey,
    HotkeyMode, LlmConfig, LlmPreset, LlmProvider,
};
use push_to_talk::dictionary_utils::{
    entries_to_words, extract_word, format_entry, remove_entries, upsert_entry,
};
use push_to_talk::pipeline::prepare_text;

fn save_path(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("config.json")
}

fn test_preset(id: &str, name: &str) -> LlmPreset {
    LlmPreset {
        id: id.to_string(),
        name: name.to_string(),
        system_prompt: "prompt".to_string(),
        provider_id: None,
        model: None,
        selected_for_display: true,
    }
}

fn hotkey(keys: Vec<HotkeyKey>, release: Option<Vec<HotkeyKey>>) -> HotkeyConfig {
    HotkeyConfig {
        keys,
        mode: HotkeyMode::Press,
        enable_release_lock: false,
        release_mode_keys: release,
    }
}

// ============================================================================
// Config defaults & normalization
// ============================================================================

#[test]
fn default_config_is_normalized_and_valid() {
    let mut cfg = AppConfig::new();
    assert!(!cfg.normalize(), "default config should already be normalized");
    cfg.validate().expect("default config must validate");

    assert_eq!(cfg.theme, "light");
    assert_eq!(cfg.noise_reduction_strength, 0);
    assert_eq!(cfg.close_action, None);
    assert!(!cfg.use_realtime_asr);
    assert!(!cfg.enable_llm_post_process);
    assert!(!cfg.enable_dictionary_enhancement);
    assert!(!cfg.enable_result_selection);
    assert!(!cfg.enable_live_transcript);
    assert!(cfg.tnl_config.enabled);
    assert_eq!(cfg.learning_config.observation_duration_secs, 15);
    assert_eq!(cfg.llm_config.presets.len(), 2);
    assert_eq!(cfg.llm_config.active_preset_id, "polishing");
    assert_eq!(cfg.asr_config.selection.active_provider, push_to_talk::config::AsrProvider::DoubaoIme);
    assert!(!cfg.asr_config.selection.enable_fallback);
    assert_eq!(cfg.dual_hotkey_config, DualHotkeyConfig::default());
    assert_eq!(
        cfg.dual_hotkey_config.dictation.release_mode_keys,
        Some(vec![HotkeyKey::F2])
    );
    assert!(cfg.dual_hotkey_config.assistant.release_mode_keys.is_none());
}

#[test]
fn normalize_repairs_invalid_fields() {
    let mut cfg = AppConfig::new();
    cfg.theme = "  DARK ".to_string();
    cfg.noise_reduction_strength = 250;
    cfg.close_action = Some(" EXIT ".to_string());
    cfg.dictionary = vec![
        "  foo  ".to_string(),
        "bar".to_string(),
        "foo".to_string(),
        "   ".to_string(),
        "|auto".to_string(),
        "baz|auto".to_string(),
        "baz|auto".to_string(),
    ];
    cfg.builtin_dictionary_domains = vec![
        " AI ".to_string(),
        "编程".to_string(),
        "".to_string(),
        "AI".to_string(),
        "网络".to_string(),
        "数据".to_string(),
        "安全".to_string(),
        "多余".to_string(),
    ];

    assert!(cfg.normalize(), "normalize must report changes");
    assert_eq!(cfg.theme, "dark");
    assert_eq!(cfg.noise_reduction_strength, 100);
    assert_eq!(cfg.close_action, None, "invalid close_action becomes None");
    assert_eq!(
        cfg.dictionary,
        vec!["foo", "bar", "baz|auto"],
        "trimmed, empties dropped, exact duplicates removed, order preserved"
    );
    assert_eq!(
        cfg.builtin_dictionary_domains,
        vec!["AI", "编程", "网络", "数据", "安全"],
        "trimmed, deduped, empty dropped, capped at 5"
    );
}

#[test]
fn normalize_accepts_light_dark_and_valid_close_action() {
    let mut cfg = AppConfig::new();
    cfg.theme = "Neon".to_string();
    cfg.close_action = Some(" MINIMIZE ".to_string());
    assert!(cfg.normalize());
    assert_eq!(cfg.theme, "light", "unknown theme falls back to light");
    assert_eq!(cfg.close_action.as_deref(), Some("minimize"));

    let mut cfg = AppConfig::new();
    cfg.theme = "dark".to_string();
    cfg.close_action = Some("close".to_string());
    assert!(!cfg.normalize(), "valid values should be a no-op");
    assert_eq!(cfg.theme, "dark");
    assert_eq!(cfg.close_action.as_deref(), Some("close"));
}

#[test]
fn normalize_restores_empty_presets_and_repairs_active_preset() {
    let mut cfg = AppConfig::new();
    cfg.llm_config.presets.clear();
    assert!(cfg.normalize());
    assert_eq!(cfg.llm_config.presets.len(), 2);
    assert!(cfg
        .llm_config
        .presets
        .iter()
        .any(|p| p.id == cfg.llm_config.active_preset_id));

    let mut cfg = AppConfig::new();
    cfg.llm_config.presets = vec![test_preset("alpha", "Alpha"), test_preset("beta", "Beta")];
    cfg.llm_config.active_preset_id = "does-not-exist".to_string();
    assert!(cfg.normalize());
    assert_eq!(cfg.llm_config.active_preset_id, "alpha");

    let mut cfg = AppConfig::new();
    let mut bad = test_preset("p1", "P1");
    bad.model = Some("orphan-model".to_string());
    bad.provider_id = None;
    cfg.llm_config.presets = vec![bad];
    cfg.llm_config.active_preset_id = "p1".to_string();
    assert!(cfg.normalize());
    assert_eq!(cfg.llm_config.presets[0].model, None);
}

// ============================================================================
// Config validation
// ============================================================================

#[test]
fn validate_rejects_invalid_theme_noise_and_close_action() {
    let mut cfg = AppConfig::new();
    cfg.theme = "neon".to_string();
    assert!(cfg.validate().is_err(), "invalid theme must be rejected");

    let mut cfg = AppConfig::new();
    cfg.noise_reduction_strength = 101;
    assert!(cfg.validate().is_err(), "noise > 100 must be rejected");

    let mut cfg = AppConfig::new();
    cfg.noise_reduction_strength = 100;
    assert!(cfg.validate().is_ok(), "noise == 100 is valid");

    let mut cfg = AppConfig::new();
    cfg.close_action = Some("exit".to_string());
    assert!(cfg.validate().is_err(), "invalid close_action must be rejected");
}

#[test]
fn validate_rejects_preset_invariants() {
    let mut cfg = AppConfig::new();
    cfg.llm_config.presets.clear();
    assert!(cfg.validate().is_err(), "empty presets must be rejected");

    let mut cfg = AppConfig::new();
    cfg.llm_config.presets = vec![test_preset("a", "A")];
    cfg.llm_config.active_preset_id = "missing".to_string();
    assert!(
        cfg.validate().is_err(),
        "active_preset_id mismatch must be rejected"
    );

    let mut cfg = AppConfig::new();
    let mut p = test_preset("a", "A");
    p.model = Some("some-model".to_string());
    p.provider_id = None;
    cfg.llm_config.presets = vec![p];
    cfg.llm_config.active_preset_id = "a".to_string();
    assert!(
        cfg.validate().is_err(),
        "preset model without provider must be rejected"
    );

    // Same preset is valid once the provider is set.
    cfg.llm_config.presets[0].provider_id = Some("prov".to_string());
    assert!(cfg.validate().is_ok());
}

#[test]
fn validate_rejects_empty_dictionary_word() {
    for bad in ["", "   ", "|auto", " |auto"] {
        let mut cfg = AppConfig::new();
        cfg.dictionary = vec![bad.to_string()];
        assert!(
            cfg.validate().is_err(),
            "dictionary entry {:?} must be rejected",
            bad
        );
    }

    let mut cfg = AppConfig::new();
    cfg.dictionary = vec!["claude".to_string(), "rust|auto".to_string()];
    assert!(cfg.validate().is_ok());
}

#[test]
fn validate_rejects_conflicting_dual_hotkeys() {
    let mut cfg = AppConfig::new();
    cfg.dual_hotkey_config.assistant =
        hotkey(vec![HotkeyKey::ControlLeft, HotkeyKey::MetaLeft], None);
    assert!(cfg.validate().is_err(), "identical dual hotkeys must be rejected");

    let mut cfg = AppConfig::new();
    cfg.dual_hotkey_config.dictation =
        hotkey(vec![HotkeyKey::ControlLeft, HotkeyKey::Space], Some(vec![HotkeyKey::F2]));
    cfg.dual_hotkey_config.assistant = hotkey(
        vec![HotkeyKey::ControlLeft, HotkeyKey::ShiftLeft, HotkeyKey::Space],
        None,
    );
    assert!(
        cfg.validate().is_err(),
        "subset dual hotkeys must be rejected"
    );

    let mut cfg = AppConfig::new();
    cfg.dual_hotkey_config.dictation = hotkey(vec![HotkeyKey::KeyA], None);
    assert!(
        cfg.validate().is_err(),
        "invalid individual hotkey must be rejected by dual validate"
    );
}

// ============================================================================
// Config persistence & migrations
// ============================================================================

#[test]
fn config_save_load_roundtrip_and_clearing_persists() {
    let dir = tempfile::tempdir().unwrap();
    let path = save_path(&dir);

    let mut cfg = AppConfig::new();
    cfg.dictionary = vec!["claude".to_string(), "rust|auto".to_string()];
    cfg.llm_config.presets = vec![test_preset("p1", "P1"), test_preset("p2", "P2")];
    cfg.llm_config.active_preset_id = "p1".to_string();
    cfg.theme = "dark".to_string();
    cfg.noise_reduction_strength = 50;
    cfg.close_action = Some("minimize".to_string());
    cfg.save_to_path(&path).expect("save valid config");

    let (loaded, migrated) = AppConfig::load_with_migration_from_path(&path).unwrap();
    assert!(!migrated);
    assert_eq!(loaded.dictionary, vec!["claude", "rust|auto"]);
    assert_eq!(loaded.llm_config.presets.len(), 2);
    assert_eq!(loaded.llm_config.active_preset_id, "p1");
    assert_eq!(loaded.theme, "dark");
    assert_eq!(loaded.noise_reduction_strength, 50);
    assert_eq!(loaded.close_action.as_deref(), Some("minimize"));

    // Full replacement must be able to clear dictionary and remove presets
    // (old save_config smart-merge restored previous non-empty values).
    let mut cleared = loaded;
    cleared.dictionary.clear();
    cleared.llm_config.presets = vec![test_preset("only", "Only")];
    cleared.llm_config.active_preset_id = "only".to_string();
    cleared.save_to_path(&path).expect("save cleared config");

    let raw = std::fs::read_to_string(&path).unwrap();
    let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(json["dictionary"], serde_json::json!([]));
    assert_eq!(json["llm_config"]["presets"].as_array().unwrap().len(), 1);

    let (reloaded, _) = AppConfig::load_with_migration_from_path(&path).unwrap();
    assert!(reloaded.dictionary.is_empty());
    assert_eq!(reloaded.llm_config.presets.len(), 1);
    assert_eq!(reloaded.llm_config.presets[0].id, "only");
    assert_eq!(reloaded.llm_config.active_preset_id, "only");
}

#[test]
fn config_save_rejects_invalid_configs() {
    let dir = tempfile::tempdir().unwrap();
    let path = save_path(&dir);

    let mut cfg = AppConfig::new();
    cfg.theme = "neon".to_string();
    assert!(cfg.save_to_path(&path).is_err());
    assert!(!path.exists(), "invalid config must not be written");

    let mut cfg = AppConfig::new();
    cfg.llm_config.presets.clear();
    assert!(
        cfg.save_to_path(&path).is_err(),
        "empty presets must be rejected on save"
    );
    assert!(!path.exists());

    let mut cfg = AppConfig::new();
    cfg.llm_config.active_preset_id = "missing".to_string();
    assert!(cfg.save_to_path(&path).is_err());
    assert!(!path.exists());
}

#[test]
fn config_migration_legacy_flat_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = save_path(&dir);

    // Mirrors an old config: root API keys, legacy flat llm_config, legacy flat
    // assistant_config, legacy single hotkey_config. No `shared`/`llm` groups.
    let legacy = serde_json::json!({
        "dashscope_api_key": "sk-qwen-legacy",
        "siliconflow_api_key": "sk-sense-legacy",
        "hotkey_config": {
            "keys": ["alt_left", "key_a"]
        },
        "llm_config": {
            "endpoint": "https://legacy.example/v1",
            "model": "legacy-model",
            "api_key": "sk-legacy"
        },
        "assistant_config": {
            "enabled": true,
            "endpoint": "https://old.example/v1",
            "model": "old-model",
            "api_key": "sk-old",
            "qa_system_prompt": "OLD QA"
        }
    });
    std::fs::write(&path, serde_json::to_string_pretty(&legacy).unwrap()).unwrap();

    let (cfg, migrated) = AppConfig::load_with_migration_from_path(&path).unwrap();
    assert!(migrated, "legacy config must report migrated = true");

    // Migration 1: root keys -> asr credentials
    assert_eq!(cfg.asr_config.credentials.qwen_api_key, "sk-qwen-legacy");
    assert_eq!(
        cfg.asr_config.credentials.sensevoice_api_key,
        "sk-sense-legacy"
    );

    // Migration 2: flat llm_config -> shared legacy fields
    assert_eq!(
        cfg.llm_config.shared.endpoint.as_deref(),
        Some("https://legacy.example/v1")
    );
    assert_eq!(cfg.llm_config.shared.api_key.as_deref(), Some("sk-legacy"));
    assert_eq!(
        cfg.llm_config.shared.default_model.as_deref(),
        Some("legacy-model")
    );

    // Migration 5: old hotkey_config -> dictation hotkey
    assert!(cfg.hotkey_config.is_none());
    assert_eq!(
        cfg.dual_hotkey_config.dictation.keys,
        vec![HotkeyKey::AltLeft, HotkeyKey::KeyA]
    );

    // Migration 3 + 7: assistant flat config differs from shared, so migration 7
    // creates two providers and re-binds features to the registry.
    assert_eq!(cfg.llm_config.shared.providers.len(), 2);
    let polishing = cfg
        .llm_config
        .shared
        .providers
        .iter()
        .find(|p| {
            p.endpoint == "https://legacy.example/v1"
                && p.api_key == "sk-legacy"
                && p.default_model == "legacy-model"
        })
        .expect("polishing provider migrated");
    let assistant = cfg
        .llm_config
        .shared
        .providers
        .iter()
        .find(|p| {
            p.endpoint == "https://old.example/v1"
                && p.api_key == "sk-old"
                && p.default_model == "old-model"
        })
        .expect("assistant provider migrated");
    assert_ne!(polishing.id, assistant.id);
    assert_eq!(cfg.llm_config.shared.default_provider_id, polishing.id);
    assert_eq!(
        cfg.llm_config.shared.polishing_provider_id.as_deref(),
        Some(polishing.id.as_str())
    );
    assert_eq!(
        cfg.llm_config.shared.assistant_provider_id.as_deref(),
        Some(assistant.id.as_str())
    );
    assert!(cfg.assistant_config.llm.use_shared);
    assert!(cfg.assistant_config.llm.endpoint.is_none());
    assert!(cfg.assistant_config.llm.api_key.is_none());
    assert!(cfg.assistant_config.llm.model.is_none());
    assert_eq!(cfg.assistant_config.qa_system_prompt, "OLD QA");
}

#[test]
fn config_load_missing_file_returns_defaults_without_migration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("does-not-exist.json");
    let (cfg, migrated) = AppConfig::load_with_migration_from_path(&path).unwrap();
    assert!(!migrated);
    assert!(!path.exists());
    assert_eq!(cfg.theme, "light");
    assert_eq!(cfg.llm_config.presets.len(), 2);
    assert!(cfg.validate().is_ok());
}

// ============================================================================
// Builtin dictionary parsing & runtime words
// ============================================================================

#[test]
fn builtin_dictionary_parse_and_runtime_words() {
    let raw = "\
【AI】:[Claude, GPT-4, claude,  , Kubernetes]
【编程】:[Rust, claude]
【网络】:[HTTP]
【数据】:[SQL]
【安全】:[TLS]
【多余】:[Extra]
malformed line
【空】:[]
";
    let parsed = parse_builtin_domains(raw);
    assert_eq!(parsed.len(), 7);
    assert_eq!(
        parsed[0],
        (
            "AI".to_string(),
            vec![
                "Claude".to_string(),
                "GPT-4".to_string(),
                "claude".to_string(),
                "Kubernetes".to_string()
            ]
        ),
        "domain words must be trimmed and deduped"
    );
    assert_eq!(parsed[6].0, "空");
    assert!(parsed[6].1.is_empty());

    let mut cfg = AppConfig::new();
    cfg.dictionary = vec![
        "Alice".to_string(),
        "Claude|auto".to_string(),
        "Alice".to_string(),
    ];
    // Six selected domains: only the first five may contribute.
    cfg.builtin_dictionary_domains = vec![
        "AI".to_string(),
        "编程".to_string(),
        "网络".to_string(),
        "数据".to_string(),
        "安全".to_string(),
        "多余".to_string(),
    ];
    let words = runtime_dictionary_words(&cfg, raw);
    assert_eq!(
        words,
        vec![
            "Alice", "Claude", "GPT-4", "claude", "Kubernetes", "Rust", "HTTP", "SQL", "TLS"
        ],
        "personal words first, then selected domains in order, deduped, capped at 5 domains"
    );
    assert!(!words.contains(&"Extra".to_string()));
}

// ============================================================================
// Custom ASR response extraction
// ============================================================================

#[test]
fn custom_asr_response_extraction() {
    let cases = [
        (serde_json::json!({"choices":[{"message":{"content":"hello"}}]}), Some("hello")),
        (serde_json::json!({"choices":[{"delta":{"content":"delta text"}}]}), Some("delta text")),
        (serde_json::json!({"text":"plain text"}), Some("plain text")),
        (serde_json::json!({"result":{"text":"result text"}}), Some("result text")),
        (serde_json::json!({"data":{"text":"data text"}}), Some("data text")),
    ];
    for (value, expected) in cases {
        assert_eq!(extract_custom_asr_text(&value), expected.map(str::to_string));
    }

    assert_eq!(extract_custom_asr_text(&serde_json::json!({"text": ""})), None);
    assert_eq!(
        extract_custom_asr_text(&serde_json::json!({"choices":[{"message":{"content":""}}]})),
        None
    );
    assert_eq!(
        extract_custom_asr_text(&serde_json::json!({"result":{"text":""}})),
        None
    );
    assert_eq!(extract_custom_asr_text(&serde_json::json!({"foo":"bar"})), None);
    assert_eq!(extract_custom_asr_text(&serde_json::json!({})), None);
    // Empty first candidate falls through to the next known shape.
    assert_eq!(
        extract_custom_asr_text(&serde_json::json!({"text":"", "data":{"text":"fallback"}})),
        Some("fallback".to_string())
    );
}

// ============================================================================
// Error sanitization
// ============================================================================

#[test]
fn sanitize_error_text_masks_secrets() {
    let sk = "sk-1234567890abcdef";
    let masked = sanitize_error_text(&format!("auth failed {} end", sk));
    assert!(masked.contains("sk-***"), "sk- token must be masked: {}", masked);
    assert!(!masked.contains(sk), "raw sk- token must not leak: {}", masked);

    let long_token = "A".repeat(41);
    let masked = sanitize_error_text(&format!("token {} rejected", long_token));
    assert!(masked.contains("***(41)"), "long token masked: {}", masked);
    assert!(!masked.contains(&long_token));

    // 40 chars is at the boundary and is not masked by the generic rule.
    let boundary = "B".repeat(40);
    let out = sanitize_error_text(&boundary);
    assert_eq!(out, boundary);

    // Normal Chinese text is left intact (not treated as a secret).
    let chinese = "网络连接失败，请检查设置";
    assert_eq!(sanitize_error_text(chinese), chinese);

    let mixed = sanitize_error_text("请求失败 请重试");
    assert_eq!(mixed, "请求失败 请重试");
}

// ============================================================================
// Hotkey validation
// ============================================================================

#[test]
fn hotkey_config_validation_rules() {
    assert!(HotkeyConfig::default().validate().is_ok());
    assert!(hotkey(vec![], None).validate().is_err(), "empty keys invalid");
    assert!(
        hotkey(vec![HotkeyKey::KeyA], None).validate().is_err(),
        "plain key without modifier/function key invalid"
    );
    assert!(
        hotkey(vec![HotkeyKey::KeyA, HotkeyKey::Space], None)
            .validate()
            .is_err(),
        "multiple non-modifier keys invalid"
    );
    assert!(
        hotkey(vec![HotkeyKey::F12], None).validate().is_ok(),
        "single function key is allowed"
    );
    assert!(
        hotkey(
            vec![
                HotkeyKey::ControlLeft,
                HotkeyKey::ShiftLeft,
                HotkeyKey::AltLeft,
                HotkeyKey::MetaLeft,
                HotkeyKey::KeyA
            ],
            None
        )
        .validate()
        .is_err(),
        "more than 4 keys invalid"
    );
    assert!(
        hotkey(vec![HotkeyKey::ControlLeft, HotkeyKey::ControlLeft], None)
            .validate()
            .is_err(),
        "duplicate keys invalid"
    );

    // Release-mode shortcut validation
    let main = vec![HotkeyKey::ControlLeft, HotkeyKey::MetaLeft];
    assert!(hotkey(main.clone(), Some(vec![])).validate().is_err());
    assert!(hotkey(main.clone(), Some(vec![HotkeyKey::KeyA])).validate().is_err());
    assert!(hotkey(
        main.clone(),
        Some(vec![
            HotkeyKey::F1,
            HotkeyKey::F2,
            HotkeyKey::F3,
            HotkeyKey::F4,
            HotkeyKey::F5
        ])
    )
    .validate()
    .is_err());
    assert!(hotkey(main.clone(), Some(vec![HotkeyKey::F1, HotkeyKey::F1])).validate().is_err());
    assert!(hotkey(main.clone(), Some(vec![HotkeyKey::ControlLeft, HotkeyKey::MetaLeft]))
        .validate()
        .is_err());
    assert!(hotkey(main, Some(vec![HotkeyKey::F2])).validate().is_ok());
}

#[test]
fn dual_hotkey_validation_conflicts() {
    assert!(DualHotkeyConfig::default().validate().is_ok());

    let same = DualHotkeyConfig {
        dictation: hotkey(vec![HotkeyKey::AltLeft, HotkeyKey::Space], None),
        assistant: hotkey(vec![HotkeyKey::AltLeft, HotkeyKey::Space], None),
    };
    assert!(same.validate().is_err(), "identical hotkeys conflict");

    let subset = DualHotkeyConfig {
        dictation: hotkey(vec![HotkeyKey::ControlLeft, HotkeyKey::Space], None),
        assistant: hotkey(
            vec![HotkeyKey::ControlLeft, HotkeyKey::ShiftLeft, HotkeyKey::Space],
            None,
        ),
    };
    assert!(subset.validate().is_err(), "subset relationship conflicts");

    let disjoint = DualHotkeyConfig {
        dictation: hotkey(vec![HotkeyKey::ControlLeft, HotkeyKey::MetaLeft], Some(vec![HotkeyKey::F2])),
        assistant: hotkey(vec![HotkeyKey::AltLeft, HotkeyKey::Space], None),
    };
    assert!(disjoint.validate().is_ok());
}

// ============================================================================
// Dictionary utilities
// ============================================================================

#[test]
fn dictionary_utils_edges() {
    assert_eq!(format_entry("  claude  ", "manual"), "claude");
    assert_eq!(format_entry("  claude  ", "auto"), "claude|auto");
    assert_eq!(format_entry("   ", "auto"), "|auto");

    assert_eq!(extract_word("claude"), "claude");
    assert_eq!(extract_word("claude|auto"), "claude");
    assert_eq!(extract_word("word|auto|extra"), "word");
    assert_eq!(extract_word(""), "");

    let mut entries = vec![];
    upsert_entry(&mut entries, "rust", "auto");
    assert_eq!(entries, vec!["rust|auto"]);
    upsert_entry(&mut entries, "rust", "auto");
    assert_eq!(entries, vec!["rust|auto"], "auto must not duplicate/downgrade");
    upsert_entry(&mut entries, "rust", "manual");
    assert_eq!(entries, vec!["rust"], "manual upgrades auto entry");
    upsert_entry(&mut entries, "rust", "auto");
    assert_eq!(entries, vec!["rust"], "auto must not downgrade manual entry");
    upsert_entry(&mut entries, "  ", "manual");
    assert_eq!(entries, vec!["rust"], "empty word is ignored");

    upsert_entry(&mut entries, "claude", "manual");
    upsert_entry(&mut entries, "python", "auto");
    remove_entries(&mut entries, &["rust".to_string(), "missing".to_string()]);
    assert_eq!(entries, vec!["claude", "python|auto"]);

    assert_eq!(
        entries_to_words(&entries),
        vec!["claude".to_string(), "python".to_string()]
    );
}

// ============================================================================
// Provider resolution helpers
// ============================================================================

#[test]
fn normalize_chat_completions_endpoint_rules() {
    assert_eq!(normalize_chat_completions_endpoint("   "), "");
    assert_eq!(
        normalize_chat_completions_endpoint("https://api.example.com/v1"),
        "https://api.example.com/v1/chat/completions"
    );
    assert_eq!(
        normalize_chat_completions_endpoint("https://api.example.com/v1/"),
        "https://api.example.com/v1/chat/completions"
    );
    assert_eq!(
        normalize_chat_completions_endpoint(
            "https://api.example.com/v1/chat/completions"
        ),
        "https://api.example.com/v1/chat/completions"
    );
    assert_eq!(
        normalize_chat_completions_endpoint("https://api.example.com/v1/chat.completions"),
        "https://api.example.com/v1/chat/completions"
    );
}

#[test]
fn resolve_polishing_prefers_active_preset_provider() {
    let mut llm = LlmConfig::default();
    llm.shared.providers = vec![
        LlmProvider {
            id: "a".to_string(),
            name: "A".to_string(),
            endpoint: "https://a.example/v1".to_string(),
            api_key: "ka".to_string(),
            default_model: "ma".to_string(),
            reasoning_effort: Some("high".to_string()),
            extra_body: Some("{\"temperature\":0.2}".to_string()),
        },
        LlmProvider {
            id: "b".to_string(),
            name: "B".to_string(),
            endpoint: "https://b.example/v1/chat/completions".to_string(),
            api_key: "kb".to_string(),
            default_model: "mb".to_string(),
            reasoning_effort: None,
            extra_body: None,
        },
    ];
    llm.shared.default_provider_id = "a".to_string();
    llm.shared.polishing_provider_id = Some("a".to_string());
    llm.shared.polishing_model = Some("shared-polish".to_string());

    let mut preset = test_preset("p1", "P1");
    preset.provider_id = Some("b".to_string());
    llm.presets = vec![preset];
    llm.active_preset_id = "p1".to_string();

    // Active preset's provider override wins and skips shared.polishing_model.
    let r = llm.resolve_polishing();
    assert_eq!(r.endpoint, "https://b.example/v1/chat/completions");
    assert_eq!(r.api_key, "kb");
    assert_eq!(r.model, "mb");
    assert!(r.reasoning_effort.is_none());

    // Dangling provider -> fall back to shared chain.
    llm.presets[0].provider_id = Some("missing".to_string());
    let r = llm.resolve_polishing();
    assert_eq!(r.endpoint, "https://a.example/v1/chat/completions");
    assert_eq!(r.api_key, "ka");
    assert_eq!(r.model, "shared-polish");
    assert_eq!(r.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(r.extra_body.as_deref(), Some("{\"temperature\":0.2}"));

    // No provider override -> same shared chain.
    llm.presets[0].provider_id = None;
    let r = llm.resolve_polishing();
    assert_eq!(r.model, "shared-polish");
}

// ============================================================================
// Pipeline prepare_text (async, hermetic)
// ============================================================================

#[tokio::test]
async fn prepare_text_disabled_returns_input_unchanged() {
    let raw = "  Hello   world  ".to_string();
    let prepared = prepare_text(None, vec![], true, false, raw.clone()).await;
    assert_eq!(prepared.asr_text, raw);
    assert_eq!(prepared.text, raw, "tnl disabled must not modify text");
    assert!(!prepared.tnl_changed);
    assert!(!prepared.candidate_changed);
    assert!(prepared.tnl_diagnostics.is_none());
    assert!(prepared.candidate_llm_time_ms.is_none());
}

#[tokio::test]
async fn prepare_text_enabled_keeps_plain_text() {
    let raw = "Hello world".to_string();
    let prepared = prepare_text(None, vec![], false, true, raw.clone()).await;
    assert_eq!(prepared.asr_text, raw);
    assert_eq!(prepared.text, raw);
    assert!(!prepared.tnl_changed);
    assert!(!prepared.candidate_changed);
    assert!(prepared.candidate_llm_time_ms.is_none());
}