//! Dockable workspace panels registered with `gpui-component`'s `DockArea`.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use core_types::{
    ConnectionState, ExpectRule, RecordingFormat, RecordingStatus, RemoteMetrics, SessionId,
    SessionTransport, TabColor, ZmodemProgress, new_session_id,
};
use gpui_kit::assets::IconName;
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Hsla,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::{
            BasePanel, BasePanelView, Panel, PanelEvent, PanelInfo, PanelState, TitleStyle,
            panel_handle, register_panel,
        },
        menu::{PopupMenu, PopupMenuItem},
    },
    div, px,
};
use protocol::{LocalPtyConfig, LocalPtyTransport, RemoteMetricsMonitor, SessionEventReceiver};
use serde::{Deserialize, Serialize};
use term_engine::{SessionRecorder, TerminalConfig, TerminalEngine};

use crate::terminal_palette::rgb_bytes;
use crate::terminal_view::{SessionStateHook, TerminalView};
use crate::theme::{RADIUS_INPUT, RADIUS_MODAL};
use crate::workspace::layout::{
    PANEL_OUTLINE, PANEL_QUICK_BAR, PANEL_SENDER, PANEL_SESSIONS, PANEL_SFTP, PANEL_TERMINAL,
    PANEL_TRANSFERS,
};
use crate::workspace::outline_panel::HistoryOutlinePanel;
use crate::workspace::remote_edit::WorkspaceRemoteEditHandle;
use crate::workspace::sender_panel::SenderPanel;
use crate::workspace::session_manager::SessionManagerPanel;
use crate::workspace::sftp_explorer::{SftpExplorerPanel, WorkspaceSftpHandle};
use crate::workspace::snippets_panel::SnippetsPanel;
use crate::workspace::transfer_queue::TransferQueuePanel;

/// Blue tab accent complementing [`TabColor::PROD_RED`], [`TabColor::STAGING_YELLOW`],
/// and [`TabColor::DEV_GREEN`].
pub const TAB_COLOR_BLUE: TabColor = TabColor::rgb(0x61, 0xAF, 0xEF);

/// Kind of session backing a persisted [`TerminalPanel`] inside `layout.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RestoredSessionKind {
    #[default]
    Local,
    SavedSession {
        session_id: SessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
    },
}

/// Target used when retrying or connecting an existing [`TerminalPanel`] tab in-place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetryTarget {
    SavedSession(SessionId),
    LocalPty,
}

/// Workspace-handled user actions emitted from [`TerminalPanel`] cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalPanelEvent {
    RetryRequested,
    DuplicateRequested,
    EditSessionRequested(SessionId),
}

/// Persisted state payload for a [`TerminalPanel`] inside `layout.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalPanelPayload {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_color: Option<TabColor>,
    #[serde(default)]
    pub session_kind: RestoredSessionKind,
}

/// Cycle through the built-in tab group colors (`Default -> Prod -> Staging -> Dev -> Blue -> Default`).
pub fn next_tab_color(current: Option<TabColor>) -> Option<TabColor> {
    match current {
        None => Some(TabColor::PROD_RED),
        Some(c) if c == TabColor::PROD_RED => Some(TabColor::STAGING_YELLOW),
        Some(c) if c == TabColor::STAGING_YELLOW => Some(TabColor::DEV_GREEN),
        Some(c) if c == TabColor::DEV_GREEN => Some(TAB_COLOR_BLUE),
        Some(_) => None,
    }
}

/// Human-readable label for a tab color indicator.
pub fn tab_color_label(color: Option<TabColor>) -> &'static str {
    match color {
        None => "Default",
        Some(c) if c == TabColor::PROD_RED => "Prod",
        Some(c) if c == TabColor::STAGING_YELLOW => "Staging",
        Some(c) if c == TabColor::DEV_GREEN => "Dev",
        Some(c) if c == TAB_COLOR_BLUE => "Blue",
        Some(_) => "Custom",
    }
}

/// Convert [`core_types::TabColor`] to a GPUI [`Hsla`] color.
pub fn tab_color_to_hsla(color: TabColor) -> Hsla {
    rgb_bytes(color.r, color.g, color.b)
}

/// Build a serialized [`PanelState`] for a local terminal tab.
pub fn build_terminal_panel_state(title: &str, tab_color: Option<TabColor>) -> PanelState {
    build_terminal_panel_state_with_kind(title, tab_color, RestoredSessionKind::Local)
}

/// Build a serialized [`PanelState`] for a terminal tab with explicit [`RestoredSessionKind`].
pub fn build_terminal_panel_state_with_kind(
    title: &str,
    tab_color: Option<TabColor>,
    session_kind: RestoredSessionKind,
) -> PanelState {
    let payload = TerminalPanelPayload {
        title: title.to_owned(),
        tab_color,
        session_kind,
    };
    PanelState {
        panel_name: PANEL_TERMINAL.to_owned(),
        children: Vec::new(),
        info: PanelInfo::panel(serde_json::to_value(payload).unwrap_or(serde_json::Value::Null)),
    }
}

