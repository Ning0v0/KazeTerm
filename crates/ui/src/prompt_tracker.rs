//! Safe terminal prompt line tracking (with alt-screen & secret-prompt guards)
//! and floating autocomplete popup / ghost-text delta calculation.

use gpui_kit::Keystroke;
use intelligence::{CompletionCandidate, parse_completion_context};

/// Substrings checked case-insensitively on the cursor row to detect credential prompts.
const SENSITIVE_PROMPT_MARKERS: &[&str] = &[
    "password:",
    "passphrase",
    "pin:",
    "[sudo]",
    "verification code:",
    "passcode:",
    "enter otp",
    "token:",
    "secret:",
];

/// Return `true` if `line` appears to prompt for a password, passphrase, PIN, or OTP token.
pub fn is_sensitive_prompt_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    SENSITIVE_PROMPT_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

/// Action reported by [`PromptInputTracker::handle_keystroke`] to drive autocomplete & history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptTrackerOutcome {
    /// Editable command buffer changed (query or refresh autocomplete).
    Updated,
    /// Input line was aborted (`Ctrl+C` / `Ctrl+D`); clear popup without recording.
    Aborted,
    /// User pressed `Enter`; carries `Some(command)` if safe and recordable, or `None`.
    Submitted(Option<String>),
    /// Keystroke did not apply to a trackable prompt buffer (e.g. alt-screen or password prompt).
    Ignored,
}

/// Lightweight per-terminal state machine tracking the user's current editable shell line.
#[derive(Debug, Default, Clone)]
pub struct PromptInputTracker {
    buffer: String,
    cursor: usize,
    suppressed_line: bool,
}

