//! Thread-safe terminal emulation core wrapping `alacritty_terminal::Term` and `FairMutex`.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use alacritty_terminal::{
    Term,
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point, Side},
    selection::{Selection, SelectionType},
    term::{TermMode, cell::Flags as AlacrittyCellFlags, point_to_viewport, viewport_to_point},
    vte::ansi::Processor,
};
use core_types::{PromptMarkKind, TerminalSize};
use parking_lot::{FairMutex, Mutex};

use crate::{
    config::TerminalConfig,
    events::{EngineEventProxy, TerminalOutputEvent},
    osc7::{Osc7Tracker, extract_cwd_from_prompt_line},
    osc133::{CommandBlock, CommandBlockIndex, Osc133Tracker},
    snapshot::{
        CellFlags, CursorShape, CursorState, SelectionBounds, SnapshotCell, TerminalColor,
        TerminalNamedColor, TerminalSnapshot, ViewportFoldMarker,
    },
};

/// Maximum bytes parsed per `FairMutex` acquisition so sustained output bursts cannot starve UI frames.
const FEED_CHUNK_SIZE: usize = 64 * 1024;

/// Viewport scroll navigation actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollDelta {
    /// Positive values scroll up into scrollback history; negative values scroll toward live bottom.
    Lines(i32),
    PageUp,
    PageDown,
    Top,
    Bottom,
}

impl From<ScrollDelta> for Scroll {
    fn from(value: ScrollDelta) -> Self {
        match value {
            ScrollDelta::Lines(n) => Self::Delta(n),
            ScrollDelta::PageUp => Self::PageUp,
            ScrollDelta::PageDown => Self::PageDown,
            ScrollDelta::Top => Self::Top,
            ScrollDelta::Bottom => Self::Bottom,
        }
    }
}

/// Selection geometry modes supported by [`TerminalEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionKind {
    /// Character-wise linear selection.
    Normal,
    /// Word/token-aware semantic selection.
    Semantic,
    /// Full-line selection.
    Lines,
    /// Rectangular block selection.
    Block,
}

impl From<SelectionKind> for SelectionType {
    fn from(value: SelectionKind) -> Self {
        match value {
            SelectionKind::Normal => Self::Simple,
            SelectionKind::Semantic => Self::Semantic,
            SelectionKind::Lines => Self::Lines,
            SelectionKind::Block => Self::Block,
        }
    }
}

/// Horizontal half of a cell where a mouse selection anchor starts or ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellSide {
    Left,
    Right,
}