/// Filter stale legacy remote tab titles when restoring a [`RestoredSessionKind::Local`] tab.
pub fn normalize_restored_local_title(title: Option<String>) -> Option<String> {
    title.and_then(|raw| {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if !trimmed.is_empty() && (lower.starts_with("local shell") || lower == "local pty") {
            Some(trimmed.to_owned())
        } else {
            None
        }
    })
}

/// Parse persisted terminal title & tab color from [`PanelInfo`], defaulting missing fields cleanly.
pub fn parse_terminal_panel_payload(info: &PanelInfo) -> Option<TerminalPanelPayload> {
    let PanelInfo::Panel(value) = info else {
        return None;
    };
    serde_json::from_value::<TerminalPanelPayload>(value.clone()).ok()
}

static NEXT_TERMINAL_SEQ: AtomicUsize = AtomicUsize::new(1);

fn next_default_terminal_title() -> String {
    let seq = NEXT_TERMINAL_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("Local Shell {seq}")
}

/// Return the lowest available `"Local Shell N"` title (`N >= 1`) not present in `existing_titles`.
pub fn next_available_local_shell_title<I, S>(existing_titles: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut used = HashSet::new();
    for title in existing_titles {
        let trimmed = title.as_ref().trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("local shell ")
            && let Ok(num) = rest.trim().parse::<usize>()
            && num >= 1
        {
            used.insert(num);
        }
    }
    let mut candidate = 1usize;
    while used.contains(&candidate) {
        candidate += 1;
    }
    format!("Local Shell {candidate}")
}

enum TerminalPanelContent {
    Connecting(SharedString),
    Live(Entity<TerminalView>),
    Disconnected {
        subtitle: Option<SharedString>,
        note: SharedString,
    },
    Error(SharedString),
}

/// Dockable center-area panel hosting one live GPU-accelerated [`TerminalView`] session.
pub struct TerminalPanel {
    session_id: SessionId,
    title: SharedString,
    tab_color: Option<TabColor>,
    session_kind: RestoredSessionKind,
    retry_target: Option<RetryTarget>,
    is_active: bool,
    closed: bool,
    focus_handle: FocusHandle,
    content: TerminalPanelContent,
    metrics_monitor: Option<RemoteMetricsMonitor>,
}

impl TerminalPanel {
    /// Spawn a new live local PTY session inside a dockable [`TerminalPanel`].
    pub fn spawn_local(title: Option<String>, cx: &mut Context<Self>) -> Self {
        Self::spawn_local_with_color(title, None, cx)
    }

    /// Spawn a new live local PTY session with an optional [`TabColor`].
    pub fn spawn_local_with_color(
        title: Option<String>,
        tab_color: Option<TabColor>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::spawn_local_for_session(new_session_id(), title, tab_color, cx)
    }

    /// Spawn a live local PTY session bound to an explicit [`SessionId`] and optional [`TabColor`].
    pub fn spawn_local_for_session(
        session_id: SessionId,
        title: Option<String>,
        tab_color: Option<TabColor>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::spawn_local_for_session_with_expect(session_id, title, tab_color, Vec::new(), cx)
    }

    /// Spawn a live local PTY session with optional [`ExpectRule`] automation rules.
    pub fn spawn_local_for_session_with_expect(
        session_id: SessionId,
        title: Option<String>,
        tab_color: Option<TabColor>,
        expect_rules: Vec<ExpectRule>,
        cx: &mut Context<Self>,
    ) -> Self {
        let resolved_title = title
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(next_default_terminal_title);

        let engine = Arc::new(TerminalEngine::new(TerminalConfig::default()));
        let content = match LocalPtyTransport::spawn(LocalPtyConfig::default()) {
            Ok((pty, events)) => {
                let transport = Arc::new(pty);
                TerminalPanelContent::Live(cx.new(|cx| {
                    TerminalView::new_with_options(
                        engine,
                        transport,
                        events,
                        None,
                        expect_rules,
                        cx,
                    )
                    .with_session_label(resolved_title.clone())
                }))
            }
            Err(err) => TerminalPanelContent::Error(SharedString::from(format!(
                "Failed to launch local shell: {err}"
            ))),
        };

        Self {
            session_id,
            title: SharedString::from(resolved_title),
            tab_color,
            session_kind: RestoredSessionKind::Local,
            retry_target: Some(RetryTarget::LocalPty),
            is_active: false,
            closed: false,
            focus_handle: cx.focus_handle(),
            content,
            metrics_monitor: None,
        }
    }

    /// Tag this panel as originating from a saved Vault session for layout persistence and retry.
    pub fn with_saved_session_metadata(
        mut self,
        session_id: SessionId,
        subtitle: Option<String>,
    ) -> Self {
        self.session_kind = RestoredSessionKind::SavedSession {
            session_id,
            subtitle,
        };
        self.retry_target = Some(RetryTarget::SavedSession(session_id));
        self
    }