impl PromptInputTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn buffer(&self) -> &str {
        &self.buffer
    }

    pub fn cursor_byte(&self) -> usize {
        self.cursor
    }

    pub fn is_at_end(&self) -> bool {
        self.cursor == self.buffer.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    pub fn is_suppressed(&self) -> bool {
        self.suppressed_line
    }

    pub fn reset(&mut self) {
        self.buffer.clear();
        self.cursor = 0;
        self.suppressed_line = false;
    }

    pub fn insert_str(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.buffer.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    pub fn backspace(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        let prev = prev_char_boundary(&self.buffer, self.cursor);
        self.buffer.drain(prev..self.cursor);
        self.cursor = prev;
        true
    }

    pub fn delete_forward(&mut self) -> bool {
        if self.cursor >= self.buffer.len() {
            return false;
        }
        let next = next_char_boundary(&self.buffer, self.cursor);
        self.buffer.drain(self.cursor..next);
        true
    }

    pub fn move_left(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        self.cursor = prev_char_boundary(&self.buffer, self.cursor);
        true
    }

    pub fn move_right(&mut self) -> bool {
        if self.cursor >= self.buffer.len() {
            return false;
        }
        self.cursor = next_char_boundary(&self.buffer, self.cursor);
        true
    }

    pub fn move_home(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        self.cursor = 0;
        true
    }

    pub fn move_end(&mut self) -> bool {
        if self.cursor == self.buffer.len() {
            return false;
        }
        self.cursor = self.buffer.len();
        true
    }

    /// `Ctrl+U`: clear content before the cursor (matches readline `unix-line-discard`).
    pub fn clear_line(&mut self) {
        if self.cursor > 0 {
            self.buffer.drain(..self.cursor);
            self.cursor = 0;
        }
    }

    /// `Ctrl+W`: delete the whitespace + word immediately before cursor (`unix-word-rubout`).
    pub fn delete_word_backward(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let mut pos = self.cursor;
        while pos > 0 {
            let prev = prev_char_boundary(&self.buffer, pos);
            if !self.buffer[prev..pos].chars().all(char::is_whitespace) {
                break;
            }
            pos = prev;
        }
        while pos > 0 {
            let prev = prev_char_boundary(&self.buffer, pos);
            if self.buffer[prev..pos].chars().all(char::is_whitespace) {
                break;
            }
            pos = prev;
        }
        self.buffer.drain(pos..self.cursor);
        self.cursor = pos;
    }

    /// Synchronize the tracked buffer with an accepted [`AcceptDelta`] sent to the PTY.
    pub fn apply_accept_delta(&mut self, delta: &AcceptDelta) {
        for _ in 0..delta.backspaces {
            let _ = self.backspace();
        }
        self.insert_str(&delta.insert_text);
    }

    /// Update buffer state for a forwarded `keystroke`, enforcing alt-screen & password guards.
    pub fn handle_keystroke(
        &mut self,
        keystroke: &Keystroke,
        is_alt_screen: bool,
        cursor_row_text: Option<&str>,
    ) -> PromptTrackerOutcome {
        if is_alt_screen {
            self.reset();
            return PromptTrackerOutcome::Ignored;
        }

        if keystroke.modifiers.platform {
            return PromptTrackerOutcome::Ignored;
        }

        if cursor_row_text.is_some_and(is_sensitive_prompt_line) {
            self.buffer.clear();
            self.cursor = 0;
            self.suppressed_line = true;
        }

        let key_lower = keystroke.key.to_ascii_lowercase();

        if keystroke.modifiers.control && !keystroke.modifiers.alt {
            return match key_lower.as_str() {
                "c" | "d" => {
                    self.reset();
                    PromptTrackerOutcome::Aborted
                }
                "u" => {
                    if self.suppressed_line {
                        return PromptTrackerOutcome::Ignored;
                    }
                    self.clear_line();
                    PromptTrackerOutcome::Updated
                }
                "w" => {
                    if self.suppressed_line {
                        return PromptTrackerOutcome::Ignored;
                    }
                    self.delete_word_backward();
                    PromptTrackerOutcome::Updated
                }
                "a" => {
                    if !self.suppressed_line && self.move_home() {
                        PromptTrackerOutcome::Updated
                    } else {
                        PromptTrackerOutcome::Ignored
                    }
                }
                "e" => {
                    if !self.suppressed_line && self.move_end() {
                        PromptTrackerOutcome::Updated
                    } else {
                        PromptTrackerOutcome::Ignored
                    }
                }
                _ => PromptTrackerOutcome::Ignored,
            };
        }

        match key_lower.as_str() {
            "enter" => {
                let suppressed = self.suppressed_line;
                let raw = std::mem::take(&mut self.buffer);
                self.cursor = 0;
                self.suppressed_line = false;

                if suppressed || raw.starts_with(char::is_whitespace) || raw.trim().is_empty() {
                    return PromptTrackerOutcome::Submitted(None);
                }
                return PromptTrackerOutcome::Submitted(Some(raw.trim().to_owned()));
            }
            "tab" | "up" | "down" => {
                self.reset();
                return PromptTrackerOutcome::Ignored;
            }
            "escape" => return PromptTrackerOutcome::Ignored,
            "backspace" => {
                if self.suppressed_line {
                    return PromptTrackerOutcome::Ignored;
                }
                return if self.backspace() {
                    PromptTrackerOutcome::Updated
                } else {
                    PromptTrackerOutcome::Ignored
                };
            }
            "delete" => {
                if self.suppressed_line {
                    return PromptTrackerOutcome::Ignored;
                }
                return if self.delete_forward() {
                    PromptTrackerOutcome::Updated
                } else {
                    PromptTrackerOutcome::Ignored
                };
            }
            "left" => {
                return if !self.suppressed_line && self.move_left() {
                    PromptTrackerOutcome::Updated
                } else {
                    PromptTrackerOutcome::Ignored
                };
            }
            "right" => {
                return if !self.suppressed_line && self.move_right() {
                    PromptTrackerOutcome::Updated
                } else {
                    PromptTrackerOutcome::Ignored
                };
            }
            "home" => {
                return if !self.suppressed_line && self.move_home() {
                    PromptTrackerOutcome::Updated
                } else {
                    PromptTrackerOutcome::Ignored
                };
            }
            "end" => {
                return if !self.suppressed_line && self.move_end() {
                    PromptTrackerOutcome::Updated
                } else {
                    PromptTrackerOutcome::Ignored
                };
            }
            _ => {}
        }

        if self.suppressed_line || keystroke.modifiers.alt {
            return PromptTrackerOutcome::Ignored;
        }

        let printable = keystroke
            .key_char
            .as_deref()
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
            .or_else(|| (key_lower == "space").then_some(" "));

        if let Some(ch) = printable {
            self.insert_str(ch);
            PromptTrackerOutcome::Updated
        } else {
            PromptTrackerOutcome::Ignored
        }
    }

    /// Update tracker on clipboard paste, resetting if multi-line or suppressed.
    pub fn handle_paste(&mut self, text: &str, is_alt_screen: bool, cursor_row_text: Option<&str>) {
        if is_alt_screen {
            self.reset();
            return;
        }
        if cursor_row_text.is_some_and(is_sensitive_prompt_line) {
            self.buffer.clear();
            self.cursor = 0;
            self.suppressed_line = true;
            return;
        }
        if self.suppressed_line {
            return;
        }
        if text.contains('\n') || text.contains('\r') {
            self.reset();
            return;
        }
        self.insert_str(text);
    }
}

/// Exact keystroke delta transmitted to the PTY when accepting an autocomplete candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptDelta {
    pub backspaces: usize,
    pub insert_text: String,
}

