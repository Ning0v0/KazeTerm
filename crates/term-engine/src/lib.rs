//! [Layer 1] Depends on core-types: alacritty_terminal wrapper, OSC 7/133 interception, output folding index, Regex highlight.

pub mod config;
pub mod engine;
pub mod events;
pub mod osc7;
pub mod snapshot;

pub use config::{DEFAULT_SCROLLBACK_LINES, TerminalConfig};
pub use engine::{CellSide, ScrollDelta, SelectionKind, TerminalEngine};
pub use events::{ClipboardTarget, TerminalOutputEvent};
pub use osc7::{MAX_OSC7_PAYLOAD_BYTES, Osc7Tracker, parse_osc7_uri};
pub use snapshot::{
    CellFlags, CursorShape, CursorState, GridPoint, SelectionBounds, SnapshotCell, TerminalColor,
    TerminalNamedColor, TerminalSnapshot,
};

/// Architectural layer in the workspace DAG (see AGENTS.md §3).
pub const LAYER: u8 = 1;

const _: () = assert!(LAYER > core_types::LAYER);

#[cfg(test)]
mod tests {
    use std::hint::black_box;

    #[test]
    fn layer_sits_above_dependencies() {
        assert!(black_box(super::LAYER) > black_box(core_types::LAYER));
    }
}
