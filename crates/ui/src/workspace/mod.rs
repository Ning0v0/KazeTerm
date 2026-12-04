//! WindTerm-style 5-region IDE workspace built on `gpui-component`'s [`DockArea`].

pub mod layout;
pub mod panels;
pub mod status_bar;

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Task, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::{DockArea, DockEvent, DockPlacement, DockSkin, PanelStyle},
    },
    div, px,
};

use self::layout::{
    DOCK_AREA_ID, WORKSPACE_LAYOUT_VERSION, WorkspaceLayoutStore, default_dock_area_state,
};
use self::panels::{TerminalPanel, into_dock_panel, register_workspace_panels};
use self::status_bar::{StatusBarSnapshot, render_status_bar};

const LAYOUT_SAVE_DEBOUNCE: Duration = Duration::from_millis(250);

/// Platform-native quit shortcut label displayed in the top IDE chrome strip.
#[cfg(target_os = "macos")]
const QUIT_HINT: &str = "Cmd+Q";

/// Platform-native quit shortcut label displayed in the top IDE chrome strip.
#[cfg(not(target_os = "macos"))]
const QUIT_HINT: &str = "Ctrl+Q";

/// Main IDE workspace view coordinating top chrome, 5-region [`DockArea`], and footer status bar.
pub struct WorkspaceView {
    dock_area: Entity<DockArea>,
    _dock_skin: Rc<DockSkin>,
    layout_store: WorkspaceLayoutStore,
    _subscriptions: Vec<Subscription>,
    save_task: Option<Task<()>>,
}

