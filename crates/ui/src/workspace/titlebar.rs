//! Frameless integrated IDE titlebar built on `gpui-component`'s [`TitleBar`].

use core_types::TabColor;
use gpui_kit::{
    Context, IntoElement, ParentElement as _, Styled as _,
    component::{
        ActiveTheme as _, Sizable as _, TitleBar,
        button::{Button, ButtonVariants as _},
        dock::DockPlacement,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use crate::keybindings::{CommandId, display_shortcut};
use crate::theme::ThemeId;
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

/// Render the frameless integrated window titlebar with IDE workspace actions.
pub fn render_workspace_titlebar(
    state: &TitleBarState,
    cx: &mut Context<WorkspaceView>,
) -> impl IntoElement {
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let border = theme.border;

    let color_label = format!("Color: {}", tab_color_label(state.active_tab_color));
    let theme_label = format!("Theme: {}", state.active_theme.label());
    let palette_label = format!(
        "Palette {}",
        display_shortcut(CommandId::OpenCommandPalette, cx)
    );
    let quit_hint = display_shortcut(CommandId::Quit, cx);
    let tab_dot_color = state.active_tab_color.map(tab_color_to_hsla);

    let make_dock_toggle = |id: &'static str,
                            label: &'static str,
                            open: bool,
                            placement: DockPlacement,
                            cx: &mut Context<WorkspaceView>| {
        let btn = Button::new(id).xsmall().label(label);
        let btn = if open { btn.secondary() } else { btn.ghost() };
        btn.on_click(cx.listener(move |this, _ev, window, cx| {
            this.toggle_dock(placement, window, cx);
        }))
    };

    TitleBar::new()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(div().text_sm().text_color(fg).pr(px(4.0)).child("KazeTerm"))
                .child(
                    Button::new("titlebar-new-tab")
                        .xsmall()
                        .primary()
                        .label("+ New Tab")
                        .on_click(cx.listener(|this, _ev, window, cx| {
                            this.new_local_terminal(window, cx);
                        })),
                )
                .child(
                    Button::new("titlebar-split-right")
                        .xsmall()
                        .ghost()
                        .label("Split Right")
                        .on_click(cx.listener(|this, _ev, window, cx| {
                            this.split_active_terminal(
                                gpui_kit::component::Placement::Right,
                                window,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new("titlebar-split-down")
                        .xsmall()
                        .ghost()
                        .label("Split Down")
                        .on_click(cx.listener(|this, _ev, window, cx| {
                            this.split_active_terminal(
                                gpui_kit::component::Placement::Bottom,
                                window,
                                cx,
                            );
                        })),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .pr(px(6.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .when_some(tab_dot_color, |this, dot| {
                            this.child(div().size(px(8.0)).rounded_full().bg(dot))
                        })
                        .child(
                            Button::new("titlebar-tab-color")
                                .xsmall()
                                .ghost()
                                .label(color_label)
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    this.cycle_active_tab_color(cx);
                                })),
                        ),
                )
                .child(
                    Button::new("titlebar-theme")
                        .xsmall()
                        .ghost()
                        .label(theme_label)
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.cycle_theme(cx);
                        })),
                )
                .child(div().w(px(1.0)).h(px(14.0)).bg(border))
                .child(make_dock_toggle(
                    "titlebar-toggle-left",
                    "Left",
                    state.left_open,
                    DockPlacement::Left,
                    cx,
                ))
                .child(make_dock_toggle(
                    "titlebar-toggle-bottom",
                    "Bottom",
                    state.bottom_open,
                    DockPlacement::Bottom,
                    cx,
                ))
                .child(make_dock_toggle(
                    "titlebar-toggle-right",
                    "Right",
                    state.right_open,
                    DockPlacement::Right,
                    cx,
                ))
                .child(
                    Button::new("titlebar-command-palette")
                        .xsmall()
                        .secondary()
                        .label(palette_label)
                        .on_click(cx.listener(|this, _ev, window, cx| {
                            this.open_command_palette(PaletteMode::CommandSearch, window, cx);
                        })),
                )
                .child(
                    Button::new("titlebar-reset-layout")
                        .xsmall()
                        .ghost()
                        .label("Reset")
                        .on_click(cx.listener(|this, _ev, window, cx| {
                            this.reset_layout(window, cx);
                        })),
                )
                .child(
                    div()
                        .pl(px(4.0))
                        .text_xs()
                        .text_color(muted)
                        .child(quit_hint),
                ),
        )
}
