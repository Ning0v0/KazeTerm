//! Terminal color palette resolution and row background quad coalescing.

use gpui_kit::{Hsla, Rgba, rgb};
use term_engine::{SelectionBounds, SnapshotCell, TerminalColor, TerminalNamedColor};

/// Terminal color theme used to resolve ANSI, 256-color, and TrueColor attributes.
#[derive(Debug, Clone)]
pub struct TerminalPalette {
    pub background: Hsla,
    pub foreground: Hsla,
    pub cursor: Hsla,
    pub selection_bg: Hsla,
    pub ansi: [Hsla; 16],
}

impl Default for TerminalPalette {
    fn default() -> Self {
        Self {
            background: rgb(0x1E2127).into(),
            foreground: rgb(0xABB2BF).into(),
            cursor: rgb(0x528BFF).into(),
            selection_bg: rgb(0x3E4451).into(),
            ansi: [
                rgb(0x282C34).into(), // 0: Black
                rgb(0xE06C75).into(), // 1: Red
                rgb(0x98C379).into(), // 2: Green
                rgb(0xE5C07B).into(), // 3: Yellow
                rgb(0x61AFEF).into(), // 4: Blue
                rgb(0xC678DD).into(), // 5: Magenta
                rgb(0x56B6C2).into(), // 6: Cyan
                rgb(0xABB2BF).into(), // 7: White
                rgb(0x5C6370).into(), // 8: Bright Black
                rgb(0xE06C75).into(), // 9: Bright Red
                rgb(0x98C379).into(), // 10: Bright Green
                rgb(0xE5C07B).into(), // 11: Bright Yellow
                rgb(0x61AFEF).into(), // 12: Bright Blue
                rgb(0xC678DD).into(), // 13: Bright Magenta
                rgb(0x56B6C2).into(), // 14: Bright Cyan
                rgb(0xFFFFFF).into(), // 15: Bright White
            ],
        }
    }
}

impl TerminalPalette {
    /// Resolve any [`TerminalColor`] into a GPUI [`Hsla`] color.
    pub fn resolve(&self, color: TerminalColor) -> Hsla {
        match color {
            TerminalColor::Named(named) => self.resolve_named(named),
            TerminalColor::Indexed(idx) => self.resolve_indexed(idx),
            TerminalColor::Rgb { r, g, b } => rgb_bytes(r, g, b),
        }
    }

    /// Resolve effective `(fg, bg)` colors for a cell, applying `INVERSE`, selection, `DIM`, and `HIDDEN`.
    pub fn effective_colors(&self, cell: &SnapshotCell, selected: bool) -> (Hsla, Hsla) {
        let mut fg = self.resolve(cell.fg);
        let mut bg = self.resolve(cell.bg);

        if cell.flags.is_inverse() {
            std::mem::swap(&mut fg, &mut bg);
        }
        if selected {
            bg = self.selection_bg;
        }
        if cell.flags.is_dim() {
            fg.a *= 0.65;
        }
        if cell.flags.is_hidden() {
            fg = bg;
        }

        (fg, bg)
    }

    fn resolve_named(&self, named: TerminalNamedColor) -> Hsla {
        match named {
            TerminalNamedColor::Black => self.ansi[0],
            TerminalNamedColor::Red => self.ansi[1],
            TerminalNamedColor::Green => self.ansi[2],
            TerminalNamedColor::Yellow => self.ansi[3],
            TerminalNamedColor::Blue => self.ansi[4],
            TerminalNamedColor::Magenta => self.ansi[5],
            TerminalNamedColor::Cyan => self.ansi[6],
            TerminalNamedColor::White => self.ansi[7],
            TerminalNamedColor::BrightBlack => self.ansi[8],
            TerminalNamedColor::BrightRed => self.ansi[9],
            TerminalNamedColor::BrightGreen => self.ansi[10],
            TerminalNamedColor::BrightYellow => self.ansi[11],
            TerminalNamedColor::BrightBlue => self.ansi[12],
            TerminalNamedColor::BrightMagenta => self.ansi[13],
            TerminalNamedColor::BrightCyan => self.ansi[14],
            TerminalNamedColor::BrightWhite | TerminalNamedColor::BrightForeground => self.ansi[15],
            TerminalNamedColor::Foreground => self.foreground,
            TerminalNamedColor::Background => self.background,
            TerminalNamedColor::Cursor => self.cursor,
            TerminalNamedColor::DimBlack => dim_color(self.ansi[0]),
            TerminalNamedColor::DimRed => dim_color(self.ansi[1]),
            TerminalNamedColor::DimGreen => dim_color(self.ansi[2]),
            TerminalNamedColor::DimYellow => dim_color(self.ansi[3]),
            TerminalNamedColor::DimBlue => dim_color(self.ansi[4]),
            TerminalNamedColor::DimMagenta => dim_color(self.ansi[5]),
            TerminalNamedColor::DimCyan => dim_color(self.ansi[6]),
            TerminalNamedColor::DimWhite => dim_color(self.ansi[7]),
            TerminalNamedColor::DimForeground => dim_color(self.foreground),
        }
    }

