//! Thread-safe terminal emulation core wrapping `alacritty_terminal::Term` and `FairMutex`.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use alacritty_terminal::{
    Term,
    grid::{Dimensions, Scroll},
    index::{Column, Point, Side},
    selection::{Selection, SelectionType},
    term::{TermMode, point_to_viewport, viewport_to_point},
    vte::ansi::Processor,
};
use core_types::TerminalSize;
use parking_lot::{FairMutex, Mutex};

use crate::{
    config::TerminalConfig,
    events::{EngineEventProxy, TerminalOutputEvent},
    osc7::Osc7Tracker,
    snapshot::{
        CellFlags, CursorShape, CursorState, SelectionBounds, SnapshotCell, TerminalColor,
        TerminalSnapshot,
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
pub struct TerminalEngine {
    term: FairMutex<Term<EngineEventProxy>>,
    parser: Mutex<Processor>,
    osc7: Mutex<Osc7Tracker>,
    events: EngineEventProxy,
    dirty: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    cwd_generation: AtomicU64,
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
            events,
            dirty,
            generation,
            cwd_generation: AtomicU64::new(0),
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

        // Lock ordering invariant: `parser` is ONLY ever acquired here, always before `term`.
        let mut parser = self.parser.lock();
        for chunk in bytes.chunks(FEED_CHUNK_SIZE) {
            let mut term = self.term.lock();
            parser.advance(&mut *term, chunk);
        }
        self.mark_dirty();
    }

    /// Resize the terminal viewport while preserving scrollback history.
    pub fn resize(&self, size: TerminalSize) {
        let dims = TermDimensions::from(size);
        {
            let mut term = self.term.lock();
            term.resize(dims);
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
            let point = clamp_viewport_to_point(&term, row, col);
            term.selection = Some(Selection::new(kind.into(), point, side.into()));
        }
        self.mark_dirty();
    }

    /// Extend or update the active text selection to viewport `(row, col)`.
    pub fn update_selection(&self, row: usize, col: usize, side: CellSide) {
        let updated = {
            let mut term = self.term.lock();
            let point = clamp_viewport_to_point(&term, row, col);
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
        let (cols, rows, display_offset, history_size, generation, lines, cursor, selection, mode) = {
            let term = self.term.lock();
            let cols = term.columns();
            let rows = term.screen_lines();
            let history_size = term.history_size();
            let generation = self.generation.load(Ordering::Acquire);

            let content = term.renderable_content();
            let display_offset = content.display_offset;
            let palette = content.colors;
            let mode = content.mode;

            let mut lines = vec![vec![SnapshotCell::default(); cols]; rows];
            for indexed in content.display_iter {
                let Some(vp) = point_to_viewport(display_offset, indexed.point) else {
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

            let cursor_shape: CursorShape = content.cursor.shape.into();
            let cursor_vp = point_to_viewport(display_offset, content.cursor.point);
            let cursor = match cursor_vp {
                Some(vp) if vp.line < rows && vp.column.0 < cols => CursorState {
                    col: vp.column.0,
                    row: vp.line,
                    shape: cursor_shape,
                    visible: mode.contains(TermMode::SHOW_CURSOR)
                        && cursor_shape != CursorShape::Hidden,
                },
                _ => CursorState {
                    col: content.cursor.point.column.0.min(cols.saturating_sub(1)),
                    row: rows.saturating_sub(1),
                    shape: cursor_shape,
                    visible: false,
                },
            };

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
            lines,
        }
    }

    fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
}

fn clamp_viewport_to_point(term: &Term<EngineEventProxy>, row: usize, col: usize) -> Point {
    let clamped_row = row.min(term.screen_lines().saturating_sub(1));
    let clamped_col = col.min(term.columns().saturating_sub(1));
    viewport_to_point(
        term.grid().display_offset(),
        Point::new(clamped_row, Column(clamped_col)),
    )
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
}
