//! GPUI desktop application bootstrap and root view hosting the IDE workspace.

use gpui_kit::{
    App, AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    Styled, Window, WindowBounds, WindowOptions,
    component::{ActiveTheme, TitleBar},
    div, px, size,
};

use crate::keybindings::{KeybindingStore, bind_workspace_keys};
use crate::workspace::WorkspaceView;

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

gpui_kit::actions!(kazeterm, [Quit, NewWindow]);

/// Root GPUI view hosting the 5-region IDE [`WorkspaceView`].
pub struct KazeTermRootView {
    workspace: Entity<WorkspaceView>,
}

impl KazeTermRootView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let workspace = cx.new(|cx| WorkspaceView::new(window, cx));
        Self { workspace }
    }
}

impl Render for KazeTermRootView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .id("kazeterm-root")
            .size_full()
            .overflow_hidden()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(self.workspace.clone())
    }
}

/// Open a new centered KazeTerm desktop window.
pub fn open_main_window(cx: &mut App) {
    let bounds = WindowBounds::centered(
        None,
        size(px(DEFAULT_WINDOW_WIDTH), px(DEFAULT_WINDOW_HEIGHT)),
        cx,
    );
    let options = WindowOptions {
        window_bounds: Some(bounds),
        ..TitleBar::window_options()
    };

    if let Err(err) = gpui_kit::open_window(options, cx, |window, cx| {
        cx.new(|cx| KazeTermRootView::new(window, cx))
    }) {
        eprintln!("failed to open KazeTerm desktop window: {err}");
    }
}

/// Launch the GPUI desktop event loop and open the centered frameless HiDPI window.
pub fn run_desktop_app() {
    let app = gpui_kit::application().with_assets(gpui_kit::assets::AllAssets);
    app.on_reopen(|cx| {
        if cx.windows().is_empty() {
            open_main_window(cx);
        }
        cx.activate(true);
    });
    app.run(|cx: &mut App| {
        gpui_kit::init(cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(|_: &NewWindow, cx| {
            open_main_window(cx);
            cx.activate(true);
        });

        let keybindings = KeybindingStore::default_location().load_or_default();
        bind_workspace_keys(&keybindings, cx);
        cx.activate(true);

        open_main_window(cx);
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
