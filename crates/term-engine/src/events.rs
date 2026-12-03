//! Terminal output events and `alacritty_terminal::event::EventListener` bridge.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use alacritty_terminal::{
    event::{Event, EventListener},
    term::ClipboardType,
};
use parking_lot::Mutex;

/// Clipboard target requested by OSC 52 store sequences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardTarget {
    /// System clipboard (`c`).
    Clipboard,
    /// Primary selection buffer (`p`, X11/Wayland).
    Selection,
}

impl From<ClipboardType> for ClipboardTarget {
    fn from(value: ClipboardType) -> Self {
        match value {
            ClipboardType::Clipboard => Self::Clipboard,
            ClipboardType::Selection => Self::Selection,
        }
    }
}

/// Typed UI/session-facing events emitted by the terminal state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalOutputEvent {
    /// Window or tab title updated via OSC 0/2.
    TitleChanged(String),
    /// Window or tab title reset to default.
    TitleReset,
    /// Terminal bell (`BEL` / `0x07`) triggered.
    Bell,
    /// Remote application requested writing text to clipboard (OSC 52).
    ClipboardStore {
        target: ClipboardTarget,
        text: String,
    },
    /// Terminal requested session exit.
    Exit,
}

/// Thread-safe event listener capturing PTY write-backs and typed UI events.
#[derive(Clone)]
pub(crate) struct EngineEventProxy {
    pty_writes: Arc<Mutex<Vec<String>>>,
    events: Arc<Mutex<Vec<TerminalOutputEvent>>>,
    dirty: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
}

impl EngineEventProxy {
    pub(crate) fn new(dirty: Arc<AtomicBool>, generation: Arc<AtomicU64>) -> Self {
        Self {
            pty_writes: Arc::new(Mutex::new(Vec::new())),
            events: Arc::new(Mutex::new(Vec::new())),
            dirty,
            generation,
        }
    }

    pub(crate) fn drain_pty_writes(&self) -> Vec<String> {
        let mut guard = self.pty_writes.lock();
        std::mem::take(&mut *guard)
    }

    pub(crate) fn drain_events(&self) -> Vec<TerminalOutputEvent> {
        let mut guard = self.events.lock();
        std::mem::take(&mut *guard)
    }

    fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
}

impl EventListener for EngineEventProxy {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(text) => {
                self.pty_writes.lock().push(text);
            }
            Event::Title(title) => {
                self.events
                    .lock()
                    .push(TerminalOutputEvent::TitleChanged(title));
            }
            Event::ResetTitle => {
                self.events.lock().push(TerminalOutputEvent::TitleReset);
            }
            Event::Bell => {
                self.events.lock().push(TerminalOutputEvent::Bell);
            }
            Event::ClipboardStore(target, text) => {
                self.events
                    .lock()
                    .push(TerminalOutputEvent::ClipboardStore {
                        target: target.into(),
                        text,
                    });
            }
            Event::Exit => {
                self.events.lock().push(TerminalOutputEvent::Exit);
            }
            Event::Wakeup | Event::CursorBlinkingChange => {
                self.mark_dirty();
            }
            Event::MouseCursorDirty
            | Event::ClipboardLoad(_, _)
            | Event::ColorRequest(_, _)
            | Event::TextAreaSizeRequest(_)
            | Event::ChildExit(_) => {}
        }
    }
}
