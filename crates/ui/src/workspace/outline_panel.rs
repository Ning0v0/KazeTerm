//! Live Right-dock `HistoryOutlinePanel` (`PANEL_OUTLINE`) displaying `OSC 133` command blocks,
//! exit-status badges, collapsible output toggles, and click-to-jump terminal navigation.

use std::time::Duration;

use core_types::SessionId;
use gpui_kit::{
    App, Context, EventEmitter, FocusHandle, Focusable, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task,
    WeakEntity, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::{BasePanel, Panel, PanelEvent},
    },
    div, px,
};
use term_engine::{CommandBlock, TerminalEngine};

use crate::theme::RADIUS_INPUT;
use crate::workspace::WorkspaceView;
use crate::workspace::intelligence_state::WorkspaceIntelligenceHandle;
use crate::workspace::layout::PANEL_OUTLINE;

const OUTLINE_POLL_INTERVAL: Duration = Duration::from_millis(150);

/// Pure, headless-testable state snapshot for [`HistoryOutlinePanel`].
#[derive(Debug, Default, Clone)]
pub struct OutlineSnapshot {
    pub session_id: Option<SessionId>,
    pub session_title: String,
    pub blocks: Vec<CommandBlock>,
    pub history_size: usize,
    pub blocks_generation: u64,
    pub selected_block_id: Option<u64>,
}

impl OutlineSnapshot {
    pub fn new() -> Self {
        Self::default()
    }

    /// Synchronize snapshot from the currently active terminal engine, returning `true` when changed.
    pub fn sync_from_engine(
        &mut self,
        session_id: Option<SessionId>,
        title: String,
        engine: Option<&TerminalEngine>,
    ) -> bool {
        let Some(engine) = engine else {
            let changed = self.session_id.is_some()
                || !self.blocks.is_empty()
                || !self.session_title.is_empty();
            if changed {
                self.session_id = None;
                self.session_title.clear();
                self.blocks.clear();
                self.history_size = 0;
                self.blocks_generation = 0;
                self.selected_block_id = None;
            }
            return changed;
        };

        let next_gen = engine.command_blocks_generation();
        let next_history = engine.history_size();
        let same_session = self.session_id == session_id;
        if same_session
            && self.session_title == title
            && self.blocks_generation == next_gen
            && self.history_size == next_history
        {
            return false;
        }

        self.session_id = session_id;
        self.session_title = title;
        self.blocks = engine.command_blocks();
        self.history_size = next_history;
        self.blocks_generation = next_gen;
        if let Some(selected) = self.selected_block_id
            && !self.blocks.iter().any(|b| b.id == selected)
        {
            self.selected_block_id = None;
        }
        true
    }

    /// Convert a block's `prompt_line` into a 1-based line number from scrollback top.
    pub fn display_line_number(&self, block: &CommandBlock) -> usize {
        (self.history_size as i32 + block.prompt_line + 1).max(1) as usize
    }

    /// Jump `engine` directly to `block_id` (unfolding if folded) and mark it selected.
    pub fn select_and_jump(&mut self, engine: &TerminalEngine, block_id: u64) -> bool {
        if !engine.jump_to_block(block_id) {
            return false;
        }
        self.selected_block_id = Some(block_id);
        self.blocks = engine.command_blocks();
        self.blocks_generation = engine.command_blocks_generation();
        true
    }

    /// Toggle folded state for `block_id` on `engine` and refresh the snapshot block list.
    pub fn toggle_fold(&mut self, engine: &TerminalEngine, block_id: u64) -> bool {
        if !engine.toggle_fold_block(block_id) {
            return false;
        }
        self.blocks = engine.command_blocks();
        self.blocks_generation = engine.command_blocks_generation();
        true
    }
}

/// Right-dock History Outline showing `OSC 133` commands, exit badges, fold toggles, and jump navigation.
pub struct HistoryOutlinePanel {
    focus_handle: FocusHandle,
    workspace: Option<WeakEntity<WorkspaceView>>,
    snapshot: OutlineSnapshot,
    _poll_task: Task<()>,
}

impl HistoryOutlinePanel {
    /// Construct the live Right-dock Outline panel synced with the active center terminal.
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let workspace = cx
            .try_global::<WorkspaceIntelligenceHandle>()
            .map(|h| h.workspace.clone());

        let poll_task = cx.spawn(async move |this, cx| {
            loop {
                let keep_going = cx.update(|cx| {
                    let Some(panel) = this.upgrade() else {
                        return false;
                    };
                    panel.update(cx, |panel, cx| {
                        panel.refresh_from_workspace(cx);
                    });
                    true
                });
                if !keep_going {
                    break;
                }
                cx.background_executor().timer(OUTLINE_POLL_INTERVAL).await;
            }
        });

