//! UI-agnostic render snapshot types decoupling `crates/ui` from `alacritty_terminal`.

use alacritty_terminal::{
    index::Point,
    selection::SelectionRange,
    term::{cell::Flags as AlacrittyFlags, color::Colors},
    vte::ansi::{Color, CursorShape as AlacrittyCursorShape, NamedColor},
};

use crate::osc133::CommandBlock;

/// Named terminal color slots mapped by the UI theme engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminalNamedColor {
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    White,
    BrightBlack,
    BrightRed,
    BrightGreen,
    BrightYellow,
    BrightBlue,
    BrightMagenta,
    BrightCyan,
    BrightWhite,
    Foreground,
    Background,
    Cursor,
    DimBlack,
    DimRed,
    DimGreen,
    DimYellow,
    DimBlue,
    DimMagenta,
    DimCyan,
    DimWhite,
    BrightForeground,
    DimForeground,
}

impl From<NamedColor> for TerminalNamedColor {
    fn from(value: NamedColor) -> Self {
        match value {
            NamedColor::Black => Self::Black,
            NamedColor::Red => Self::Red,
            NamedColor::Green => Self::Green,
            NamedColor::Yellow => Self::Yellow,
            NamedColor::Blue => Self::Blue,
            NamedColor::Magenta => Self::Magenta,
            NamedColor::Cyan => Self::Cyan,
            NamedColor::White => Self::White,
            NamedColor::BrightBlack => Self::BrightBlack,
            NamedColor::BrightRed => Self::BrightRed,
            NamedColor::BrightGreen => Self::BrightGreen,
            NamedColor::BrightYellow => Self::BrightYellow,
            NamedColor::BrightBlue => Self::BrightBlue,
            NamedColor::BrightMagenta => Self::BrightMagenta,
            NamedColor::BrightCyan => Self::BrightCyan,
            NamedColor::BrightWhite => Self::BrightWhite,
            NamedColor::Foreground => Self::Foreground,
            NamedColor::Background => Self::Background,
            NamedColor::Cursor => Self::Cursor,
            NamedColor::DimBlack => Self::DimBlack,
            NamedColor::DimRed => Self::DimRed,
            NamedColor::DimGreen => Self::DimGreen,
            NamedColor::DimYellow => Self::DimYellow,
            NamedColor::DimBlue => Self::DimBlue,
            NamedColor::DimMagenta => Self::DimMagenta,
            NamedColor::DimCyan => Self::DimCyan,
            NamedColor::DimWhite => Self::DimWhite,
            NamedColor::BrightForeground => Self::BrightForeground,
            NamedColor::DimForeground => Self::DimForeground,
        }
    }
}

/// Resolved cell color supporting named theme slots, 256-color palette indices, and 24-bit RGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminalColor {
    Named(TerminalNamedColor),
    Indexed(u8),
    Rgb { r: u8, g: u8, b: u8 },
}

impl TerminalColor {
    pub(crate) fn from_alacritty(color: Color, palette: &Colors) -> Self {
        match color {
            Color::Spec(rgb) => Self::Rgb {
                r: rgb.r,
                g: rgb.g,
                b: rgb.b,
            },
            Color::Indexed(idx) => {
                if let Some(rgb) = palette[usize::from(idx)] {
                    Self::Rgb {
                        r: rgb.r,
                        g: rgb.g,
                        b: rgb.b,
                    }
                } else {
                    Self::Indexed(idx)
                }
            }
            Color::Named(named) => {
                if let Some(rgb) = palette[named] {
                    Self::Rgb {
                        r: rgb.r,
                        g: rgb.g,
                        b: rgb.b,
                    }
                } else {
                    Self::Named(named.into())
                }
            }
        }
    }
}

/// Pure-Rust bitflag wrapper describing per-cell style and wide-character attributes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct CellFlags(u16);

impl CellFlags {
    pub const INVERSE: Self = Self(1 << 0);
    pub const BOLD: Self = Self(1 << 1);
    pub const ITALIC: Self = Self(1 << 2);
    pub const UNDERLINE: Self = Self(1 << 3);
    pub const WRAPLINE: Self = Self(1 << 4);
    pub const WIDE_CHAR: Self = Self(1 << 5);
    pub const WIDE_CHAR_SPACER: Self = Self(1 << 6);
    pub const DIM: Self = Self(1 << 7);
    pub const HIDDEN: Self = Self(1 << 8);
    pub const STRIKETHROUGH: Self = Self(1 << 9);
    pub const LEADING_WIDE_CHAR_SPACER: Self = Self(1 << 10);
    pub const DOUBLE_UNDERLINE: Self = Self(1 << 11);
    pub const UNDERCURL: Self = Self(1 << 12);
    pub const DOTTED_UNDERLINE: Self = Self(1 << 13);
    pub const DASHED_UNDERLINE: Self = Self(1 << 14);

