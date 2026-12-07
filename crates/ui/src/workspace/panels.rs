//! Dockable workspace panels registered with `gpui-component`'s `DockArea`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use core_types::{
    ConnectionState, ExpectRule, RecordingFormat, RecordingStatus, RemoteMetrics, SessionId,
    SessionTransport, TabColor, ZmodemProgress, new_session_id,
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, Hsla, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Window,
    component::{
        ActiveTheme as _,
        dock::{
            BasePanel, BasePanelView, Panel, PanelBuildContext, PanelEvent, PanelInfo, PanelState,
            TitleStyle, panel_handle, register_panel,
        },
    },
    div, px,
};
use protocol::{LocalPtyConfig, LocalPtyTransport, RemoteMetricsMonitor, SessionEventReceiver};
use serde::{Deserialize, Serialize};
use term_engine::{SessionRecorder, TerminalConfig, TerminalEngine};

use crate::terminal_palette::rgb_bytes;
use crate::terminal_view::{SessionStateHook, TerminalView};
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

/// Persisted state payload for a [`TerminalPanel`] inside `layout.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalPanelPayload {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_color: Option<TabColor>,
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

/// Build a serialized [`PanelState`] for a terminal tab.
pub fn build_terminal_panel_state(title: &str, tab_color: Option<TabColor>) -> PanelState {
    let payload = TerminalPanelPayload {
        title: title.to_owned(),
        tab_color,
    };
    PanelState {
        panel_name: PANEL_TERMINAL.to_owned(),
        children: Vec::new(),
        info: PanelInfo::panel(serde_json::to_value(payload).unwrap_or(serde_json::Value::Null)),
    }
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

enum TerminalPanelContent {
    Connecting(SharedString),
    Live(Entity<TerminalView>),
    Error(SharedString),
}

/// Dockable center-area panel hosting one live GPU-accelerated [`TerminalView`] session.
pub struct TerminalPanel {
    session_id: SessionId,
    title: SharedString,
    tab_color: Option<TabColor>,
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
            is_active: false,
            closed: false,
            focus_handle: cx.focus_handle(),
            content,
            metrics_monitor: None,
        }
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
        let resolved_title = if title.trim().is_empty() {
            "Connecting...".to_owned()
        } else {
            title
        };
        Self {
            session_id,
            title: SharedString::from(resolved_title),
            tab_color,
            is_active: false,
            closed: false,
            focus_handle: cx.focus_handle(),
            content: TerminalPanelContent::Connecting(status_detail.into()),
            metrics_monitor: None,
        }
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
            TerminalPanelContent::Connecting(_) | TerminalPanelContent::Error(_) => None,
        }
    }

    pub fn terminal_focus_handle(&self, cx: &App) -> Option<FocusHandle> {
        match &self.content {
            TerminalPanelContent::Live(view) => Some(view.read(cx).focus_handle().clone()),
            TerminalPanelContent::Connecting(_) | TerminalPanelContent::Error(_) => None,
        }
    }

    /// Return the underlying [`SessionTransport`] if this tab has finished connecting.
    pub fn transport(&self, cx: &App) -> Option<Arc<dyn SessionTransport>> {
        match &self.content {
            TerminalPanelContent::Live(view) => Some(view.read(cx).transport()),
            TerminalPanelContent::Connecting(_) | TerminalPanelContent::Error(_) => None,
        }
    }

    /// Return the underlying [`TerminalEngine`] if this tab is live.
    pub fn engine(&self, cx: &App) -> Option<Arc<TerminalEngine>> {
        match &self.content {
            TerminalPanelContent::Live(view) => Some(Arc::clone(view.read(cx).engine())),
            TerminalPanelContent::Connecting(_) | TerminalPanelContent::Error(_) => None,
        }
    }

    /// Return the latest decoded `OSC 7` working directory for this tab, if live and known.
    pub fn working_dir(&self, cx: &App) -> Option<String> {
        match &self.content {
            TerminalPanelContent::Live(view) => view.read(cx).working_dir(),
            TerminalPanelContent::Connecting(_) | TerminalPanelContent::Error(_) => None,
        }
    }

    pub fn set_recorder(
        &self,
        next: Option<Arc<SessionRecorder>>,
        cx: &App,
    ) -> Option<Arc<SessionRecorder>> {
        match &self.content {
            TerminalPanelContent::Live(view) => view.read(cx).set_recorder(next),
            TerminalPanelContent::Connecting(_) | TerminalPanelContent::Error(_) => None,
        }
    }

    pub fn recording_format(&self, cx: &App) -> Option<RecordingFormat> {
        match &self.content {
            TerminalPanelContent::Live(view) => view.read(cx).recording_format(),
            TerminalPanelContent::Connecting(_) | TerminalPanelContent::Error(_) => None,
        }
    }

    pub fn recording_status(&self, cx: &App) -> RecordingStatus {
        match &self.content {
            TerminalPanelContent::Live(view) => view.read(cx).recording_status(),
            TerminalPanelContent::Connecting(_) | TerminalPanelContent::Error(_) => {
                RecordingStatus::Idle
            }
        }
    }

    pub fn zmodem_progress(&self, cx: &App) -> Option<ZmodemProgress> {
        match &self.content {
            TerminalPanelContent::Live(view) => view.read(cx).zmodem_progress(),
            TerminalPanelContent::Connecting(_) | TerminalPanelContent::Error(_) => None,
        }
    }

    pub fn cancel_zmodem(&self, cx: &App) {
        if let TerminalPanelContent::Live(view) = &self.content {
            view.read(cx).cancel_zmodem();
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

impl Focusable for TerminalPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.content {
            TerminalPanelContent::Live(view) => view.read(cx).focus_handle().clone(),
            TerminalPanelContent::Connecting(_) | TerminalPanelContent::Error(_) => {
                self.focus_handle.clone()
            }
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
                TerminalPanelContent::Error(_) => {}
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
        build_terminal_panel_state(self.title.as_ref(), self.tab_color)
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
            TerminalPanelContent::Error(message) => {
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
                            .text_color(theme.danger)
                            .child(format!("Connection failed: {}", self.title)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(message.clone()),
                    )
            }
        }
    }
}

fn persisted_terminal_payload(ctx: &PanelBuildContext<'_>) -> (Option<String>, Option<TabColor>) {
    match parse_terminal_panel_payload(ctx.info()) {
        Some(payload) => (Some(payload.title), payload.tab_color),
        None => (None, None),
    }
}

/// Register all 7 workspace panels in `gpui-component`'s global [`gpui_kit::component::dock::PanelRegistry`].
pub fn register_workspace_panels(cx: &mut App) {
    register_panel(cx, PANEL_TERMINAL, |ctx, _window, cx| {
        let (title, tab_color) = persisted_terminal_payload(&ctx);
        panel_handle(cx.new(|cx| TerminalPanel::spawn_local_with_color(title, tab_color, cx)))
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
}
