//! Live Bottom-dock SFTP Transfer Queue panel displaying concurrent uploads and downloads.

use std::sync::Arc;
use std::time::Duration;

use core_types::{TransferDirection, TransferOverwritePolicy};
use gpui_kit::{
    App, Context, EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task,
    Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::{BasePanel, Panel, PanelEvent},
    },
    div, px,
};

use crate::workspace::layout::PANEL_TRANSFERS;
use crate::workspace::sftp_explorer::{format_bytes, format_speed};
use crate::workspace::transfer_manager::{
    TransferJobSnapshot, TransferJobStatus, TransferManager, WorkspaceTransferHandle,
};

const TRANSFER_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Bottom-dock panel listing queued, active, and completed SFTP file transfers.
pub struct TransferQueuePanel {
    focus_handle: FocusHandle,
    manager: Option<Arc<TransferManager>>,
    last_seen_gen: u64,
    jobs: Vec<TransferJobSnapshot>,
    policy: TransferOverwritePolicy,
    _poll_task: Task<()>,
}

impl TransferQueuePanel {
    /// Construct the live Transfer Queue panel wired to [`WorkspaceTransferHandle`].
    pub fn new(cx: &mut Context<Self>) -> Self {
        let manager = cx
            .try_global::<WorkspaceTransferHandle>()
            .map(|h| Arc::clone(&h.manager));

        let poll_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TRANSFER_POLL_INTERVAL).await;
                let keep_going = cx.update(|cx| {
                    let Some(panel) = this.upgrade() else {
                        return false;
                    };
                    panel.update(cx, |panel, cx| {
                        panel.refresh_if_changed(cx);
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
            manager,
            last_seen_gen: u64::MAX,
            jobs: Vec::new(),
            policy: TransferOverwritePolicy::Overwrite,
            _poll_task: poll_task,
        };
        panel.refresh_if_changed(cx);
        panel
    }

    fn refresh_if_changed(&mut self, cx: &mut Context<Self>) {
        let Some(mgr) = &self.manager else {
            return;
        };
        let current_gen = mgr.generation();
        if current_gen == self.last_seen_gen {
            return;
        }
        self.last_seen_gen = current_gen;
        self.policy = mgr.default_policy();
        self.jobs = mgr.snapshot_jobs();
        cx.notify();
    }

    fn set_policy(&mut self, policy: TransferOverwritePolicy, cx: &mut Context<Self>) {
        if let Some(mgr) = &self.manager {
            mgr.set_default_policy(policy);
            self.refresh_if_changed(cx);
        }
    }

    fn clear_finished(&mut self, cx: &mut Context<Self>) {
        if let Some(mgr) = &self.manager {
            mgr.clear_finished();
            self.refresh_if_changed(cx);
        }
    }
}

impl EventEmitter<PanelEvent> for TransferQueuePanel {}

impl Focusable for TransferQueuePanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for TransferQueuePanel {
    fn panel_name(&self) -> &'static str {
        PANEL_TRANSFERS
    }

    fn closable(&self, _cx: &App) -> bool {
        false
    }

    fn zoomable(&self, _cx: &App) -> bool {
        false
    }
}

impl Panel for TransferQueuePanel {
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Transfers"))
    }

    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        "Transfers"
    }

    fn inner_padding(&self, _cx: &App) -> bool {
        true
    }
}

