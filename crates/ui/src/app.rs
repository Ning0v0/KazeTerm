//! Minimal GPUI desktop window bootstrap for M0 startup and HiDPI verification.

use gpui_kit::{
    App, AppContext, Context, InteractiveElement, IntoElement, KeyBinding, ParentElement, Render,
    Styled, TitlebarOptions, Window, WindowBounds, WindowOptions,
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
    },
    div, px, size,
};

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

/// Human-readable quit shortcut label shown in the verification view.
#[cfg(target_os = "macos")]
const QUIT_HINT: &str = "Cmd+Q";

/// Human-readable quit shortcut label shown in the verification view.
#[cfg(not(target_os = "macos"))]
const QUIT_HINT: &str = "Ctrl+Q";

gpui_kit::actions!(kazeterm, [Quit]);

/// Minimal root view verifying GPU rendering, HiDPI scaling, and pointer events.
pub struct KazeTermRootView {
    click_count: u64,
}

impl KazeTermRootView {
    pub fn new() -> Self {
        Self { click_count: 0 }
    }

    pub fn click_count(&self) -> u64 {
        self.click_count
    }
}

impl Default for KazeTermRootView {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for KazeTermRootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scale_factor = window.scale_factor();
        let viewport = window.viewport_size();
        let logical_w = f32::from(viewport.width);
        let logical_h = f32::from(viewport.height);
        let physical_w = (logical_w * scale_factor).round() as u32;
        let physical_h = (logical_h * scale_factor).round() as u32;

        let theme = cx.theme();
        let bg = theme.background;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let border = theme.border;
        let card_bg = theme.secondary;

        let target_platform = format!("{} / {}", std::env::consts::OS, std::env::consts::ARCH);
        let scale_text = format!("{scale_factor:.2}x");
        let logical_text = format!("{logical_w:.0} × {logical_h:.0} px");
        let physical_text = format!("{physical_w} × {physical_h} px");
        let button_label = format!("Verify GPU Repaint (Clicks: {})", self.click_count);

        div()
            .id("kazeterm-root")
            .flex()
            .flex_col()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(20.0))
            .bg(bg)
            .text_color(fg)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().text_xl().child(WINDOW_TITLE))
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .child("M0 GPU & HiDPI Verification Window"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w(px(420.0))
                    .p(px(16.0))
                    .gap(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(border)
                    .bg(card_bg)
                    .child(metric_row("Scale Factor", scale_text, muted))
                    .child(metric_row("Logical Viewport", logical_text, muted))
                    .child(metric_row("Physical Backing", physical_text, muted))
                    .child(metric_row("Platform (OS / ARCH)", target_platform, muted))
                    .child(metric_row("Quit Shortcut", QUIT_HINT.to_owned(), muted)),
            )
            .child(
                Button::new("verify-gpu-repaint")
                    .primary()
                    .label(button_label)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.click_count = this.click_count.saturating_add(1);
                        cx.notify();
                    })),
            )
    }
}

fn metric_row(label: &'static str, value: String, muted: gpui_kit::Hsla) -> impl IntoElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .text_sm()
        .child(div().text_color(muted).child(label))
        .child(div().child(value))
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

            gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| KazeTermRootView::new()))
                .expect("failed to open KazeTerm desktop window");
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_view_starts_at_zero_clicks() {
        let view = KazeTermRootView::new();
        assert_eq!(view.click_count(), 0);
        assert_eq!(KazeTermRootView::default().click_count(), 0);
    }

    #[test]
    fn window_defaults_are_valid() {
        assert!(!WINDOW_TITLE.is_empty());
        assert_eq!(DEFAULT_WINDOW_WIDTH, 1200.0);
        assert_eq!(DEFAULT_WINDOW_HEIGHT, 800.0);
        assert!(QUIT_KEYSTROKE.ends_with("-q"));
    }
}
