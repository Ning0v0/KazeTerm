//! Terminal color palette resolution and row background quad coalescing.

use gpui_kit::{Hsla, Rgba, rgb};
use term_engine::{
    HighlightStyle, SelectionBounds, SnapshotCell, TerminalColor, TerminalNamedColor,
};

/// Terminal color theme used to resolve ANSI, 256-color, and TrueColor attributes.
#[derive(Debug, Clone, PartialEq)]
pub struct TerminalPalette {
    pub background: Hsla,
    pub foreground: Hsla,
    pub cursor: Hsla,
    pub selection_bg: Hsla,
    pub ansi: [Hsla; 16],
}

impl Default for TerminalPalette {
    fn default() -> Self {
        Self::one_dark()
    }
}

impl TerminalPalette {
    /// Crisp neutral dark slate palette (`Dark`).
    pub fn dark() -> Self {
        Self {
            background: rgb(0x181A1F).into(),
            foreground: rgb(0xE6EDF3).into(),
            cursor: rgb(0x58A6FF).into(),
            selection_bg: rgb(0x2D3A4F).into(),
            ansi: [
                rgb(0x21262D).into(), // 0: Black
                rgb(0xF85149).into(), // 1: Red
                rgb(0x3FB950).into(), // 2: Green
                rgb(0xD29922).into(), // 3: Yellow
                rgb(0x58A6FF).into(), // 4: Blue
                rgb(0xBC8CFF).into(), // 5: Magenta
                rgb(0x39C5CF).into(), // 6: Cyan
                rgb(0xB1BAC4).into(), // 7: White
                rgb(0x6E7681).into(), // 8: Bright Black
                rgb(0xFF7B72).into(), // 9: Bright Red
                rgb(0x56D364).into(), // 10: Bright Green
                rgb(0xE3B341).into(), // 11: Bright Yellow
                rgb(0x79C0FF).into(), // 12: Bright Blue
                rgb(0xD2A8FF).into(), // 13: Bright Magenta
                rgb(0x56D4DD).into(), // 14: Bright Cyan
                rgb(0xF0F6FC).into(), // 15: Bright White
            ],
        }
    }

    /// High-contrast daylight palette (`Light`).
    pub fn light() -> Self {
        Self {
            background: rgb(0xFAFAFA).into(),
            foreground: rgb(0x24292F).into(),
            cursor: rgb(0x0969DA).into(),
            selection_bg: rgb(0xDDF4FF).into(),
            ansi: [
                rgb(0x24292F).into(), // 0: Black
                rgb(0xCF222E).into(), // 1: Red
                rgb(0x116329).into(), // 2: Green
                rgb(0x9A6700).into(), // 3: Yellow
                rgb(0x0969DA).into(), // 4: Blue
                rgb(0x8250DF).into(), // 5: Magenta
                rgb(0x1B7C83).into(), // 6: Cyan
                rgb(0x6E7781).into(), // 7: White
                rgb(0x57606A).into(), // 8: Bright Black
                rgb(0xA40E26).into(), // 9: Bright Red
                rgb(0x1A7F37).into(), // 10: Bright Green
                rgb(0xBF8700).into(), // 11: Bright Yellow
                rgb(0x218BFF).into(), // 12: Bright Blue
                rgb(0xA475F9).into(), // 13: Bright Magenta
                rgb(0x3192AA).into(), // 14: Bright Cyan
                rgb(0x8C959F).into(), // 15: Bright White
            ],
        }
    }

    /// Classic Dracula dark purple palette (`Dracula`).
    pub fn dracula() -> Self {
        Self {
            background: rgb(0x282A36).into(),
            foreground: rgb(0xF8F8F2).into(),
            cursor: rgb(0xFF79C6).into(),
            selection_bg: rgb(0x44475A).into(),
            ansi: [
                rgb(0x21222C).into(), // 0: Black
                rgb(0xFF5555).into(), // 1: Red
                rgb(0x50FA7B).into(), // 2: Green
                rgb(0xF1FA8C).into(), // 3: Yellow
                rgb(0xBD93F9).into(), // 4: Blue
                rgb(0xFF79C6).into(), // 5: Magenta
                rgb(0x8BE9FD).into(), // 6: Cyan
                rgb(0xF8F8F2).into(), // 7: White
                rgb(0x6272A4).into(), // 8: Bright Black
                rgb(0xFF6E6E).into(), // 9: Bright Red
                rgb(0x69FF94).into(), // 10: Bright Green
                rgb(0xFFFFA5).into(), // 11: Bright Yellow
                rgb(0xD6ACFF).into(), // 12: Bright Blue
                rgb(0xFF92DF).into(), // 13: Bright Magenta
                rgb(0xA4FFFF).into(), // 14: Bright Cyan
                rgb(0xFFFFFF).into(), // 15: Bright White
            ],
        }
    }