    /// Construct a [`TerminalPanel`] already backed by an established transport and event stream.
    pub fn from_connected_session(
        session_id: SessionId,
        title: String,
        tab_color: Option<TabColor>,
        transport: Arc<dyn SessionTransport>,
        events: SessionEventReceiver,
        cx: &mut Context<Self>,
    ) -> Self {
        let resolved_title = if title.trim().is_empty() {
            next_default_terminal_title()
        } else {
            title
        };
        let monitor = RemoteMetricsMonitor::spawn_default(
            &crate::terminal_view::tokio_handle(),
            Arc::clone(&transport),
        );
        let engine = Arc::new(TerminalEngine::new(TerminalConfig::default()));
        let view = cx.new(|cx| {
            TerminalView::new(engine, transport, events, cx)
                .with_session_label(resolved_title.clone())
        });
        Self {
            session_id,
            title: SharedString::from(resolved_title),
            tab_color,
            session_kind: RestoredSessionKind::Local,
            retry_target: None,
            is_active: false,
            closed: false,
            focus_handle: cx.focus_handle(),
            content: TerminalPanelContent::Live(view),
            metrics_monitor: Some(monitor),
        }
    }

    /// Construct a [`TerminalPanel`] displaying a non-blocking connecting placeholder until SSH finishes.
    pub fn connecting(
        session_id: SessionId,
        title: String,
        tab_color: Option<TabColor>,
        status_detail: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::connecting_saved_session(session_id, title, tab_color, None, status_detail, cx)
    }

    /// Construct a [`TerminalPanel`] in connecting state for a saved session with persistence metadata.
    ///
    /// Allocates a fresh runtime tab [`SessionId`] so multiple live tabs opened from the same
    /// saved Vault profile stay isolated in SFTP, live-edit, and broadcast registries.
    pub fn connecting_saved_session(
        profile_id: SessionId,
        title: String,
        tab_color: Option<TabColor>,
        subtitle: Option<String>,
        status_detail: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let resolved_title = if title.trim().is_empty() {
            "Connecting...".to_owned()
        } else {
            title
        };
        Self {
            session_id: new_session_id(),
            title: SharedString::from(resolved_title),
            tab_color,
            session_kind: RestoredSessionKind::SavedSession {
                session_id: profile_id,
                subtitle,
            },
            retry_target: Some(RetryTarget::SavedSession(profile_id)),
            is_active: false,
            closed: false,
            focus_handle: cx.focus_handle(),
            content: TerminalPanelContent::Connecting(status_detail.into()),
            metrics_monitor: None,
        }
    }