impl AcceptDelta {
    /// Encode backspaces (`0x7f`) + suffix bytes for transmission over `SessionTransport`.
    pub fn to_pty_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.backspaces + self.insert_text.len());
        out.resize(self.backspaces, 0x7f);
        out.extend_from_slice(self.insert_text.as_bytes());
        out
    }
}

/// Compute the minimal PTY edit delta needed to accept `candidate` at `(buffer, cursor_byte)`.
pub fn compute_accept_delta(
    buffer: &str,
    cursor_byte: usize,
    candidate: &CompletionCandidate,
) -> Option<AcceptDelta> {
    if cursor_byte > buffer.len() || !buffer.is_char_boundary(cursor_byte) {
        return None;
    }

    let ctx = parse_completion_context(buffer, cursor_byte);
    let token_len = ctx.active_token.len();
    if candidate.insert_text.len() >= token_len
        && candidate.insert_text.is_char_boundary(token_len)
        && candidate.insert_text.as_bytes()[..token_len]
            .eq_ignore_ascii_case(ctx.active_token.as_bytes())
    {
        return Some(AcceptDelta {
            backspaces: 0,
            insert_text: candidate.insert_text[token_len..].to_owned(),
        });
    }

    let seg_len = ctx.active_segment.len();
    if candidate.text.len() >= seg_len
        && candidate.text.is_char_boundary(seg_len)
        && candidate.text.as_bytes()[..seg_len].eq_ignore_ascii_case(ctx.active_segment.as_bytes())
    {
        return Some(AcceptDelta {
            backspaces: 0,
            insert_text: candidate.text[seg_len..].to_owned(),
        });
    }

    Some(AcceptDelta {
        backspaces: ctx.active_token.chars().count(),
        insert_text: candidate.insert_text.clone(),
    })
}

/// UI state of the floating autocomplete popup overlay inside [`crate::TerminalView`].
#[derive(Debug, Default, Clone)]
pub struct AutocompletePopupState {
    pub candidates: Vec<CompletionCandidate>,
    pub selected_index: usize,
    pub dismissed: bool,
    pub dismissed_for_input: Option<String>,
}