    /// Atom OneDark inspired palette (`OneDark`).
    pub fn one_dark() -> Self {
        Self {
            background: rgb(0x0D1017).into(),
            foreground: rgb(0xD7DBE0).into(),
            cursor: rgb(0x4F8BFF).into(),
            selection_bg: rgb(0x1B2436).into(),
            ansi: [
                rgb(0x0D1017).into(), // 0: Black
                rgb(0xF85149).into(), // 1: Red
                rgb(0x3FB950).into(), // 2: Green
                rgb(0xE5C07B).into(), // 3: Yellow
                rgb(0x4F8BFF).into(), // 4: Blue
                rgb(0xC678DD).into(), // 5: Magenta
                rgb(0x56B6C2).into(), // 6: Cyan
                rgb(0xD7DBE0).into(), // 7: White
                rgb(0x5C6370).into(), // 8: Bright Black
                rgb(0xFF7B72).into(), // 9: Bright Red
                rgb(0x56D364).into(), // 10: Bright Green
                rgb(0xE5C07B).into(), // 11: Bright Yellow
                rgb(0x79B8FF).into(), // 12: Bright Blue
                rgb(0xD2A8FF).into(), // 13: Bright Magenta
                rgb(0x56D4DD).into(), // 14: Bright Cyan
                rgb(0xF0F6FC).into(), // 15: Bright White
            ],
        }
    }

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

pub(crate) fn rgb_bytes(r: u8, g: u8, b: u8) -> Hsla {
    Hsla::from(Rgba {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: 1.0,
    })
}

/// Convert 8-bit RGBA components into a GPUI [`Hsla`] color.
pub fn rgba_bytes(r: u8, g: u8, b: u8, a: u8) -> Hsla {
    Hsla::from(Rgba {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: f32::from(a) / 255.0,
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
    coalesce_row_backgrounds_for_line(
        cells,
        Some(row as i32 - display_offset as i32),
        selection,
        palette,
    )
}

/// Merge horizontally adjacent cells sharing the same non-default background color for an explicit grid `line`.
pub fn coalesce_row_backgrounds_for_line(
    cells: &[SnapshotCell],
    grid_line: Option<i32>,
    selection: Option<SelectionBounds>,
    palette: &TerminalPalette,
) -> Vec<BackgroundRun> {
    coalesce_row_backgrounds_with_highlights(cells, grid_line, selection, &[], palette)
}

/// Layered highlight entry distinguishing global built-ins from user per-shell highlights.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayeredCellHighlight {
    pub style: HighlightStyle,
    /// When `true` (per-shell user highlight), overrides even non-default ANSI cell backgrounds.
    pub force_override: bool,
}

/// Merge horizontally adjacent background quads including optional keyword highlight tints.
///
/// Explicit text selection always takes visual precedence over keyword highlight backgrounds.
pub fn coalesce_row_backgrounds_with_highlights(
    cells: &[SnapshotCell],
    grid_line: Option<i32>,
    selection: Option<SelectionBounds>,
    row_highlights: &[Option<HighlightStyle>],
    palette: &TerminalPalette,
) -> Vec<BackgroundRun> {
    let layered: Vec<Option<LayeredCellHighlight>> = row_highlights
        .iter()
        .map(|entry| {
            entry.map(|style| LayeredCellHighlight {
                style,
                force_override: false,
            })
        })
        .collect();
    coalesce_row_backgrounds_with_layered_highlights(cells, grid_line, selection, &layered, palette)
}

/// Merge horizontally adjacent background quads with priority:
/// Selection > per-shell user highlight (`force_override`) > ANSI cell bg > global highlight.
pub fn coalesce_row_backgrounds_with_layered_highlights(
    cells: &[SnapshotCell],
    grid_line: Option<i32>,
    selection: Option<SelectionBounds>,
    row_highlights: &[Option<LayeredCellHighlight>],
    palette: &TerminalPalette,
) -> Vec<BackgroundRun> {
    let mut runs: Vec<BackgroundRun> = Vec::new();
    let mut active: Option<BackgroundRun> = None;

    for (col, cell) in cells.iter().enumerate() {
        let selected = match (grid_line, selection) {
            (Some(line), Some(sel)) => sel.contains_grid_cell(line, col),
            _ => false,
        };
        let (_, mut bg) = palette.effective_colors(cell, selected);
        if !selected
            && let Some(Some(layered)) = row_highlights.get(col)
            && let Some(rgba) = layered.style.bg
            && (layered.force_override || bg == palette.background)
        {
            bg = rgba_bytes(rgba.r, rgba.g, rgba.b, rgba.a);
        }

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
    fn one_dark_uses_direction_a_terminal_surface() {
        let palette = TerminalPalette::one_dark();
        assert_eq!(palette.background, rgb_bytes(0x0D, 0x10, 0x17));
        assert_eq!(palette.foreground, rgb_bytes(0xD7, 0xDB, 0xE0));
        assert_eq!(palette.cursor, rgb_bytes(0x4F, 0x8B, 0xFF));
        assert_eq!(palette.ansi[1], rgb_bytes(0xF8, 0x51, 0x49));
        assert_eq!(palette.ansi[2], rgb_bytes(0x3F, 0xB9, 0x50));
        assert_eq!(palette.ansi[3], rgb_bytes(0xE5, 0xC0, 0x7B));
        assert_eq!(palette.ansi[4], rgb_bytes(0x4F, 0x8B, 0xFF));
    }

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

        let hl_style = HighlightStyle {
            fg: Some(term_engine::HighlightRgb::new(248, 81, 73)),
            bg: Some(term_engine::HighlightRgba::new(248, 81, 73, 42)),
            bold: true,
        };
        let hl_row = vec![Some(hl_style), None, None, None, Some(hl_style), None];
        let hl_runs = coalesce_row_backgrounds_with_highlights(
            &row_cells,
            Some(0),
            selection,
            &hl_row,
            &palette,
        );
        // Col 0 gets keyword highlight tint; col 4 stays selection_bg (selection takes precedence).
        assert_eq!(hl_runs[0].start_col, 0);
        assert_eq!(hl_runs[0].end_col, 1);
        assert_eq!(hl_runs[0].color, rgba_bytes(248, 81, 73, 42));
        assert_eq!(
            hl_runs.last().expect("selection run").color,
            palette.selection_bg
        );

        // Layered priority: Selection > per-shell force_override > ANSI bg > global built-in.
        let shell_style = HighlightStyle {
            fg: Some(term_engine::HighlightRgb::new(255, 220, 80)),
            bg: Some(term_engine::HighlightRgba::new(255, 220, 80, 96)),
            bold: true,
        };
        let layered = vec![
            Some(LayeredCellHighlight {
                style: hl_style,
                force_override: false,
            }), // col 0: default bg -> global tint applies
            Some(LayeredCellHighlight {
                style: shell_style,
                force_override: true,
            }), // col 1: ANSI red bg -> per-shell force_override wins
            Some(LayeredCellHighlight {
                style: hl_style,
                force_override: false,
            }), // col 2: ANSI red bg -> ANSI bg wins over global built-in
            None, // col 3: inverse green bg
            Some(LayeredCellHighlight {
                style: shell_style,
                force_override: true,
            }), // col 4: selected -> selection_bg wins over per-shell
            None, // col 5: selected
        ];
        let layered_runs = coalesce_row_backgrounds_with_layered_highlights(
            &row_cells,
            Some(0),
            selection,
            &layered,
            &palette,
        );
        assert_eq!(layered_runs[0].color, rgba_bytes(248, 81, 73, 42));
        assert_eq!(layered_runs[1].color, rgba_bytes(255, 220, 80, 96));
        assert_eq!(layered_runs[2].color, rgb_bytes(200, 10, 20));
        assert_eq!(layered_runs[3].color, rgb_bytes(10, 200, 20));
        assert_eq!(layered_runs[4].color, palette.selection_bg);
    }
}