    /// Construct a restored saved-session tab in a non-spawning disconnected state.
    pub fn disconnected_saved_session(
        profile_id: SessionId,
        title: String,
        tab_color: Option<TabColor>,
        subtitle: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let resolved_title = if title.trim().is_empty() {
            "Saved Session".to_owned()
        } else {
            title
        };
        let subtitle_shared = subtitle
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| SharedString::from(s.to_owned()));
        Self {
            session_id: new_session_id(),
            title: SharedString::from(resolved_title),
            tab_color,
            session_kind: RestoredSessionKind::SavedSession {
                session_id: profile_id,
                subtitle,
            },
            retry_target: Some(RetryTarget::SavedSession(profile_id)),
            is_active: false,
            closed: false,
            focus_handle: cx.focus_handle(),
            content: TerminalPanelContent::Disconnected {
                subtitle: subtitle_shared,
                note: SharedString::from("Session disconnected after restart"),
            },
            metrics_monitor: None,
        }
    }

    /// Transition an existing panel in-place back into `Connecting` state for retry/reconnect.
    pub fn set_connecting(
        &mut self,
        title: Option<String>,
        tab_color: Option<Option<TabColor>>,
        subtitle: Option<Option<String>>,
        status_detail: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        if let Some(prev) = self.metrics_monitor.take() {
            prev.stop();
        }
        if let TerminalPanelContent::Live(view) = &self.content {
            view.read(cx).close_transport();
        }
        if let Some(new_title) = title.filter(|t| !t.trim().is_empty()) {
            self.title = SharedString::from(new_title);
        }
        if let Some(new_color) = tab_color {
            self.tab_color = new_color;
        }
        if let Some(new_subtitle) = subtitle
            && let RestoredSessionKind::SavedSession { subtitle: sub, .. } = &mut self.session_kind
        {
            *sub = new_subtitle;
        }
        self.content = TerminalPanelContent::Connecting(status_detail.into());
        if self.is_active
            && let Some(handle) = cx.try_global::<WorkspaceSftpHandle>()
        {
            handle
                .ctx
                .set_connecting_session(self.session_id, self.title.to_string());
        }
        cx.notify();
    }

    /// Update the status note shown on a disconnected tab (e.g. when Vault must be unlocked first).
    pub fn set_disconnected_note(&mut self, note: impl Into<SharedString>, cx: &mut Context<Self>) {
        if let TerminalPanelContent::Disconnected { note: current, .. } = &mut self.content {
            *current = note.into();
            cx.notify();
        }
    }

    /// Spawn a local PTY directly inside this existing tab (used for retrying local or LocalPty sessions).
    pub fn attach_local_pty(
        &mut self,
        title: Option<String>,
        tab_color: Option<Option<TabColor>>,
        expect_rules: Vec<ExpectRule>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(prev) = self.metrics_monitor.take() {
            prev.stop();
        }
        if let TerminalPanelContent::Live(view) = &self.content {
            view.read(cx).close_transport();
        }
        if let Some(new_title) = title.filter(|t| !t.trim().is_empty()) {
            self.title = SharedString::from(new_title);
        }
        if let Some(new_color) = tab_color {
            self.tab_color = new_color;
        }

        let panel_title = self.title.to_string();
        let engine = Arc::new(TerminalEngine::new(TerminalConfig::default()));
        match LocalPtyTransport::spawn(LocalPtyConfig::default()) {
            Ok((pty, events)) => {
                let transport: Arc<dyn SessionTransport> = Arc::new(pty);
                let view = cx.new(|cx| {
                    TerminalView::new_with_options(
                        Arc::clone(&engine),
                        Arc::clone(&transport),
                        events,
                        None,
                        expect_rules,
                        cx,
                    )
                    .with_session_label(panel_title)
                });
                let fh = view.read(cx).focus_handle().clone();
                self.content = TerminalPanelContent::Live(view);
                if let Some(handle) = cx.try_global::<WorkspaceSftpHandle>() {
                    handle.ctx.set_session_engine(self.session_id, engine);
                }
                if self.is_active {
                    window.focus(&fh, cx);
                    if let Some(handle) = cx.try_global::<WorkspaceSftpHandle>() {
                        handle.ctx.set_active_session(
                            self.session_id,
                            self.title.to_string(),
                            transport,
                        );
                    }
                }
            }
            Err(err) => {
                self.content = TerminalPanelContent::Error(SharedString::from(format!(
                    "Failed to launch local shell: {err}"
                )));
            }
        }
        cx.notify();
    }

    pub fn retry_target(&self) -> Option<&RetryTarget> {
        self.retry_target.as_ref()
    }

    pub fn session_kind(&self) -> &RestoredSessionKind {
        &self.session_kind
    }

    /// Attach a connected transport to a pending connecting panel and focus the terminal if active.
    pub fn attach_connected_session(
        &mut self,
        transport: Arc<dyn SessionTransport>,
        events: SessionEventReceiver,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.attach_connected_session_with_expect(transport, events, Vec::new(), window, cx);
    }

    /// Attach a connected transport with [`ExpectRule`] automation rules and focus if active.
    pub fn attach_connected_session_with_expect(
        &mut self,
        transport: Arc<dyn SessionTransport>,
        events: SessionEventReceiver,
        expect_rules: Vec<ExpectRule>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(prev) = self.metrics_monitor.take() {
            prev.stop();
        }
        let monitor = RemoteMetricsMonitor::spawn_default(
            &crate::terminal_view::tokio_handle(),
            Arc::clone(&transport),
        );
        self.metrics_monitor = Some(monitor);
        let engine = Arc::new(TerminalEngine::new(TerminalConfig::default()));
        let panel_title = self.title.to_string();
        let sftp_ctx = cx
            .try_global::<WorkspaceSftpHandle>()
            .map(|h| Arc::clone(&h.ctx));
        let hook_session_id = self.session_id;
        let hook_transport = Arc::clone(&transport);
        let saw_reconnecting = Arc::new(AtomicBool::new(false));
        let state_hook: Option<SessionStateHook> = sftp_ctx.map(|ctx| {
            Arc::new(move |state: &ConnectionState| match state {
                ConnectionState::Reconnecting { .. } => {
                    saw_reconnecting.store(true, Ordering::Release);
                    ctx.handle_session_reconnecting(hook_session_id);
                }
                ConnectionState::Connected => {
                    if saw_reconnecting.swap(false, Ordering::AcqRel) {
                        ctx.handle_session_reconnected(
                            hook_session_id,
                            Arc::clone(&hook_transport),
                        );
                    }
                }
                ConnectionState::Connecting | ConnectionState::Disconnected { .. } => {}
            }) as SessionStateHook
        });

        let view = cx.new(|cx| {
            TerminalView::new_with_options(
                Arc::clone(&engine),
                Arc::clone(&transport),
                events,
                state_hook,
                expect_rules,
                cx,
            )
            .with_session_label(panel_title)
        });
        let fh = view.read(cx).focus_handle().clone();
        self.content = TerminalPanelContent::Live(view);
        if let Some(handle) = cx.try_global::<WorkspaceSftpHandle>() {
            handle.ctx.set_session_engine(self.session_id, engine);
        }
        if self.is_active {
            window.focus(&fh, cx);
            if let Some(handle) = cx.try_global::<WorkspaceSftpHandle>() {
                handle
                    .ctx
                    .set_active_session(self.session_id, self.title.to_string(), transport);
            }
        }
        cx.notify();
    }

    /// Transition this panel to an actionable error message if session startup fails.
    pub fn set_connection_error(
        &mut self,
        message: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.content = TerminalPanelContent::Error(message.into());
        cx.notify();
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    pub fn title_text(&self) -> &SharedString {
        &self.title
    }

    pub fn tab_color(&self) -> Option<TabColor> {
        self.tab_color
    }

    /// Update this tab's group color, notify the workspace to persist layout, and repaint.
    pub fn set_tab_color(&mut self, color: Option<TabColor>, cx: &mut Context<Self>) {
        if self.tab_color != color {
            self.tab_color = color;
            cx.emit(PanelEvent::LayoutChanged);
            cx.notify();
        }
    }

    pub fn is_active(&self) -> bool {
        self.is_active
    }

    pub fn grid_size(&self, cx: &App) -> Option<(usize, usize)> {
        match &self.content {
            TerminalPanelContent::Live(view) => Some(view.read(cx).grid_size()),
            TerminalPanelContent::Connecting(_)
            | TerminalPanelContent::Disconnected { .. }
            | TerminalPanelContent::Error(_) => None,
        }
    }

    pub fn terminal_focus_handle(&self, cx: &App) -> Option<FocusHandle> {
        match &self.content {
            TerminalPanelContent::Live(view) => Some(view.read(cx).focus_handle().clone()),
            TerminalPanelContent::Connecting(_)
            | TerminalPanelContent::Disconnected { .. }
            | TerminalPanelContent::Error(_) => None,
        }
    }

    /// Return the underlying [`SessionTransport`] if this tab has finished connecting.
    pub fn transport(&self, cx: &App) -> Option<Arc<dyn SessionTransport>> {
        match &self.content {
            TerminalPanelContent::Live(view) => Some(view.read(cx).transport()),
            TerminalPanelContent::Connecting(_)
            | TerminalPanelContent::Disconnected { .. }
            | TerminalPanelContent::Error(_) => None,
        }
    }

    /// Return the underlying [`TerminalEngine`] if this tab is live.
    pub fn engine(&self, cx: &App) -> Option<Arc<TerminalEngine>> {
        match &self.content {
            TerminalPanelContent::Live(view) => Some(Arc::clone(view.read(cx).engine())),
            TerminalPanelContent::Connecting(_)
            | TerminalPanelContent::Disconnected { .. }
            | TerminalPanelContent::Error(_) => None,
        }
    }

    /// Return the latest decoded `OSC 7` working directory for this tab, if live and known.
    pub fn working_dir(&self, cx: &App) -> Option<String> {
        match &self.content {
            TerminalPanelContent::Live(view) => view.read(cx).working_dir(),
            TerminalPanelContent::Connecting(_)
            | TerminalPanelContent::Disconnected { .. }
            | TerminalPanelContent::Error(_) => None,
        }
    }

    pub fn set_recorder(
        &self,
        next: Option<Arc<SessionRecorder>>,
        cx: &App,
    ) -> Option<Arc<SessionRecorder>> {
        match &self.content {
            TerminalPanelContent::Live(view) => view.read(cx).set_recorder(next),
            TerminalPanelContent::Connecting(_)
            | TerminalPanelContent::Disconnected { .. }
            | TerminalPanelContent::Error(_) => None,
        }
    }

    pub fn recording_format(&self, cx: &App) -> Option<RecordingFormat> {
        match &self.content {
            TerminalPanelContent::Live(view) => view.read(cx).recording_format(),
            TerminalPanelContent::Connecting(_)
            | TerminalPanelContent::Disconnected { .. }
            | TerminalPanelContent::Error(_) => None,
        }
    }

    pub fn recording_status(&self, cx: &App) -> RecordingStatus {
        match &self.content {
            TerminalPanelContent::Live(view) => view.read(cx).recording_status(),
            TerminalPanelContent::Connecting(_)
            | TerminalPanelContent::Disconnected { .. }
            | TerminalPanelContent::Error(_) => RecordingStatus::Idle,
        }
    }

    pub fn zmodem_progress(&self, cx: &App) -> Option<ZmodemProgress> {
        match &self.content {
            TerminalPanelContent::Live(view) => view.read(cx).zmodem_progress(),
            TerminalPanelContent::Connecting(_)
            | TerminalPanelContent::Disconnected { .. }
            | TerminalPanelContent::Error(_) => None,
        }
    }

    pub fn cancel_zmodem(&self, cx: &App) {
        if let TerminalPanelContent::Live(view) = &self.content {
            view.read(cx).cancel_zmodem();
        }
    }

    /// Toggle the ephemeral per-shell highlight bar inside this tab's [`TerminalView`].
    pub fn toggle_shell_highlight_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let TerminalPanelContent::Live(view) = &self.content {
            view.update(cx, |tv, cx| tv.toggle_session_highlight_bar(window, cx));
        }
    }

    /// Return the number of active ephemeral per-shell highlight rules on this tab.
    pub fn session_highlight_count(&self, cx: &App) -> usize {
        match &self.content {
            TerminalPanelContent::Live(view) => view.read(cx).session_highlight_count(),
            TerminalPanelContent::Connecting(_)
            | TerminalPanelContent::Disconnected { .. }
            | TerminalPanelContent::Error(_) => 0,
        }
    }

    /// Inject a command string (with optional Enter `\r`) into this terminal tab's active view.
    pub fn inject_command(
        &mut self,
        command: &str,
        execute: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match &self.content {
            TerminalPanelContent::Live(view) => {
                view.update(cx, |tv, cx| tv.inject_command(command, execute, cx));
                Ok(())
            }
            TerminalPanelContent::Connecting(_) => {
                Err("Terminal session is still connecting.".to_owned())
            }
            TerminalPanelContent::Disconnected { .. } => {
                Err("Terminal session is disconnected. Click Connect to reconnect.".to_owned())
            }
            TerminalPanelContent::Error(err) => Err(format!("Terminal unavailable: {err}")),
        }
    }

    /// Return `(latest, cpu_series)` once remote resource metrics have arrived for this session.
    pub fn remote_metrics_snapshot(&self) -> Option<(RemoteMetrics, Vec<f32>)> {
        let monitor = self.metrics_monitor.as_ref()?;
        let (latest, series) = monitor.snapshot();
        latest.map(|m| (m, series))
    }

    /// Monotonically increasing telemetry sample counter for efficient status-bar change detection.
    pub fn remote_metrics_generation(&self) -> u64 {
        self.metrics_monitor
            .as_ref()
            .map_or(0, RemoteMetricsMonitor::generation)
    }
}

