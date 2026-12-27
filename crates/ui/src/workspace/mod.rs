//! WindTerm-style 5-region IDE workspace built on `gpui-component`'s [`DockArea`].

pub mod command_palette;
pub mod intelligence_state;
pub mod layout;
pub mod outline_panel;
pub mod panels;
pub mod remote_edit;
pub mod sender_panel;
pub mod session_launcher;
pub mod session_manager;
pub mod sftp_explorer;
pub mod snippets_panel;
pub mod status_bar;
pub mod titlebar;
pub mod transfer_manager;
pub mod transfer_queue;

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use core_types::{
    Bytes, COMMON_SERIAL_BAUD_RATES, ExpectRule, ProtocolKind, RecordingFormat, SerialDataBits,
    SerialFlowControl, SerialParity, SerialStopBits, SessionId, SessionTransport, TabColor,
    TerminalSize, ZmodemProgress, new_session_id,
};
use gpui_kit::assets::IconName;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EntityId, Global, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, WeakEntity, Window,
    component::{
        ActiveTheme as _, Disableable as _, Placement, Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::{DockArea, DockEvent, DockPlacement, DockSkin, InsertTarget, PanelId, PanelStyle},
        input::Input,
        menu::{DropdownMenu as _, PopupMenuItem},
        switch::Switch,
    },
    div, px,
};
use protocol::{SerialTransport, SessionEventReceiver, SshTransport, TelnetTransport};
use term_engine::{HighlightEngine, SessionRecorder, default_recording_path};
use vault::VaultStore;

pub use self::command_palette::{
    CommandPaletteOverlay, ImportSource, PaletteEntry, PaletteEntryKind, PaletteMode,
    RecordingAction, fuzzy_match_score, rank_palette_entries,
};
use self::command_palette::{
    build_command_and_theme_entries, build_open_tab_entries, build_session_entries,
};
use self::intelligence_state::{WorkspaceIntelligence, WorkspaceIntelligenceHandle};
use self::layout::{
    DOCK_AREA_ID, WORKSPACE_LAYOUT_VERSION, WorkspaceLayoutStore, default_config_dir,
    default_dock_area_state,
};
use self::panels::{
    RetryTarget, TAB_COLOR_BLUE, TerminalPanel, TerminalPanelEvent, into_dock_panel,
    next_available_local_shell_title, next_tab_color, register_workspace_panels, tab_color_to_hsla,
};
use self::remote_edit::{RemoteEditManager, WorkspaceRemoteEditHandle};
use self::sender_panel::{BroadcastTargetInfo, SendTarget, resolve_broadcast_targets};
use self::session_launcher::{
    LaunchError, default_vault_path, resolve_expect_rules, resolve_serial_launch_plan,
    resolve_ssh_launch_plan, resolve_telnet_launch_plan,
};
use self::session_manager::{
    AuthKind, SessionEditorView, SessionManagerPanel, VaultIdleLockMonitor, WorkspaceVaultHandle,
    format_session_subtitle,
};
use self::sftp_explorer::{ActiveSftpContext, WorkspaceSftpHandle};
use self::status_bar::{RemoteMetricsSummary, StatusBarSnapshot, render_status_bar};
use self::titlebar::{TitleBarState, render_workspace_titlebar};
use self::transfer_manager::{TransferManager, WorkspaceTransferHandle};
pub use crate::keybindings::{
    CloseActiveTab, CycleTabColor, CycleTheme, FocusSessionSearch, LockVault, NewLocalTab,
    OpenCommandPalette, OpenKeybindings, OpenSettings, ResetLayout, SplitDown, SplitRight,
    ToggleBottomDock, ToggleLeftDock, ToggleRightDock, ToggleShellHighlight,
};
use crate::keybindings::{CommandId, KeybindingStore, active_keybindings, bind_workspace_keys};
use crate::terminal_view::tokio_handle;
use crate::theme::{
    AppSettings, AppSettingsStore, RADIUS_INPUT, RADIUS_MODAL, TerminalDisplaySettings, ThemeId,
    apply_theme,
};

const LAYOUT_SAVE_DEBOUNCE: Duration = Duration::from_millis(250);
const STATUS_POLL_INTERVAL: Duration = Duration::from_millis(500);

type TransportConnectHandle =
    tokio::task::JoinHandle<Result<(Arc<dyn SessionTransport>, SessionEventReceiver), String>>;
type StatusBarSignature = (
    Option<SessionId>,
    u64,
    Option<String>,
    usize,
    usize,
    Option<RecordingFormat>,
    Option<(String, u64)>,
);

/// GPUI global providing shared read/write access to the terminal [`HighlightEngine`].
pub(crate) struct WorkspaceHighlightHandle {
    pub engine: Arc<RwLock<HighlightEngine>>,
}

impl Global for WorkspaceHighlightHandle {}

/// Main IDE workspace view coordinating integrated [`TitleBar`], 5-region [`DockArea`], and status bar.
pub struct WorkspaceView {
    dock_area: Entity<DockArea>,
    _dock_skin: Rc<DockSkin>,
    layout_store: WorkspaceLayoutStore,
    settings_store: AppSettingsStore,
    keybinding_store: KeybindingStore,
    vault: Result<Arc<VaultStore>, String>,
    vault_idle_lock: Arc<VaultIdleLockMonitor>,
    sftp_ctx: Arc<ActiveSftpContext>,
    transfer_manager: Arc<TransferManager>,
    _remote_edit_manager: Arc<RemoteEditManager>,
    intelligence: Arc<WorkspaceIntelligence>,
    highlight_engine: Arc<RwLock<HighlightEngine>>,
    active_theme: ThemeId,
    palette: Option<Entity<CommandPaletteOverlay>>,
    subscribed_terminals: HashSet<EntityId>,
    pending_vault_connect: Option<(WeakEntity<TerminalPanel>, SessionId)>,
    _subscriptions: Vec<Subscription>,
    save_task: Option<Task<()>>,
    _status_poll_task: Task<()>,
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
        cx.set_global(TerminalDisplaySettings {
            show_line_numbers: settings.show_line_numbers,
        });

        let keybinding_store = KeybindingStore::default_location();
        let keybindings = keybinding_store.load_or_default();
        bind_workspace_keys(&keybindings, cx);

        let (vault, vault_idle_lock) = match cx
            .try_global::<WorkspaceVaultHandle>()
            .filter(|handle| handle.store.is_ok())
        {
            Some(handle) => (handle.store.clone(), Arc::clone(&handle.idle_lock)),
            None => (
                VaultStore::open(default_vault_path())
                    .map(Arc::new)
                    .map_err(|err| format!("Failed to open session vault: {err}")),
                Arc::new(VaultIdleLockMonitor::new(settings.vault_auto_lock_secs)),
            ),
        };
        vault_idle_lock.set_timeout_secs(settings.vault_auto_lock_secs);
        let sftp_ctx = ActiveSftpContext::new();
        sftp_ctx.configure_settings(settings.sftp_follow_cwd, settings_store.clone());
        let transfer_manager = TransferManager::with_default_runtime();
        let remote_edit_manager = RemoteEditManager::with_default_runtime();
        let intelligence = match cx.try_global::<WorkspaceIntelligenceHandle>() {
            Some(handle) => Arc::clone(&handle.state),
            None => {
                let intel = WorkspaceIntelligence::new(settings.autocomplete_enabled);
                intel.configure_settings(settings.autocomplete_enabled, settings_store.clone());
                intel
            }
        };
        let highlight_engine = match cx.try_global::<WorkspaceHighlightHandle>() {
            Some(handle) => Arc::clone(&handle.engine),
            None => {
                let mut hl = HighlightEngine::with_defaults();
                hl.set_enabled(settings.keyword_highlighting_enabled);
                Arc::new(RwLock::new(hl))
            }
        };
        let workspace_weak = cx.entity().downgrade();
        cx.set_global(WorkspaceVaultHandle {
            store: vault.clone(),
            workspace: workspace_weak.clone(),
            idle_lock: Arc::clone(&vault_idle_lock),
        });
        cx.set_global(WorkspaceSftpHandle {
            ctx: Arc::clone(&sftp_ctx),
        });
        cx.set_global(WorkspaceTransferHandle {
            manager: Arc::clone(&transfer_manager),
        });
        cx.set_global(WorkspaceRemoteEditHandle {
            manager: Arc::clone(&remote_edit_manager),
        });
        cx.set_global(WorkspaceIntelligenceHandle {
            state: Arc::clone(&intelligence),
            workspace: workspace_weak,
        });
        cx.set_global(WorkspaceHighlightHandle {
            engine: Arc::clone(&highlight_engine),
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
            let panel =
                cx.new(|cx| TerminalPanel::spawn_local(Some("Local Shell 1".to_owned()), cx));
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

        let status_poll_task = cx.spawn(async move |this, cx| {
            let mut last_sig: Option<StatusBarSignature> = None;
            loop {
                cx.background_executor().timer(STATUS_POLL_INTERVAL).await;
                let keep_going = cx.update(|cx| {
                    let Some(ws) = this.upgrade() else {
                        return false;
                    };
                    ws.update(cx, |ws, cx| {
                        if let Ok(store) = &ws.vault {
                            ws.vault_idle_lock.check_and_lock(store);
                        }
                        let sig = ws.status_bar_signature(cx);
                        if last_sig.as_ref() != Some(&sig) {
                            last_sig = Some(sig);
                            cx.notify();
                        }
                    });
                    true
                });
                if !keep_going {
                    break;
                }
            }
        });

        let mut view = Self {
            dock_area,
            _dock_skin: dock_skin,
            layout_store,
            settings_store,
            keybinding_store,
            vault,
            vault_idle_lock,
            sftp_ctx,
            transfer_manager,
            _remote_edit_manager: remote_edit_manager,
            intelligence,
            highlight_engine,
            active_theme,
            palette: None,
            subscribed_terminals: HashSet::new(),
            pending_vault_connect: None,
            _subscriptions: vec![sub],
            save_task: None,
            _status_poll_task: status_poll_task,
        };
        view.subscribe_all_center_terminals(window, cx);
        view.focus_active_terminal(window, cx);
        view.sync_active_sftp(cx);
        view
    }

    fn subscribe_terminal_panel(
        &mut self,
        panel: &Entity<TerminalPanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.subscribed_terminals.insert(panel.entity_id()) {
            return;
        }
        let sub = cx.subscribe_in(
            panel,
            window,
            |this, panel, event: &TerminalPanelEvent, window, cx| match event {
                TerminalPanelEvent::RetryRequested => {
                    this.retry_terminal_panel(panel.clone(), window, cx);
                }
                TerminalPanelEvent::DuplicateRequested => {
                    match panel.read(cx).retry_target().cloned() {
                        Some(RetryTarget::SavedSession(profile_id)) => {
                            let _ = this.launch_session(profile_id, window, cx);
                        }
                        Some(RetryTarget::LocalPty) | None => {
                            this.new_local_terminal(window, cx);
                        }
                    }
                }
                TerminalPanelEvent::EditSessionRequested(session_id) => {
                    this.open_session_editor_for(*session_id, window, cx);
                }
            },
        );
        self._subscriptions.push(sub);
    }

    fn subscribe_all_center_terminals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for panel in self.center_terminals(cx) {
            self.subscribe_terminal_panel(&panel, window, cx);
        }
    }

