//! Stream-safe `OSC 133` shell command boundary parser and collapsible output block index.

use std::time::{SystemTime, UNIX_EPOCH};

use core_types::PromptMarkKind;

/// Maximum buffered `OSC 133` payload bytes retained per sequence (`8 KiB`).
pub const MAX_OSC133_PAYLOAD_BYTES: usize = 8 * 1024;

/// Maximum number of [`CommandBlock`] entries retained per terminal instance.
pub const MAX_COMMAND_BLOCKS: usize = 2_000;

/// Single parsed `OSC 133` semantic prompt/command marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Osc133Event {
    pub kind: PromptMarkKind,
    pub exit_code: Option<i32>,
}

/// Metadata tracking one executed shell command and its captured output line span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandBlock {
    pub id: u64,
    pub command_preview: String,
    pub prompt_line: i32,
    pub output_start_line: Option<i32>,
    pub end_line: Option<i32>,
    pub exit_code: Option<i32>,
    pub folded: bool,
    pub started_at_epoch_secs: u64,
}

impl CommandBlock {
    /// Number of captured output lines (`0` when no output span is recorded).
    pub fn output_line_count(&self) -> usize {
        if let (Some(start), Some(end)) = (self.output_start_line, self.end_line)
            && end >= start
        {
            (end - start + 1) as usize
        } else {
            0
        }
    }

    /// Return `true` when this completed command block has at least one collapsible output line.
    pub fn is_foldable(&self) -> bool {
        self.end_line.is_some() && self.output_line_count() >= 1
    }

    /// Return `true` while command execution has started (`133;C`) and not yet finished (`133;D`).
    pub fn is_running(&self) -> bool {
        self.exit_code.is_none() && self.end_line.is_none()
    }