        Self {
            focus_handle: cx.focus_handle(),
            workspace,
            snapshot: OutlineSnapshot::new(),
            _poll_task: poll_task,
        }
    }

    fn refresh_from_workspace(&mut self, cx: &mut Context<Self>) {
        let active = self
            .workspace
            .as_ref()
            .and_then(|w| w.upgrade())
            .and_then(|ws| ws.read(cx).active_terminal_engine(cx));

        let changed = match active {
            Some((sid, title, engine)) => {
                self.snapshot
                    .sync_from_engine(Some(sid), title, Some(engine.as_ref()))
            }
            None => self.snapshot.sync_from_engine(None, String::new(), None),
        };
        if changed {
            cx.notify();
        }
    }

    fn on_click_block(&mut self, block_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = self.workspace.as_ref().and_then(|w| w.upgrade()) else {
            return;
        };
        let jumped = ws.update(cx, |ws, cx| {
            ws.jump_active_terminal_to_block(block_id, window, cx)
        });
        if jumped {
            self.snapshot.selected_block_id = Some(block_id);
            self.refresh_from_workspace(cx);
            cx.notify();
        }
    }

    fn on_toggle_fold(&mut self, block_id: u64, cx: &mut Context<Self>) {
        let Some(ws) = self.workspace.as_ref().and_then(|w| w.upgrade()) else {
            return;
        };
        let changed = ws.update(cx, |ws, cx| {
            ws.toggle_active_terminal_fold_block(block_id, cx)
        });
        if changed {
            self.refresh_from_workspace(cx);
            cx.notify();
        }
    }

    fn on_set_all_folded(&mut self, folded: bool, cx: &mut Context<Self>) {
        let Some(ws) = self.workspace.as_ref().and_then(|w| w.upgrade()) else {
            return;
        };
        let changed = ws.update(cx, |ws, cx| ws.set_active_terminal_all_folded(folded, cx));
        if changed > 0 {
            self.refresh_from_workspace(cx);
            cx.notify();
        }
    }
}

impl EventEmitter<PanelEvent> for HistoryOutlinePanel {}

impl Focusable for HistoryOutlinePanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for HistoryOutlinePanel {
    fn panel_name(&self) -> &'static str {
        PANEL_OUTLINE
    }

    fn closable(&self, _cx: &App) -> bool {
        false
    }

    fn zoomable(&self, _cx: &App) -> bool {
        false
    }
}

impl Panel for HistoryOutlinePanel {
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Outline"))
    }

    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        "Outline"
    }

    fn inner_padding(&self, _cx: &App) -> bool {
        true
    }
}

fn exit_status_badge(
    block: &CommandBlock,
    success: Hsla,
    danger: Hsla,
    warning: Hsla,
) -> (String, Hsla) {
    match block.exit_code {
        Some(0) => ("✓".to_owned(), success),
        Some(code) => (format!("✗ {code}"), danger),
        None => ("●".to_owned(), warning),
    }
}