impl AutocompletePopupState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_visible(&self) -> bool {
        !self.dismissed && !self.candidates.is_empty()
    }

    pub fn clear(&mut self) {
        self.candidates.clear();
        self.selected_index = 0;
        self.dismissed = false;
        self.dismissed_for_input = None;
    }

    pub fn dismiss(&mut self, current_input: &str) {
        self.dismissed = true;
        self.dismissed_for_input = Some(current_input.to_owned());
    }

    pub fn selected(&self) -> Option<&CompletionCandidate> {
        self.candidates.get(self.selected_index)
    }

    pub fn select_next(&mut self) {
        if !self.candidates.is_empty() {
            self.selected_index = (self.selected_index + 1) % self.candidates.len();
        }
    }

    pub fn select_prev(&mut self) {
        if !self.candidates.is_empty() {
            self.selected_index = if self.selected_index == 0 {
                self.candidates.len() - 1
            } else {
                self.selected_index - 1
            };
        }
    }

    pub fn update(&mut self, current_input: &str, candidates: Vec<CompletionCandidate>) {
        if current_input.is_empty() || candidates.is_empty() {
            self.candidates.clear();
            self.selected_index = 0;
            if current_input.is_empty() {
                self.dismissed = false;
                self.dismissed_for_input = None;
            }
            return;
        }

        if self.dismissed_for_input.as_deref() == Some(current_input) {
            self.candidates = candidates;
            self.selected_index = 0;
            return;
        }

        self.dismissed = false;
        self.dismissed_for_input = None;
        self.candidates = candidates;
        self.selected_index = 0;
    }

    /// Return muted inline ghost text suffix when visible, cursor is at end, and prefix extends cleanly.
    pub fn ghost_text(&self, buffer: &str, cursor_byte: usize) -> Option<String> {
        if !self.is_visible() || cursor_byte != buffer.len() || buffer.is_empty() {
            return None;
        }
        let selected = self.selected()?;
        let delta = compute_accept_delta(buffer, cursor_byte, selected)?;
        if delta.backspaces == 0 && !delta.insert_text.is_empty() {
            Some(delta.insert_text)
        } else {
            None
        }
    }
}

fn prev_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    if idx == 0 {
        return 0;
    }
    idx -= 1;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn next_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    if idx >= s.len() {
        return s.len();
    }
    idx += 1;
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

#[cfg(test)]
mod tests {
    use gpui_kit::Modifiers;
    use intelligence::CompletionKind;

    use super::*;

    fn ks_char(key: &str, key_char: &str) -> Keystroke {
        Keystroke {
            modifiers: Modifiers::none(),
            key: key.to_owned(),
            key_char: Some(key_char.to_owned()),
        }
    }

    fn ks_named(key: &str) -> Keystroke {
        Keystroke {
            modifiers: Modifiers::none(),
            key: key.to_owned(),
            key_char: None,
        }
    }

    fn ks_ctrl(key: &str) -> Keystroke {
        Keystroke {
            modifiers: Modifiers::control(),
            key: key.to_owned(),
            key_char: None,
        }
    }

    #[test]
    fn prompt_tracker_handles_editing_aborts_submissions_and_security_guards() {
        let mut tracker = PromptInputTracker::new();

        for (k, ch) in [
            ("g", "g"),
            ("i", "i"),
            ("t", "t"),
            ("space", " "),
            ("x", "x"),
        ] {
            assert_eq!(
                tracker.handle_keystroke(&ks_char(k, ch), false, Some("alice@host:~$ git x")),
                PromptTrackerOutcome::Updated
            );
        }
        assert_eq!(tracker.buffer(), "git x");
        assert_eq!(
            tracker.handle_keystroke(&ks_named("backspace"), false, None),
            PromptTrackerOutcome::Updated
        );
        assert_eq!(tracker.buffer(), "git ");

        // Mid-line cursor navigation + Ctrl+W / Ctrl+U.
        tracker.insert_str("commit --amend");
        assert_eq!(tracker.buffer(), "git commit --amend");
        tracker.handle_keystroke(&ks_named("left"), false, None);
        assert!(!tracker.is_at_end());
        tracker.handle_keystroke(&ks_named("right"), false, None);
        assert!(tracker.is_at_end());
        tracker.handle_keystroke(&ks_ctrl("w"), false, None);
        assert_eq!(tracker.buffer(), "git commit ");
        tracker.handle_keystroke(&ks_ctrl("u"), false, None);
        assert_eq!(tracker.buffer(), "");

        // Re-enter and abort with Ctrl+C -> must NOT submit.
        tracker.insert_str("rm -rf /tmp/scratch");
        assert_eq!(
            tracker.handle_keystroke(&ks_ctrl("c"), false, None),
            PromptTrackerOutcome::Aborted
        );
        assert!(tracker.is_empty());

        // Enter submits trimmed command cleanly.
        tracker.insert_str("ls -la");
        assert_eq!(
            tracker.handle_keystroke(&ks_named("enter"), false, Some("$ ls -la")),
            PromptTrackerOutcome::Submitted(Some("ls -la".to_owned()))
        );

        // Password prompt suppresses keystroke buffering AND Enter recording.
        for (k, ch) in [("s", "s"), ("e", "e"), ("c", "c")] {
            assert_eq!(
                tracker.handle_keystroke(&ks_char(k, ch), false, Some("[sudo] password for user:")),
                PromptTrackerOutcome::Ignored
            );
            assert!(tracker.is_suppressed());
            assert!(tracker.is_empty());
        }
        assert_eq!(
            tracker.handle_keystroke(&ks_named("enter"), false, Some("[sudo] password for user:")),
            PromptTrackerOutcome::Submitted(None)
        );
        assert!(!tracker.is_suppressed());

        // Alt-screen mode clears active buffer and ignores keystrokes cleanly.
        tracker.insert_str("vim ");
        assert_eq!(
            tracker.handle_keystroke(&ks_char("a", "a"), true, None),
            PromptTrackerOutcome::Ignored
        );
        assert!(tracker.is_empty());
    }