impl EventEmitter<PanelEvent> for TerminalPanel {}
impl EventEmitter<TerminalPanelEvent> for TerminalPanel {}

impl Focusable for TerminalPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.content {
            TerminalPanelContent::Live(view) => view.read(cx).focus_handle().clone(),
            TerminalPanelContent::Connecting(_)
            | TerminalPanelContent::Disconnected { .. }
            | TerminalPanelContent::Error(_) => self.focus_handle.clone(),
        }
    }
}

impl BasePanel for TerminalPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_TERMINAL
    }

    fn closable(&self, _cx: &App) -> bool {
        true
    }

    fn zoomable(&self, _cx: &App) -> bool {
        true
    }

    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.is_active = active;
        if active {
            match &self.content {
                TerminalPanelContent::Live(view) => {
                    let fh = view.read(cx).focus_handle().clone();
                    let transport = view.read(cx).transport();
                    let engine = Arc::clone(view.read(cx).engine());
                    window.focus(&fh, cx);
                    if let Some(handle) = cx.try_global::<WorkspaceSftpHandle>() {
                        handle.ctx.set_session_engine(self.session_id, engine);
                        handle.ctx.set_active_session(
                            self.session_id,
                            self.title.to_string(),
                            transport,
                        );
                    }
                }
                TerminalPanelContent::Connecting(_) => {
                    if let Some(handle) = cx.try_global::<WorkspaceSftpHandle>() {
                        handle
                            .ctx
                            .set_connecting_session(self.session_id, self.title.to_string());
                    }
                }
                TerminalPanelContent::Disconnected { .. } | TerminalPanelContent::Error(_) => {}
            }
        }
        cx.notify();
    }

    fn on_removed(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.closed = true;
        if let Some(monitor) = self.metrics_monitor.take() {
            monitor.stop();
        }
        if let Some(handle) = cx.try_global::<WorkspaceSftpHandle>() {
            handle.ctx.evict_session(self.session_id);
        }
        if let Some(handle) = cx.try_global::<WorkspaceRemoteEditHandle>() {
            handle.manager.close_session(self.session_id);
        }
        if let TerminalPanelContent::Live(view) = &self.content {
            view.read(cx).close_transport();
        }
    }

    fn dump(&self, _cx: &App) -> PanelState {
        build_terminal_panel_state_with_kind(
            self.title.as_ref(),
            self.tab_color,
            self.session_kind.clone(),
        )
    }
}

