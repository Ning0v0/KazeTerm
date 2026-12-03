//! GPUI desktop application bootstrap and root view hosting the live local terminal.

use std::sync::Arc;

use gpui_kit::{
    App, AppContext, Context, Entity, InteractiveElement, IntoElement, KeyBinding, ParentElement,
    Render, Styled, TitlebarOptions, Window, WindowBounds, WindowOptions, component::ActiveTheme,
    div, px, size,
};
use protocol::{LocalPtyConfig, LocalPtyTransport};
use term_engine::{TerminalConfig, TerminalEngine};

use crate::terminal_view::TerminalView;

/// Default window title for the desktop application.
pub const WINDOW_TITLE: &str = "KazeTerm — Pure Rust SSH IDE";

/// Default logical window width in pixels.
pub const DEFAULT_WINDOW_WIDTH: f32 = 1200.0;

/// Default logical window height in pixels.
pub const DEFAULT_WINDOW_HEIGHT: f32 = 800.0;

/// Platform-native quit keystroke registered on startup.
#[cfg(target_os = "macos")]
pub const QUIT_KEYSTROKE: &str = "cmd-q";

/// Platform-native quit keystroke registered on startup.
#[cfg(not(target_os = "macos"))]
pub const QUIT_KEYSTROKE: &str = "ctrl-q";

/// Human-readable quit shortcut label shown in the top strip.
#[cfg(target_os = "macos")]
const QUIT_HINT: &str = "Cmd+Q";

/// Human-readable quit shortcut label shown in the top strip.
#[cfg(not(target_os = "macos"))]
const QUIT_HINT: &str = "Ctrl+Q";

gpui_kit::actions!(kazeterm, [Quit]);

/// Root GPUI view hosting the slim top telemetry strip and full-viewport [`TerminalView`].
pub struct KazeTermRootView {
    terminal: Result<Entity<TerminalView>, String>,
}

impl KazeTermRootView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let engine = Arc::new(TerminalEngine::new(TerminalConfig::default()));
        let terminal = match LocalPtyTransport::spawn(LocalPtyConfig::default()) {
            Ok((pty, events)) => {
                let transport = Arc::new(pty);
                let view = cx.new(|cx| TerminalView::new(engine, transport, events, cx));
                let focus_handle = view.read(cx).focus_handle().clone();
                window.focus(&focus_handle, cx);
                Ok(view)
            }
            Err(err) => Err(format!("Failed to launch local shell: {err}")),
        };

        Self { terminal }
    }
}

impl Render for KazeTermRootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scale_factor = window.scale_factor();
        let grid_label = match &self.terminal {
            Ok(view) => {
                let (cols, rows) = view.read(cx).grid_size();
                format!("{cols}×{rows}")
            }
            Err(_) => "error".to_owned(),
        };

        let theme = cx.theme();
        let bg = theme.background;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let border = theme.border;
        let strip_bg = theme.secondary;

        let target_platform = format!("{} / {}", std::env::consts::OS, std::env::consts::ARCH);
        let status_info = format!(
            "{target_platform}  •  {scale_factor:.2}x HiDPI  •  {grid_label}  •  Quit: {QUIT_HINT}"
        );

        let body = match &self.terminal {
            Ok(view) => div()
                .flex_1()
                .size_full()
                .overflow_hidden()
                .child(view.clone()),
            Err(message) => div()
                .flex_1()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .child(message.clone()),
        };

        div()
            .id("kazeterm-root")
            .flex()
            .flex_col()
            .size_full()
            .bg(bg)
            .text_color(fg)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .h(px(28.0))
                    .px(px(12.0))
                    .items_center()
                    .justify_between()
                    .bg(strip_bg)
                    .border_b_1()
                    .border_color(border)
                    .text_xs()
                    .child("KazeTerm")
                    .child(div().text_color(muted).child(status_info)),
            )
            .child(body)
    }
}

/// Launch the GPUI desktop event loop and open the main centered HiDPI window.
pub fn run_desktop_app() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx: &mut App| {
            gpui_kit::init(cx);
            cx.on_action(|_: &Quit, cx| cx.quit());
            cx.bind_keys([KeyBinding::new(QUIT_KEYSTROKE, Quit, None)]);
            cx.activate(true);

            let bounds = WindowBounds::centered(
                None,
                size(px(DEFAULT_WINDOW_WIDTH), px(DEFAULT_WINDOW_HEIGHT)),
                cx,
            );
            let options = WindowOptions {
                window_bounds: Some(bounds),
                titlebar: Some(TitlebarOptions {
                    title: Some(WINDOW_TITLE.into()),
                    ..Default::default()
                }),
                ..Default::default()
            };

            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| KazeTermRootView::new(window, cx))
            })
            .expect("failed to open KazeTerm desktop window");
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_defaults_are_valid() {
        assert!(!WINDOW_TITLE.is_empty());
        assert_eq!(DEFAULT_WINDOW_WIDTH, 1200.0);
        assert_eq!(DEFAULT_WINDOW_HEIGHT, 800.0);
        assert!(QUIT_KEYSTROKE.ends_with("-q"));
    }
}
