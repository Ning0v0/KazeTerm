//! Fixed slim bottom status bar displaying OS/arch, HiDPI scale, terminal geometry, and dock states.

use gpui_kit::{
    Context, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, component::ActiveTheme as _, div, px,
};

use crate::workspace::WorkspaceView;

/// Immutable telemetry rendered by [`render_status_bar`].
#[derive(Debug, Clone, PartialEq)]
pub struct StatusBarSnapshot {
    pub os_arch: String,
    pub scale_factor: f32,
    pub active_grid: Option<(usize, usize)>,
    pub active_cwd: Option<String>,
    pub terminal_count: usize,
    pub active_transfers: usize,
    pub left_open: bool,
    pub right_open: bool,
    pub bottom_open: bool,
    pub autocomplete_enabled: bool,
}

fn compact_cwd(cwd: &str, max_chars: usize) -> String {
    let total = cwd.chars().count();
    if total <= max_chars || max_chars <= 1 {
        return cwd.to_owned();
    }
    let tail_chars = max_chars - 1;
    let skip = total - tail_chars;
    let tail: String = cwd.chars().skip(skip).collect();
    format!("…{tail}")
}

fn status_chip(
    label: &'static str,
    active: bool,
    border: Hsla,
    accent: Hsla,
    accent_fg: Hsla,
    muted_fg: Hsla,
    transparent: Hsla,
) -> gpui_kit::Div {
    let (bg, fg) = if active {
        (accent, accent_fg)
    } else {
        (transparent, muted_fg)
    };

    div()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(3.0))
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_xs()
        .text_color(fg)
        .child(label)
}

/// Render the slim fixed footer strip beneath the [`gpui_kit::component::dock::DockArea`].
pub fn render_status_bar(
    snapshot: &StatusBarSnapshot,
    cx: &mut Context<WorkspaceView>,
) -> impl IntoElement {
    let theme = cx.theme();
    let status_bar_bg = theme.status_bar;
    let status_bar_border = theme.status_bar_border;
    let muted_fg = theme.muted_foreground;
    let border = theme.border;
    let accent = theme.accent;
    let accent_fg = theme.accent_foreground;
    let transparent = theme.transparent;

    let grid_label = match snapshot.active_grid {
        Some((cols, rows)) => format!("{cols}×{rows}"),
        None => "--×--".to_owned(),
    };
    let tabs_word = if snapshot.terminal_count == 1 {
        "tab"
    } else {
        "tabs"
    };
    let cwd_suffix = match &snapshot.active_cwd {
        Some(cwd) if !cwd.is_empty() => format!("  •  {}", compact_cwd(cwd, 42)),
        _ => String::new(),
    };
    let xfer_suffix = if snapshot.active_transfers > 0 {
        format!("  •  {} xfer active", snapshot.active_transfers)
    } else {
        String::new()
    };
    let telemetry = format!(
        "{}  •  {:.2}x HiDPI  •  {}  •  {} {}{}{}",
        snapshot.os_arch,
        snapshot.scale_factor,
        grid_label,
        snapshot.terminal_count,
        tabs_word,
        cwd_suffix,
        xfer_suffix
    );
    let ac_label = if snapshot.autocomplete_enabled {
        "AC: ON"
    } else {
        "AC: OFF"
    };

    div()
        .flex()
        .flex_row()
        .h(px(24.0))
        .px(px(12.0))
        .items_center()
        .justify_between()
        .bg(status_bar_bg)
        .border_t_1()
        .border_color(status_bar_border)
        .text_xs()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(div().text_color(muted_fg).child("Docks:"))
                .child(status_chip(
                    "L",
                    snapshot.left_open,
                    border,
                    accent,
                    accent_fg,
                    muted_fg,
                    transparent,
                ))
                .child(status_chip(
                    "B",
                    snapshot.bottom_open,
                    border,
                    accent,
                    accent_fg,
                    muted_fg,
                    transparent,
                ))
                .child(status_chip(
                    "R",
                    snapshot.right_open,
                    border,
                    accent,
                    accent_fg,
                    muted_fg,
                    transparent,
                ))
                .child(div().w(px(1.0)).h(px(12.0)).mx(px(4.0)).bg(border))
                .child(
                    status_chip(
                        ac_label,
                        snapshot.autocomplete_enabled,
                        border,
                        accent,
                        accent_fg,
                        muted_fg,
                        transparent,
                    )
                    .id("statusbar-autocomplete-toggle")
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.toggle_autocomplete(cx);
                    })),
                ),
        )
        .child(div().text_color(muted_fg).child(telemetry))
}