impl Panel for TerminalPanel {
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(self.title.clone())
    }

    fn title(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let indicator = self
            .tab_color
            .map(tab_color_to_hsla)
            .unwrap_or_else(|| cx.theme().primary);
        let dot_color = self
            .tab_color
            .map(tab_color_to_hsla)
            .unwrap_or(cx.theme().muted_foreground);
        let mut row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(4.0));
        if self.is_active {
            row = row.child(div().w(px(2.0)).h(px(14.0)).rounded(px(1.0)).bg(indicator));
        }
        row.child(div().size(px(6.0)).rounded_full().bg(dot_color))
            .child(self.title.clone())
    }

    fn title_style(&self, cx: &App) -> Option<TitleStyle> {
        let theme = cx.theme();
        Some(if self.is_active {
            TitleStyle {
                background: theme.tab_active,
                foreground: theme.tab_active_foreground,
            }
        } else {
            TitleStyle {
                background: theme.tab_bar,
                foreground: theme.tab_foreground,
            }
        })
    }

    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }

    fn dropdown_menu(
        &mut self,
        menu: PopupMenu,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PopupMenu {
        let dup_panel = cx.entity().clone();
        let hl_panel = cx.entity().clone();
        menu.item(
            PopupMenuItem::new("Duplicate Shell")
                .icon(IconName::Copy)
                .on_click(move |_ev, _window, cx| {
                    dup_panel.update(cx, |_panel, cx| {
                        cx.emit(TerminalPanelEvent::DuplicateRequested);
                    });
                }),
        )
        .item(
            PopupMenuItem::new("Shell Highlight...")
                .icon(IconName::Highlighter)
                .on_click(move |_ev, window, cx| {
                    hl_panel.update(cx, |panel, cx| {
                        panel.toggle_shell_highlight_bar(window, cx);
                    });
                }),
        )
    }
}