    fn next_local_shell_title(&self, cx: &App) -> String {
        let titles: Vec<String> = self
            .center_terminals(cx)
            .into_iter()
            .map(|p| p.read(cx).title_text().to_string())
            .collect();
        next_available_local_shell_title(&titles)
    }

    /// Spawn a new live local PTY [`TerminalPanel`] tab in the Center dock and focus it.
    pub fn new_local_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.next_local_shell_title(cx);
        let panel = cx.new(|cx| TerminalPanel::spawn_local(Some(title), cx));
        self.subscribe_terminal_panel(&panel, window, cx);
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
        self.vault_idle_lock.record_activity();
        let store = self.vault.as_ref().map_err(Clone::clone)?;
        let profile = store
            .get_session(session_id)
            .map_err(|err| format!("Failed to read session: {err}"))?
            .ok_or_else(|| format!("Session {session_id} no longer exists."))?;
        let subtitle = Some(format_session_subtitle(&profile));

        match profile.protocol {
            ProtocolKind::LocalPty => {
                let expect_rules =
                    resolve_expect_rules(store, &profile).map_err(|err| err.to_string())?;
                let panel = cx.new(|cx| {
                    TerminalPanel::spawn_local_for_session_with_expect(
                        new_session_id(),
                        Some(profile.name),
                        profile.tab_color,
                        expect_rules,
                        cx,
                    )
                    .with_saved_session_metadata(profile.id, subtitle)
                });
                self.subscribe_terminal_panel(&panel, window, cx);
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
                    TerminalPanel::connecting_saved_session(
                        plan.session_id,
                        plan.title.clone(),
                        plan.tab_color,
                        subtitle,
                        status_detail,
                        cx,
                    )
                });
                self.subscribe_terminal_panel(&panel, window, cx);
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