    /// Inclusive grid line range `(start_line, end_line)` of captured output when foldable.
    pub fn output_range(&self) -> Option<(i32, i32)> {
        if self.is_foldable() {
            Some((self.output_start_line?, self.end_line?))
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ParserState {
    #[default]
    Ground,
    SawEsc,
    SawOsc,
    Saw1,
    Saw13,
    Saw133,
    InPayload,
    InPayloadEsc,
    Overflow,
    OverflowEsc,
}

/// Streaming byte-level parser for FinalTerm / VS Code / WezTerm `OSC 133` sequences.
///
/// Supports both `BEL` (`\x1b]133;...\x07`) and `ST` (`\x1b]133;...\x1b\\`) terminators across
/// arbitrary chunk splits with bounded buffering (`MAX_OSC133_PAYLOAD_BYTES`).
#[derive(Debug)]
pub struct Osc133Tracker {
    state: ParserState,
    payload: Vec<u8>,
}

impl Default for Osc133Tracker {
    fn default() -> Self {
        Self::new()
    }
}

impl Osc133Tracker {
    /// Construct an empty [`Osc133Tracker`] in `Ground` state.
    pub fn new() -> Self {
        Self {
            state: ParserState::Ground,
            payload: Vec::new(),
        }
    }

    /// Scan `bytes` from index `0` until the first valid `OSC 133` event terminates (returning
    /// `(consumed_bytes, Some(event))`) or the slice is exhausted (`(bytes.len(), None)`).
    pub fn scan_next_event(&mut self, bytes: &[u8]) -> (usize, Option<Osc133Event>) {
        for (idx, &b) in bytes.iter().enumerate() {
            match self.state {
                ParserState::Ground => {
                    if b == 0x1b {
                        self.state = ParserState::SawEsc;
                    }
                }
                ParserState::SawEsc => {
                    if b == b']' {
                        self.state = ParserState::SawOsc;
                    } else if b == 0x1b {
                        self.state = ParserState::SawEsc;
                    } else {
                        self.state = ParserState::Ground;
                    }
                }
                ParserState::SawOsc => {
                    if b == b'1' {
                        self.state = ParserState::Saw1;
                    } else if b == 0x1b {
                        self.state = ParserState::SawEsc;
                    } else {
                        self.state = ParserState::Ground;
                    }
                }
                ParserState::Saw1 => {
                    if b == b'3' {
                        self.state = ParserState::Saw13;
                    } else if b == 0x1b {
                        self.state = ParserState::SawEsc;
                    } else {
                        self.state = ParserState::Ground;
                    }
                }
                ParserState::Saw13 => {
                    if b == b'3' {
                        self.state = ParserState::Saw133;
                    } else if b == 0x1b {
                        self.state = ParserState::SawEsc;
                    } else {
                        self.state = ParserState::Ground;
                    }
                }
                ParserState::Saw133 => {
                    if b == b';' {
                        self.payload.clear();
                        self.state = ParserState::InPayload;
                    } else if b == 0x1b {
                        self.state = ParserState::SawEsc;
                    } else {
                        self.state = ParserState::Ground;
                    }
                }
                ParserState::InPayload => match b {
                    0x07 => {
                        self.state = ParserState::Ground;
                        if let Some(ev) = self.commit_payload() {
                            return (idx + 1, Some(ev));
                        }
                    }
                    0x1b => {
                        self.state = ParserState::InPayloadEsc;
                    }
                    0x18 | 0x1a => {
                        self.payload.clear();
                        self.state = ParserState::Ground;
                    }
                    _ => {
                        if self.payload.len() < MAX_OSC133_PAYLOAD_BYTES {
                            self.payload.push(b);
                        } else {
                            self.payload.clear();
                            self.state = ParserState::Overflow;
                        }
                    }
                },
                ParserState::InPayloadEsc => match b {
                    b'\\' => {
                        self.state = ParserState::Ground;
                        if let Some(ev) = self.commit_payload() {
                            return (idx + 1, Some(ev));
                        }
                    }
                    b']' => {
                        self.payload.clear();
                        self.state = ParserState::SawOsc;
                    }
                    0x1b => {
                        self.payload.clear();
                        self.state = ParserState::SawEsc;
                    }
                    _ => {
                        self.payload.clear();
                        self.state = ParserState::Ground;
                    }
                },
                ParserState::Overflow => match b {
                    0x07 | 0x18 | 0x1a => {
                        self.state = ParserState::Ground;
                    }
                    0x1b => {
                        self.state = ParserState::OverflowEsc;
                    }
                    _ => {}
                },
                ParserState::OverflowEsc => match b {
                    b'\\' => {
                        self.state = ParserState::Ground;
                    }
                    b']' => {
                        self.state = ParserState::SawOsc;
                    }
                    0x1b => {
                        self.state = ParserState::SawEsc;
                    }
                    _ => {
                        self.state = ParserState::Ground;
                    }
                },
            }
        }

        (bytes.len(), None)
    }

    /// Scan all `OSC 133` events contained within `bytes`, preserving cross-chunk parser state.
    pub fn feed_bytes(&mut self, bytes: &[u8]) -> Vec<Osc133Event> {
        let mut events = Vec::new();
        let mut offset = 0usize;
        while offset < bytes.len() {
            let (consumed, event) = self.scan_next_event(&bytes[offset..]);
            if consumed == 0 {
                break;
            }
            offset += consumed;
            if let Some(ev) = event {
                events.push(ev);
            }
        }
        events
    }

    fn commit_payload(&mut self) -> Option<Osc133Event> {
        let ev = std::str::from_utf8(&self.payload)
            .ok()
            .and_then(parse_osc133_payload);
        self.payload.clear();
        ev
    }
}

/// Parse an `OSC 133;` payload (e.g. `"A"`, `"B"`, `"C"`, `"D;0"`, `"D;127;aid=42"`).
pub fn parse_osc133_payload(payload: &str) -> Option<Osc133Event> {
    let mut parts = payload.split(';');
    let code_str = parts.next()?.trim();
    let mut chars = code_str.chars();
    let code_ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let kind = PromptMarkKind::from_osc133(code_ch)?;

    let exit_code = if kind == PromptMarkKind::CommandFinished {
        parts.next().and_then(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.contains('=') {
                None
            } else {
                trimmed.parse::<i32>().ok()
            }
        })
    } else {
        None
    };

    Some(Osc133Event { kind, exit_code })
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Bounded command block index synchronized with grid line indices inside [`crate::TerminalEngine`].
#[derive(Debug, Default)]
pub(crate) struct CommandBlockIndex {
    blocks: Vec<CommandBlock>,
    next_id: u64,
    generation: u64,
    pending_prompt_line: Option<i32>,
    pending_cmd_start: Option<(i32, usize)>,
    active_block_id: Option<u64>,
}

impl CommandBlockIndex {
    pub fn new() -> Self {
        Self {
            blocks: Vec::new(),
            next_id: 1,
            generation: 0,
            pending_prompt_line: None,
            pending_cmd_start: None,
            active_block_id: None,
        }
    }

    pub fn blocks(&self) -> &[CommandBlock] {
        &self.blocks
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn pending_command_start(&self) -> Option<(i32, usize)> {
        self.pending_cmd_start
    }

    fn bump_generation(&mut self) {
        self.generation = self.generation.saturating_add(1);
    }

    pub fn shift_lines(&mut self, delta: i32, min_valid_line: i32) {
        if delta == 0 && self.blocks.is_empty() {
            return;
        }
        let mut changed = false;

        if delta != 0 {
            if let Some(line) = self.pending_prompt_line.as_mut() {
                *line += delta;
            }
            if let Some((line, _)) = self.pending_cmd_start.as_mut() {
                *line += delta;
            }
            for block in &mut self.blocks {
                block.prompt_line += delta;
                if let Some(s) = block.output_start_line.as_mut() {
                    *s += delta;
                }
                if let Some(e) = block.end_line.as_mut() {
                    *e += delta;
                }
                changed = true;
            }
        }

        let before_len = self.blocks.len();
        let active_id = self.active_block_id;
        self.blocks.retain(|block| {
            Some(block.id) == active_id
                || block.end_line.unwrap_or(block.prompt_line) >= min_valid_line
        });
        if self.blocks.len() != before_len {
            changed = true;
        }

        for block in &mut self.blocks {
            if block.prompt_line < min_valid_line {
                block.prompt_line = min_valid_line;
                changed = true;
            }
            if let Some(start) = block.output_start_line
                && start < min_valid_line
            {
                block.output_start_line = Some(min_valid_line);
                changed = true;
            }
            if let (Some(start), Some(end)) = (block.output_start_line, block.end_line)
                && start > end
            {
                block.output_start_line = None;
                block.end_line = None;
                if block.folded {
                    block.folded = false;
                }
                changed = true;
            }
        }

        if changed {
            self.bump_generation();
        }
    }

    pub fn on_prompt_start(&mut self, cursor_line: i32) {
        let mut changed = false;
        if let Some(active_id) = self.active_block_id.take()
            && let Some(block) = self.blocks.iter_mut().find(|b| b.id == active_id)
        {
            if let Some(start) = block.output_start_line
                && cursor_line > start
            {
                block.end_line = Some(cursor_line - 1);
            } else {
                block.output_start_line = None;
                block.end_line = None;
            }
            changed = true;
        }

        for block in &mut self.blocks {
            if block.folded
                && let Some((start, end)) = block.output_range()
                && cursor_line >= start
                && cursor_line <= end
            {
                block.folded = false;
                changed = true;
            }
        }

        self.pending_prompt_line = Some(cursor_line);
        self.pending_cmd_start = None;
        if changed {
            self.bump_generation();
        }
    }

    pub fn on_command_start(&mut self, cursor_line: i32, cursor_col: usize) {
        self.pending_cmd_start = Some((cursor_line, cursor_col));
        if self.pending_prompt_line.is_none() {
            self.pending_prompt_line = Some(cursor_line);
        }
    }

    pub fn on_output_start(
        &mut self,
        cursor_line: i32,
        cursor_col: usize,
        command_preview: String,
    ) {
        let prompt_line = self
            .pending_prompt_line
            .take()
            .or_else(|| self.pending_cmd_start.map(|(line, _)| line))
            .unwrap_or(cursor_line);
        self.pending_cmd_start = None;

        let output_start_line = if cursor_line == prompt_line || cursor_col > 0 {
            cursor_line + 1
        } else {
            cursor_line
        };

        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);

        self.blocks.push(CommandBlock {
            id,
            command_preview,
            prompt_line,
            output_start_line: Some(output_start_line),
            end_line: None,
            exit_code: None,
            folded: false,
            started_at_epoch_secs: current_epoch_secs(),
        });
        self.active_block_id = Some(id);

        if self.blocks.len() > MAX_COMMAND_BLOCKS {
            let excess = self.blocks.len() - MAX_COMMAND_BLOCKS;
            self.blocks.drain(..excess);
        }
        self.bump_generation();
    }

    pub fn on_command_finished(
        &mut self,
        cursor_line: i32,
        cursor_col: usize,
        exit_code: Option<i32>,
    ) {
        let Some(active_id) = self.active_block_id.take() else {
            return;
        };
        let Some(block) = self.blocks.iter_mut().find(|b| b.id == active_id) else {
            return;
        };

        let candidate_end = if cursor_col == 0 {
            cursor_line - 1
        } else {
            cursor_line
        };
        if let Some(start) = block.output_start_line
            && candidate_end >= start
        {
            block.end_line = Some(candidate_end);
        } else {
            block.output_start_line = None;
            block.end_line = None;
            block.folded = false;
        }
        block.exit_code = exit_code;
        self.bump_generation();
    }

    pub fn toggle_fold(&mut self, block_id: u64, cursor_line: i32) -> bool {
        let Some(idx) = self.blocks.iter().position(|b| b.id == block_id) else {
            return false;
        };
        let next = !self.blocks[idx].folded;
        self.set_folded(block_id, next, cursor_line)
    }

    pub fn set_folded(&mut self, block_id: u64, folded: bool, cursor_line: i32) -> bool {
        let Some(block) = self.blocks.iter_mut().find(|b| b.id == block_id) else {
            return false;
        };
        if folded {
            let Some((start, end)) = block.output_range() else {
                return false;
            };
            if cursor_line >= start && cursor_line <= end {
                return false;
            }
        }
        if block.folded == folded {
            return false;
        }
        block.folded = folded;
        self.bump_generation();
        true
    }

    pub fn set_all_folded(&mut self, folded: bool, cursor_line: i32) -> usize {
        let mut changed = 0usize;
        for block in &mut self.blocks {
            if folded {
                let Some((start, end)) = block.output_range() else {
                    continue;
                };
                if cursor_line >= start && cursor_line <= end {
                    continue;
                }
                if !block.folded {
                    block.folded = true;
                    changed += 1;
                }
            } else if block.folded {
                block.folded = false;
                changed += 1;
            }
        }
        if changed > 0 {
            self.bump_generation();
        }
        changed
    }

    pub fn unfold_containing_or_starting_at(&mut self, line: i32) -> bool {
        let mut changed = false;
        for block in &mut self.blocks {
            if !block.folded {
                continue;
            }
            let in_output = block
                .output_range()
                .is_some_and(|(start, end)| line >= start && line <= end);
            if block.prompt_line == line || in_output {
                block.folded = false;
                changed = true;
            }
        }
        if changed {
            self.bump_generation();
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_osc133_abcd_bel_st_exit_codes_and_extra_params() {
        let mut tracker = Osc133Tracker::new();
        let stream = concat!(
            "\x1b]133;A\x07",
            "$ ",
            "\x1b]133;B\x1b\\",
            "cargo test\r\n",
            "\x1b]133;C;cmdline_url=true\x07",
            "ok\r\n",
            "\x1b]133;D;0;aid=42;k=i\x1b\\",
            "\x1b]133;A\x07",
            "$ ",
            "\x1b]133;B\x07",
            "false\r\n",
            "\x1b]133;C\x07",
            "\x1b]133;D;127\x07",
            "\x1b]133;D;aid=99\x07",
            "\x1b]133;D\x07",
            "\x1b]133;Z\x07",
            "\x1b]133;\x07"
        );

        let events = tracker.feed_bytes(stream.as_bytes());
        assert_eq!(
            events,
            vec![
                Osc133Event {
                    kind: PromptMarkKind::PromptStart,
                    exit_code: None,
                },
                Osc133Event {
                    kind: PromptMarkKind::CommandStart,
                    exit_code: None,
                },
                Osc133Event {
                    kind: PromptMarkKind::OutputStart,
                    exit_code: None,
                },
                Osc133Event {
                    kind: PromptMarkKind::CommandFinished,
                    exit_code: Some(0),
                },
                Osc133Event {
                    kind: PromptMarkKind::PromptStart,
                    exit_code: None,
                },
                Osc133Event {
                    kind: PromptMarkKind::CommandStart,
                    exit_code: None,
                },
                Osc133Event {
                    kind: PromptMarkKind::OutputStart,
                    exit_code: None,
                },
                Osc133Event {
                    kind: PromptMarkKind::CommandFinished,
                    exit_code: Some(127),
                },
                Osc133Event {
                    kind: PromptMarkKind::CommandFinished,
                    exit_code: None,
                },
                Osc133Event {
                    kind: PromptMarkKind::CommandFinished,
                    exit_code: None,
                },
            ]
        );
    }

    #[test]
    fn handles_1byte_split_chunks_and_8kib_overflow_recovery() {
        let mut tracker = Osc133Tracker::new();
        let mut payload = Vec::new();
        // Oversized malformed payload exceeding 8 KiB, terminated by BEL.
        payload.extend_from_slice(b"\x1b]133;");
        payload.resize(payload.len() + MAX_OSC133_PAYLOAD_BYTES + 256, b'X');
        payload.push(0x07);
        // Followed by valid ST-terminated marker split across 1-byte chunks.
        payload.extend_from_slice(b"\x1b]133;D;42\x1b\\");

        let mut events = Vec::new();
        for chunk in payload.chunks(1) {
            events.extend(tracker.feed_bytes(chunk));
        }

        assert_eq!(
            events,
            vec![Osc133Event {
                kind: PromptMarkKind::CommandFinished,
                exit_code: Some(42),
            }]
        );
    }
}