impl Render for TerminalPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.content {
            TerminalPanelContent::Live(view) => {
                div().size_full().overflow_hidden().child(view.clone())
            }
            TerminalPanelContent::Connecting(detail) => {
                let theme = cx.theme();
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(6.0))
                    .p(px(16.0))
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.foreground)
                            .child(self.title.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(detail.clone()),
                    )
            }
            TerminalPanelContent::Disconnected { subtitle, note } => {
                let theme = cx.theme();
                let mut actions = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .pt(px(4.0))
                    .child(
                        Button::new("terminal-connect-btn")
                            .small()
                            .primary()
                            .icon(IconName::Play)
                            .label("Connect")
                            .on_click(cx.listener(|_this, _ev, _w, cx| {
                                cx.emit(TerminalPanelEvent::RetryRequested);
                            })),
                    );
                if let Some(RetryTarget::SavedSession(sid)) = self.retry_target {
                    actions = actions.child(
                        Button::new("terminal-disconnected-edit-btn")
                            .small()
                            .secondary()
                            .icon(IconName::Pencil)
                            .label("Edit Session")
                            .on_click(cx.listener(move |_this, _ev, _w, cx| {
                                cx.emit(TerminalPanelEvent::EditSessionRequested(sid));
                            })),
                    );
                }

                let mut card = div()
                    .max_w(px(440.0))
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .p(px(20.0))
                    .rounded(px(RADIUS_MODAL))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                Icon::new(IconName::Unplug)
                                    .size(px(16.0))
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(self.title.clone()),
                            ),
                    );
                if let Some(sub) = subtitle {
                    card = card.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(sub.clone()),
                    );
                }
                card = card
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(note.clone()),
                    )
                    .child(actions);

                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(24.0))
                    .child(card)
            }
            TerminalPanelContent::Error(message) => {
                let theme = cx.theme();
                let mut actions = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .pt(px(4.0));
                if self.retry_target.is_some() {
                    actions = actions.child(
                        Button::new("terminal-retry-btn")
                            .small()
                            .primary()
                            .icon(IconName::RotateCw)
                            .label("Retry")
                            .on_click(cx.listener(|_this, _ev, _w, cx| {
                                cx.emit(TerminalPanelEvent::RetryRequested);
                            })),
                    );
                }
                if let Some(RetryTarget::SavedSession(sid)) = self.retry_target {
                    actions = actions.child(
                        Button::new("terminal-error-edit-btn")
                            .small()
                            .secondary()
                            .icon(IconName::Pencil)
                            .label("Edit Session")
                            .on_click(cx.listener(move |_this, _ev, _w, cx| {
                                cx.emit(TerminalPanelEvent::EditSessionRequested(sid));
                            })),
                    );
                }

                let card = div()
                    .max_w(px(460.0))
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .p(px(20.0))
                    .rounded(px(RADIUS_MODAL))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                Icon::new(IconName::CircleAlert)
                                    .size(px(16.0))
                                    .text_color(theme.danger),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.danger)
                                    .child(format!("Connection failed: {}", self.title)),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .p(px(10.0))
                            .rounded(px(RADIUS_INPUT))
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.background)
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .whitespace_normal()
                            .child(message.clone()),
                    )
                    .child(actions);

                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(24.0))
                    .child(card)
            }
        }
    }
}

/// Register all 7 workspace panels in `gpui-component`'s global [`gpui_kit::component::dock::PanelRegistry`].
pub fn register_workspace_panels(cx: &mut App) {
    register_panel(cx, PANEL_TERMINAL, |ctx, _window, cx| {
        let payload = parse_terminal_panel_payload(ctx.info());
        panel_handle(cx.new(|cx| match payload {
            Some(TerminalPanelPayload {
                title,
                tab_color,
                session_kind:
                    RestoredSessionKind::SavedSession {
                        session_id,
                        subtitle,
                    },
            }) => TerminalPanel::disconnected_saved_session(
                session_id, title, tab_color, subtitle, cx,
            ),
            Some(TerminalPanelPayload {
                title,
                tab_color,
                session_kind: RestoredSessionKind::Local,
            }) => TerminalPanel::spawn_local_with_color(
                normalize_restored_local_title(Some(title)),
                tab_color,
                cx,
            ),
            None => TerminalPanel::spawn_local_with_color(None, None, cx),
        }))
    });
    register_panel(cx, PANEL_SESSIONS, |_ctx, window, cx| {
        panel_handle(cx.new(|cx| SessionManagerPanel::new(window, cx)))
    });
    register_panel(cx, PANEL_SFTP, |_ctx, window, cx| {
        panel_handle(cx.new(|cx| SftpExplorerPanel::new(window, cx)))
    });
    register_panel(cx, PANEL_OUTLINE, |_ctx, window, cx| {
        panel_handle(cx.new(|cx| HistoryOutlinePanel::new(window, cx)))
    });
    register_panel(cx, PANEL_QUICK_BAR, |_ctx, window, cx| {
        panel_handle(cx.new(|cx| SnippetsPanel::new(window, cx)))
    });
    register_panel(cx, PANEL_SENDER, |_ctx, window, cx| {
        panel_handle(cx.new(|cx| SenderPanel::new(window, cx)))
    });
    register_panel(cx, PANEL_TRANSFERS, |_ctx, _window, cx| {
        panel_handle(cx.new(TransferQueuePanel::new))
    });
}