                self.attach_async_transport(
                    panel_weak,
                    join_handle,
                    plan.expect_rules,
                    "SSH",
                    window,
                    cx,
                );
                Ok(())
            }
            ProtocolKind::Serial => {
                let plan =
                    resolve_serial_launch_plan(store, session_id).map_err(|err| err.to_string())?;
                let status_detail = format!(
                    "Opening serial port {} ({})...",
                    plan.config.port_name,
                    plan.config.summary()
                );
                let panel = cx.new(|cx| {
                    TerminalPanel::connecting_saved_session(
                        plan.session_id,
                        plan.title.clone(),
                        plan.tab_color,
                        subtitle,
                        status_detail,
                        cx,
                    )
                });
                self.subscribe_terminal_panel(&panel, window, cx);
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

                let join_handle = tokio_handle().spawn_blocking(move || {
                    let (transport, events) =
                        SerialTransport::open(plan.config).map_err(|err| err.to_string())?;
                    Ok::<_, String>((Arc::new(transport) as Arc<dyn SessionTransport>, events))
                });

                self.attach_async_transport(
                    panel_weak,
                    join_handle,
                    plan.expect_rules,
                    "Serial",
                    window,
                    cx,
                );
                Ok(())
            }
            ProtocolKind::Telnet => {
                let plan =
                    resolve_telnet_launch_plan(store, session_id).map_err(|err| err.to_string())?;
                let status_detail = format!(
                    "Connecting to telnet://{}:{}...",
                    plan.config.host, plan.config.port
                );
                let panel = cx.new(|cx| {
                    TerminalPanel::connecting_saved_session(
                        plan.session_id,
                        plan.title.clone(),
                        plan.tab_color,
                        subtitle,
                        status_detail,
                        cx,
                    )
                });
                self.subscribe_terminal_panel(&panel, window, cx);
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
                        TelnetTransport::connect(plan.config, TerminalSize::default())
                            .await
                            .map_err(|err| err.to_string())?;
                    Ok::<_, String>((Arc::new(transport) as Arc<dyn SessionTransport>, events))
                });

                self.attach_async_transport(
                    panel_weak,
                    join_handle,
                    plan.expect_rules,
                    "Telnet",
                    window,
                    cx,
                );
                Ok(())
            }
        }
    }

    /// Reconnect or retry an existing [`TerminalPanel`] tab in-place without opening a duplicate tab.
    pub fn retry_terminal_panel(
        &mut self,
        panel: Entity<TerminalPanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = panel.read(cx).retry_target().cloned() else {
            return;
        };

        match target {
            RetryTarget::LocalPty => {
                panel.update(cx, |p, cx| {
                    p.attach_local_pty(None, None, Vec::new(), window, cx);
                });
                cx.notify();
            }
            RetryTarget::SavedSession(session_id) => {
                self.vault_idle_lock.record_activity();
                let store = match &self.vault {
                    Ok(store) => store,
                    Err(err) => {
                        let msg = err.clone();
                        panel.update(cx, |p, cx| p.set_connection_error(msg, cx));
                        return;
                    }
                };

                let profile = match store.get_session(session_id) {
                    Ok(Some(profile)) => profile,
                    Ok(None) => {
                        panel.update(cx, |p, cx| {
                            p.set_connection_error(
                                format!("Session {session_id} no longer exists in Vault."),
                                cx,
                            );
                        });
                        return;
                    }
                    Err(err) => {
                        panel.update(cx, |p, cx| {
                            p.set_connection_error(format!("Failed to read session: {err}"), cx);
                        });
                        return;
                    }
                };
                let subtitle = Some(format_session_subtitle(&profile));

                match profile.protocol {
                    ProtocolKind::LocalPty => match resolve_expect_rules(store, &profile) {
                        Ok(expect_rules) => {
                            panel.update(cx, |p, cx| {
                                p.attach_local_pty(
                                    Some(profile.name),
                                    Some(profile.tab_color),
                                    expect_rules,
                                    window,
                                    cx,
                                );
                            });
                        }
                        Err(LaunchError::VaultLocked) => {
                            self.prompt_unlock_for_pending_connect(&panel, session_id, window, cx);
                        }
                        Err(err) => {
                            panel.update(cx, |p, cx| p.set_connection_error(err.to_string(), cx));
                        }
                    },
                    ProtocolKind::Ssh => match resolve_ssh_launch_plan(store, session_id) {
                        Ok(plan) => {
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
                            panel.update(cx, |p, cx| {
                                p.set_connecting(
                                    Some(plan.title.clone()),
                                    Some(plan.tab_color),
                                    Some(subtitle),
                                    status_detail,
                                    cx,
                                );
                            });
                            let panel_weak = panel.downgrade();
                            let join_handle = tokio_handle().spawn(async move {
                                let (transport, events) = SshTransport::connect_via_jump_chain(
                                    plan.jump_hops,
                                    plan.target,
                                )
                                .await
                                .map_err(|err| err.to_string())?;
                                for rule in plan.port_forwards {
                                    if let Err(err) = transport.start_port_forward(rule).await {
                                        let _ = transport.close().await;
                                        return Err(format!("Port forward setup failed: {err}"));
                                    }
                                }
                                Ok::<_, String>((
                                    Arc::new(transport) as Arc<dyn SessionTransport>,
                                    events,
                                ))
                            });
                            self.attach_async_transport(
                                panel_weak,
                                join_handle,
                                plan.expect_rules,
                                "SSH",
                                window,
                                cx,
                            );
                        }
                        Err(LaunchError::VaultLocked) => {
                            self.prompt_unlock_for_pending_connect(&panel, session_id, window, cx);
                        }
                        Err(err) => {
                            panel.update(cx, |p, cx| p.set_connection_error(err.to_string(), cx));
                        }
                    },
                    ProtocolKind::Serial => match resolve_serial_launch_plan(store, session_id) {
                        Ok(plan) => {
                            let status_detail = format!(
                                "Opening serial port {} ({})...",
                                plan.config.port_name,
                                plan.config.summary()
                            );
                            panel.update(cx, |p, cx| {
                                p.set_connecting(
                                    Some(plan.title.clone()),
                                    Some(plan.tab_color),
                                    Some(subtitle),
                                    status_detail,
                                    cx,
                                );
                            });
                            let panel_weak = panel.downgrade();
                            let join_handle = tokio_handle().spawn_blocking(move || {
                                let (transport, events) = SerialTransport::open(plan.config)
                                    .map_err(|err| err.to_string())?;
                                Ok::<_, String>((
                                    Arc::new(transport) as Arc<dyn SessionTransport>,
                                    events,
                                ))
                            });
                            self.attach_async_transport(
                                panel_weak,
                                join_handle,
                                plan.expect_rules,
                                "Serial",
                                window,
                                cx,
                            );
                        }
                        Err(LaunchError::VaultLocked) => {
                            self.prompt_unlock_for_pending_connect(&panel, session_id, window, cx);
                        }
                        Err(err) => {
                            panel.update(cx, |p, cx| p.set_connection_error(err.to_string(), cx));
                        }
                    },
                    ProtocolKind::Telnet => match resolve_telnet_launch_plan(store, session_id) {
                        Ok(plan) => {
                            let status_detail = format!(
                                "Connecting to telnet://{}:{}...",
                                plan.config.host, plan.config.port
                            );
                            panel.update(cx, |p, cx| {
                                p.set_connecting(
                                    Some(plan.title.clone()),
                                    Some(plan.tab_color),
                                    Some(subtitle),
                                    status_detail,
                                    cx,
                                );
                            });
                            let panel_weak = panel.downgrade();
                            let join_handle = tokio_handle().spawn(async move {
                                let (transport, events) =
                                    TelnetTransport::connect(plan.config, TerminalSize::default())
                                        .await
                                        .map_err(|err| err.to_string())?;
                                Ok::<_, String>((
                                    Arc::new(transport) as Arc<dyn SessionTransport>,
                                    events,
                                ))
                            });
                            self.attach_async_transport(
                                panel_weak,
                                join_handle,
                                plan.expect_rules,
                                "Telnet",
                                window,
                                cx,
                            );
                        }
                        Err(LaunchError::VaultLocked) => {
                            self.prompt_unlock_for_pending_connect(&panel, session_id, window, cx);
                        }
                        Err(err) => {
                            panel.update(cx, |p, cx| p.set_connection_error(err.to_string(), cx));
                        }
                    },
                }
                cx.notify();
            }
        }
    }

    fn prompt_unlock_for_pending_connect(
        &mut self,
        panel: &Entity<TerminalPanel>,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_vault_connect = Some((panel.downgrade(), session_id));
        panel.update(cx, |p, cx| {
            p.set_disconnected_note(
                "Vault is locked — unlock Vault in the Sessions sidebar to connect.",
                cx,
            );
        });
        if !self.dock_area.read(cx).is_dock_open(DockPlacement::Left) {
            self.dock_area.update(cx, |area, cx| {
                area.toggle_dock(DockPlacement::Left, window, cx);
            });
        }
        if let Some(session_panel) = self.session_manager_entity(cx) {
            let pid = PanelId::from(session_panel.entity_id());
            self.dock_area.update(cx, |area, cx| {
                area.select_panel(pid, window, cx);
            });
            session_panel.update(cx, |sm, cx| sm.open_vault_drawer_action(window, cx));
        }
        cx.notify();
    }

    /// Resume connecting a restored/errored terminal tab after the user unlocks the Vault.
    pub fn resume_pending_vault_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((panel_weak, _session_id)) = self.pending_vault_connect.take()
            && let Some(panel) = panel_weak.upgrade()
            && !panel.read(cx).is_closed()
        {
            self.retry_terminal_panel(panel, window, cx);
        }
    }

    /// Open the Session Manager edit modal for `session_id` (triggered from failed/disconnected tabs).
    pub fn open_session_editor_for(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(session_panel) = self.session_manager_entity(cx) {
            session_panel.update(cx, |sm, cx| {
                sm.open_session_editor_by_id(session_id, window, cx);
            });
        }
    }

    fn attach_async_transport(
        &self,
        panel_weak: gpui_kit::WeakEntity<TerminalPanel>,
        join_handle: TransportConnectHandle,
        expect_rules: Vec<ExpectRule>,
        protocol_label: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |_this, cx| match join_handle.await {
            Ok(Ok((transport, events))) => {
                let mut close_transport: Option<Arc<dyn SessionTransport>> = None;
                let _ = cx.update(|window, cx| {
                    if let Some(panel) = panel_weak.upgrade() {
                        if panel.read(cx).is_closed() {
                            close_transport = Some(transport);
                        } else {
                            panel.update(cx, |panel, cx| {
                                panel.attach_connected_session_with_expect(
                                    transport,
                                    events,
                                    expect_rules,
                                    window,
                                    cx,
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
                                format!("{protocol_label} connection task panicked: {join_err}"),
                                cx,
                            );
                        });
                    }
                });
            }
        })
        .detach();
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

        let title = self.next_local_shell_title(cx);
        let new_panel = cx.new(|cx| TerminalPanel::spawn_local(Some(title), cx));
        self.subscribe_terminal_panel(&new_panel, window, cx);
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
        let existing = self.settings_store.load_or_default();
        let show_line_numbers = cx
            .try_global::<TerminalDisplaySettings>()
            .map(|s| s.show_line_numbers)
            .unwrap_or(existing.show_line_numbers);
        let _ = self.settings_store.save(&AppSettings {
            theme: theme_id,
            sftp_follow_cwd: self.sftp_ctx.follow_cwd(),
            autocomplete_enabled: self.intelligence.autocomplete_enabled(),
            keyword_highlighting_enabled: self.keyword_highlighting_enabled(),
            show_line_numbers,
            vault_auto_lock_secs: existing.vault_auto_lock_secs,
        });
        cx.notify();
    }

    /// Update the persisted shell line-number gutter display setting and repaint terminals.
    pub fn set_show_line_numbers(&mut self, enabled: bool, cx: &mut Context<Self>) {
        cx.set_global(TerminalDisplaySettings {
            show_line_numbers: enabled,
        });
        let mut settings = self.settings_store.load_or_default();
        settings.show_line_numbers = enabled;
        let _ = self.settings_store.save(&settings);
        cx.refresh_windows();
        cx.notify();
    }

    /// Return whether autocomplete suggestions are currently enabled.
    pub fn autocomplete_enabled(&self) -> bool {
        self.intelligence.autocomplete_enabled()
    }

    /// Return whether SFTP Explorer auto-follows terminal CWD changes.
    pub fn sftp_follow_cwd(&self) -> bool {
        self.sftp_ctx.follow_cwd()
    }

    /// Update the persisted SFTP follow-CWD toggle.
    pub fn set_sftp_follow_cwd(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.sftp_ctx.set_follow_cwd(enabled);
        cx.notify();
    }

    /// Toggle the ephemeral per-shell highlight bar on the active terminal tab.
    pub fn toggle_active_shell_highlight_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(panel) = self.active_terminal_entity(cx) {
            panel.update(cx, |p, cx| p.toggle_shell_highlight_bar(window, cx));
            cx.notify();
        }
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
        self.subscribe_all_center_terminals(window, cx);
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

    fn session_manager_entity(&self, cx: &App) -> Option<Entity<SessionManagerPanel>> {
        let area = self.dock_area.read(cx);
        area.layout(DockPlacement::Left).and_then(|tree| {
            tree.panels().find_map(|pid| {
                area.panel(pid)
                    .and_then(|pv| pv.view().downcast::<SessionManagerPanel>().ok())
            })
        })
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

    fn status_bar_signature(&self, cx: &App) -> StatusBarSignature {
        let active = self.active_terminal_entity(cx);
        let (sid, metrics_gen, cwd, shell_hl_count, rec_fmt, zm) = match active {
            Some(panel) => {
                let p = panel.read(cx);
                let zm_key = p
                    .zmodem_progress(cx)
                    .map(|z| (z.file_name, z.bytes_transferred));
                (
                    Some(p.session_id()),
                    p.remote_metrics_generation(),
                    p.working_dir(cx),
                    p.session_highlight_count(cx),
                    p.recording_format(cx),
                    zm_key,
                )
            }
            None => (None, 0, None, 0, None, None),
        };
        (
            sid,
            metrics_gen,
            cwd,
            shell_hl_count,
            self.transfer_manager.active_count(),
            rec_fmt,
            zm,
        )
    }

    /// Start recording the active terminal session off the GPUI main thread.
    pub fn start_active_recording(&mut self, format: RecordingFormat, cx: &mut Context<Self>) {
        let Some(panel) = self.active_terminal_entity(cx) else {
            return;
        };
        let (title, cols, rows) = {
            let p = panel.read(cx);
            let (cols, rows) = p.grid_size(cx).unwrap_or((80, 24));
            (p.title_text().to_string(), cols as u16, rows as u16)
        };
        let path = default_recording_path(&default_config_dir().join("recordings"), &title, format);
        let panel_weak = panel.downgrade();

        cx.spawn(async move |this, cx| {
            let title_clone = title.clone();
            let res = tokio_handle()
                .spawn_blocking(move || {
                    SessionRecorder::start(path, format, cols, rows, Some(title_clone))
                })
                .await;
            if let Ok(Ok(recorder)) = res {
                let rec = Arc::new(recorder);
                let mut replaced = None;
                cx.update(|cx| {
                    if let Some(panel) = panel_weak.upgrade() {
                        replaced = panel.read(cx).set_recorder(Some(rec), cx);
                    }
                    let _ = this.update(cx, |_, cx| cx.notify());
                });
                if let Some(old_rec) = replaced {
                    tokio_handle().spawn_blocking(move || {
                        let _ = old_rec.finish();
                    });
                }
            }
        })
        .detach();
    }

    /// Stop recording the active terminal session and flush buffered data off the main thread.
    pub fn stop_active_recording(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = self.active_terminal_entity(cx) else {
            return;
        };
        if let Some(rec) = panel.read(cx).set_recorder(None, cx) {
            tokio_handle().spawn_blocking(move || {
                let _ = rec.finish();
            });
        }
        cx.notify();
    }

    /// Toggle recording on the active terminal tab (starts `AsciinemaV2` when idle).
    pub fn toggle_active_recording(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = self.active_terminal_entity(cx) else {
            return;
        };
        if panel.read(cx).recording_format(cx).is_some() {
            self.stop_active_recording(cx);
        } else {
            self.start_active_recording(RecordingFormat::AsciinemaV2, cx);
        }
    }

    /// Cancel any active Zmodem transfer on the active terminal tab (`CAN×5`).
    pub fn cancel_active_zmodem(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = self.active_terminal_entity(cx) {
            panel.read(cx).cancel_zmodem(cx);
            cx.notify();
        }
    }

    /// Return `(title, osc7_working_dir)` for the active center terminal tab, if present.
    pub fn active_terminal_context(&self, cx: &App) -> Option<(String, Option<String>)> {
        let panel = self.active_terminal_entity(cx)?;
        let p = panel.read(cx);
        Some((p.title_text().to_string(), p.working_dir(cx)))
    }

    /// Return `(session_id, title, engine)` for the active center terminal tab, if live.
    pub fn active_terminal_engine(
        &self,
        cx: &App,
    ) -> Option<(SessionId, String, Arc<term_engine::TerminalEngine>)> {
        let panel = self.active_terminal_entity(cx)?;
        let p = panel.read(cx);
        let engine = p.engine(cx)?;
        Some((p.session_id(), p.title_text().to_string(), engine))
    }

    /// Jump the active terminal viewport to `block_id` (auto-unfolding if needed) and focus it.
    pub fn jump_active_terminal_to_block(
        &mut self,
        block_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(panel) = self.active_terminal_entity(cx) else {
            return false;
        };
        let (engine, fh) = {
            let p = panel.read(cx);
            (p.engine(cx), p.terminal_focus_handle(cx))
        };
        let Some(engine) = engine else {
            return false;
        };
        let jumped = engine.jump_to_block(block_id);
        if jumped {
            if let Some(fh) = fh {
                window.focus(&fh, cx);
            }
            cx.notify();
        }
        jumped
    }

    /// Toggle output folding for `block_id` in the active center terminal tab.
    pub fn toggle_active_terminal_fold_block(
        &mut self,
        block_id: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((_, _, engine)) = self.active_terminal_engine(cx) else {
            return false;
        };
        let changed = engine.toggle_fold_block(block_id);
        if changed {
            cx.notify();
        }
        changed
    }

    /// Fold or unfold all foldable `OSC 133` command blocks in the active terminal tab.
    pub fn set_active_terminal_all_folded(
        &mut self,
        folded: bool,
        cx: &mut Context<Self>,
    ) -> usize {
        let Some((_, _, engine)) = self.active_terminal_engine(cx) else {
            return 0;
        };
        let changed = engine.set_all_blocks_folded(folded);
        if changed > 0 {
            cx.notify();
        }
        changed
    }

    /// Return whether viewport Regex keyword highlighting is currently enabled.
    pub fn keyword_highlighting_enabled(&self) -> bool {
        self.highlight_engine
            .read()
            .map(|hl| hl.is_enabled())
            .unwrap_or(true)
    }

    /// Toggle viewport Regex keyword highlighting and persist to `settings.json`.
    pub fn toggle_keyword_highlighting(&mut self, cx: &mut Context<Self>) -> bool {
        let next = self
            .highlight_engine
            .write()
            .expect("highlight write lock")
            .toggle_enabled();
        let mut settings = self.settings_store.load_or_default();
        settings.keyword_highlighting_enabled = next;
        let _ = self.settings_store.save(&settings);
        cx.refresh_windows();
        cx.notify();
        next
    }

    /// Count connected broadcast targets across `CurrentTab`, `SameGroup`, and `AllTabs`.
    pub fn broadcast_target_counts(&self, cx: &App) -> (usize, usize, usize, Option<TabColor>) {
        let panels = self.center_terminals(cx);
        let tabs: Vec<BroadcastTargetInfo> = panels
            .iter()
            .map(|panel| {
                let p = panel.read(cx);
                BroadcastTargetInfo {
                    session_id: p.session_id(),
                    tab_color: p.tab_color(),
                    is_active: p.is_active(),
                    is_connected: p.transport(cx).is_some(),
                }
            })
            .collect();
        let active_color = tabs
            .iter()
            .find(|t| t.is_active)
            .or_else(|| tabs.first())
            .and_then(|t| t.tab_color);
        (
            resolve_broadcast_targets(&tabs, SendTarget::CurrentTab).len(),
            resolve_broadcast_targets(&tabs, SendTarget::SameGroup).len(),
            resolve_broadcast_targets(&tabs, SendTarget::AllTabs).len(),
            active_color,
        )
    }

    /// Dispatch raw command `bytes` to all connected tabs matching `target`, returning count sent.
    pub fn broadcast_input(
        &mut self,
        target: SendTarget,
        bytes: Vec<u8>,
        cx: &mut Context<Self>,
    ) -> usize {
        if bytes.is_empty() {
            return 0;
        }
        let panels = self.center_terminals(cx);
        let tabs: Vec<BroadcastTargetInfo> = panels
            .iter()
            .map(|panel| {
                let p = panel.read(cx);
                BroadcastTargetInfo {
                    session_id: p.session_id(),
                    tab_color: p.tab_color(),
                    is_active: p.is_active(),
                    is_connected: p.transport(cx).is_some(),
                }
            })
            .collect();

        let target_ids = resolve_broadcast_targets(&tabs, target);
        let payload = Bytes::from(bytes);
        let mut sent = 0usize;

        for panel in panels {
            let sid = panel.read(cx).session_id();
            if !target_ids.contains(&sid) {
                continue;
            }
            let (transport, engine) = {
                let p = panel.read(cx);
                (p.transport(cx), p.engine(cx))
            };
            let Some(transport) = transport else {
                continue;
            };
            if let Some(engine) = engine {
                engine.scroll_to_bottom();
            }
            let chunk = payload.clone();
            tokio_handle().spawn(async move {
                let _ = transport.send_input(chunk).await;
            });
            sent += 1;
        }
        if sent > 0 {
            cx.notify();
        }
        sent
    }

    /// Dispatch `command` (optionally executing with `\r`) into the active center terminal tab.
    pub fn dispatch_command_to_active_terminal(
        &mut self,
        command: &str,
        execute: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(String, Option<String>), String> {
        let Some(panel) = self.active_terminal_entity(cx) else {
            return Err("No active terminal tab available.".to_owned());
        };
        let (title, cwd, fh) = {
            let p = panel.read(cx);
            (
                p.title_text().to_string(),
                p.working_dir(cx),
                p.terminal_focus_handle(cx),
            )
        };
        panel.update(cx, |p, cx| p.inject_command(command, execute, cx))?;
        if let Some(fh) = fh {
            window.focus(&fh, cx);
        }
        Ok((title, cwd))
    }

    /// Toggle terminal autocomplete & ghost-text suggestions and persist via `AppSettingsStore`.
    pub fn toggle_autocomplete(&mut self, cx: &mut Context<Self>) {
        let next = !self.intelligence.autocomplete_enabled();
        self.intelligence.set_autocomplete_enabled(next);
        cx.notify();
    }

    fn focus_active_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.active_terminal_entity(cx)
            && let Some(fh) = panel.read(cx).terminal_focus_handle(cx)
        {
            window.focus(&fh, cx);
        }
    }

    fn sync_active_sftp(&self, cx: &App) {
        let Some(panel) = self.active_terminal_entity(cx) else {
            return;
        };
        let p = panel.read(cx);
        if let Some(engine) = p.engine(cx) {
            self.sftp_ctx.set_session_engine(p.session_id(), engine);
        }
        if let Some(transport) = p.transport(cx) {
            self.sftp_ctx
                .set_active_session(p.session_id(), p.title_text().to_string(), transport);
        } else {
            self.sftp_ctx
                .set_connecting_session(p.session_id(), p.title_text().to_string());
        }
    }

    /// Close the currently active terminal tab and move focus to the next remaining terminal.
    pub fn close_active_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_panel) = self.active_terminal_entity(cx) else {
            return;
        };
        self.dock_area.update(cx, |area, cx| {
            area.remove_panel(active_panel, window, cx);
        });
        self.focus_active_terminal(window, cx);
        cx.notify();
    }

    /// Select and focus an open center [`TerminalPanel`] matching `session_id`.
    pub fn activate_terminal_tab(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self
            .center_terminals(cx)
            .into_iter()
            .find(|panel| panel.read(cx).session_id() == session_id);
        let Some(panel) = target else {
            return;
        };
        let pid = PanelId::from(panel.entity_id());
        self.dock_area.update(cx, |area, cx| {
            area.select_panel(pid, window, cx);
        });
        if let Some(fh) = panel.read(cx).terminal_focus_handle(cx) {
            window.focus(&fh, cx);
        }
        cx.notify();
    }

    /// Reveal the Left dock (`Sessions`), select `SessionManagerPanel`, and focus its search input.
    pub fn focus_session_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dock_area.read(cx).is_dock_open(DockPlacement::Left) {
            self.dock_area.update(cx, |area, cx| {
                area.toggle_dock(DockPlacement::Left, window, cx);
            });
        }

        let session_panel = {
            let area = self.dock_area.read(cx);
            area.layout(DockPlacement::Left).and_then(|tree| {
                tree.panels().find_map(|pid| {
                    area.panel(pid)
                        .and_then(|pv| pv.view().downcast::<SessionManagerPanel>().ok())
                })
            })
        };

        if let Some(panel) = session_panel {
            let pid = PanelId::from(panel.entity_id());
            self.dock_area.update(cx, |area, cx| {
                area.select_panel(pid, window, cx);
            });
            panel.update(cx, |p, cx| p.focus_search(window, cx));
        }
        cx.notify();
    }

    /// Lock the shared encrypted [`VaultStore`] and refresh any open [`SessionManagerPanel`].
    pub fn lock_vault(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(store) = &self.vault {
            store.lock();
        }
        let session_panel = {
            let area = self.dock_area.read(cx);
            area.layout(DockPlacement::Left).and_then(|tree| {
                tree.panels().find_map(|pid| {
                    area.panel(pid)
                        .and_then(|pv| pv.view().downcast::<SessionManagerPanel>().ok())
                })
            })
        };
        if let Some(panel) = session_panel {
            panel.update(cx, |p, cx| p.lock_vault_action(window, cx));
        }
        cx.notify();
    }

    /// Open (or switch mode / toggle) the Command Palette or Keybindings Editor overlay.
    pub fn open_command_palette(
        &mut self,
        mode: PaletteMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(existing) = &self.palette {
            let current_mode = existing.read(cx).mode();
            if current_mode == mode {
                self.close_command_palette(window, cx);
                return;
            }
            existing.update(cx, |overlay, cx| overlay.switch_mode(mode, window, cx));
            cx.notify();
            return;
        }

        let mut entries = build_command_and_theme_entries(&active_keybindings(cx));
        let open_tabs: Vec<(SessionId, String)> = self
            .center_terminals(cx)
            .into_iter()
            .map(|panel| {
                let p = panel.read(cx);
                (p.session_id(), p.title_text().to_string())
            })
            .collect();
        entries.extend(build_open_tab_entries(&open_tabs));

        if let Ok(store) = &self.vault
            && let Ok(sessions) = store.list_sessions()
        {
            entries.extend(build_session_entries(&sessions));
        }

        let ws_weak = cx.entity().downgrade();
        let store = self.keybinding_store.clone();
        let overlay =
            cx.new(|cx| CommandPaletteOverlay::new(mode, entries, store, ws_weak, window, cx));
        self.palette = Some(overlay);
        cx.notify();
    }

    /// Close the Command Palette overlay and restore focus to the active terminal pane.
    pub fn close_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.take().is_some() {
            self.focus_active_terminal(window, cx);
            cx.notify();
        }
    }

    /// Dispatch a [`CommandId`] triggered via the Command Palette or shortcuts.
    pub fn execute_command(&mut self, cmd: CommandId, window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            CommandId::OpenCommandPalette => {
                self.open_command_palette(PaletteMode::CommandSearch, window, cx);
            }
            CommandId::NewLocalTab => self.new_local_terminal(window, cx),
            CommandId::SplitRight => self.split_active_terminal(Placement::Right, window, cx),
            CommandId::SplitDown => self.split_active_terminal(Placement::Bottom, window, cx),
            CommandId::CloseActiveTab => self.close_active_terminal(window, cx),
            CommandId::ToggleLeftDock => self.toggle_dock(DockPlacement::Left, window, cx),
            CommandId::ToggleRightDock => self.toggle_dock(DockPlacement::Right, window, cx),
            CommandId::ToggleBottomDock => self.toggle_dock(DockPlacement::Bottom, window, cx),
            CommandId::ResetLayout => self.reset_layout(window, cx),
            CommandId::CycleTabColor => self.cycle_active_tab_color(cx),
            CommandId::CycleTheme => self.cycle_theme(cx),
            CommandId::FocusSessionSearch => self.focus_session_search(window, cx),
            CommandId::LockVault => self.lock_vault(window, cx),
            CommandId::OpenSettings => {
                self.open_command_palette(PaletteMode::Settings, window, cx);
            }
            CommandId::OpenKeybindings => {
                self.open_command_palette(PaletteMode::KeybindingsEditor, window, cx);
            }
            CommandId::ToggleShellHighlight => {
                self.toggle_active_shell_highlight_bar(window, cx);
            }
            CommandId::NewWindow => {
                crate::app::open_main_window(cx);
                cx.activate(true);
            }
            CommandId::Quit => cx.quit(),
        }
    }

    /// Execute a selected [`PaletteEntry`] and close the overlay unless opening Keybindings Editor.
    pub fn execute_palette_entry(
        &mut self,
        entry: PaletteEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match entry.kind {
            PaletteEntryKind::Command(CommandId::OpenSettings) => {
                self.open_command_palette(PaletteMode::Settings, window, cx);
            }
            PaletteEntryKind::Command(CommandId::OpenKeybindings) => {
                self.open_command_palette(PaletteMode::KeybindingsEditor, window, cx);
            }
            PaletteEntryKind::Command(cmd) => {
                self.close_command_palette(window, cx);
                self.execute_command(cmd, window, cx);
            }
            PaletteEntryKind::Theme(theme_id) => {
                self.set_theme(theme_id, cx);
                self.close_command_palette(window, cx);
            }
            PaletteEntryKind::Import(source) => {
                self.close_command_palette(window, cx);
                self.trigger_import(source, window, cx);
            }
            PaletteEntryKind::Recording(action) => {
                self.close_command_palette(window, cx);
                match action {
                    RecordingAction::StartAsciinema => {
                        self.start_active_recording(RecordingFormat::AsciinemaV2, cx);
                    }
                    RecordingAction::StartPlainText => {
                        self.start_active_recording(RecordingFormat::PlainText, cx);
                    }
                    RecordingAction::Stop => {
                        self.stop_active_recording(cx);
                    }
                }
            }
            PaletteEntryKind::OpenTab { session_id, .. } => {
                self.close_command_palette(window, cx);
                self.activate_terminal_tab(session_id, window, cx);
            }
            PaletteEntryKind::SavedSession { session_id, .. } => {
                self.close_command_palette(window, cx);
                let _ = self.launch_session(session_id, window, cx);
            }
        }
    }

    /// Reveal the Left dock `Sessions` panel and invoke the requested external session importer.
    pub fn trigger_import(
        &mut self,
        source: ImportSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.dock_area.read(cx).is_dock_open(DockPlacement::Left) {
            self.dock_area.update(cx, |area, cx| {
                area.toggle_dock(DockPlacement::Left, window, cx);
            });
        }

        let session_panel = {
            let area = self.dock_area.read(cx);
            area.layout(DockPlacement::Left).and_then(|tree| {
                tree.panels().find_map(|pid| {
                    area.panel(pid)
                        .and_then(|pv| pv.view().downcast::<SessionManagerPanel>().ok())
                })
            })
        };

        if let Some(panel) = session_panel {
            let pid = PanelId::from(panel.entity_id());
            self.dock_area.update(cx, |area, cx| {
                area.select_panel(pid, window, cx);
            });
            panel.update(cx, |p, cx| match source {
                ImportSource::OpenSsh => p.import_openssh_action(cx),
                ImportSource::Putty => p.prompt_import_putty(cx),
                ImportSource::Xshell => p.prompt_import_xshell(cx),
            });
        }
        cx.notify();
    }
}