    #[test]
    fn accept_delta_ghost_text_cycling_and_dismiss_work_cleanly() {
        // 1. Subcommand suffix delta: "git co" -> "git commit" produces "mmit".
        let git_commit = CompletionCandidate {
            text: "git commit".to_owned(),
            insert_text: "commit".to_owned(),
            description: "Git — Record staged changes".to_owned(),
            kind: CompletionKind::Subcommand,
            score: 800,
        };
        assert_eq!(
            compute_accept_delta("git co", 6, &git_commit),
            Some(AcceptDelta {
                backspaces: 0,
                insert_text: "mmit".to_owned(),
            })
        );

        // 2. Flag delta: "tar -" -> "-xvf" produces "xvf".
        let tar_flag = CompletionCandidate {
            text: "-xvf".to_owned(),
            insert_text: "-xvf".to_owned(),
            description: "Extract archive".to_owned(),
            kind: CompletionKind::Flag,
            score: 900,
        };
        assert_eq!(
            compute_accept_delta("tar -", 5, &tar_flag),
            Some(AcceptDelta {
                backspaces: 0,
                insert_text: "xvf".to_owned(),
            })
        );

        // 3. Fuzzy / acronym delta: "dc" -> "docker compose up" backspaces 2 chars and inserts full command.
        let dc = CompletionCandidate {
            text: "docker compose up".to_owned(),
            insert_text: "docker compose up".to_owned(),
            description: "Docker — Start compose".to_owned(),
            kind: CompletionKind::Subcommand,
            score: 610,
        };
        let fuzzy_delta = compute_accept_delta("dc", 2, &dc).expect("fuzzy delta");
        assert_eq!(fuzzy_delta.backspaces, 2);
        assert_eq!(fuzzy_delta.insert_text, "docker compose up");
        assert_eq!(fuzzy_delta.to_pty_bytes(), b"\x7f\x7fdocker compose up");

        // Popup cycling, ghost text, and Esc dismissal lifecycle.
        let mut popup = AutocompletePopupState::new();
        popup.update("git co", vec![git_commit.clone(), dc.clone()]);
        assert!(popup.is_visible());
        assert_eq!(popup.ghost_text("git co", 6).as_deref(), Some("mmit"));
        // Mid-line cursor disables inline ghost text.
        assert_eq!(popup.ghost_text("git co", 4), None);

        // Wrap-around Next / Prev cycling.
        popup.select_next();
        assert_eq!(popup.selected_index, 1);
        popup.select_next();
        assert_eq!(popup.selected_index, 0);
        popup.select_prev();
        assert_eq!(popup.selected_index, 1);

        // Esc dismisses for current input, and typing a new token re-opens popup cleanly.
        popup.dismiss("git co");
        assert!(!popup.is_visible());
        assert_eq!(popup.ghost_text("git co", 6), None);
        popup.update("git co", vec![git_commit.clone()]);
        assert!(!popup.is_visible());
        popup.update("git com", vec![git_commit]);
        assert!(popup.is_visible());
    }
}
