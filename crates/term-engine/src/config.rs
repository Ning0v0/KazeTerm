//! Configuration types for initializing a [`crate::TerminalEngine`].

use core_types::TerminalSize;

/// Default scrollback history capacity (50,000 lines, per PLAN.md M1).
pub const DEFAULT_SCROLLBACK_LINES: usize = 50_000;

/// Configuration passed to [`crate::TerminalEngine::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalConfig {
    /// Initial viewport dimensions in columns and rows.
    pub size: TerminalSize,
    /// Maximum number of lines retained in the scrollback buffer.
    pub scrolling_history: usize,
    /// Characters treated as word boundaries during semantic (double-click) selection.
    pub semantic_escape_chars: String,
    /// Enable Kitty keyboard protocol negotiation support.
    pub kitty_keyboard: bool,
}

impl TerminalConfig {
    /// Create a configuration with the given viewport size and default 50,000-line scrollback.
    pub fn new(size: TerminalSize) -> Self {
        Self {
            size,
            ..Self::default()
        }
    }

    /// Override the maximum scrollback history line count.
    pub fn with_scrollback(mut self, lines: usize) -> Self {
        self.scrolling_history = lines;
        self
    }

    pub(crate) fn to_alacritty_config(&self) -> alacritty_terminal::term::Config {
        alacritty_terminal::term::Config {
            scrolling_history: self.scrolling_history,
            semantic_escape_chars: self.semantic_escape_chars.clone(),
            kitty_keyboard: self.kitty_keyboard,
            ..alacritty_terminal::term::Config::default()
        }
    }
}

impl Default for TerminalConfig {
    fn default() -> Self {
        let alacritty_default = alacritty_terminal::term::Config::default();
        Self {
            size: TerminalSize::default(),
            scrolling_history: DEFAULT_SCROLLBACK_LINES,
            semantic_escape_chars: alacritty_default.semantic_escape_chars,
            kitty_keyboard: alacritty_default.kitty_keyboard,
        }
    }
}