impl Render for TransferQueuePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let border = theme.border;
        let secondary = theme.secondary;
        let primary = theme.primary;
        let accent_fg = theme.accent_foreground;
        let danger = theme.danger;
        let success_fg = theme.success_foreground;
        let bg = theme.background;

        let active_count = self.jobs.iter().filter(|j| j.status.is_active()).count();
        let make_policy_btn = |id: &'static str,
                               label: &'static str,
                               target: TransferOverwritePolicy,
                               cx: &mut Context<Self>| {
            let btn = Button::new(id).xsmall().label(label);
            let btn = if self.policy == target {
                btn.secondary()
            } else {
                btn.ghost()
            };
            btn.on_click(cx.listener(move |this, _ev, _w, cx| {
                this.set_policy(target, cx);
            }))
        };

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(6.0))
            .pb(px(6.0))
            .border_b_1()
            .border_color(border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(div().text_xs().text_color(fg).child(format!(
                        "Transfers ({} active, {} total)",
                        active_count,
                        self.jobs.len()
                    )))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(3.0))
                            .child(div().text_xs().text_color(muted).child("Conflict:"))
                            .child(make_policy_btn(
                                "xfer-policy-overwrite",
                                "Overwrite",
                                TransferOverwritePolicy::Overwrite,
                                cx,
                            ))
                            .child(make_policy_btn(
                                "xfer-policy-resume",
                                "Resume",
                                TransferOverwritePolicy::Resume,
                                cx,
                            ))
                            .child(make_policy_btn(
                                "xfer-policy-skip",
                                "Skip",
                                TransferOverwritePolicy::Skip,
                                cx,
                            )),
                    ),
            )
            .child(
                Button::new("xfer-clear-finished")
                    .xsmall()
                    .ghost()
                    .label("Clear Finished")
                    .on_click(cx.listener(|this, _ev, _w, cx| {
                        this.clear_finished(cx);
                    })),
            );

        if self.jobs.is_empty() {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(header)
                .child(
                    div()
                        .pt(px(8.0))
                        .text_xs()
                        .text_color(muted)
                        .child("No SFTP transfers queued. Upload or drop files in SFTP Explorer."),
                )
                .into_any_element();
        }

        let mut list = div()
            .id("transfer-queue-scroll")
            .flex_1()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .pt(px(4.0));

        for (idx, job) in self.jobs.iter().enumerate() {
            let dir_badge = match job.direction {
                TransferDirection::Upload => "UP",
                TransferDirection::Download => "DOWN",
            };
            let pct_ratio = job.progress.fraction().unwrap_or(0.0).clamp(0.0, 1.0) as f32;
            let pct_label = format!("{:.0}%", pct_ratio * 100.0);
            let bytes_label = match job.progress.total_bytes {
                Some(total) => format!(
                    "{} / {}",
                    format_bytes(job.progress.transferred_bytes),
                    format_bytes(total)
                ),
                None => format_bytes(job.progress.transferred_bytes),
            };
            let speed_label = format_speed(job.progress.speed_bytes_per_sec);
            let status_color = match &job.status {
                TransferJobStatus::Failed(_) => danger,
                TransferJobStatus::Running => accent_fg,
                TransferJobStatus::Completed => success_fg,
                _ => muted,
            };
            let status_text = match &job.status {
                TransferJobStatus::Failed(msg) => format!("Failed: {msg}"),
                other => other.label().to_owned(),
            };

            let job_id = job.id;
            let bar_width_px = 120.0 * pct_ratio;

            let mut row = div()
                .id(("xfer-row", idx))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(border)
                .bg(secondary)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .overflow_hidden()
                        .gap(px(2.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(div().text_xs().text_color(accent_fg).child(dir_badge))
                                .child(div().text_xs().text_color(fg).child(job.file_name.clone()))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(job.remote_path.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .w(px(120.0))
                                        .h(px(6.0))
                                        .rounded(px(3.0))
                                        .bg(bg)
                                        .overflow_hidden()
                                        .child(div().h_full().w(px(bar_width_px)).bg(primary)),
                                )
                                .child(div().text_xs().text_color(fg).child(pct_label))
                                .child(div().text_xs().text_color(muted).child(bytes_label))
                                .child(div().text_xs().text_color(muted).child(speed_label))
                                .child(div().text_xs().text_color(status_color).child(status_text)),
                        ),
                );

            if job.status.is_active() {
                row = row.child(
                    Button::new(("xfer-cancel", idx))
                        .xsmall()
                        .ghost()
                        .label("Cancel")
                        .on_click(cx.listener(move |this, _ev, _w, cx| {
                            if let Some(mgr) = &this.manager {
                                mgr.cancel_job(job_id);
                                this.refresh_if_changed(cx);
                            }
                        })),
                );
            } else if matches!(
                job.status,
                TransferJobStatus::Failed(_) | TransferJobStatus::Cancelled
            ) {
                row = row.child(
                    Button::new(("xfer-retry", idx))
                        .xsmall()
                        .secondary()
                        .label("Retry")
                        .on_click(cx.listener(move |this, _ev, _w, cx| {
                            if let Some(mgr) = &this.manager {
                                mgr.retry_job(job_id);
                                this.refresh_if_changed(cx);
                            }
                        })),
                );
            }

            list = list.child(row);
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .overflow_hidden()
            .child(header)
            .child(list)
            .into_any_element()
    }
}
