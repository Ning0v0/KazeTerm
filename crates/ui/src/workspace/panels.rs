//! Dockable workspace panels registered with `gpui-component`'s `DockArea`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use core_types::{SessionId, new_session_id};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Window,
    component::{
        ActiveTheme as _,
        dock::{
            BasePanel, BasePanelView, Panel, PanelBuildContext, PanelEvent, PanelInfo, PanelState,
            panel_handle, register_panel,
        },
    },
    div, px,
};
use protocol::{LocalPtyConfig, LocalPtyTransport};
use term_engine::{TerminalConfig, TerminalEngine};

use crate::terminal_view::TerminalView;
use crate::workspace::layout::{
    PANEL_OUTLINE, PANEL_QUICK_BAR, PANEL_SENDER, PANEL_SESSIONS, PANEL_SFTP, PANEL_TERMINAL,
    PANEL_TRANSFERS,
};

static NEXT_TERMINAL_SEQ: AtomicUsize = AtomicUsize::new(1);

fn next_default_terminal_title() -> String {
    let seq = NEXT_TERMINAL_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("Local Shell {seq}")
}

/// Dockable center-area panel hosting one live GPU-accelerated [`TerminalView`] session.
pub struct TerminalPanel {
    session_id: SessionId,
    title: SharedString,
    is_active: bool,
    focus_handle: FocusHandle,
    terminal: Result<Entity<TerminalView>, String>,
}

impl TerminalPanel {
    /// Spawn a new live local PTY session inside a dockable [`TerminalPanel`].
    pub fn spawn_local(title: Option<String>, cx: &mut Context<Self>) -> Self {
        let session_id = new_session_id();
        let resolved_title = title
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(next_default_terminal_title);

        let engine = Arc::new(TerminalEngine::new(TerminalConfig::default()));
        let terminal = match LocalPtyTransport::spawn(LocalPtyConfig::default()) {
            Ok((pty, events)) => {
                let transport = Arc::new(pty);
                Ok(cx.new(|cx| TerminalView::new(engine, transport, events, cx)))
            }
            Err(err) => Err(format!("Failed to launch local shell: {err}")),
        };

        Self {
            session_id,
            title: SharedString::from(resolved_title),
            is_active: false,
            focus_handle: cx.focus_handle(),
            terminal,
        }
    }

    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    pub fn title_text(&self) -> &SharedString {
        &self.title
    }

    pub fn is_active(&self) -> bool {
        self.is_active
    }

    pub fn grid_size(&self, cx: &App) -> Option<(usize, usize)> {
        self.terminal
            .as_ref()
            .ok()
            .map(|view| view.read(cx).grid_size())
    }

    pub fn terminal_focus_handle(&self, cx: &App) -> Option<FocusHandle> {
        self.terminal
            .as_ref()
            .ok()
            .map(|view| view.read(cx).focus_handle().clone())
    }
}

impl EventEmitter<PanelEvent> for TerminalPanel {}

impl Focusable for TerminalPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.terminal {
            Ok(view) => view.read(cx).focus_handle().clone(),
            Err(_) => self.focus_handle.clone(),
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
        if active && let Ok(view) = &self.terminal {
            let fh = view.read(cx).focus_handle().clone();
            window.focus(&fh, cx);
        }
        cx.notify();
    }

    fn on_removed(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(view) = &self.terminal {
            view.read(cx).close_transport();
        }
    }

    fn dump(&self, _cx: &App) -> PanelState {
        PanelState {
            panel_name: PANEL_TERMINAL.to_owned(),
            children: Vec::new(),
            info: PanelInfo::panel(serde_json::json!({ "title": self.title.as_ref() })),
        }
    }
}

impl Panel for TerminalPanel {
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(self.title.clone())
    }

    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.title.clone()
    }

    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}

impl Render for TerminalPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.terminal {
            Ok(view) => div().size_full().overflow_hidden().child(view.clone()),
            Err(message) => {
                let theme = cx.theme();
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(message.clone())
            }
        }
    }
}