impl Render for HistoryOutlinePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let border = theme.border;
        let secondary = theme.secondary;
        let accent = theme.accent;
        let accent_fg = theme.accent_foreground;
        let danger = theme.danger;

        let has_foldable = self.snapshot.blocks.iter().any(CommandBlock::is_foldable);
        let session_header = if self.snapshot.session_title.is_empty() {
            "No Active Terminal".to_owned()
        } else {
            format!(
                "{} ({})",
                self.snapshot.session_title,
                self.snapshot.blocks.len()
            )
        };

        let mut header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(4.0))
            .child(div().text_xs().text_color(fg).child(session_header));

        if has_foldable {
            header = header.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        Button::new("outline-fold-all")
                            .xsmall()
                            .ghost()
                            .label("Fold")
                            .on_click(cx.listener(|this, _ev, _w, cx| {
                                this.on_set_all_folded(true, cx);
                            })),
                    )
                    .child(
                        Button::new("outline-expand-all")
                            .xsmall()
                            .ghost()
                            .label("Expand")
                            .on_click(cx.listener(|this, _ev, _w, cx| {
                                this.on_set_all_folded(false, cx);
                            })),
                    ),
            );
        }

        let mut list = div()
            .id("outline-blocks-scroll-list")
            .flex_1()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .rounded(px(RADIUS_INPUT))
            .border_1()
            .border_color(border)
            .p(px(4.0));

        if self.snapshot.blocks.is_empty() {
            list = list.child(
                div()
                    .p(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_xs()
                            .text_color(fg)
                            .child("No OSC 133 command blocks captured yet."),
                    )
                    .child(
                        div().text_xs().text_color(muted).child(
                            "Enable shell integration emitting OSC 133 A/B/C/D markers to navigate and fold outputs.",
                        ),
                    ),
            );
        } else {
            for (idx, block) in self.snapshot.blocks.iter().enumerate() {
                let block_id = block.id;
                let is_selected = self.snapshot.selected_block_id == Some(block_id);
                let row_bg = if is_selected { accent } else { secondary };
                let (status_label, status_color) = exit_status_badge(
                    block,
                    theme.success_foreground,
                    danger,
                    theme.warning_foreground,
                );
                let line_num = self.snapshot.display_line_number(block);
                let cmd_label = if block.command_preview.trim().is_empty() {
                    "(command)".to_owned()
                } else {
                    block.command_preview.clone()
                };
                let count = block.output_line_count();
                let count_label = match count {
                    0 => "no output".to_owned(),
                    1 => "1 line".to_owned(),
                    n => format!("{n} lines"),
                };
                let fold_glyph = if block.folded { "▶" } else { "▼" };

                let fold_el = if block.is_foldable() {
                    div()
                        .id(("outline-fold-btn", idx))
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(px(3.0))
                        .border_1()
                        .border_color(border)
                        .text_xs()
                        .text_color(accent_fg)
                        .cursor_pointer()
                        .child(fold_glyph)
                        .on_click(cx.listener(move |this, _ev, _w, cx| {
                            this.on_toggle_fold(block_id, cx);
                        }))
                        .into_any_element()
                } else {
                    div()
                        .w(px(20.0))
                        .text_xs()
                        .text_color(muted)
                        .child("·")
                        .into_any_element()
                };

                let jump_el = div()
                    .id(("outline-jump-row", idx))
                    .flex_1()
                    .overflow_hidden()
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .on_click(cx.listener(move |this, _ev, window, cx| {
                        this.on_click_block(block_id, window, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .px(px(4.0))
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .border_1()
                                            .border_color(border)
                                            .bg(secondary)
                                            .text_xs()
                                            .text_color(status_color)
                                            .child(status_label),
                                    )
                                    .child(div().text_xs().text_color(fg).child(cmd_label)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(format!("L{line_num}")),
                            ),
                    )
                    .child(div().text_xs().text_color(muted).child(if block.folded {
                        format!("{count_label} (folded)")
                    } else {
                        count_label
                    }));

                list = list.child(
                    div()
                        .id(("outline-block-card", idx))
                        .p(px(5.0))
                        .rounded(px(RADIUS_INPUT))
                        .border_1()
                        .border_color(border)
                        .bg(row_bg)
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(6.0))
                        .child(fold_el)
                        .child(jump_el),
                );
            }
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .overflow_hidden()
            .bg(secondary)
            .p(px(8.0))
            .child(header)
            .child(list)
    }
}

#[cfg(test)]
mod tests {
    use core_types::{TerminalSize, new_session_id};
    use term_engine::{TerminalConfig, TerminalEngine};

    use super::*;

    #[test]
    fn outline_snapshot_syncs_blocks_folds_and_jumps_on_live_engine() {
        let engine = TerminalEngine::new(TerminalConfig::new(TerminalSize::new(40, 6)));
        let sid = new_session_id();
        let mut outline = OutlineSnapshot::new();

        // Feed two completed blocks (pass & fail) pushing block 1 into scrollback, plus one running block.
        let stream = concat!(
            "\x1b]133;A\x07$ \x1b]133;B\x07ls -la\r\n",
            "\x1b]133;C\x07a1\r\na2\r\na3\r\na4\r\n\x1b]133;D;0\x07",
            "\x1b]133;A\x07$ \x1b]133;B\x07make test\r\n",
            "\x1b]133;C\x07err-1\r\nerr-2\r\n\x1b]133;D;1\x07",
            "\x1b]133;A\x07$ \x1b]133;B\x07tail -f app.log\r\n",
            "\x1b]133;C\x07listening...\r\n",
        );
        engine.feed_bytes(stream.as_bytes());

        assert!(outline.sync_from_engine(Some(sid), "prod".to_owned(), Some(&engine)));
        assert!(!outline.sync_from_engine(Some(sid), "prod".to_owned(), Some(&engine)));
        assert_eq!(outline.blocks.len(), 3);
        assert_eq!(outline.blocks[0].exit_code, Some(0));
        assert_eq!(outline.blocks[1].exit_code, Some(1));
        assert!(outline.blocks[2].is_running());
        assert_eq!(outline.display_line_number(&outline.blocks[0]), 1);

        let first_id = outline.blocks[0].id;
        assert!(outline.toggle_fold(&engine, first_id));
        assert!(outline.blocks[0].folded);
        assert!(!outline.toggle_fold(&engine, 99_999));

        assert!(outline.select_and_jump(&engine, first_id));
        assert_eq!(outline.selected_block_id, Some(first_id));
        assert!(!outline.blocks[0].folded);
        assert!(engine.display_offset() > 0);
        assert_eq!(engine.snapshot().line_text(0).as_deref(), Some("$ ls -la"));
    }
}
