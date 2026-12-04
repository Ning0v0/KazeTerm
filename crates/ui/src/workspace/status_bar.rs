//! Fixed slim bottom status bar displaying OS/arch, HiDPI scale, terminal geometry, and dock states.

use gpui_kit::{
    App, IntoElement, ParentElement as _, Styled as _, component::ActiveTheme as _, div, px,
};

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

fn dock_badge(label: &'static str, open: bool, cx: &App) -> gpui_kit::Div {
    let theme = cx.theme();
    let (bg, fg) = if open {
        (theme.accent, theme.accent_foreground)
    } else {
        (theme.transparent, theme.muted_foreground)
    };

    div()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(3.0))
        .border_1()
        .border_color(theme.border)
        .bg(bg)
        .text_xs()
        .text_color(fg)
        .child(label)
}

/// Render the slim fixed footer strip beneath the [`gpui_kit::component::dock::DockArea`].
pub fn render_status_bar(snapshot: &StatusBarSnapshot, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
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

    div()
        .flex()
        .flex_row()
        .h(px(24.0))
        .px(px(12.0))
        .items_center()
        .justify_between()
        .bg(theme.status_bar)
        .border_t_1()
        .border_color(theme.status_bar_border)
        .text_xs()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(div().text_color(theme.muted_foreground).child("Docks:"))
                .child(dock_badge("L", snapshot.left_open, cx))
                .child(dock_badge("B", snapshot.bottom_open, cx))
                .child(dock_badge("R", snapshot.right_open, cx)),
        )
        .child(div().text_color(theme.muted_foreground).child(telemetry))
}