    /// Return the raw bit representation.
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// Return `true` if no flags are set.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Return `true` if all bits in `other` are present in `self`.
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub const fn is_bold(self) -> bool {
        self.contains(Self::BOLD)
    }

    /// Return a copy of these flags with `BOLD` enabled.
    pub const fn with_bold(self) -> Self {
        Self(self.0 | Self::BOLD.0)
    }

    pub const fn is_italic(self) -> bool {
        self.contains(Self::ITALIC)
    }

    pub const fn has_any_underline(self) -> bool {
        (self.0
            & (Self::UNDERLINE.0
                | Self::DOUBLE_UNDERLINE.0
                | Self::UNDERCURL.0
                | Self::DOTTED_UNDERLINE.0
                | Self::DASHED_UNDERLINE.0))
            != 0
    }

    pub const fn is_inverse(self) -> bool {
        self.contains(Self::INVERSE)
    }

    pub const fn is_dim(self) -> bool {
        self.contains(Self::DIM)
    }

    pub const fn is_hidden(self) -> bool {
        self.contains(Self::HIDDEN)
    }

    pub const fn is_strikethrough(self) -> bool {
        self.contains(Self::STRIKETHROUGH)
    }

    pub const fn is_wide(self) -> bool {
        self.contains(Self::WIDE_CHAR)
    }

    pub const fn is_wide_spacer(self) -> bool {
        self.contains(Self::WIDE_CHAR_SPACER)
    }

    pub(crate) fn from_alacritty(flags: AlacrittyFlags) -> Self {
        let mut bits = 0u16;
        if flags.contains(AlacrittyFlags::INVERSE) {
            bits |= Self::INVERSE.0;
        }
        if flags.contains(AlacrittyFlags::BOLD) {
            bits |= Self::BOLD.0;
        }
        if flags.contains(AlacrittyFlags::ITALIC) {
            bits |= Self::ITALIC.0;
        }
        if flags.contains(AlacrittyFlags::UNDERLINE) {
            bits |= Self::UNDERLINE.0;
        }
        if flags.contains(AlacrittyFlags::WRAPLINE) {
            bits |= Self::WRAPLINE.0;
        }
        if flags.contains(AlacrittyFlags::WIDE_CHAR) {
            bits |= Self::WIDE_CHAR.0;
        }
        if flags.contains(AlacrittyFlags::WIDE_CHAR_SPACER) {
            bits |= Self::WIDE_CHAR_SPACER.0;
        }
        if flags.contains(AlacrittyFlags::DIM) {
            bits |= Self::DIM.0;
        }
        if flags.contains(AlacrittyFlags::HIDDEN) {
            bits |= Self::HIDDEN.0;
        }
        if flags.contains(AlacrittyFlags::STRIKEOUT) {
            bits |= Self::STRIKETHROUGH.0;
        }
        if flags.contains(AlacrittyFlags::LEADING_WIDE_CHAR_SPACER) {
            bits |= Self::LEADING_WIDE_CHAR_SPACER.0;
        }
        if flags.contains(AlacrittyFlags::DOUBLE_UNDERLINE) {
            bits |= Self::DOUBLE_UNDERLINE.0;
        }
        if flags.contains(AlacrittyFlags::UNDERCURL) {
            bits |= Self::UNDERCURL.0;
        }
        if flags.contains(AlacrittyFlags::DOTTED_UNDERLINE) {
            bits |= Self::DOTTED_UNDERLINE.0;
        }
        if flags.contains(AlacrittyFlags::DASHED_UNDERLINE) {
            bits |= Self::DASHED_UNDERLINE.0;
        }
        Self(bits)
    }
}

/// Single rendered cell inside a [`TerminalSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotCell {
    pub c: char,
    /// Optional zero-width combining characters attached to this cell.
    pub zerowidth: Option<Vec<char>>,
    pub fg: TerminalColor,
    pub bg: TerminalColor,
    pub flags: CellFlags,
}

impl Default for SnapshotCell {
    fn default() -> Self {
        Self {
            c: ' ',
            zerowidth: None,
            fg: TerminalColor::Named(TerminalNamedColor::Foreground),
            bg: TerminalColor::Named(TerminalNamedColor::Background),
            flags: CellFlags::default(),
        }
    }
}

/// Visual shape of the terminal cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Beam,
    HollowBlock,
    Hidden,
}

impl From<AlacrittyCursorShape> for CursorShape {
    fn from(value: AlacrittyCursorShape) -> Self {
        match value {
            AlacrittyCursorShape::Block => Self::Block,
            AlacrittyCursorShape::Underline => Self::Underline,
            AlacrittyCursorShape::Beam => Self::Beam,
            AlacrittyCursorShape::HollowBlock => Self::HollowBlock,
            AlacrittyCursorShape::Hidden => Self::Hidden,
        }
    }
}

/// Viewport-relative cursor state captured in a [`TerminalSnapshot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorState {
    pub col: usize,
    pub row: usize,
    pub shape: CursorShape,
    pub visible: bool,
}

