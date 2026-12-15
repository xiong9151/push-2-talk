//! Typed in-process event bus replacing Tauri's `AppHandle::emit`.
//!
//! Backend threads (audio callbacks, tokio tasks, hotkey listener) push events
//! into a crossbeam channel. The UI drains the receiver once per frame and is
//! woken immediately through the registered waker (egui's `request_repaint`).

use std::sync::{Arc, Mutex};

use crossbeam_channel::{unbounded, Receiver, Sender};

use crate::learning::coordinator::LearningSuggestion;
use crate::types::{
    PresetProgressEvent, TranscriptionResult, TranscriptionResultItem, TurnCompletePayload,
    TurnErrorPayload, TurnPendingPayload,
};

#[derive(Debug, Clone)]
pub enum AppEvent {
    /// Audio RMS level (0.0..=1.0) for overlay waveform, throttled to ~30 Hz.
    AudioLevel(f32),
    RecordingStarted,
    RecordingLocked,
    RecordingStopped,
    Transcribing,
    /// "polishing" or "assistant"
    PostProcessing(&'static str),
    LiveTranscript(String),
    TranscriptionComplete(TranscriptionResult),
    TranscriptionResults(Vec<TranscriptionResultItem>),
    PresetProgress(PresetProgressEvent),
    TranscriptionCancelled,
    /// Ask the UI to hide the overlay window (used before inserting text).
    OverlayHide,
    /// Ask the UI to hide the assistant result panel.
    HideResultPanel,
    PolishingFailed(String),
    Error(String),
    VocabularyLearningSuggestion(LearningSuggestion),
    DictionaryUpdated,
    ConfigUpdated,
    BuiltinDictionaryUpdated {
        endpoint: String,
        changed: bool,
        size_bytes: usize,
    },
    AssistantTurnPending(TurnPendingPayload),
    AssistantTurnComplete(TurnCompletePayload),
    AssistantTurnError(TurnErrorPayload),
    AssistantConversationCleared,
    UsageStatsUpdated,
}

type Waker = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct EventBus {
    tx: Sender<AppEvent>,
    waker: Arc<Mutex<Option<Waker>>>,
}

impl EventBus {
    /// Create a connected (bus, receiver) pair.
    pub fn new() -> (Self, Receiver<AppEvent>) {
        let (tx, rx) = unbounded();
        (
            Self {
                tx,
                waker: Arc::new(Mutex::new(None)),
            },
            rx,
        )
    }

    /// Emit an event to the UI thread. Never blocks and never panics if the
    /// receiver was dropped.
    pub fn emit(&self, event: AppEvent) {
        let _ = self.tx.send(event);
        if let Some(waker) = self.waker.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            waker();
        }
    }

    /// Register a waker invoked after every `emit` (e.g. `ctx.request_repaint`).
    pub fn set_waker(&self, waker: Waker) {
        *self.waker.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new().0
    }
}