    fn resolve_indexed(&self, idx: u8) -> Hsla {
        match idx {
            0..=15 => self.ansi[usize::from(idx)],
            16..=231 => {
                const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];
                let v = idx - 16;
                let r = CUBE[usize::from(v / 36)];
                let g = CUBE[usize::from((v % 36) / 6)];
                let b = CUBE[usize::from(v % 6)];
                rgb_bytes(r, g, b)
            }
            232..=255 => {
                let gray = 8 + 10 * (idx - 232);
                rgb_bytes(gray, gray, gray)
            }
        }
    }
}

fn dim_color(mut color: Hsla) -> Hsla {
    color.a *= 0.65;
    color
}

fn rgb_bytes(r: u8, g: u8, b: u8) -> Hsla {
    Hsla::from(Rgba {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: 1.0,
    })
}

/// Coalesced horizontal background run for a single row (`start_col..end_col`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BackgroundRun {
    pub start_col: usize,
    pub end_col: usize,
    pub color: Hsla,
}

/// Merge horizontally adjacent cells sharing the same non-default background color into single quads.
pub fn coalesce_row_backgrounds(
    cells: &[SnapshotCell],
    row: usize,
    display_offset: usize,
    selection: Option<SelectionBounds>,
    palette: &TerminalPalette,
) -> Vec<BackgroundRun> {
    let mut runs: Vec<BackgroundRun> = Vec::new();
    let mut active: Option<BackgroundRun> = None;

    for (col, cell) in cells.iter().enumerate() {
        let selected = selection
            .map(|sel| sel.contains_viewport_cell(row, col, display_offset))
            .unwrap_or(false);
        let (_, bg) = palette.effective_colors(cell, selected);

        if bg == palette.background {
            if let Some(run) = active.take() {
                runs.push(run);
            }
            continue;
        }

        match active.as_mut() {
            Some(run) if run.color == bg && run.end_col == col => {
                run.end_col = col + 1;
            }
            Some(run) => {
                runs.push(*run);
                active = Some(BackgroundRun {
                    start_col: col,
                    end_col: col + 1,
                    color: bg,
                });
            }
            None => {
                active = Some(BackgroundRun {
                    start_col: col,
                    end_col: col + 1,
                    color: bg,
                });
            }
        }
    }

    if let Some(run) = active {
        runs.push(run);
    }

    runs
}

#[cfg(test)]
mod tests {
    use super::*;
    use term_engine::{CellFlags, GridPoint};

    #[test]
    fn resolves_named_indexed_and_rgb_colors() {
        let palette = TerminalPalette::default();

        assert_eq!(
            palette.resolve(TerminalColor::Named(TerminalNamedColor::Background)),
            palette.background
        );
        assert_eq!(
            palette.resolve(TerminalColor::Named(TerminalNamedColor::Foreground)),
            palette.foreground
        );
        assert_eq!(palette.resolve(TerminalColor::Indexed(0)), palette.ansi[0]);
        // Index 196 = 16 + 5*36 + 0*6 + 0 => RGB(255, 0, 0)
        assert_eq!(
            palette.resolve(TerminalColor::Indexed(196)),
            rgb_bytes(255, 0, 0)
        );
        // Grayscale endpoints 232 (8,8,8) and 255 (238,238,238)
        assert_eq!(
            palette.resolve(TerminalColor::Indexed(232)),
            rgb_bytes(8, 8, 8)
        );
        assert_eq!(
            palette.resolve(TerminalColor::Indexed(255)),
            rgb_bytes(238, 238, 238)
        );
        assert_eq!(
            palette.resolve(TerminalColor::Rgb {
                r: 12,
                g: 34,
                b: 56
            }),
            rgb_bytes(12, 34, 56)
        );
    }

    #[test]
    fn coalesces_adjacent_row_backgrounds_and_handles_selection_and_inverse() {
        let palette = TerminalPalette::default();
        let red = TerminalColor::Rgb {
            r: 200,
            g: 10,
            b: 20,
        };
        let green = TerminalColor::Rgb {
            r: 10,
            g: 200,
            b: 20,
        };

        let row_cells = vec![
            SnapshotCell::default(), // col 0: default bg -> omitted
            SnapshotCell {
                bg: red,
                ..Default::default()
            }, // col 1: red
            SnapshotCell {
                bg: red,
                ..Default::default()
            }, // col 2: red (coalesces with col 1)
            SnapshotCell {
                fg: green,
                flags: CellFlags::INVERSE,
                ..Default::default()
            }, // col 3: inverse -> green bg
            SnapshotCell::default(), // col 4: selected -> selection_bg
            SnapshotCell::default(), // col 5: selected -> selection_bg (coalesces with col 4)
        ];

        let selection = Some(SelectionBounds {
            start: GridPoint { line: 0, col: 4 },
            end: GridPoint { line: 0, col: 5 },
            is_block: false,
        });

        let runs = coalesce_row_backgrounds(&row_cells, 0, 0, selection, &palette);
        assert_eq!(
            runs,
            vec![
                BackgroundRun {
                    start_col: 1,
                    end_col: 3,
                    color: rgb_bytes(200, 10, 20),
                },
                BackgroundRun {
                    start_col: 3,
                    end_col: 4,
                    color: rgb_bytes(10, 200, 20),
                },
                BackgroundRun {
                    start_col: 4,
                    end_col: 6,
                    color: palette.selection_bg,
                },
            ]
        );
    }
}
