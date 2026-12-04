//! WindTerm-style 5-region IDE workspace built on `gpui-component`'s [`DockArea`].

pub mod layout;
pub mod panels;
pub mod session_launcher;
pub mod session_manager;
pub mod status_bar;
pub mod titlebar;

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use core_types::{ProtocolKind, SessionId, SessionTransport, TabColor};
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Task, Window,
    component::{
        ActiveTheme as _, Placement,
        dock::{DockArea, DockEvent, DockPlacement, DockSkin, InsertTarget, PanelId, PanelStyle},
    },
    div,
};
use protocol::SshTransport;
use vault::VaultStore;

use self::layout::{
    DOCK_AREA_ID, WORKSPACE_LAYOUT_VERSION, WorkspaceLayoutStore, default_dock_area_state,
};
use self::panels::{TerminalPanel, into_dock_panel, next_tab_color, register_workspace_panels};
use self::session_launcher::{default_vault_path, resolve_ssh_launch_plan};
use self::session_manager::WorkspaceVaultHandle;
use self::status_bar::{StatusBarSnapshot, render_status_bar};
use self::titlebar::{TitleBarState, render_workspace_titlebar};
use crate::terminal_view::tokio_handle;
use crate::theme::{AppSettings, AppSettingsStore, ThemeId, apply_theme};

const LAYOUT_SAVE_DEBOUNCE: Duration = Duration::from_millis(250);

gpui_kit::actions!(
    kazeterm,
    [
        NewLocalTab,
        SplitRight,
        SplitDown,
        CycleTabColor,
        CycleTheme
    ]
);

/// Main IDE workspace view coordinating integrated [`TitleBar`], 5-region [`DockArea`], and status bar.
pub struct WorkspaceView {
    dock_area: Entity<DockArea>,
    _dock_skin: Rc<DockSkin>,
    layout_store: WorkspaceLayoutStore,
    settings_store: AppSettingsStore,
    vault: Result<Arc<VaultStore>, String>,
    active_theme: ThemeId,
    _subscriptions: Vec<Subscription>,
    save_task: Option<Task<()>>,
}