macro_rules! define_placeholder_panel {
    ($struct_name:ident, $panel_name:expr, $title:expr, $subtitle:expr, $detail:expr) => {
        /// Placeholder dockable panel prepared for upcoming M3/M4/M5 feature integration.
        pub struct $struct_name {
            focus_handle: FocusHandle,
        }

        impl $struct_name {
            pub fn new(cx: &mut Context<Self>) -> Self {
                Self {
                    focus_handle: cx.focus_handle(),
                }
            }
        }

        impl EventEmitter<PanelEvent> for $struct_name {}

        impl Focusable for $struct_name {
            fn focus_handle(&self, _cx: &App) -> FocusHandle {
                self.focus_handle.clone()
            }
        }

        impl BasePanel for $struct_name {
            fn panel_name(&self) -> &'static str {
                $panel_name
            }

            fn closable(&self, _cx: &App) -> bool {
                false
            }

            fn zoomable(&self, _cx: &App) -> bool {
                false
            }
        }

        impl Panel for $struct_name {
            fn tab_name(&self, _cx: &App) -> Option<SharedString> {
                Some(SharedString::from($title))
            }

            fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                $title
            }

            fn inner_padding(&self, _cx: &App) -> bool {
                true
            }
        }

        impl Render for $struct_name {
            fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                render_placeholder_body($title, $subtitle, $detail, cx)
            }
        }
    };
}

define_placeholder_panel!(
    SessionManagerPanel,
    PANEL_SESSIONS,
    "Sessions",
    "Encrypted Session Tree (M3 Task 3)",
    "Saved SSH profiles, folders, tags, and OpenSSH/PuTTY/Xshell imports will appear here."
);

define_placeholder_panel!(
    SftpExplorerPanel,
    PANEL_SFTP,
    "SFTP",
    "Multiplexed SFTP Explorer (M4)",
    "Remote filesystem browser synchronized with active SSH sessions via OSC 7."
);

define_placeholder_panel!(
    OutlinePanel,
    PANEL_OUTLINE,
    "Outline",
    "Command History Outline (M5)",
    "OSC 133 semantic command block navigation and collapsible output index."
);

define_placeholder_panel!(
    QuickBarPanel,
    PANEL_QUICK_BAR,
    "Quick Bar",
    "Parameterized Quick Commands (M5)",
    "Reusable snippet buttons and one-click server telemetry macros."
);

define_placeholder_panel!(
    SenderPanel,
    PANEL_SENDER,
    "Sender",
    "Multi-Line Command Sender (M5)",
    "Compose multi-line commands targeting Current Tab, Tab Group, or Broadcast All."
);

define_placeholder_panel!(
    TransferQueuePanel,
    PANEL_TRANSFERS,
    "Transfers",
    "SFTP Transfer Queue (M4)",
    "Concurrent upload/download progress, speed metrics, and conflict policies."
);

fn render_placeholder_body(
    title: &'static str,
    subtitle: &'static str,
    detail: &'static str,
    cx: &App,
) -> gpui_kit::Div {
    let theme = cx.theme();
    div()
        .size_full()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .p(px(12.0))
        .child(div().text_sm().text_color(theme.foreground).child(title))
        .child(
            div()
                .text_xs()
                .text_color(theme.accent_foreground)
                .child(subtitle),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(detail),
        )
}

fn persisted_terminal_title(ctx: &PanelBuildContext<'_>) -> Option<String> {
    let PanelInfo::Panel(value) = ctx.info() else {
        return None;
    };
    value
        .get("title")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned)
}

/// Register all 7 workspace panels in `gpui-component`'s global [`gpui_kit::component::dock::PanelRegistry`].
pub fn register_workspace_panels(cx: &mut App) {
    register_panel(cx, PANEL_TERMINAL, |ctx, _window, cx| {
        let title = persisted_terminal_title(&ctx);
        panel_handle(cx.new(|cx| TerminalPanel::spawn_local(title, cx)))
    });
    register_panel(cx, PANEL_SESSIONS, |_ctx, _window, cx| {
        panel_handle(cx.new(SessionManagerPanel::new))
    });
    register_panel(cx, PANEL_SFTP, |_ctx, _window, cx| {
        panel_handle(cx.new(SftpExplorerPanel::new))
    });
    register_panel(cx, PANEL_OUTLINE, |_ctx, _window, cx| {
        panel_handle(cx.new(OutlinePanel::new))
    });
    register_panel(cx, PANEL_QUICK_BAR, |_ctx, _window, cx| {
        panel_handle(cx.new(QuickBarPanel::new))
    });
    register_panel(cx, PANEL_SENDER, |_ctx, _window, cx| {
        panel_handle(cx.new(SenderPanel::new))
    });
    register_panel(cx, PANEL_TRANSFERS, |_ctx, _window, cx| {
        panel_handle(cx.new(TransferQueuePanel::new))
    });
}

/// Wrap a typed [`Panel`] entity into a dock-compatible [`BasePanelView`].
pub(crate) fn into_dock_panel<P: Panel>(entity: Entity<P>) -> Arc<dyn BasePanelView> {
    panel_handle(entity)
}