/// Grid-space coordinate (`line < 0` denotes scrollback history; `0..rows` denotes live screen).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct GridPoint {
    pub line: i32,
    pub col: usize,
}

impl From<Point> for GridPoint {
    fn from(value: Point) -> Self {
        Self {
            line: value.line.0,
            col: value.column.0,
        }
    }
}

/// Active selection bounds in grid coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionBounds {
    pub start: GridPoint,
    pub end: GridPoint,
    pub is_block: bool,
}

impl SelectionBounds {
    /// Return `true` if grid coordinate `(line, col)` lies within this selection.
    pub fn contains_grid_cell(&self, line: i32, col: usize) -> bool {
        if line < self.start.line || line > self.end.line {
            return false;
        }
        let after_start = col >= self.start.col || (line != self.start.line && !self.is_block);
        let before_end = col <= self.end.col || (line != self.end.line && !self.is_block);
        after_start && before_end
    }

    /// Return `true` if viewport cell `(row, col)` lies within this selection given `display_offset`.
    pub fn contains_viewport_cell(&self, row: usize, col: usize, display_offset: usize) -> bool {
        self.contains_grid_cell(row as i32 - display_offset as i32, col)
    }
}

impl From<SelectionRange> for SelectionBounds {
    fn from(value: SelectionRange) -> Self {
        Self {
            start: value.start.into(),
            end: value.end.into(),
            is_block: value.is_block,
        }
    }
}

/// Viewport gutter / summary marker for a foldable `OSC 133` command block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewportFoldMarker {
    pub viewport_row: usize,
    pub block_id: u64,
    pub folded: bool,
    pub hidden_lines: usize,
    pub is_summary_row: bool,
}

/// Immutable, UI-agnostic snapshot of the visible terminal viewport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSnapshot {
    pub cols: usize,
    pub rows: usize,
    pub display_offset: usize,
    pub history_size: usize,
    pub cursor: CursorState,
    pub selection: Option<SelectionBounds>,
    pub alt_screen: bool,
    pub bracketed_paste: bool,
    pub app_cursor_mode: bool,
    pub generation: u64,
    pub working_dir: Option<String>,
    pub command_blocks: Vec<CommandBlock>,
    /// Underlying grid line index for each viewport row (`None` for folded summary / padding rows).
    pub row_lines: Vec<Option<i32>>,
    pub fold_markers: Vec<ViewportFoldMarker>,
    /// Viewport rows (`lines.len() == rows`), each with `cols` cells.
    pub lines: Vec<Vec<SnapshotCell>>,
}

impl TerminalSnapshot {
    /// Return `true` if the terminal is currently in Alternate Screen buffer mode (`vim`, `less`, etc.).
    pub fn is_alt_screen(&self) -> bool {
        self.alt_screen
    }

    /// Return the captured `OSC 133` command blocks as of this snapshot.
    pub fn command_blocks(&self) -> &[CommandBlock] {
        &self.command_blocks
    }

    /// Map a viewport row index to its underlying grid line (`None` for synthetic summary rows).
    pub fn row_grid_line(&self, row: usize) -> Option<i32> {
        self.row_lines.get(row).copied().flatten()
    }

    /// Return `true` if viewport cell `(row, col)` is highlighted by the active selection.
    pub fn is_cell_selected(&self, row: usize, col: usize) -> bool {
        let Some(selection) = self.selection else {
            return false;
        };
        let Some(line) = self.row_grid_line(row) else {
            return false;
        };
        selection.contains_grid_cell(line, col)
    }

    /// Return fold markers for prompt rows and folded summary rows currently visible in viewport.
    pub fn fold_markers(&self) -> &[ViewportFoldMarker] {
        &self.fold_markers
    }

    /// If viewport `row` is a collapsed output summary row, return its `CommandBlock::id`.
    pub fn summary_block_at_row(&self, row: usize) -> Option<u64> {
        self.fold_markers
            .iter()
            .find(|marker| marker.is_summary_row && marker.viewport_row == row)
            .map(|marker| marker.block_id)
    }

    /// Borrow the cell at viewport `(row, col)`.
    pub fn cell(&self, row: usize, col: usize) -> Option<&SnapshotCell> {
        self.lines.get(row)?.get(col)
    }

    /// Extract visible text of viewport `row` (skipping wide-char spacers and trimming trailing spaces).
    pub fn line_text(&self, row: usize) -> Option<String> {
        let cells = self.lines.get(row)?;
        let mut out = String::with_capacity(cells.len());
        for cell in cells {
            if cell.flags.is_wide_spacer()
                || cell.flags.contains(CellFlags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            out.push(cell.c);
            if let Some(zw) = &cell.zerowidth {
                for &ch in zw {
                    out.push(ch);
                }
            }
        }
        Some(out.trim_end().to_owned())
    }
}