impl WorkspaceView {
    /// Construct the workspace using the default per-OS `layout.json` location.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_with_store(WorkspaceLayoutStore::default_location(), window, cx)
    }

    /// Construct the workspace backed by an explicit [`WorkspaceLayoutStore`].
    pub fn new_with_store(
        layout_store: WorkspaceLayoutStore,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        register_workspace_panels(cx);

        let (dock_area, dock_skin) =
            DockSkin::dock_area(DOCK_AREA_ID, Some(WORKSPACE_LAYOUT_VERSION), window, cx);
        dock_skin.set_panel_style(PanelStyle::TabBar, cx);
        dock_skin.set_close_button_visible(true, cx);
        dock_skin.set_toggle_button_visible(true, cx);

        let initial_state = layout_store.load_or_default();
        let loaded_ok = dock_area
            .update(cx, |area, cx| area.load(initial_state, window, cx))
            .is_ok();
        if !loaded_ok {
            let _ = dock_area.update(cx, |area, cx| {
                area.load(default_dock_area_state(), window, cx)
            });
        }

        // Guarantee at least one live terminal in Center even if an older layout removed all tabs.
        let center_empty = dock_area.read(cx).is_empty(DockPlacement::Center, cx);
        if center_empty {
            let panel = cx.new(|cx| TerminalPanel::spawn_local(None, cx));
            dock_area.update(cx, |area, cx| {
                area.add_panel_view(
                    into_dock_panel(panel),
                    DockPlacement::Center,
                    None,
                    window,
                    cx,
                );
            });
        }

        let sub = cx.subscribe(&dock_area, |this, dock_area, event, cx| {
            if matches!(event, DockEvent::LayoutChanged) {
                this.schedule_layout_save(dock_area, cx);
                cx.notify();
            }
        });

        let mut view = Self {
            dock_area,
            _dock_skin: dock_skin,
            layout_store,
            _subscriptions: vec![sub],
            save_task: None,
        };
        view.focus_active_terminal(window, cx);
        view
    }

    /// Spawn a new live local PTY [`TerminalPanel`] tab in the Center dock and focus it.
    pub fn new_local_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = cx.new(|cx| TerminalPanel::spawn_local(None, cx));
        let focus = panel.read(cx).terminal_focus_handle(cx);
        self.dock_area.update(cx, |area, cx| {
            area.add_panel_view(
                into_dock_panel(panel),
                DockPlacement::Center,
                None,
                window,
                cx,
            );
        });
        if let Some(fh) = focus {
            window.focus(&fh, cx);
        }
        cx.notify();
    }

    /// Collapse or expand the specified perimeter dock (`Left`, `Right`, or `Bottom`).
    pub fn toggle_dock(
        &mut self,
        placement: DockPlacement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dock_area.update(cx, |area, cx| {
            area.toggle_dock(placement, window, cx);
        });
        cx.notify();
    }

    /// Clear persisted `layout.json` and restore the default 5-region WindTerm layout.
    pub fn reset_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.layout_store.clear();
        let default_state = default_dock_area_state();
        let _ = self
            .dock_area
            .update(cx, |area, cx| area.load(default_state, window, cx));
        self.focus_active_terminal(window, cx);
        let dumped = self.dock_area.read(cx).dump(cx);
        let _ = self.layout_store.save(&dumped);
        cx.notify();
    }

    fn schedule_layout_save(&mut self, dock_area: Entity<DockArea>, cx: &mut Context<Self>) {
        let store = self.layout_store.clone();
        self.save_task = Some(cx.spawn(async move |_this, cx| {
            cx.background_executor().timer(LAYOUT_SAVE_DEBOUNCE).await;
            let state = cx.update(|cx| dock_area.read(cx).dump(cx));
            let _ = store.save(&state);
        }));
    }

    fn center_terminals(&self, cx: &App) -> Vec<Entity<TerminalPanel>> {
        let area = self.dock_area.read(cx);
        let Some(tree) = area.layout(DockPlacement::Center) else {
            return Vec::new();
        };
        tree.panels()
            .filter_map(|panel_id| area.panel(panel_id))
            .filter_map(|panel_view| panel_view.view().downcast::<TerminalPanel>().ok())
            .collect()
    }

    fn focus_active_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let terminals = self.center_terminals(cx);
        let target = terminals
            .iter()
            .find(|panel| panel.read(cx).is_active())
            .or_else(|| terminals.first());
        if let Some(panel) = target
            && let Some(fh) = panel.read(cx).terminal_focus_handle(cx)
        {
            window.focus(&fh, cx);
        }
    }

    fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let area = self.dock_area.read(cx);
        let left_open = area.is_dock_open(DockPlacement::Left);
        let bottom_open = area.is_dock_open(DockPlacement::Bottom);
        let right_open = area.is_dock_open(DockPlacement::Right);
        let theme = cx.theme();
        let bg = theme.secondary;
        let border = theme.border;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;

        let make_toggle = |id: &'static str,
                           label: &'static str,
                           open: bool,
                           placement: DockPlacement,
                           cx: &mut Context<Self>| {
            let btn = Button::new(id).xsmall().label(label);
            let btn = if open { btn.secondary() } else { btn.ghost() };
            btn.on_click(cx.listener(move |this, _ev, window, cx| {
                this.toggle_dock(placement, window, cx);
            }))
        };

        div()
            .flex()
            .flex_row()
            .h(px(34.0))
            .px(px(12.0))
            .items_center()
            .justify_between()
            .bg(bg)
            .border_b_1()
            .border_color(border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(div().text_sm().text_color(fg).child("KazeTerm"))
                    .child(
                        Button::new("new-local-tab")
                            .xsmall()
                            .primary()
                            .label("+ New Local Tab")
                            .on_click(cx.listener(|this, _ev, window, cx| {
                                this.new_local_terminal(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(make_toggle(
                        "toggle-left-dock",
                        "Left",
                        left_open,
                        DockPlacement::Left,
                        cx,
                    ))
                    .child(make_toggle(
                        "toggle-bottom-dock",
                        "Bottom",
                        bottom_open,
                        DockPlacement::Bottom,
                        cx,
                    ))
                    .child(make_toggle(
                        "toggle-right-dock",
                        "Right",
                        right_open,
                        DockPlacement::Right,
                        cx,
                    ))
                    .child(
                        Button::new("reset-layout")
                            .xsmall()
                            .ghost()
                            .label("Reset Layout")
                            .on_click(cx.listener(|this, _ev, window, cx| {
                                this.reset_layout(window, cx);
                            })),
                    )
                    .child(
                        div()
                            .pl(px(6.0))
                            .text_xs()
                            .text_color(muted)
                            .child(QUIT_HINT),
                    ),
            )
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let terminals = self.center_terminals(cx);
        let active_grid = terminals
            .iter()
            .find(|panel| panel.read(cx).is_active())
            .or_else(|| terminals.first())
            .and_then(|panel| panel.read(cx).grid_size(cx));

        let area = self.dock_area.read(cx);
        let status_snapshot = StatusBarSnapshot {
            os_arch: format!("{} / {}", std::env::consts::OS, std::env::consts::ARCH),
            scale_factor: window.scale_factor(),
            active_grid,
            terminal_count: terminals.len(),
            left_open: area.is_dock_open(DockPlacement::Left),
            right_open: area.is_dock_open(DockPlacement::Right),
            bottom_open: area.is_dock_open(DockPlacement::Bottom),
        };

        let theme = cx.theme();
        div()
            .id("kazeterm-workspace-root")
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(self.render_top_bar(cx))
            .child(
                div()
                    .flex_1()
                    .size_full()
                    .overflow_hidden()
                    .child(self.dock_area.clone()),
            )
            .child(render_status_bar(&status_snapshot, cx))
    }
}