/// Wrap a typed [`Panel`] entity into a dock-compatible [`BasePanelView`].
pub(crate) fn into_dock_panel<P: Panel>(entity: Entity<P>) -> Arc<dyn BasePanelView> {
    panel_handle(entity)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_panel_state_round_trips_title_and_tab_color_and_defaults_legacy() {
        let state_colored = build_terminal_panel_state("prod-db", Some(TabColor::PROD_RED));
        let parsed = parse_terminal_panel_payload(&state_colored.info).expect("parse colored");
        assert_eq!(parsed.title, "prod-db");
        assert_eq!(parsed.tab_color, Some(TabColor::PROD_RED));

        let state_plain = build_terminal_panel_state("Local Shell 2", None);
        let parsed_plain = parse_terminal_panel_payload(&state_plain.info).expect("parse plain");
        assert_eq!(parsed_plain.title, "Local Shell 2");
        assert_eq!(parsed_plain.tab_color, None);

        // Legacy v1 layout.json payload with no `tab_color` key
        let legacy_info = PanelInfo::panel(serde_json::json!({ "title": "Local Shell 1" }));
        let parsed_legacy = parse_terminal_panel_payload(&legacy_info).expect("parse legacy");
        assert_eq!(parsed_legacy.title, "Local Shell 1");
        assert_eq!(parsed_legacy.tab_color, None);

        // Color cycling loop
        let c1 = next_tab_color(None);
        let c2 = next_tab_color(c1);
        let c3 = next_tab_color(c2);
        let c4 = next_tab_color(c3);
        let c5 = next_tab_color(c4);
        assert_eq!(c1, Some(TabColor::PROD_RED));
        assert_eq!(c2, Some(TabColor::STAGING_YELLOW));
        assert_eq!(c3, Some(TabColor::DEV_GREEN));
        assert_eq!(c4, Some(TAB_COLOR_BLUE));
        assert_eq!(c5, None);
    }

    #[test]
    fn terminal_panel_payload_supports_saved_session_and_legacy_defaults() {
        let sid = new_session_id();
        let saved_state = build_terminal_panel_state_with_kind(
            "Mainland_openwrt",
            Some(TabColor::STAGING_YELLOW),
            RestoredSessionKind::SavedSession {
                session_id: sid,
                subtitle: Some("root@192.168.1.1".to_owned()),
            },
        );
        let parsed = parse_terminal_panel_payload(&saved_state.info).expect("parse saved");
        assert_eq!(parsed.title, "Mainland_openwrt");
        assert_eq!(parsed.tab_color, Some(TabColor::STAGING_YELLOW));
        assert_eq!(
            parsed.session_kind,
            RestoredSessionKind::SavedSession {
                session_id: sid,
                subtitle: Some("root@192.168.1.1".to_owned()),
            }
        );

        // Legacy v0.1.0 layout JSON without `session_kind` defaults to Local
        let legacy_remote_info = PanelInfo::panel(serde_json::json!({
            "title": "Mainland_openwrt",
            "tab_color": { "r": 248, "g": 81, "b": 73 }
        }));
        let parsed_legacy =
            parse_terminal_panel_payload(&legacy_remote_info).expect("parse legacy");
        assert_eq!(parsed_legacy.session_kind, RestoredSessionKind::Local);

        // Legacy remote titles must not be reused as local shell tab names
        assert_eq!(
            normalize_restored_local_title(Some(parsed_legacy.title)),
            None
        );
        assert_eq!(
            normalize_restored_local_title(Some("Local Shell 3".to_owned())),
            Some("Local Shell 3".to_owned())
        );
        assert_eq!(
            normalize_restored_local_title(Some("Local PTY".to_owned())),
            Some("Local PTY".to_owned())
        );
        assert_eq!(normalize_restored_local_title(Some("   ".to_owned())), None);

        // RetryTarget and TerminalPanelEvent equality checks
        assert_eq!(
            RetryTarget::SavedSession(sid),
            RetryTarget::SavedSession(sid)
        );
        assert_ne!(RetryTarget::LocalPty, RetryTarget::SavedSession(sid));
        assert_eq!(
            TerminalPanelEvent::EditSessionRequested(sid),
            TerminalPanelEvent::EditSessionRequested(sid)
        );
    }

    #[test]
    fn next_available_local_shell_title_reuses_lowest_closed_number() {
        assert_eq!(
            next_available_local_shell_title(Vec::<&str>::new()),
            "Local Shell 1"
        );
        assert_eq!(
            next_available_local_shell_title(["Local Shell 1"]),
            "Local Shell 2"
        );
        // Closing Local Shell 2 leaves only 1 -> next is 2 again.
        assert_eq!(
            next_available_local_shell_title(["Local Shell 1", "prod-ssh"]),
            "Local Shell 2"
        );
        // Closing Local Shell 1 leaves 2 -> next reuses 1.
        assert_eq!(
            next_available_local_shell_title(["Local Shell 2"]),
            "Local Shell 1"
        );
        // Closing all local shells with SSH tabs still open resets to 1.
        assert_eq!(
            next_available_local_shell_title(["prod-ssh", "staging-ssh"]),
            "Local Shell 1"
        );
        // Case-insensitive matching and gap filling.
        assert_eq!(
            next_available_local_shell_title(["local shell 1", "LOCAL SHELL 3"]),
            "Local Shell 2"
        );
    }
}
