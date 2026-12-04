//! Bottom-dock multi-line command Sender & broadcast router (`PANEL_SENDER`).

use std::sync::Arc;
use std::time::Duration;

use core_types::{Bytes, SessionId, SessionTransport, TabColor};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, WeakEntity, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::{BasePanel, Panel, PanelEvent},
        input::{InputEvent, Textarea, TextareaState},
    },
    div, px,
};

use crate::workspace::WorkspaceView;
use crate::workspace::intelligence_state::WorkspaceIntelligenceHandle;
use crate::workspace::layout::PANEL_SENDER;

const SENDER_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Broadcast destination scope selected inside [`SenderPanel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SendTarget {
    /// Deliver only to the active terminal tab.
    #[default]
    CurrentTab,
    /// Deliver to all connected tabs sharing the active tab's [`TabColor`] group (or active tab if ungrouped).
    SameGroup,
    /// Broadcast simultaneously to every connected terminal tab across the workspace.
    AllTabs,
}

/// Lightweight per-tab routing metadata passed to [`resolve_broadcast_targets`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BroadcastTargetInfo {
    pub session_id: SessionId,
    pub tab_color: Option<TabColor>,
    pub is_active: bool,
    pub is_connected: bool,
}

/// Resolve the exact ordered list of connected [`SessionId`]s matching `target`.
pub fn resolve_broadcast_targets(
    tabs: &[BroadcastTargetInfo],
    target: SendTarget,
) -> Vec<SessionId> {
    if tabs.is_empty() {
        return Vec::new();
    }

    let active = tabs
        .iter()
        .find(|tab| tab.is_active)
        .or_else(|| tabs.first());

    match target {
        SendTarget::CurrentTab => active
            .filter(|tab| tab.is_connected)
            .map(|tab| vec![tab.session_id])
            .unwrap_or_default(),
        SendTarget::SameGroup => {
            let Some(active) = active else {
                return Vec::new();
            };
            match active.tab_color {
                Some(color) => tabs
                    .iter()
                    .filter(|tab| tab.is_connected && tab.tab_color == Some(color))
                    .map(|tab| tab.session_id)
                    .collect(),
                None => {
                    if active.is_connected {
                        vec![active.session_id]
                    } else {
                        Vec::new()
                    }
                }
            }
        }
        SendTarget::AllTabs => tabs
            .iter()
            .filter(|tab| tab.is_connected)
            .map(|tab| tab.session_id)
            .collect(),
    }
}

/// Normalize line endings (`\r\n` -> `\n`) and optionally append a trailing newline before sending.
pub fn format_sender_payload(text: &str, append_newline: bool) -> Vec<u8> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut normalized = text.replace("\r\n", "\n");
    if append_newline && !normalized.is_empty() && !normalized.ends_with('\n') {
        normalized.push('\n');
    }
    normalized.into_bytes()
}

/// Async helper writing `payload` concurrently to every matched connected [`SessionTransport`].
pub async fn broadcast_bytes_to_transports(
    transports: &[(SessionId, Option<Arc<dyn SessionTransport>>)],
    tabs: &[BroadcastTargetInfo],
    target: SendTarget,
    payload: Bytes,
) -> usize {
    if payload.is_empty() {
        return 0;
    }
    let target_ids = resolve_broadcast_targets(tabs, target);
    let mut sent = 0usize;
    for sid in target_ids {
        if let Some((_, Some(transport))) = transports.iter().find(|(id, _)| *id == sid)
            && transport.send_input(payload.clone()).await.is_ok()
        {
            sent += 1;
        }
    }
    sent
}

/// Live Bottom-dock Multi-Line Command Sender & Broadcast Router (`PANEL_SENDER`).
pub struct SenderPanel {
    focus_handle: FocusHandle,
    workspace: Option<WeakEntity<WorkspaceView>>,
    editor: Entity<TextareaState>,
    target: SendTarget,
    append_newline: bool,
    last_sent: Option<String>,
    status_notice: Option<String>,
    counts: (usize, usize, usize),
    _subscriptions: Vec<Subscription>,
    _poll_task: Task<()>,
}

impl SenderPanel {
    /// Construct the Bottom-dock Multi-Line [`SenderPanel`].
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let workspace = cx
            .try_global::<WorkspaceIntelligenceHandle>()
            .map(|h| h.workspace.clone());

        let editor = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Multi-line command... (Enter: newline, Cmd/Ctrl+Enter: send)")
        });
        let sub = cx.subscribe_in(&editor, window, |this, _, event, window, cx| {
            if matches!(
                event,
                InputEvent::PressEnter {
                    secondary: true,
                    ..
                }
            ) {
                this.send_payload(window, cx);
            }
        });

        let poll_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(SENDER_POLL_INTERVAL).await;
                let keep_going = cx.update(|cx| {
                    let Some(panel) = this.upgrade() else {
                        return false;
                    };
                    panel.update(cx, |panel, cx| {
                        panel.refresh_counts(cx);
                    });
                    true
                });
                if !keep_going {
                    break;
                }
            }
        });

        let mut panel = Self {
            focus_handle: cx.focus_handle(),
            workspace,
            editor,
            target: SendTarget::CurrentTab,
            append_newline: true,
            last_sent: None,
            status_notice: None,
            counts: (0, 0, 0),
            _subscriptions: vec![sub],
            _poll_task: poll_task,
        };
        panel.refresh_counts(cx);
        panel
    }

    fn refresh_counts(&mut self, cx: &mut Context<Self>) {
        let next = self
            .workspace
            .as_ref()
            .and_then(|w| w.upgrade())
            .map(|ws| {
                let (cur, grp, all, _) = ws.read(cx).broadcast_target_counts(cx);
                (cur, grp, all)
            })
            .unwrap_or((0, 0, 0));
        if next != self.counts {
            self.counts = next;
            cx.notify();
        }
    }

    fn send_payload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.editor.read(cx).value().to_string();
        let payload = format_sender_payload(&raw, self.append_newline);
        if payload.is_empty() {
            self.status_notice = Some("Enter a command before sending.".to_owned());
            cx.notify();
            return;
        }

        let Some(ws) = self.workspace.as_ref().and_then(|w| w.upgrade()) else {
            self.status_notice = Some("Workspace unavailable.".to_owned());
            cx.notify();
            return;
        };

        let target = self.target;
        let sent = ws.update(cx, |ws, cx| ws.broadcast_input(target, payload, cx));
        if sent > 0 {
            self.last_sent = Some(raw);
            self.editor.update(cx, |state, cx| {
                state.set_value("", window, cx);
            });
            self.status_notice = Some(format!(
                "Sent to {sent} tab{}.",
                if sent == 1 { "" } else { "s" }
            ));
        } else {
            self.status_notice = Some("No connected target tabs.".to_owned());
        }
        self.refresh_counts(cx);
        cx.notify();
    }

    fn recall_last(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prev) = self.last_sent.clone() else {
            self.status_notice = Some("No previous payload to recall.".to_owned());
            cx.notify();
            return;
        };
        self.editor.update(cx, |state, cx| {
            state.set_value(prev, window, cx);
        });
        cx.notify();
    }

    fn clear_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
        self.status_notice = None;
        cx.notify();
    }
}

impl EventEmitter<PanelEvent> for SenderPanel {}

impl Focusable for SenderPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for SenderPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_SENDER
    }

    fn closable(&self, _cx: &App) -> bool {
        false
    }

    fn zoomable(&self, _cx: &App) -> bool {
        false
    }
}

impl Panel for SenderPanel {
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Sender"))
    }

    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        "Sender"
    }

    fn inner_padding(&self, _cx: &App) -> bool {
        true
    }
}

impl Render for SenderPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let border = theme.border;
        let danger = theme.danger;
        let accent_fg = theme.accent_foreground;

        let (cur_count, grp_count, all_count) = self.counts;
        let is_cur = self.target == SendTarget::CurrentTab;
        let is_grp = self.target == SendTarget::SameGroup;
        let is_all = self.target == SendTarget::AllTabs;

        let cur_btn = {
            let btn = Button::new("sender-target-current").xsmall();
            if is_cur { btn.secondary() } else { btn.ghost() }
                .label(format!("Current ({cur_count})"))
                .on_click(cx.listener(|this, _ev, _w, cx| {
                    this.target = SendTarget::CurrentTab;
                    cx.notify();
                }))
        };
        let grp_btn = {
            let btn = Button::new("sender-target-group").xsmall();
            if is_grp { btn.secondary() } else { btn.ghost() }
                .label(format!("Group ({grp_count})"))
                .on_click(cx.listener(|this, _ev, _w, cx| {
                    this.target = SendTarget::SameGroup;
                    cx.notify();
                }))
        };
        let all_btn = {
            let btn = Button::new("sender-target-all").xsmall();
            if is_all { btn.danger() } else { btn.ghost() }
                .label(format!("All ({all_count})"))
                .on_click(cx.listener(|this, _ev, _w, cx| {
                    this.target = SendTarget::AllTabs;
                    cx.notify();
                }))
        };

        let nl_btn = {
            let btn = Button::new("sender-toggle-nl").xsmall();
            if self.append_newline {
                btn.secondary()
            } else {
                btn.ghost()
            }
            .label(if self.append_newline {
                "+ \\n: ON"
            } else {
                "+ \\n: OFF"
            })
            .on_click(cx.listener(|this, _ev, _w, cx| {
                this.append_newline = !this.append_newline;
                cx.notify();
            }))
        };

        let mut toolbar = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(div().text_xs().text_color(muted).child("Target:"))
                    .child(cur_btn)
                    .child(grp_btn)
                    .child(all_btn)
                    .child(div().w(px(1.0)).h(px(12.0)).bg(border))
                    .child(nl_btn),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        Button::new("sender-recall")
                            .xsmall()
                            .ghost()
                            .label("Recall")
                            .on_click(cx.listener(|this, _ev, w, cx| {
                                this.recall_last(w, cx);
                            })),
                    )
                    .child(
                        Button::new("sender-clear")
                            .xsmall()
                            .ghost()
                            .label("Clear")
                            .on_click(cx.listener(|this, _ev, w, cx| {
                                this.clear_editor(w, cx);
                            })),
                    )
                    .child({
                        let send_btn = Button::new("sender-send").xsmall();
                        if is_all {
                            send_btn.danger().label(format!("Broadcast ({all_count})"))
                        } else {
                            send_btn.primary().label("Send")
                        }
                        .on_click(cx.listener(|this, _ev, w, cx| {
                            this.send_payload(w, cx);
                        }))
                    }),
            );

        if is_all {
            toolbar = toolbar.child(
                div()
                    .text_xs()
                    .text_color(danger)
                    .child(format!("BROADCASTING TO ALL {all_count} CONNECTED TAB(S)")),
            );
        } else if let Some(notice) = &self.status_notice {
            toolbar = toolbar.child(div().text_xs().text_color(accent_fg).child(notice.clone()));
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(toolbar)
            .child(
                div()
                    .flex_1()
                    .size_full()
                    .child(Textarea::new(&self.editor).xsmall().h(px(110.0))),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use core_types::{SftpClient, TerminalSize, TransportResult, async_trait, new_session_id};

    use super::*;

    struct MockBroadcastTransport {
        received: Arc<Mutex<Vec<Vec<u8>>>>,
    }

    impl MockBroadcastTransport {
        fn new() -> Self {
            Self {
                received: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn chunks(&self) -> Vec<Vec<u8>> {
            self.received.lock().expect("received lock").clone()
        }
    }

    #[async_trait]
    impl SessionTransport for MockBroadcastTransport {
        async fn send_input(&self, data: Bytes) -> TransportResult<()> {
            self.received
                .lock()
                .expect("received lock")
                .push(data.to_vec());
            Ok(())
        }

        async fn resize(&self, _size: TerminalSize) -> TransportResult<()> {
            Ok(())
        }

        async fn open_sftp(&self) -> TransportResult<Option<Box<dyn SftpClient>>> {
            Ok(None)
        }

        async fn exec_oneshot(&self, _cmd: &str) -> TransportResult<String> {
            Ok(String::new())
        }

        async fn close(&self) -> TransportResult<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn broadcast_target_routing_and_payload_dispatch_across_modes_and_disconnected_tabs() {
        assert_eq!(
            format_sender_payload("echo hi\r\nls -la", true),
            b"echo hi\nls -la\n"
        );
        assert_eq!(format_sender_payload("echo hi\n", true), b"echo hi\n");
        assert_eq!(format_sender_payload("echo hi", false), b"echo hi");
        assert_eq!(format_sender_payload("", true), b"");

        let red = Some(TabColor::PROD_RED);
        let blue = Some(TabColor::rgb(0x61, 0xAF, 0xEF));

        let sid1 = new_session_id(); // active, red, connected
        let sid2 = new_session_id(); // red, connected
        let sid3 = new_session_id(); // red, connected
        let sid4 = new_session_id(); // red, DISCONNECTED
        let sid5 = new_session_id(); // blue, connected

        let tabs = vec![
            BroadcastTargetInfo {
                session_id: sid1,
                tab_color: red,
                is_active: true,
                is_connected: true,
            },
            BroadcastTargetInfo {
                session_id: sid2,
                tab_color: red,
                is_active: false,
                is_connected: true,
            },
            BroadcastTargetInfo {
                session_id: sid3,
                tab_color: red,
                is_active: false,
                is_connected: true,
            },
            BroadcastTargetInfo {
                session_id: sid4,
                tab_color: red,
                is_active: false,
                is_connected: false,
            },
            BroadcastTargetInfo {
                session_id: sid5,
                tab_color: blue,
                is_active: false,
                is_connected: true,
            },
        ];

        assert_eq!(
            resolve_broadcast_targets(&tabs, SendTarget::CurrentTab),
            vec![sid1]
        );
        assert_eq!(
            resolve_broadcast_targets(&tabs, SendTarget::SameGroup),
            vec![sid1, sid2, sid3]
        );
        assert_eq!(
            resolve_broadcast_targets(&tabs, SendTarget::AllTabs),
            vec![sid1, sid2, sid3, sid5]
        );

        // Ungrouped active tab falls back to active tab only for SameGroup.
        let ungrouped = vec![
            BroadcastTargetInfo {
                session_id: sid1,
                tab_color: None,
                is_active: true,
                is_connected: true,
            },
            BroadcastTargetInfo {
                session_id: sid2,
                tab_color: None,
                is_active: false,
                is_connected: true,
            },
        ];
        assert_eq!(
            resolve_broadcast_targets(&ungrouped, SendTarget::SameGroup),
            vec![sid1]
        );

        // Async transport dispatch across CurrentTab, SameGroup, and AllTabs skips disconnected sid4.
        let t1 = Arc::new(MockBroadcastTransport::new());
        let t2 = Arc::new(MockBroadcastTransport::new());
        let t3 = Arc::new(MockBroadcastTransport::new());
        let t5 = Arc::new(MockBroadcastTransport::new());
        let transports: Vec<(SessionId, Option<Arc<dyn SessionTransport>>)> = vec![
            (sid1, Some(Arc::clone(&t1) as Arc<dyn SessionTransport>)),
            (sid2, Some(Arc::clone(&t2) as Arc<dyn SessionTransport>)),
            (sid3, Some(Arc::clone(&t3) as Arc<dyn SessionTransport>)),
            (sid4, None),
            (sid5, Some(Arc::clone(&t5) as Arc<dyn SessionTransport>)),
        ];

        let payload = Bytes::from(format_sender_payload("uname -a\nuptime", true));
        assert_eq!(
            broadcast_bytes_to_transports(
                &transports,
                &tabs,
                SendTarget::CurrentTab,
                payload.clone()
            )
            .await,
            1
        );
        assert_eq!(
            broadcast_bytes_to_transports(
                &transports,
                &tabs,
                SendTarget::SameGroup,
                payload.clone()
            )
            .await,
            3
        );
        assert_eq!(
            broadcast_bytes_to_transports(&transports, &tabs, SendTarget::AllTabs, payload.clone())
                .await,
            4
        );

        assert_eq!(t1.chunks().len(), 3);
        assert_eq!(t2.chunks().len(), 2);
        assert_eq!(t3.chunks().len(), 2);
        assert_eq!(t5.chunks().len(), 1);
        assert_eq!(t5.chunks()[0], b"uname -a\nuptime\n");
    }
}