fn editor_field(label: &'static str, input: impl IntoElement, muted: Hsla) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(div().text_xs().text_color(muted).child(label))
        .child(input)
}

fn render_session_editor_modal(
    view: &SessionEditorView,
    panel: Entity<SessionManagerPanel>,
    cx: &mut Context<WorkspaceView>,
) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let border = theme.border;
    let elevated = theme.muted;
    let backdrop = Hsla {
        h: 0.0,
        s: 0.0,
        l: 0.0,
        a: 0.72,
    };

    let heading = if view.editing {
        "Edit Session"
    } else {
        "New Session"
    };

    let panel_close = panel.clone();
    let panel_escape = panel.clone();
    let panel_backdrop = panel.clone();
    let panel_save = panel.clone();

    let mut protocol_row = div().flex().flex_row().flex_wrap().gap(px(4.0));
    for (id, label, protocol) in [
        ("session-proto-ssh", "SSH", ProtocolKind::Ssh),
        ("session-proto-local", "Local PTY", ProtocolKind::LocalPty),
        ("session-proto-serial", "Serial", ProtocolKind::Serial),
        ("session-proto-telnet", "Telnet", ProtocolKind::Telnet),
    ] {
        let selected = view.protocol == protocol;
        let panel = panel.clone();
        let mut button = Button::new(id).xsmall();
        button = if selected {
            button.secondary()
        } else {
            button.ghost()
        };
        protocol_row = protocol_row.child(button.label(label).on_click(move |_ev, window, cx| {
            panel.update(cx, |panel, cx| {
                panel.set_session_editor_protocol(protocol, window, cx);
            });
        }));
    }

    let mut auth_row = div().flex().flex_row().gap(px(4.0));
    for (id, label, auth_kind) in [
        ("session-auth-agent", "SSH Agent", AuthKind::Agent),
        ("session-auth-password", "Password", AuthKind::Password),
        ("session-auth-key", "Public Key", AuthKind::PublicKey),
    ] {
        let selected = view.auth_kind == auth_kind;
        let panel = panel.clone();
        let mut button = Button::new(id).xsmall();
        button = if selected {
            button.secondary()
        } else {
            button.ghost()
        };
        auth_row = auth_row.child(button.label(label).on_click(move |_ev, _w, cx| {
            panel.update(cx, |panel, cx| {
                panel.set_session_editor_auth(auth_kind, cx);
            });
        }));
    }

    let mut color_row = div().flex().flex_row().items_center().gap(px(8.0));
    for (idx, (label, color)) in [
        ("None", None),
        ("Prod", Some(TabColor::PROD_RED)),
        ("Staging", Some(TabColor::STAGING_YELLOW)),
        ("Dev", Some(TabColor::DEV_GREEN)),
        ("Blue", Some(TAB_COLOR_BLUE)),
    ]
    .into_iter()
    .enumerate()
    {
        let selected = view.tab_color == color;
        let dot = color.map(tab_color_to_hsla).unwrap_or(muted);
        let panel = panel.clone();
        let mut swatch = Button::new(("session-color-swatch", idx)).xsmall();
        swatch = if selected {
            swatch.secondary()
        } else {
            swatch.ghost()
        };
        color_row = color_row.child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(2.0))
                .child(
                    swatch
                        .tooltip(label)
                        .child(div().size(px(10.0)).rounded_full().bg(dot))
                        .on_click(move |_ev, _w, cx| {
                            panel.update(cx, |panel, cx| {
                                panel.set_session_editor_tab_color(color, cx);
                            });
                        }),
                )
                .child(div().text_xs().text_color(muted).child(label)),
        );
    }

    let jump_panel = panel.clone();
    let jump_hosts = view.jump_hosts.clone();
    let forward_panel = panel.clone();

    let mut card = div()
        .id("session-editor-card")
        .w(px(520.0))
        .max_h(px(760.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .p(px(16.0))
        .rounded(px(RADIUS_MODAL))
        .border_1()
        .border_color(border)
        .bg(elevated)
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(div().text_sm().text_color(theme.foreground).child(heading))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child("Configure the connection and appearance."),
                        ),
                )
                .child(
                    Button::new("session-editor-close")
                        .xsmall()
                        .ghost()
                        .icon(IconName::X)
                        .tooltip("Close")
                        .on_click({
                            let panel = panel_close.clone();
                            move |_ev, window, cx| {
                                panel.update(cx, |panel, cx| {
                                    panel.close_session_editor_modal(window, cx);
                                });
                            }
                        }),
                ),
        );

    let mut body = div()
        .id("session-editor-body")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(editor_field(
            "DISPLAY NAME",
            Input::new(&view.name).xsmall(),
            muted,
        ))
        .child(editor_field(
            "FOLDER",
            Input::new(&view.folder).xsmall(),
            muted,
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(div().text_xs().text_color(muted).child("PROTOCOL"))
                .child(protocol_row),
        );

    match view.protocol {
        ProtocolKind::Ssh => {
            body = body
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(8.0))
                        .child(div().flex_1().min_w_0().child(editor_field(
                            "HOST",
                            Input::new(&view.host).xsmall(),
                            muted,
                        )))
                        .child(div().w(px(96.0)).flex_shrink_0().child(editor_field(
                            "PORT",
                            Input::new(&view.port).xsmall(),
                            muted,
                        ))),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(8.0))
                        .child(div().flex_1().min_w_0().child(editor_field(
                            "USERNAME",
                            Input::new(&view.username).xsmall(),
                            muted,
                        )))
                        .child(div().w(px(120.0)).flex_shrink_0().child(editor_field(
                            "KEEPALIVE (S)",
                            Input::new(&view.keepalive).xsmall(),
                            muted,
                        ))),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(div().text_xs().text_color(muted).child("AUTH"))
                        .child(auth_row),
                );

            if view.is_public_key() {
                let key_panel = panel.clone();
                body = body.child(editor_field(
                    "IDENTITY FILE",
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&view.identity_file).xsmall()),
                        )
                        .child(
                            Button::new("session-editor-browse-key")
                                .xsmall()
                                .secondary()
                                .icon(IconName::FolderOpen)
                                .label("Browse...")
                                .on_click(move |_ev, window, cx| {
                                    key_panel.update(cx, |panel, cx| {
                                        panel.prompt_pick_identity_file(window, cx);
                                    });
                                }),
                        ),
                    muted,
                ));
            }
            if view.auth_kind != AuthKind::Agent {
                body = body.child(editor_field(
                    "PASSWORD / PASSPHRASE",
                    Input::new(&view.secret).xsmall(),
                    muted,
                ));
            }

            body = body.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        Button::new("session-editor-jump")
                            .xsmall()
                            .secondary()
                            .icon(IconName::Network)
                            .label(format!("Jump Host: {}", view.jump_label))
                            .dropdown_menu(move |menu, _window, _cx| {
                                let none_panel = jump_panel.clone();
                                let mut menu = menu.item(PopupMenuItem::new("None").on_click(
                                    move |_ev, _w, cx| {
                                        none_panel.update(cx, |panel, cx| {
                                            panel.set_session_editor_jump(None, cx);
                                        });
                                    },
                                ));
                                for (hop_id, hop_name) in jump_hosts.clone() {
                                    let hop_panel = jump_panel.clone();
                                    menu = menu.item(PopupMenuItem::new(hop_name).on_click(
                                        move |_ev, _w, cx| {
                                            hop_panel.update(cx, |panel, cx| {
                                                panel.set_session_editor_jump(Some(hop_id), cx);
                                            });
                                        },
                                    ));
                                }
                                menu
                            }),
                    )
                    .child(
                        Switch::new("session-editor-forward-agent")
                            .checked(view.forward_agent)
                            .label("Forward Agent")
                            .on_click(move |checked, _w, cx| {
                                forward_panel.update(cx, |panel, cx| {
                                    panel.set_session_editor_forward_agent(*checked, cx);
                                });
                            }),
                    ),
            );
        }
        ProtocolKind::LocalPty => {
            body = body.child(editor_field(
                "SHELL / COMMAND",
                Input::new(&view.host).xsmall(),
                muted,
            ));
        }
        ProtocolKind::Serial => {
            let ports = view.serial_ports.clone();
            let ports_loading = view.serial_ports_loading;
            let port_menu_panel = panel.clone();
            let port_refresh_panel = panel.clone();
            let baud_menu_panel = panel.clone();
            let ports_label = if ports_loading {
                "Scanning...".to_owned()
            } else if ports.is_empty() {
                "Ports (0)".to_owned()
            } else {
                format!("Ports ({})", ports.len())
            };

            let mut data_bits_row = div().flex().flex_row().gap(px(4.0));
            for (idx, bits) in SerialDataBits::ALL.into_iter().enumerate() {
                let selected = view.serial_data_bits == bits;
                let panel = panel.clone();
                let mut button = Button::new(("serial-databits", idx)).xsmall();
                button = if selected {
                    button.secondary()
                } else {
                    button.ghost()
                };
                data_bits_row =
                    data_bits_row.child(button.label(bits.label()).on_click(move |_ev, _w, cx| {
                        panel.update(cx, |panel, cx| {
                            panel.set_session_editor_serial_data_bits(bits, cx);
                        });
                    }));
            }

            let mut stop_bits_row = div().flex().flex_row().gap(px(4.0));
            for (idx, stop) in SerialStopBits::ALL.into_iter().enumerate() {
                let selected = view.serial_stop_bits == stop;
                let panel = panel.clone();
                let mut button = Button::new(("serial-stopbits", idx)).xsmall();
                button = if selected {
                    button.secondary()
                } else {
                    button.ghost()
                };
                stop_bits_row =
                    stop_bits_row.child(button.label(stop.label()).on_click(move |_ev, _w, cx| {
                        panel.update(cx, |panel, cx| {
                            panel.set_session_editor_serial_stop_bits(stop, cx);
                        });
                    }));
            }

            let mut parity_row = div().flex().flex_row().gap(px(4.0));
            for (idx, parity) in SerialParity::ALL.into_iter().enumerate() {
                let selected = view.serial_parity == parity;
                let panel = panel.clone();
                let mut button = Button::new(("serial-parity", idx)).xsmall();
                button = if selected {
                    button.secondary()
                } else {
                    button.ghost()
                };
                parity_row =
                    parity_row.child(button.label(parity.label()).on_click(move |_ev, _w, cx| {
                        panel.update(cx, |panel, cx| {
                            panel.set_session_editor_serial_parity(parity, cx);
                        });
                    }));
            }

            let mut flow_row = div().flex().flex_row().gap(px(4.0));
            for (idx, flow) in SerialFlowControl::ALL.into_iter().enumerate() {
                let selected = view.serial_flow_control == flow;
                let panel = panel.clone();
                let mut button = Button::new(("serial-flow", idx)).xsmall();
                button = if selected {
                    button.secondary()
                } else {
                    button.ghost()
                };
                flow_row =
                    flow_row.child(button.label(flow.label()).on_click(move |_ev, _w, cx| {
                        panel.update(cx, |panel, cx| {
                            panel.set_session_editor_serial_flow_control(flow, cx);
                        });
                    }));
            }

            body = body
                .child(editor_field(
                    "SERIAL PORT",
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&view.host).xsmall()),
                        )
                        .child(
                            Button::new("serial-port-picker")
                                .xsmall()
                                .secondary()
                                .label(ports_label)
                                .dropdown_menu(move |menu, _window, _cx| {
                                    if ports_loading {
                                        return menu.item(
                                            PopupMenuItem::new("Scanning serial ports...")
                                                .disabled(true),
                                        );
                                    }
                                    if ports.is_empty() {
                                        return menu.item(
                                            PopupMenuItem::new("No serial ports detected")
                                                .disabled(true),
                                        );
                                    }
                                    let mut menu = menu;
                                    for desc in ports.clone() {
                                        let pick_panel = port_menu_panel.clone();
                                        let port_name = desc.port_name.clone();
                                        let label = desc.display_label();
                                        menu = menu.item(PopupMenuItem::new(label).on_click(
                                            move |_ev, window, cx| {
                                                let chosen = port_name.clone();
                                                pick_panel.update(cx, |panel, cx| {
                                                    panel.set_session_editor_serial_port(
                                                        chosen, window, cx,
                                                    );
                                                });
                                            },
                                        ));
                                    }
                                    menu
                                }),
                        )
                        .child(
                            Button::new("serial-port-refresh")
                                .xsmall()
                                .ghost()
                                .disabled(ports_loading)
                                .icon(IconName::RefreshCw)
                                .tooltip("Refresh serial ports")
                                .on_click(move |_ev, _w, cx| {
                                    port_refresh_panel.update(cx, |panel, cx| {
                                        panel.refresh_serial_ports(cx);
                                    });
                                }),
                        ),
                    muted,
                ))
                .child(editor_field(
                    "BAUD RATE",
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&view.serial_baud_rate).xsmall()),
                        )
                        .child(
                            Button::new("serial-baud-presets")
                                .xsmall()
                                .secondary()
                                .label("Presets")
                                .dropdown_menu(move |menu, _window, _cx| {
                                    let mut menu = menu;
                                    for &baud in COMMON_SERIAL_BAUD_RATES {
                                        let pick_panel = baud_menu_panel.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(baud.to_string()).on_click(
                                                move |_ev, window, cx| {
                                                    pick_panel.update(cx, |panel, cx| {
                                                        panel.set_session_editor_serial_baud_rate(
                                                            baud, window, cx,
                                                        );
                                                    });
                                                },
                                            ),
                                        );
                                    }
                                    menu
                                }),
                        ),
                    muted,
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(div().text_xs().text_color(muted).child("DATA BITS"))
                                .child(data_bits_row),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(div().text_xs().text_color(muted).child("STOP BITS"))
                                .child(stop_bits_row),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(div().text_xs().text_color(muted).child("PARITY"))
                                .child(parity_row),
                        )
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(div().text_xs().text_color(muted).child("FLOW CONTROL"))
                                .child(flow_row),
                        ),
                );

            if let Some(err) = &view.serial_ports_error {
                body = body.child(
                    div()
                        .text_xs()
                        .text_color(theme.warning_foreground)
                        .child(format!("Port scan unavailable: {err}")),
                );
            }
        }
        ProtocolKind::Telnet => {
            body = body
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(8.0))
                        .child(div().flex_1().min_w_0().child(editor_field(
                            "HOST",
                            Input::new(&view.host).xsmall(),
                            muted,
                        )))
                        .child(div().w(px(96.0)).flex_shrink_0().child(editor_field(
                            "PORT",
                            Input::new(&view.port).xsmall(),
                            muted,
                        ))),
                )
                .child(editor_field(
                    "TERMINAL TYPE",
                    Input::new(&view.telnet_term_type).xsmall(),
                    muted,
                ));
        }
    }

    let expect_toggle_panel = panel.clone();
    let expect_arrow = if view.expect_expanded { "v" } else { ">" };
    let mut expect_box =
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(10.0))
            .rounded(px(RADIUS_INPUT))
            .border_1()
            .border_color(border)
            .bg(theme.secondary)
            .child(
                div()
                    .id("session-editor-expect-toggle")
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .on_click(move |_ev, _w, cx| {
                        expect_toggle_panel.update(cx, |panel, cx| {
                            panel.toggle_session_editor_expect_expanded(cx);
                        });
                    })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(div().text_xs().text_color(muted).child(expect_arrow))
                            .child(div().text_xs().text_color(muted).child(format!(
                                "EXPECT / AUTO-LOGIN ({})",
                                view.expect_rules.len()
                            ))),
                    )
                    .child(div().text_xs().text_color(theme.primary).child(
                        if view.expect_expanded {
                            "Hide"
                        } else {
                            "Configure"
                        },
                    )),
            );

    if view.expect_expanded {
        for (idx, rule) in view.expect_rules.iter().enumerate() {
            let toggle_panel = panel.clone();
            let remove_panel = panel.clone();
            let rule_id = rule.id;
            let mode_badge = if rule.is_regex { "REGEX" } else { "LIT" };
            let once_badge = if rule.once { "ONCE" } else { "LOOP" };
            let secret_badge = if rule.has_stored_response || !rule.response.is_empty() {
                "••••••••"
            } else {
                "(empty)"
            };
            expect_box = expect_box.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(RADIUS_INPUT))
                    .border_1()
                    .border_color(border)
                    .bg(elevated)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.foreground)
                                    .child(rule.pattern.clone()),
                            )
                            .child(div().text_size(px(10.0)).text_color(muted).child(format!(
                                "{mode_badge} · {once_badge} · {}ms · {secret_badge}",
                                rule.delay_ms
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .child({
                                let btn = Button::new(("expect-rule-en", idx)).xsmall();
                                let btn = if rule.enabled {
                                    btn.secondary()
                                } else {
                                    btn.ghost()
                                };
                                btn.label(if rule.enabled { "On" } else { "Off" }).on_click(
                                    move |_ev, _w, cx| {
                                        toggle_panel.update(cx, |panel, cx| {
                                            panel.toggle_session_editor_expect_rule_enabled(
                                                rule_id, cx,
                                            );
                                        });
                                    },
                                )
                            })
                            .child(
                                Button::new(("expect-rule-del", idx))
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::X)
                                    .on_click(move |_ev, _w, cx| {
                                        remove_panel.update(cx, |panel, cx| {
                                            panel.remove_session_editor_expect_rule(rule_id, cx);
                                        });
                                    }),
                            ),
                    ),
            );
        }

        let regex_panel = panel.clone();
        let newline_panel = panel.clone();
        let once_panel = panel.clone();
        let add_panel = panel.clone();

        expect_box = expect_box
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(6.0))
                    .child(div().flex_1().min_w_0().child(editor_field(
                        "PATTERN",
                        Input::new(&view.expect_pattern).xsmall(),
                        muted,
                    )))
                    .child(div().flex_1().min_w_0().child(editor_field(
                        "RESPONSE (ENCRYPTED)",
                        Input::new(&view.expect_response).xsmall().mask_toggle(),
                        muted,
                    ))),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_end()
                    .justify_between()
                    .gap(px(6.0))
                    .child(div().w(px(76.0)).child(editor_field(
                        "DELAY (MS)",
                        Input::new(&view.expect_delay_ms).xsmall(),
                        muted,
                    )))
                    .child({
                        let next = !view.expect_is_regex;
                        let b = Button::new("expect-flag-regex").xsmall();
                        let b = if view.expect_is_regex {
                            b.secondary()
                        } else {
                            b.ghost()
                        };
                        b.label("Regex").on_click(move |_ev, _w, cx| {
                            regex_panel.update(cx, |panel, cx| {
                                panel.set_session_editor_expect_is_regex(next, cx);
                            });
                        })
                    })
                    .child({
                        let next = !view.expect_send_newline;
                        let b = Button::new("expect-flag-cr").xsmall();
                        let b = if view.expect_send_newline {
                            b.secondary()
                        } else {
                            b.ghost()
                        };
                        b.label("Send CR").on_click(move |_ev, _w, cx| {
                            newline_panel.update(cx, |panel, cx| {
                                panel.set_session_editor_expect_send_newline(next, cx);
                            });
                        })
                    })
                    .child({
                        let next = !view.expect_once;
                        let b = Button::new("expect-flag-once").xsmall();
                        let b = if view.expect_once {
                            b.secondary()
                        } else {
                            b.ghost()
                        };
                        b.label("Once").on_click(move |_ev, _w, cx| {
                            once_panel.update(cx, |panel, cx| {
                                panel.set_session_editor_expect_once(next, cx);
                            });
                        })
                    })
                    .child(
                        Button::new("expect-rule-add")
                            .xsmall()
                            .primary()
                            .label("+ Add Rule")
                            .on_click(move |_ev, window, cx| {
                                add_panel.update(cx, |panel, cx| {
                                    panel.add_session_editor_expect_rule(window, cx);
                                });
                            }),
                    ),
            );
    }

    body = body
        .child(expect_box)
        .child(editor_field("TAGS", Input::new(&view.tags).xsmall(), muted))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(div().text_xs().text_color(muted).child("TAB COLOR"))
                .child(color_row),
        );

    card = card.child(body);

    if let Some(err) = &view.error {
        card = card.child(
            div()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(RADIUS_INPUT))
                .border_1()
                .border_color(theme.danger)
                .bg(Hsla {
                    a: 0.12,
                    ..theme.danger
                })
                .text_xs()
                .text_color(theme.danger)
                .child(err.clone()),
        );
    }

    card = card.child(
        div()
            .flex()
            .flex_row()
            .justify_end()
            .gap(px(8.0))
            .pt(px(4.0))
            .child(
                Button::new("session-editor-cancel")
                    .small()
                    .ghost()
                    .label("Cancel")
                    .on_click({
                        let panel = panel_close.clone();
                        move |_ev, window, cx| {
                            panel.update(cx, |panel, cx| {
                                panel.close_session_editor_modal(window, cx);
                            });
                        }
                    }),
            )
            .child(
                Button::new("session-editor-save")
                    .small()
                    .primary()
                    .label("Save Session")
                    .on_click(move |_ev, window, cx| {
                        panel_save.update(cx, |panel, cx| {
                            panel.save_session_editor_modal(window, cx);
                        });
                    }),
            ),
    );

    div()
        .id("session-editor-backdrop")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(backdrop)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |_this, _ev, window, cx| {
                panel_backdrop.update(cx, |panel, cx| {
                    panel.close_session_editor_modal(window, cx);
                });
            }),
        )
        .capture_key_down(cx.listener(move |_this, ev: &KeyDownEvent, window, cx| {
            if ev.keystroke.key.as_str() == "escape" {
                cx.stop_propagation();
                panel_escape.update(cx, |panel, cx| {
                    panel.close_session_editor_modal(window, cx);
                });
            }
        }))
        .child(card)
        .into_any_element()
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let terminals = self.center_terminals(cx);
        let active_terminal = terminals
            .iter()
            .find(|panel| panel.read(cx).is_active())
            .or_else(|| terminals.first());
        let active_grid = active_terminal.and_then(|panel| panel.read(cx).grid_size(cx));
        let active_cwd = active_terminal.and_then(|panel| panel.read(cx).working_dir(cx));
        let remote_metrics = active_terminal
            .and_then(|panel| panel.read(cx).remote_metrics_snapshot())
            .map(|(latest, history)| RemoteMetricsSummary::from_snapshot(latest, history));
        let recording_format =
            active_terminal.and_then(|panel| panel.read(cx).recording_format(cx));
        let zmodem_progress: Option<ZmodemProgress> =
            active_terminal.and_then(|panel| panel.read(cx).zmodem_progress(cx));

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

        let session_highlight_count = active_terminal
            .map(|panel| panel.read(cx).session_highlight_count(cx))
            .unwrap_or(0);
        let status_snapshot = StatusBarSnapshot {
            os_arch: format!("{} / {}", std::env::consts::OS, std::env::consts::ARCH),
            scale_factor: window.scale_factor(),
            active_grid,
            active_cwd,
            terminal_count: terminals.len(),
            active_transfers: self.transfer_manager.active_count(),
            left_open,
            right_open,
            bottom_open,
            autocomplete_enabled: self.intelligence.autocomplete_enabled(),
            keyword_highlighting_enabled: self.keyword_highlighting_enabled(),
            session_highlight_count,
            recording_format,
            zmodem_progress,
            remote_metrics,
        };

        let theme = cx.theme();
        let bg = theme.background;
        let fg = theme.foreground;

        let session_editor = self.session_manager_entity(cx).and_then(|panel| {
            panel
                .read(cx)
                .session_editor_view()
                .map(|view| (panel, view))
        });
        let session_modal =
            session_editor.map(|(panel, view)| render_session_editor_modal(&view, panel, cx));

        div()
            .id("kazeterm-workspace-root")
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(bg)
            .text_color(fg)
            .on_action(cx.listener(|this, _: &OpenCommandPalette, window, cx| {
                this.open_command_palette(PaletteMode::CommandSearch, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.open_command_palette(PaletteMode::Settings, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenKeybindings, window, cx| {
                this.open_command_palette(PaletteMode::KeybindingsEditor, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleShellHighlight, window, cx| {
                this.toggle_active_shell_highlight_bar(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NewLocalTab, window, cx| {
                this.new_local_terminal(window, cx);
            }))
            .on_action(cx.listener(|this, _: &SplitRight, window, cx| {
                this.split_active_terminal(Placement::Right, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SplitDown, window, cx| {
                this.split_active_terminal(Placement::Bottom, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseActiveTab, window, cx| {
                this.close_active_terminal(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleLeftDock, window, cx| {
                this.toggle_dock(DockPlacement::Left, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleRightDock, window, cx| {
                this.toggle_dock(DockPlacement::Right, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleBottomDock, window, cx| {
                this.toggle_dock(DockPlacement::Bottom, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ResetLayout, window, cx| {
                this.reset_layout(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CycleTabColor, _window, cx| {
                this.cycle_active_tab_color(cx);
            }))
            .on_action(cx.listener(|this, _: &CycleTheme, _window, cx| {
                this.cycle_theme(cx);
            }))
            .on_action(cx.listener(|this, _: &FocusSessionSearch, window, cx| {
                this.focus_session_search(window, cx);
            }))
            .on_action(cx.listener(|this, _: &LockVault, window, cx| {
                this.lock_vault(window, cx);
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
            .children(session_modal)
            .children(self.palette.clone())
    }
}