impl From<CellSide> for Side {
    fn from(value: CellSide) -> Self {
        match value {
            CellSide::Left => Self::Left,
            CellSide::Right => Self::Right,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct TermDimensions {
    cols: usize,
    rows: usize,
}

impl From<TerminalSize> for TermDimensions {
    fn from(size: TerminalSize) -> Self {
        Self {
            cols: usize::from(size.cols).max(1),
            rows: usize::from(size.rows).max(1),
        }
    }
}

impl Dimensions for TermDimensions {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

/// Thread-safe VT100/VT220/xterm/TrueColor terminal emulation engine with fair locking
/// and lock-free dirty-flag coalescing for GPU frame pacing.
///
/// Strict lock ordering across all methods: `parser` -> `term` -> `blocks`.
pub struct TerminalEngine {
    term: FairMutex<Term<EngineEventProxy>>,
    parser: Mutex<Processor>,
    osc7: Mutex<Osc7Tracker>,
    osc133: Mutex<Osc133Tracker>,
    blocks: Mutex<CommandBlockIndex>,
    events: EngineEventProxy,
    dirty: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    cwd_generation: AtomicU64,
    blocks_generation: AtomicU64,
}

impl TerminalEngine {
    /// Create a new terminal engine with the given configuration.
    pub fn new(config: TerminalConfig) -> Self {
        let dirty = Arc::new(AtomicBool::new(true));
        let generation = Arc::new(AtomicU64::new(0));
        let events = EngineEventProxy::new(Arc::clone(&dirty), Arc::clone(&generation));
        let dims = TermDimensions::from(config.size);
        let term = Term::new(config.to_alacritty_config(), &dims, events.clone());

        Self {
            term: FairMutex::new(term),
            parser: Mutex::new(Processor::new()),
            osc7: Mutex::new(Osc7Tracker::new()),
            osc133: Mutex::new(Osc133Tracker::new()),
            blocks: Mutex::new(CommandBlockIndex::new()),
            events,
            dirty,
            generation,
            cwd_generation: AtomicU64::new(0),
            blocks_generation: AtomicU64::new(0),
        }
    }

    /// Feed raw PTY / SSH bytes into the ANSI/VT state machine.
    ///
    /// Large slices are processed in bounded chunks (`64 KiB`) so UI snapshot reads
    /// waiting on the `FairMutex` are interleaved with minimal latency.
    pub fn feed_bytes(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }

        // Track OSC 7 separately from `term` so `term` and `osc7` locks are never nested.
        {
            let mut osc7 = self.osc7.lock();
            osc7.feed_bytes(bytes);
            self.cwd_generation
                .store(osc7.generation(), Ordering::Release);
        }

        // Lock ordering invariant: `parser` -> `term` -> `blocks`.
        let mut parser = self.parser.lock();
        let mut osc133 = self.osc133.lock();
        for chunk in bytes.chunks(FEED_CHUNK_SIZE) {
            let mut term = self.term.lock();
            let mut prev_history = term.history_size();
            let mut offset = 0usize;

            while offset < chunk.len() {
                let (consumed, maybe_event) = osc133.scan_next_event(&chunk[offset..]);
                if consumed == 0 {
                    break;
                }
                let slice = &chunk[offset..offset + consumed];
                parser.advance(&mut *term, slice);
                offset += consumed;

                let new_history = term.history_size();
                if new_history != prev_history {
                    if !term.mode().contains(TermMode::ALT_SCREEN) {
                        let delta = prev_history as i32 - new_history as i32;
                        let mut blocks = self.blocks.lock();
                        blocks.shift_lines(delta, -(new_history as i32));
                        self.blocks_generation
                            .store(blocks.generation(), Ordering::Release);
                    }
                    prev_history = new_history;
                }

                if let Some(event) = maybe_event
                    && !term.mode().contains(TermMode::ALT_SCREEN)
                {
                    let cursor = term.grid().cursor.point;
                    let line = cursor.line.0;
                    let col = cursor.column.0;
                    let mut blocks = self.blocks.lock();
                    match event.kind {
                        PromptMarkKind::PromptStart => blocks.on_prompt_start(line),
                        PromptMarkKind::CommandStart => blocks.on_command_start(line, col),
                        PromptMarkKind::OutputStart => {
                            let preview = blocks
                                .pending_command_start()
                                .map(|(sl, sc)| extract_command_preview(&term, sl, sc, line, col))
                                .unwrap_or_default();
                            blocks.on_output_start(line, col, preview);
                        }
                        PromptMarkKind::CommandFinished => {
                            blocks.on_command_finished(line, col, event.exit_code);
                        }
                    }
                    self.blocks_generation
                        .store(blocks.generation(), Ordering::Release);
                }
            }
        }
        self.mark_dirty();

        // Fallback CWD heuristic when OSC 7 has never been seen on this session.
        if !self.osc7.lock().has_osc7_dir() {
            let prompt_row_text = {
                let term = self.term.lock();
                if term.mode().contains(TermMode::ALT_SCREEN) {
                    None
                } else {
                    let cursor_line = term.grid().cursor.point.line;
                    Some(extract_grid_row_text(&term, cursor_line))
                }
            };
            if let Some(row_text) = prompt_row_text
                && let Some(dir) = extract_cwd_from_prompt_line(&row_text)
            {
                let mut osc7 = self.osc7.lock();
                if osc7.update_fallback_dir(&dir) {
                    self.cwd_generation
                        .store(osc7.generation(), Ordering::Release);
                }
            }
        }
    }

    /// Resize the terminal viewport while preserving scrollback history.
    pub fn resize(&self, size: TerminalSize) {
        let dims = TermDimensions::from(size);
        {
            let mut term = self.term.lock();
            let prev_history = term.history_size();
            term.resize(dims);
            let new_history = term.history_size();
            if new_history != prev_history && !term.mode().contains(TermMode::ALT_SCREEN) {
                let delta = prev_history as i32 - new_history as i32;
                let mut blocks = self.blocks.lock();
                blocks.shift_lines(delta, -(new_history as i32));
                self.blocks_generation
                    .store(blocks.generation(), Ordering::Release);
            }
        }
        self.mark_dirty();
    }

    /// Current viewport dimensions `(cols, rows)`.
    pub fn size(&self) -> (usize, usize) {
        let term = self.term.lock();
        (term.columns(), term.screen_lines())
    }

    /// Scroll the viewport through scrollback history.
    pub fn scroll_display(&self, delta: ScrollDelta) {
        let changed = {
            let mut term = self.term.lock();
            let before = term.grid().display_offset();
            term.scroll_display(delta.into());
            term.grid().display_offset() != before
        };
        if changed {
            self.mark_dirty();
        }
    }

    /// Convenience helper to jump the viewport back to the live bottom line.
    pub fn scroll_to_bottom(&self) {
        self.scroll_display(ScrollDelta::Bottom);
    }

    /// Number of lines currently scrolled up from the live bottom.
    pub fn display_offset(&self) -> usize {
        self.term.lock().grid().display_offset()
    }

    /// Number of lines currently retained in scrollback history above the viewport.
    pub fn history_size(&self) -> usize {
        self.term.lock().history_size()
    }

    /// Start a new text selection anchored at viewport `(row, col)`.
    pub fn start_selection(&self, row: usize, col: usize, kind: SelectionKind, side: CellSide) {
        {
            let mut term = self.term.lock();
            let point = {
                let blocks = self.blocks.lock();
                clamp_viewport_to_point(&term, blocks.blocks(), row, col)
            };
            term.selection = Some(Selection::new(kind.into(), point, side.into()));
        }
        self.mark_dirty();
    }

    /// Extend or update the active text selection to viewport `(row, col)`.
    pub fn update_selection(&self, row: usize, col: usize, side: CellSide) {
        let updated = {
            let mut term = self.term.lock();
            let point = {
                let blocks = self.blocks.lock();
                clamp_viewport_to_point(&term, blocks.blocks(), row, col)
            };
            if let Some(selection) = term.selection.as_mut() {
                selection.update(point, side.into());
                true
            } else {
                false
            }
        };
        if updated {
            self.mark_dirty();
        }
    }

    /// Clear any active selection.
    pub fn clear_selection(&self) {
        let cleared = {
            let mut term = self.term.lock();
            term.selection.take().is_some()
        };
        if cleared {
            self.mark_dirty();
        }
    }

    /// Extract the currently selected text for clipboard copying, if any.
    pub fn selected_text(&self) -> Option<String> {
        self.term.lock().selection_to_string()
    }

    /// Lock-free check indicating whether terminal state changed since the last [`Self::take_dirty`].
    pub fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::Acquire)
    }

    /// Atomically read and clear the dirty flag (used by the GPUI frame-pacing loop).
    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    /// Monotonically increasing generation counter bumped on every visible state mutation.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Return the latest `OSC 7` working directory decoded for this terminal, if any.
    pub fn working_dir(&self) -> Option<String> {
        self.osc7.lock().current_dir().map(str::to_owned)
    }

    /// Monotonically increasing generation counter bumped whenever `OSC 7` updates [`Self::working_dir`].
    pub fn cwd_generation(&self) -> u64 {
        self.cwd_generation.load(Ordering::Acquire)
    }

    /// Snapshot all tracked `OSC 133` command blocks in chronological order.
    pub fn command_blocks(&self) -> Vec<CommandBlock> {
        self.blocks.lock().blocks().to_vec()
    }

    /// Return `true` when at least one `OSC 133` command block has been captured.
    pub fn has_command_blocks(&self) -> bool {
        !self.blocks.lock().is_empty()
    }

    /// Monotonically increasing generation counter bumped whenever `command_blocks` changes.
    pub fn command_blocks_generation(&self) -> u64 {
        self.blocks_generation.load(Ordering::Acquire)
    }

    /// Toggle folded state on `block_id`, returning `true` if the block was found and changed.
    pub fn toggle_fold_block(&self, block_id: u64) -> bool {
        let changed = {
            let term = self.term.lock();
            let cursor_line = term.grid().cursor.point.line.0;
            let mut blocks = self.blocks.lock();
            let changed = blocks.toggle_fold(block_id, cursor_line);
            if changed {
                self.blocks_generation
                    .store(blocks.generation(), Ordering::Release);
            }
            changed
        };
        if changed {
            self.mark_dirty();
        }
        changed
    }

    /// Explicitly set folded state on `block_id`, returning `true` if state changed.
    pub fn set_block_folded(&self, block_id: u64, folded: bool) -> bool {
        let changed = {
            let term = self.term.lock();
            let cursor_line = term.grid().cursor.point.line.0;
            let mut blocks = self.blocks.lock();
            let changed = blocks.set_folded(block_id, folded, cursor_line);
            if changed {
                self.blocks_generation
                    .store(blocks.generation(), Ordering::Release);
            }
            changed
        };
        if changed {
            self.mark_dirty();
        }
        changed
    }

    /// Fold or unfold all eligible completed blocks, returning the count of blocks updated.
    pub fn set_all_blocks_folded(&self, folded: bool) -> usize {
        let changed = {
            let term = self.term.lock();
            let cursor_line = term.grid().cursor.point.line.0;
            let mut blocks = self.blocks.lock();
            let changed = blocks.set_all_folded(folded, cursor_line);
            if changed > 0 {
                self.blocks_generation
                    .store(blocks.generation(), Ordering::Release);
            }
            changed
        };
        if changed > 0 {
            self.mark_dirty();
        }
        changed
    }

    /// Scroll the viewport so grid `line` becomes visible, automatically unfolding enclosing blocks.
    pub fn scroll_to_line(&self, line: i32) {
        let mut dirty = false;
        {
            let mut term = self.term.lock();
            let cols_rows = term.screen_lines();
            let history_size = term.history_size();
            let alt_screen = term.mode().contains(TermMode::ALT_SCREEN);
            let cursor_line = term.grid().cursor.point.line.0;

            let visual_rows = {
                let mut blocks = self.blocks.lock();
                if blocks.unfold_containing_or_starting_at(line) {
                    self.blocks_generation
                        .store(blocks.generation(), Ordering::Release);
                    dirty = true;
                }
                let (visual_rows, _) = build_visual_rows(
                    blocks.blocks(),
                    history_size,
                    cols_rows,
                    cursor_line,
                    alt_screen,
                );
                visual_rows
            };

            let target_idx = visual_rows
                .iter()
                .position(|vr| matches!(vr, VisualRow::GridLine(l) if *l == line))
                .unwrap_or_else(|| {
                    let top_line = -(history_size as i32);
                    (line - top_line).clamp(0, visual_rows.len().saturating_sub(1) as i32) as usize
                });

            let max_scroll = visual_rows.len().saturating_sub(cols_rows);
            let target_offset = max_scroll.saturating_sub(target_idx);
            let current_offset = term.grid().display_offset();
            let delta = target_offset as i32 - current_offset as i32;
            if delta != 0 {
                term.scroll_display(Scroll::Delta(delta));
                dirty = true;
            }
        }
        if dirty {
            self.mark_dirty();
        }
    }

    /// Unfold (if folded) and scroll viewport to `block_id`'s prompt line, returning `true` if found.
    pub fn jump_to_block(&self, block_id: u64) -> bool {
        let prompt_line = self
            .blocks
            .lock()
            .blocks()
            .iter()
            .find(|b| b.id == block_id)
            .map(|b| b.prompt_line);
        let Some(prompt_line) = prompt_line else {
            return false;
        };
        self.scroll_to_line(prompt_line);
        true
    }

    /// Capture lightweight viewport gutter/summary markers for `OSC 133` foldable blocks.
    pub fn viewport_fold_markers(&self) -> Vec<ViewportFoldMarker> {
        let term = self.term.lock();
        let blocks = self.blocks.lock();
        if blocks.is_empty() || term.mode().contains(TermMode::ALT_SCREEN) {
            return Vec::new();
        }
        let rows = term.screen_lines();
        let history_size = term.history_size();
        let display_offset = term.grid().display_offset();
        let cursor_line = term.grid().cursor.point.line.0;
        let (visual_rows, _) =
            build_visual_rows(blocks.blocks(), history_size, rows, cursor_line, false);
        let (window_start, window_end, _) =
            compute_viewport_window(visual_rows.len(), rows, display_offset);

        let mut markers = Vec::new();
        let mut row_lines = Vec::with_capacity(rows);
        for (vp_row, vr) in visual_rows[window_start..window_end].iter().enumerate() {
            match vr {
                VisualRow::GridLine(line) => row_lines.push(Some(*line)),
                VisualRow::FoldSummary {
                    block_id,
                    hidden_lines,
                    ..
                } => {
                    row_lines.push(None);
                    markers.push(ViewportFoldMarker {
                        viewport_row: vp_row,
                        block_id: *block_id,
                        folded: true,
                        hidden_lines: *hidden_lines,
                        is_summary_row: true,
                    });
                }
            }
        }
        append_prompt_fold_markers(blocks.blocks(), &row_lines, &mut markers);
        markers
    }

    /// Return `true` when the terminal is currently in Alternate Screen buffer mode (`?1049h`).
    pub fn is_alt_screen(&self) -> bool {
        self.term.lock().mode().contains(TermMode::ALT_SCREEN)
    }

    /// Drain pending terminal query replies (e.g., DSR `\x1b[row;colR`) to write back to the PTY.
    pub fn drain_pty_writes(&self) -> Vec<String> {
        self.events.drain_pty_writes()
    }

    /// Drain pending UI/session output events (title changes, bell, OSC 52 clipboard stores).
    pub fn drain_events(&self) -> Vec<TerminalOutputEvent> {
        self.events.drain_events()
    }

    /// Capture an immutable, UI-agnostic snapshot of the currently visible viewport.
    pub fn snapshot(&self) -> TerminalSnapshot {
        let (
            cols,
            rows,
            display_offset,
            history_size,
            generation,
            lines,
            cursor,
            selection,
            mode,
            command_blocks,
            row_lines,
            fold_markers,
        ) = {
            let term = self.term.lock();
            let blocks = self.blocks.lock();
            let command_blocks = blocks.blocks().to_vec();

            let cols = term.columns();
            let rows = term.screen_lines();
            let history_size = term.history_size();
            let generation = self.generation.load(Ordering::Acquire);

            let content = term.renderable_content();
            let raw_display_offset = content.display_offset;
            let palette = content.colors;
            let mode = content.mode;
            let alt_screen = mode.contains(TermMode::ALT_SCREEN);
            let cursor_shape: CursorShape = content.cursor.shape.into();
            let cursor_point = content.cursor.point;
            let cursor_visible_flag =
                mode.contains(TermMode::SHOW_CURSOR) && cursor_shape != CursorShape::Hidden;

            let has_folded_candidate = !alt_screen && command_blocks.iter().any(|b| b.folded);
            let (visual_rows, has_active_folds) = if has_folded_candidate {
                build_visual_rows(
                    &command_blocks,
                    history_size,
                    rows,
                    cursor_point.line.0,
                    alt_screen,
                )
            } else {
                (Vec::new(), false)
            };

            let mut lines = vec![vec![SnapshotCell::default(); cols]; rows];
            let mut row_lines = Vec::with_capacity(rows);
            let mut fold_markers = Vec::new();
            let (display_offset, cursor) = if has_active_folds {
                let (window_start, window_end, eff_offset) =
                    compute_viewport_window(visual_rows.len(), rows, raw_display_offset);
                let grid = term.grid();

                for (vp_row, vr) in visual_rows[window_start..window_end].iter().enumerate() {
                    match vr {
                        VisualRow::GridLine(line) => {
                            let grid_row = &grid[Line(*line)];
                            for col in 0..cols {
                                let cell = &grid_row[Column(col)];
                                lines[vp_row][col] = SnapshotCell {
                                    c: cell.c,
                                    zerowidth: cell.zerowidth().map(<[char]>::to_vec),
                                    fg: TerminalColor::from_alacritty(cell.fg, palette),
                                    bg: TerminalColor::from_alacritty(cell.bg, palette),
                                    flags: CellFlags::from_alacritty(cell.flags),
                                };
                            }
                            row_lines.push(Some(*line));
                        }
                        VisualRow::FoldSummary {
                            block_id,
                            hidden_lines,
                            ..
                        } => {
                            let label = format!("▶ [folded {hidden_lines} lines]");
                            for (col, ch) in label.chars().take(cols).enumerate() {
                                lines[vp_row][col] = SnapshotCell {
                                    c: ch,
                                    zerowidth: None,
                                    fg: TerminalColor::Named(TerminalNamedColor::BrightCyan),
                                    bg: TerminalColor::Named(TerminalNamedColor::Background),
                                    flags: CellFlags::BOLD,
                                };
                            }
                            row_lines.push(None);
                            fold_markers.push(ViewportFoldMarker {
                                viewport_row: vp_row,
                                block_id: *block_id,
                                folded: true,
                                hidden_lines: *hidden_lines,
                                is_summary_row: true,
                            });
                        }
                    }
                }
                while row_lines.len() < rows {
                    row_lines.push(None);
                }

                let cursor_line = cursor_point.line.0;
                let cursor_vp_row = row_lines
                    .iter()
                    .position(|mapped| *mapped == Some(cursor_line));
                let cursor = match cursor_vp_row {
                    Some(vp_row) if cursor_point.column.0 < cols => CursorState {
                        col: cursor_point.column.0,
                        row: vp_row,
                        shape: cursor_shape,
                        visible: cursor_visible_flag,
                    },
                    _ => CursorState {
                        col: cursor_point.column.0.min(cols.saturating_sub(1)),
                        row: rows.saturating_sub(1),
                        shape: cursor_shape,
                        visible: false,
                    },
                };
                (eff_offset, cursor)
            } else {
                for indexed in content.display_iter {
                    let Some(vp) = point_to_viewport(raw_display_offset, indexed.point) else {
                        continue;
                    };
                    let row = vp.line;
                    let col = vp.column.0;
                    if row >= rows || col >= cols {
                        continue;
                    }
                    let cell = indexed.cell;
                    lines[row][col] = SnapshotCell {
                        c: cell.c,
                        zerowidth: cell.zerowidth().map(<[char]>::to_vec),
                        fg: TerminalColor::from_alacritty(cell.fg, palette),
                        bg: TerminalColor::from_alacritty(cell.bg, palette),
                        flags: CellFlags::from_alacritty(cell.flags),
                    };
                }
                for r in 0..rows {
                    row_lines.push(Some(r as i32 - raw_display_offset as i32));
                }
                let cursor_vp = point_to_viewport(raw_display_offset, cursor_point);
                let cursor = match cursor_vp {
                    Some(vp) if vp.line < rows && vp.column.0 < cols => CursorState {
                        col: vp.column.0,
                        row: vp.line,
                        shape: cursor_shape,
                        visible: cursor_visible_flag,
                    },
                    _ => CursorState {
                        col: cursor_point.column.0.min(cols.saturating_sub(1)),
                        row: rows.saturating_sub(1),
                        shape: cursor_shape,
                        visible: false,
                    },
                };
                (raw_display_offset, cursor)
            };

            append_prompt_fold_markers(&command_blocks, &row_lines, &mut fold_markers);
            let selection = content.selection.map(SelectionBounds::from);
            (
                cols,
                rows,
                display_offset,
                history_size,
                generation,
                lines,
                cursor,
                selection,
                mode,
                command_blocks,
                row_lines,
                fold_markers,
            )
        };

        let working_dir = self.working_dir();

        TerminalSnapshot {
            cols,
            rows,
            display_offset,
            history_size,
            cursor,
            selection,
            alt_screen: mode.contains(TermMode::ALT_SCREEN),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            app_cursor_mode: mode.contains(TermMode::APP_CURSOR),
            generation,
            working_dir,
            command_blocks,
            row_lines,
            fold_markers,
            lines,
        }
    }

    fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VisualRow {
    GridLine(i32),
    FoldSummary {
        block_id: u64,
        start_line: i32,
        hidden_lines: usize,
    },
}

fn build_visual_rows(
    blocks: &[CommandBlock],
    history_size: usize,
    rows: usize,
    cursor_line: i32,
    alt_screen: bool,
) -> (Vec<VisualRow>, bool) {
    let top_line = -(history_size as i32);
    let bottom_line = (rows as i32) - 1;
    let total = (bottom_line - top_line + 1).max(0) as usize;

    if alt_screen || !blocks.iter().any(|b| b.folded) {
        let mut out = Vec::with_capacity(total);
        for line in top_line..=bottom_line {
            out.push(VisualRow::GridLine(line));
        }
        return (out, false);
    }

    let mut folds: Vec<(i32, i32, u64, usize)> = Vec::new();
    for block in blocks {
        if !block.folded {
            continue;
        }
        let Some((raw_start, raw_end)) = block.output_range() else {
            continue;
        };
        if cursor_line >= raw_start && cursor_line <= raw_end {
            continue;
        }
        let start = raw_start.max(top_line);
        let end = raw_end.min(bottom_line);
        if start <= end {
            folds.push((start, end, block.id, block.output_line_count()));
        }
    }
    if folds.is_empty() {
        let mut out = Vec::with_capacity(total);
        for line in top_line..=bottom_line {
            out.push(VisualRow::GridLine(line));
        }
        return (out, false);
    }

    folds.sort_by_key(|f| (f.0, f.2));

    let mut visual_rows = Vec::with_capacity(total);
    let mut next_line = top_line;
    for (start, end, block_id, hidden_lines) in folds {
        if start < next_line {
            continue;
        }
        while next_line < start {
            visual_rows.push(VisualRow::GridLine(next_line));
            next_line += 1;
        }
        visual_rows.push(VisualRow::FoldSummary {
            block_id,
            start_line: start,
            hidden_lines,
        });
        next_line = end + 1;
    }
    while next_line <= bottom_line {
        visual_rows.push(VisualRow::GridLine(next_line));
        next_line += 1;
    }

    (visual_rows, true)
}

fn compute_viewport_window(
    visual_len: usize,
    rows: usize,
    display_offset: usize,
) -> (usize, usize, usize) {
    let max_scroll = visual_len.saturating_sub(rows);
    let eff_offset = display_offset.min(max_scroll);
    let start = max_scroll - eff_offset;
    let end = (start + rows).min(visual_len);
    (start, end, eff_offset)
}

fn append_prompt_fold_markers(
    blocks: &[CommandBlock],
    row_lines: &[Option<i32>],
    markers: &mut Vec<ViewportFoldMarker>,
) {
    for block in blocks {
        if !block.is_foldable() {
            continue;
        }
        if let Some(vp_row) = row_lines
            .iter()
            .position(|mapped| *mapped == Some(block.prompt_line))
        {
            markers.push(ViewportFoldMarker {
                viewport_row: vp_row,
                block_id: block.id,
                folded: block.folded,
                hidden_lines: block.output_line_count(),
                is_summary_row: false,
            });
        }
    }
}

fn extract_command_preview(
    term: &Term<EngineEventProxy>,
    start_line: i32,
    start_col: usize,
    end_line: i32,
    end_col: usize,
) -> String {
    let min_line = -(term.history_size() as i32);
    let max_line = (term.screen_lines() as i32) - 1;
    let cols = term.columns();
    if cols == 0 || start_line > end_line {
        return String::new();
    }

    let s_line = start_line.clamp(min_line, max_line);
    let e_line = end_line.clamp(min_line, max_line);
    if s_line > e_line {
        return String::new();
    }

    let grid = term.grid();
    let mut parts = Vec::new();
    for line in s_line..=e_line {
        let col_from = if line == start_line {
            start_col.min(cols)
        } else {
            0
        };
        let col_to = if line == end_line {
            end_col.min(cols)
        } else {
            cols
        };
        if col_from >= col_to {
            continue;
        }
        let grid_row = &grid[Line(line)];
        let mut row_text = String::with_capacity(col_to - col_from);
        for col in col_from..col_to {
            let cell = &grid_row[Column(col)];
            if cell.flags.contains(AlacrittyCellFlags::WIDE_CHAR_SPACER)
                || cell
                    .flags
                    .contains(AlacrittyCellFlags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            row_text.push(cell.c);
            if let Some(zw) = cell.zerowidth() {
                for &ch in zw {
                    row_text.push(ch);
                }
            }
        }
        let trimmed = row_text.trim_end();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_owned());
        }
    }

    parts.join(" ").trim().to_owned()
}

fn extract_grid_row_text(term: &Term<EngineEventProxy>, line: Line) -> String {
    let cols = term.columns();
    if cols == 0 {
        return String::new();
    }
    let grid_row = &term.grid()[line];
    let mut text = String::with_capacity(cols);
    for col in 0..cols {
        let cell = &grid_row[Column(col)];
        if cell.flags.contains(AlacrittyCellFlags::WIDE_CHAR_SPACER)
            || cell
                .flags
                .contains(AlacrittyCellFlags::LEADING_WIDE_CHAR_SPACER)
        {
            continue;
        }
        text.push(cell.c);
        if let Some(zw) = cell.zerowidth() {
            for &ch in zw {
                text.push(ch);
            }
        }
    }
    text.trim_end().to_owned()
}

fn clamp_viewport_to_point(
    term: &Term<EngineEventProxy>,
    blocks: &[CommandBlock],
    row: usize,
    col: usize,
) -> Point {
    let rows = term.screen_lines();
    let cols = term.columns();
    let clamped_row = row.min(rows.saturating_sub(1));
    let clamped_col = col.min(cols.saturating_sub(1));
    let display_offset = term.grid().display_offset();
    let alt_screen = term.mode().contains(TermMode::ALT_SCREEN);

    if !alt_screen && blocks.iter().any(|b| b.folded) {
        let cursor_line = term.grid().cursor.point.line.0;
        let (visual_rows, has_active_folds) =
            build_visual_rows(blocks, term.history_size(), rows, cursor_line, false);
        if has_active_folds {
            let (window_start, _, _) =
                compute_viewport_window(visual_rows.len(), rows, display_offset);
            return match visual_rows.get(window_start + clamped_row) {
                Some(VisualRow::GridLine(line)) => Point::new(Line(*line), Column(clamped_col)),
                Some(VisualRow::FoldSummary { start_line, .. }) => {
                    Point::new(Line(*start_line), Column(0))
                }
                None => Point::new(Line((rows.saturating_sub(1)) as i32), Column(clamped_col)),
            };
        }
    }

    viewport_to_point(display_offset, Point::new(clamped_row, Column(clamped_col)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::TerminalNamedColor;

    fn make_engine(cols: u16, rows: u16) -> TerminalEngine {
        TerminalEngine::new(TerminalConfig::new(TerminalSize::new(cols, rows)))
    }

    #[test]
    fn ansi_truecolor_sgr_flags_and_cursor_movement() {
        let engine = make_engine(40, 10);
        // Move cursor to row 3, col 5 (1-based CUP), set 24-bit fg/bg + bold + italic + underline
        engine.feed_bytes(b"\x1b[3;5H\x1b[1;3;4;38;2;12;34;56;48;2;200;150;100mHi\x1b[0m");

        let snap = engine.snapshot();
        assert_eq!(snap.cols, 40);
        assert_eq!(snap.rows, 10);
        assert_eq!(snap.cursor.row, 2);
        assert_eq!(snap.cursor.col, 6);
        assert!(snap.cursor.visible);

        let cell_h = snap.cell(2, 4).expect("cell (2, 4)");
        assert_eq!(cell_h.c, 'H');
        assert_eq!(
            cell_h.fg,
            TerminalColor::Rgb {
                r: 12,
                g: 34,
                b: 56
            }
        );
        assert_eq!(
            cell_h.bg,
            TerminalColor::Rgb {
                r: 200,
                g: 150,
                b: 100
            }
        );
        assert!(cell_h.flags.is_bold());
        assert!(cell_h.flags.is_italic());
        assert!(cell_h.flags.has_any_underline());

        let cell_i = snap.cell(2, 5).expect("cell (2, 5)");
        assert_eq!(cell_i.c, 'i');
        assert_eq!(
            snap.cell(0, 0).expect("cell (0, 0)").fg,
            TerminalColor::Named(TerminalNamedColor::Foreground)
        );
    }

    #[test]
    fn cjk_double_width_cells_and_column_advancement() {
        let engine = make_engine(20, 5);
        // Feed UTF-8 bytes split mid-character to also verify chunked UTF-8 decoding
        let payload = "中A".as_bytes();
        engine.feed_bytes(&payload[..2]);
        engine.feed_bytes(&payload[2..]);

        let snap = engine.snapshot();
        let c0 = snap.cell(0, 0).expect("col 0");
        let c1 = snap.cell(0, 1).expect("col 1");
        let c2 = snap.cell(0, 2).expect("col 2");

        assert_eq!(c0.c, '中');
        assert!(c0.flags.is_wide());
        assert!(!c0.flags.is_wide_spacer());

        assert!(c1.flags.is_wide_spacer());
        assert!(!c1.flags.is_wide());

        assert_eq!(c2.c, 'A');
        assert!(!c2.flags.is_wide());
        assert!(!c2.flags.is_wide_spacer());

        assert_eq!(snap.cursor.row, 0);
        assert_eq!(snap.cursor.col, 3);
        assert_eq!(snap.line_text(0).as_deref(), Some("中A"));
    }

    #[test]
    fn scrollback_history_retention_and_navigation() {
        let config = TerminalConfig::new(TerminalSize::new(20, 4)).with_scrollback(100);
        let engine = TerminalEngine::new(config);

        for i in 0..10 {
            engine.feed_bytes(format!("line-{i:02}\r\n").as_bytes());
        }

        // 10 newlines on a 4-row screen push 7 lines into scrollback history (10 + 1 current - 4)
        assert!(engine.history_size() >= 6);
        assert_eq!(engine.display_offset(), 0);

        let bottom_snap = engine.snapshot();
        assert_eq!(bottom_snap.line_text(2).as_deref(), Some("line-09"));

        engine.scroll_display(ScrollDelta::Top);
        assert_eq!(engine.display_offset(), engine.history_size());
        let top_snap = engine.snapshot();
        assert_eq!(top_snap.line_text(0).as_deref(), Some("line-00"));
        assert!(!top_snap.cursor.visible);

        engine.scroll_display(ScrollDelta::Lines(-2));
        assert_eq!(engine.display_offset(), engine.history_size() - 2);

        engine.scroll_to_bottom();
        assert_eq!(engine.display_offset(), 0);
        assert!(engine.snapshot().cursor.visible);
    }

    #[test]
    fn normal_and_block_rectangular_selection() {
        let engine = make_engine(20, 6);
        engine.feed_bytes(b"0123456789\r\nabcdefghij\r\nABCDEFGHIJ");

        // Normal linear selection from row 0 col 2 to row 1 col 3
        engine.start_selection(0, 2, SelectionKind::Normal, CellSide::Left);
        engine.update_selection(1, 3, CellSide::Right);
        assert_eq!(engine.selected_text().as_deref(), Some("23456789\nabcd"));

        let snap_normal = engine.snapshot();
        let bounds = snap_normal.selection.expect("normal selection bounds");
        assert!(!bounds.is_block);
        assert!(bounds.contains_viewport_cell(0, 2, 0));
        assert!(!bounds.contains_viewport_cell(0, 1, 0));
        assert!(bounds.contains_viewport_cell(1, 0, 0));
        assert!(bounds.contains_viewport_cell(1, 3, 0));
        assert!(!bounds.contains_viewport_cell(1, 4, 0));

        // Block (rectangular) selection: cols 2..=5 across rows 0..=2
        engine.start_selection(0, 2, SelectionKind::Block, CellSide::Left);
        engine.update_selection(2, 5, CellSide::Right);
        assert_eq!(engine.selected_text().as_deref(), Some("2345\ncdef\nCDEF"));

        let snap_block = engine.snapshot();
        let block_bounds = snap_block.selection.expect("block selection bounds");
        assert!(block_bounds.is_block);
        assert!(!block_bounds.contains_viewport_cell(1, 1, 0));
        assert!(block_bounds.contains_viewport_cell(1, 2, 0));
        assert!(block_bounds.contains_viewport_cell(1, 5, 0));
        assert!(!block_bounds.contains_viewport_cell(1, 6, 0));

        engine.clear_selection();
        assert_eq!(engine.selected_text(), None);
        assert_eq!(engine.snapshot().selection, None);
    }

    #[test]
    fn pty_writeback_dsr_and_output_events() {
        let engine = make_engine(80, 24);
        // Move cursor to row 4, col 7 (1-based) and query Device Status Report (DSR 6n)
        // Plus set window title (OSC 2) and ring bell (BEL)
        engine.feed_bytes(b"\x1b[4;7H\x1b[6n\x1b]2;KazeTerm Shell\x07\x07");

        let writes = engine.drain_pty_writes();
        assert_eq!(writes, vec!["\x1b[4;7R".to_owned()]);
        assert!(engine.drain_pty_writes().is_empty());

        let events = engine.drain_events();
        assert_eq!(
            events,
            vec![
                TerminalOutputEvent::TitleChanged("KazeTerm Shell".to_owned()),
                TerminalOutputEvent::Bell,
            ]
        );
        assert!(engine.drain_events().is_empty());
    }

    #[test]
    fn resize_and_dirty_flag_coalescing() {
        let engine = make_engine(80, 24);
        assert!(engine.is_dirty());
        assert!(engine.take_dirty());
        assert!(!engine.is_dirty());
        assert!(!engine.take_dirty());

        let gen0 = engine.generation();

        // Empty feed should not dirty or advance generation
        engine.feed_bytes(b"");
        assert!(!engine.is_dirty());
        assert_eq!(engine.generation(), gen0);

        // Non-empty feed sets dirty and increments generation
        engine.feed_bytes(b"hello");
        assert!(engine.is_dirty());
        let gen1 = engine.generation();
        assert!(gen1 > gen0);
        assert!(engine.take_dirty());
        assert!(!engine.is_dirty());

        // Resize updates dimensions, preserves content, sets dirty, and bumps generation
        engine.resize(TerminalSize::new(100, 30));
        assert_eq!(engine.size(), (100, 30));
        assert!(engine.is_dirty());
        assert!(engine.generation() > gen1);
        let snap = engine.snapshot();
        assert_eq!(snap.cols, 100);
        assert_eq!(snap.rows, 30);
        assert_eq!(snap.line_text(0).as_deref(), Some("hello"));
    }

    #[test]
    fn feed_bytes_updates_osc7_working_dir_and_snapshot_cleanly() {
        let engine = make_engine(40, 6);
        assert_eq!(engine.working_dir(), None);
        assert_eq!(engine.cwd_generation(), 0);
        assert_eq!(engine.snapshot().working_dir, None);

        engine.feed_bytes(b"\x1b]7;file://prod-01/srv/app%20v2\x07ready$ ");
        assert_eq!(engine.working_dir().as_deref(), Some("/srv/app v2"));
        assert_eq!(engine.cwd_generation(), 1);

        let snap = engine.snapshot();
        assert_eq!(snap.working_dir.as_deref(), Some("/srv/app v2"));
        assert_eq!(snap.line_text(0).as_deref(), Some("ready$"));
    }

    #[test]
    fn alt_screen_mode_transitions_on_decset_1049() {
        let engine = make_engine(40, 6);
        assert!(!engine.is_alt_screen());
        assert!(!engine.snapshot().is_alt_screen());

        engine.feed_bytes(b"\x1b[?1049hvim buffer");
        assert!(engine.is_alt_screen());
        assert!(engine.snapshot().is_alt_screen());

        engine.feed_bytes(b"\x1b[?1049l");
        assert!(!engine.is_alt_screen());
        assert!(!engine.snapshot().is_alt_screen());
    }

    #[test]
    fn osc133_command_block_lifecycle_folding_cursor_and_selection_integrity() {
        let engine = make_engine(40, 14);
        let stream = concat!(
            "\x1b]133;A\x07$ \x1b]133;B\x07seq 1 6\r\n",
            "\x1b]133;C\x07",
            "out-1\r\nout-2\r\nout-3\r\nout-4\r\nout-5\r\nout-6\r\n",
            "\x1b]133;D;0\x07",
            "\x1b]133;A\x07$ \x1b]133;B\x07check-err\r\n",
            "\x1b]133;C\x07",
            "ERR-alpha\r\nERR-beta\r\n",
            "\x1b]133;D;2\x07",
            "\x1b]133;A\x07$ ",
        );
        engine.feed_bytes(stream.as_bytes());

        let blocks = engine.command_blocks();
        assert_eq!(blocks.len(), 2);
        let cmd1 = &blocks[0];
        let cmd2 = &blocks[1];
        assert_eq!(cmd1.command_preview, "seq 1 6");
        assert_eq!(cmd1.exit_code, Some(0));
        assert_eq!(cmd1.output_line_count(), 6);
        assert!(cmd1.is_foldable());

        assert_eq!(cmd2.command_preview, "check-err");
        assert_eq!(cmd2.exit_code, Some(2));
        assert_eq!(cmd2.output_line_count(), 2);

        let snap_unfolded = engine.snapshot();
        assert_eq!(snap_unfolded.cursor.row, 10);
        assert_eq!(snap_unfolded.cursor.col, 2);
        assert_eq!(snap_unfolded.line_text(9).as_deref(), Some("ERR-beta"));

        // Fold cmd1: 6 output lines collapse into 1 summary row (net -5 rows).
        assert!(engine.toggle_fold_block(cmd1.id));
        let snap_folded = engine.snapshot();
        assert_eq!(snap_folded.line_text(0).as_deref(), Some("$ seq 1 6"));
        assert_eq!(
            snap_folded.line_text(1).as_deref(),
            Some("▶ [folded 6 lines]")
        );
        assert_eq!(snap_folded.summary_block_at_row(1), Some(cmd1.id));
        assert_eq!(snap_folded.line_text(2).as_deref(), Some("$ check-err"));
        assert_eq!(snap_folded.line_text(3).as_deref(), Some("ERR-alpha"));
        assert_eq!(snap_folded.line_text(4).as_deref(), Some("ERR-beta"));
        assert_eq!(snap_folded.line_text(5).as_deref(), Some("$"));
        assert_eq!(snap_folded.cursor.row, 5);
        assert_eq!(snap_folded.cursor.col, 2);
        assert!(snap_folded.cursor.visible);

        // Select "alpha" on folded viewport row 3 (`ERR-alpha`), cols 4..=8.
        engine.start_selection(3, 4, SelectionKind::Normal, CellSide::Left);
        engine.update_selection(3, 8, CellSide::Right);
        assert_eq!(engine.selected_text().as_deref(), Some("alpha"));
        let sel_folded = engine.snapshot();
        assert!(sel_folded.is_cell_selected(3, 4));
        assert!(sel_folded.is_cell_selected(3, 8));
        assert!(!sel_folded.is_cell_selected(3, 3));

        // Unfold cmd1: selection stays bound to `ERR-alpha` (now at row 8), never corrupting coords.
        assert!(engine.toggle_fold_block(cmd1.id));
        assert_eq!(engine.selected_text().as_deref(), Some("alpha"));
        let sel_reexpanded = engine.snapshot();
        assert_eq!(sel_reexpanded.cursor.row, 10);
        assert!(sel_reexpanded.is_cell_selected(8, 4));
        assert!(sel_reexpanded.is_cell_selected(8, 8));
        assert!(!sel_reexpanded.is_cell_selected(3, 4));
    }

    #[test]
    fn osc133_scroll_to_line_and_jump_to_block_auto_unfolds() {
        let config = TerminalConfig::new(TerminalSize::new(40, 6)).with_scrollback(200);
        let engine = TerminalEngine::new(config);

        let mut stream = String::new();
        stream.push_str("\x1b]133;A\x07$ \x1b]133;B\x07first-cmd\r\n\x1b]133;C\x07f1\r\nf2\r\nf3\r\n\x1b]133;D;0\x07");
        for i in 2..=12 {
            stream.push_str(&format!(
                "\x1b]133;A\x07$ \x1b]133;B\x07cmd-{i}\r\n\x1b]133;C\x07line-{i}\r\n\x1b]133;D;0\x07"
            ));
        }
        engine.feed_bytes(stream.as_bytes());

        let blocks = engine.command_blocks();
        assert_eq!(blocks.len(), 12);
        let first = &blocks[0];
        assert!(first.prompt_line < 0);
        assert_eq!(first.output_line_count(), 3);

        // Fold first command, then jump to it: must unfold and bring `first-cmd` to row 0.
        assert!(engine.toggle_fold_block(first.id));
        assert!(engine.command_blocks()[0].folded);

        assert!(engine.jump_to_block(first.id));
        let updated_first = &engine.command_blocks()[0];
        assert!(!updated_first.folded);
        assert!(engine.display_offset() > 0);

        let snap = engine.snapshot();
        assert_eq!(snap.line_text(0).as_deref(), Some("$ first-cmd"));
        assert_eq!(snap.line_text(1).as_deref(), Some("f1"));
    }

    #[test]
    fn prompt_cwd_fallback_updates_working_dir_until_osc7_takes_precedence() {
        let engine = make_engine(80, 10);
        assert_eq!(engine.working_dir(), None);

        engine.feed_bytes(b"ops@web-01:/var/www/app$ ");
        assert_eq!(engine.working_dir().as_deref(), Some("/var/www/app"));
        let gen_after_prompt = engine.cwd_generation();

        // Resize and selection must not re-run or advance prompt fallback CWD state.
        engine.resize(TerminalSize::new(100, 12));
        engine.start_selection(0, 0, SelectionKind::Normal, CellSide::Left);
        assert_eq!(engine.cwd_generation(), gen_after_prompt);

        // Alt-screen prompts must not hijack working_dir.
        engine.feed_bytes(b"\x1b[?1049hops@alt:/tmp/vim$ ");
        assert_eq!(engine.working_dir().as_deref(), Some("/var/www/app"));
        engine.feed_bytes(b"\x1b[?1049l");

        // Authoritative OSC 7 overrides fallback and blocks later prompt-line overrides.
        engine.feed_bytes(b"\x1b]7;file://web-01/srv/authoritative\x07\r\n");
        assert_eq!(engine.working_dir().as_deref(), Some("/srv/authoritative"));

        engine.feed_bytes(b"ops@web-01:/tmp/ignored$ ");
        assert_eq!(engine.working_dir().as_deref(), Some("/srv/authoritative"));
    }
}