impl WorkspaceView {
    /// Construct the workspace using the default per-OS `layout.json` and `settings.json` locations.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_with_stores(
            WorkspaceLayoutStore::default_location(),
            AppSettingsStore::default_location(),
            window,
            cx,
        )
    }

    /// Construct the workspace backed by explicit [`WorkspaceLayoutStore`] and [`AppSettingsStore`].
    pub fn new_with_stores(
        layout_store: WorkspaceLayoutStore,
        settings_store: AppSettingsStore,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = settings_store.load_or_default();
        let active_theme = settings.theme;
        apply_theme(active_theme, cx);

        let vault = VaultStore::open(default_vault_path())
            .map(Arc::new)
            .map_err(|err| format!("Failed to open session vault: {err}"));
        let workspace_weak = cx.entity().downgrade();
        cx.set_global(WorkspaceVaultHandle {
            store: vault.clone(),
            workspace: workspace_weak,
        });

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
            settings_store,
            vault,
            active_theme,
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

    /// Launch a saved session profile (`LocalPty` or `Ssh` including `ProxyJump`) into Center dock.
    pub fn launch_session(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let store = self.vault.as_ref().map_err(Clone::clone)?;
        let profile = store
            .get_session(session_id)
            .map_err(|err| format!("Failed to read session: {err}"))?
            .ok_or_else(|| format!("Session {session_id} no longer exists."))?;

        match profile.protocol {
            ProtocolKind::LocalPty => {
                let panel = cx.new(|cx| {
                    TerminalPanel::spawn_local_for_session(
                        profile.id,
                        Some(profile.name),
                        profile.tab_color,
                        cx,
                    )
                });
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
                Ok(())
            }
            ProtocolKind::Ssh => {
                let plan =
                    resolve_ssh_launch_plan(store, session_id).map_err(|err| err.to_string())?;
                let status_detail = if plan.jump_hops.is_empty() {
                    format!(
                        "Connecting to {}@{}:{}...",
                        plan.target.username, plan.target.host, plan.target.port
                    )
                } else {
                    format!(
                        "Connecting via {} jump hop(s) to {}@{}:{}...",
                        plan.jump_hops.len(),
                        plan.target.username,
                        plan.target.host,
                        plan.target.port
                    )
                };

                let panel = cx.new(|cx| {
                    TerminalPanel::connecting(
                        plan.session_id,
                        plan.title.clone(),
                        plan.tab_color,
                        status_detail,
                        cx,
                    )
                });
                let panel_weak = panel.downgrade();

                self.dock_area.update(cx, |area, cx| {
                    area.add_panel_view(
                        into_dock_panel(panel),
                        DockPlacement::Center,
                        None,
                        window,
                        cx,
                    );
                });
                cx.notify();

                let join_handle = tokio_handle().spawn(async move {
                    let (transport, events) =
                        SshTransport::connect_via_jump_chain(plan.jump_hops, plan.target)
                            .await
                            .map_err(|err| err.to_string())?;
                    for rule in plan.port_forwards {
                        if let Err(err) = transport.start_port_forward(rule).await {
                            let _ = transport.close().await;
                            return Err(format!("Port forward setup failed: {err}"));
                        }
                    }
                    Ok::<_, String>((Arc::new(transport) as Arc<dyn SessionTransport>, events))
                });

                cx.spawn_in(window, async move |_this, cx| match join_handle.await {
                    Ok(Ok((transport, events))) => {
                        let mut close_transport: Option<Arc<dyn SessionTransport>> = None;
                        let _ = cx.update(|window, cx| {
                            if let Some(panel) = panel_weak.upgrade() {
                                if panel.read(cx).is_closed() {
                                    close_transport = Some(transport);
                                } else {
                                    panel.update(cx, |panel, cx| {
                                        panel.attach_connected_session(
                                            transport, events, window, cx,
                                        );
                                    });
                                }
                            } else {
                                close_transport = Some(transport);
                            }
                        });
                        if let Some(transport) = close_transport {
                            tokio_handle().spawn(async move {
                                let _ = transport.close().await;
                            });
                        }
                    }
                    Ok(Err(err_msg)) => {
                        let _ = cx.update(|_window, cx| {
                            if let Some(panel) = panel_weak.upgrade() {
                                panel.update(cx, |panel, cx| {
                                    panel.set_connection_error(err_msg, cx);
                                });
                            }
                        });
                    }
                    Err(join_err) => {
                        let _ = cx.update(|_window, cx| {
                            if let Some(panel) = panel_weak.upgrade() {
                                panel.update(cx, |panel, cx| {
                                    panel.set_connection_error(
                                        format!("SSH connection task panicked: {join_err}"),
                                        cx,
                                    );
                                });
                            }
                        });
                    }
                })
                .detach();

                Ok(())
            }
            other => Err(format!(
                "Protocol {other:?} transport will be added in a future milestone."
            )),
        }
    }

    /// Split the active center terminal pane horizontally (`Placement::Right`) or vertically (`Placement::Bottom`).
    pub fn split_active_terminal(
        &mut self,
        placement: Placement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target_node = self.active_terminal_entity(cx).and_then(|active_panel| {
            let pid = PanelId::from(active_panel.entity_id());
            self.dock_area
                .read(cx)
                .layout(DockPlacement::Center)
                .and_then(|tree| tree.find_panel_node(pid))
        });

        let new_panel = cx.new(|cx| TerminalPanel::spawn_local(None, cx));
        let new_panel_id = PanelId::from(new_panel.entity_id());
        let focus = new_panel.read(cx).terminal_focus_handle(cx);

        self.dock_area.update(cx, |area, cx| {
            area.add_panel_view(
                into_dock_panel(new_panel),
                DockPlacement::Center,
                None,
                window,
                cx,
            );
            if let Some(node) = target_node {
                area.move_panel(
                    new_panel_id,
                    InsertTarget::Split {
                        node,
                        placement,
                        size: None,
                    },
                    window,
                    cx,
                );
            }
        });

        if let Some(fh) = focus {
            window.focus(&fh, cx);
        }
        cx.notify();
    }

    /// Cycle the [`TabColor`] of the currently active terminal tab.
    pub fn cycle_active_tab_color(&mut self, cx: &mut Context<Self>) {
        let Some(active_panel) = self.active_terminal_entity(cx) else {
            return;
        };
        let next_color = next_tab_color(active_panel.read(cx).tab_color());
        active_panel.update(cx, |panel, cx| {
            panel.set_tab_color(next_color, cx);
        });
        let dock_area = self.dock_area.clone();
        self.schedule_layout_save(dock_area, cx);
        cx.notify();
    }

    /// Switch the synchronized application theme and persist `settings.json`.
    pub fn set_theme(&mut self, theme_id: ThemeId, cx: &mut Context<Self>) {
        self.active_theme = theme_id;
        apply_theme(theme_id, cx);
        let _ = self.settings_store.save(&AppSettings { theme: theme_id });
        cx.notify();
    }

    /// Cycle cleanly through built-in themes (`Dark -> Light -> Dracula -> OneDark`).
    pub fn cycle_theme(&mut self, cx: &mut Context<Self>) {
        self.set_theme(self.active_theme.next(), cx);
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

    fn active_terminal_entity(&self, cx: &App) -> Option<Entity<TerminalPanel>> {
        let terminals = self.center_terminals(cx);
        terminals
            .iter()
            .find(|panel| panel.read(cx).is_active())
            .cloned()
            .or_else(|| terminals.into_iter().next())
    }

    fn active_tab_color(&self, cx: &App) -> Option<TabColor> {
        self.active_terminal_entity(cx)
            .and_then(|panel| panel.read(cx).tab_color())
    }

    fn focus_active_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.active_terminal_entity(cx)
            && let Some(fh) = panel.read(cx).terminal_focus_handle(cx)
        {
            window.focus(&fh, cx);
        }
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

        let active_tab_color = self.active_tab_color(cx);
        let area = self.dock_area.read(cx);
        let left_open = area.is_dock_open(DockPlacement::Left);
        let right_open = area.is_dock_open(DockPlacement::Right);
        let bottom_open = area.is_dock_open(DockPlacement::Bottom);

        let titlebar_state = TitleBarState {
            active_tab_color,
            active_theme: self.active_theme,
            left_open,
            bottom_open,
            right_open,
        };

        let status_snapshot = StatusBarSnapshot {
            os_arch: format!("{} / {}", std::env::consts::OS, std::env::consts::ARCH),
            scale_factor: window.scale_factor(),
            active_grid,
            terminal_count: terminals.len(),
            left_open,
            right_open,
            bottom_open,
        };

        let theme = cx.theme();
        let bg = theme.background;
        let fg = theme.foreground;

        div()
            .id("kazeterm-workspace-root")
            .flex()
            .flex_col()
            .size_full()
            .bg(bg)
            .text_color(fg)
            .on_action(cx.listener(|this, _: &NewLocalTab, window, cx| {
                this.new_local_terminal(window, cx);
            }))
            .on_action(cx.listener(|this, _: &SplitRight, window, cx| {
                this.split_active_terminal(Placement::Right, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SplitDown, window, cx| {
                this.split_active_terminal(Placement::Bottom, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CycleTabColor, _window, cx| {
                this.cycle_active_tab_color(cx);
            }))
            .on_action(cx.listener(|this, _: &CycleTheme, _window, cx| {
                this.cycle_theme(cx);
            }))
            .child(render_workspace_titlebar(&titlebar_state, cx))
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
