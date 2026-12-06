//! Slim 36px frameless IDE titlebar for Direction A (Zed / Linear minimal).

use core_types::TabColor;
use gpui_kit::assets::IconName;
use gpui_kit::{
    Context, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _,
    component::{
        ActiveTheme as _, Icon, Sizable as _, TitleBar,
        button::{Button, ButtonVariants as _},
        dock::DockPlacement,
    },
    div, px, rgb,
};

use crate::keybindings::{CommandId, display_shortcut};
use crate::theme::{RADIUS_INPUT, ThemeId};
use crate::workspace::WorkspaceView;
use crate::workspace::command_palette::PaletteMode;
use crate::workspace::panels::{tab_color_label, tab_color_to_hsla};

/// Live toolbar state reflected inside the integrated titlebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TitleBarState {
    pub active_tab_color: Option<TabColor>,
    pub active_theme: ThemeId,
    pub left_open: bool,
    pub bottom_open: bool,
    pub right_open: bool,
}

fn icon_button(
    id: &'static str,
    icon: IconName,
    tooltip: impl Into<gpui_kit::SharedString>,
    active: bool,
) -> Button {
    let btn = Button::new(id)
        .xsmall()
        .w(px(26.0))
        .h(px(26.0))
        .icon(icon)
        .tooltip(tooltip);
    if active { btn.secondary() } else { btn.ghost() }
}

/// Render the frameless integrated window titlebar with IDE workspace actions.
pub fn render_workspace_titlebar(
    state: &TitleBarState,
    cx: &mut Context<WorkspaceView>,
) -> impl IntoElement {
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let border = theme.border;
    let panel = theme.secondary;
    let accent = theme.primary;

    let tab_color_name = tab_color_label(state.active_tab_color);
    let tab_dot = state
        .active_tab_color
        .map(tab_color_to_hsla)
        .unwrap_or(muted);
    let palette_label = display_shortcut(CommandId::OpenCommandPalette, cx);
    let theme_label = state.active_theme.label();

    let left = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .w(px(260.0))
        .flex_shrink_0()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    Icon::new(IconName::SquareTerminal)
                        .size(px(15.0))
                        .text_color(accent),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(fg)
                        .child("KazeTerm"),
                ),
        )
        .child(
            Button::new("titlebar-new-tab")
                .xsmall()
                .w(px(26.0))
                .h(px(26.0))
                .ghost()
                .icon(IconName::Plus)
                .tooltip("New Tab")
                .on_click(cx.listener(|this, _ev, window, cx| {
                    this.new_local_terminal(window, cx);
                })),
        );

    let center = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_row()
        .justify_center()
        .child(
            div()
                .id("titlebar-command-pill")
                .h(px(26.0))
                .w_full()
                .min_w(px(320.0))
                .max_w(px(380.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .px(px(10.0))
                .rounded(px(RADIUS_INPUT))
                .border_1()
                .border_color(border)
                .bg(Hsla::from(rgb(0x161B26)))
                .cursor_pointer()
                .hover(|style| style.bg(panel).border_color(accent))
                .on_click(cx.listener(|this, _ev, window, cx| {
                    this.open_command_palette(PaletteMode::CommandSearch, window, cx);
                }))
                .child(Icon::new(IconName::Search).size(px(13.0)).text_color(muted))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_xs()
                        .text_color(muted)
                        .child("Search sessions, hosts, or commands..."),
                )
                .child(
                    div()
                        .px(px(6.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(border)
                        .bg(Hsla::from(rgb(0x1F2636)))
                        .text_xs()
                        .text_color(muted)
                        .child(palette_label),
                ),
        );

    let sep = || div().w(px(1.0)).h(px(14.0)).mx(px(2.0)).bg(border);

    let right = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(2.0))
        .w(px(260.0))
        .flex_shrink_0()
        .child(
            icon_button(
                "titlebar-split-right",
                IconName::Columns2,
                "Split Right",
                false,
            )
            .on_click(cx.listener(|this, _ev, window, cx| {
                this.split_active_terminal(gpui_kit::component::Placement::Right, window, cx);
            })),
        )
        .child(
            icon_button("titlebar-split-down", IconName::Rows2, "Split Down", false).on_click(
                cx.listener(|this, _ev, window, cx| {
                    this.split_active_terminal(gpui_kit::component::Placement::Bottom, window, cx);
                }),
            ),
        )
        .child(sep())
        .child(
            Button::new("titlebar-tab-color")
                .xsmall()
                .w(px(26.0))
                .h(px(26.0))
                .ghost()
                .tooltip(format!("Tab color: {tab_color_name}"))
                .child(div().size(px(8.0)).rounded_full().bg(tab_dot))
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.cycle_active_tab_color(cx);
                })),
        )
        .child(
            icon_button(
                "titlebar-theme",
                IconName::Palette,
                format!("Theme: {theme_label}"),
                false,
            )
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.cycle_theme(cx);
            })),
        )
        .child(div().w(px(1.0)).h(px(14.0)).mx(px(3.0)).bg(border))
        .child(
            icon_button(
                "titlebar-toggle-left",
                if state.left_open {
                    IconName::PanelLeftClose
                } else {
                    IconName::PanelLeftOpen
                },
                "Toggle Left Dock",
                state.left_open,
            )
            .on_click(cx.listener(|this, _ev, window, cx| {
                this.toggle_dock(DockPlacement::Left, window, cx);
            })),
        )
        .child(
            icon_button(
                "titlebar-toggle-bottom",
                if state.bottom_open {
                    IconName::PanelBottomClose
                } else {
                    IconName::PanelBottomOpen
                },
                "Toggle Bottom Dock",
                state.bottom_open,
            )
            .on_click(cx.listener(|this, _ev, window, cx| {
                this.toggle_dock(DockPlacement::Bottom, window, cx);
            })),
        )
        .child(
            icon_button(
                "titlebar-toggle-right",
                if state.right_open {
                    IconName::PanelRightClose
                } else {
                    IconName::PanelRightOpen
                },
                "Toggle Right Dock",
                state.right_open,
            )
            .on_click(cx.listener(|this, _ev, window, cx| {
                this.toggle_dock(DockPlacement::Right, window, cx);
            })),
        )
        .child(sep())
        .child(
            icon_button(
                "titlebar-reset-layout",
                IconName::RotateCcw,
                "Reset Layout",
                false,
            )
            .on_click(cx.listener(|this, _ev, window, cx| {
                this.reset_layout(window, cx);
            })),
        );

    TitleBar::new()
        .h(px(36.0))
        .bg(theme.title_bar)
        .border_color(theme.title_bar_border)
        .child(
            div()
                .w_full()
                .h_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(left)
                .child(center)
                .child(right),
        )
}
