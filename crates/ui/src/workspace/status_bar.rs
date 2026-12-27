//! Fixed slim bottom status bar displaying OS/arch, HiDPI scale, terminal geometry,
//! dock states, autocomplete toggle, and live remote resource sparklines.

use core_types::{RecordingFormat, RemoteMetrics, ZmodemDirection, ZmodemProgress};
use gpui_kit::{
    Context, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, component::ActiveTheme as _, div, px, rgb,
};

use crate::theme::{DIRECTION_A_DEV, DIRECTION_A_STAGING, RADIUS_INPUT};
use crate::workspace::WorkspaceView;

const SPARKLINE_MAX_BARS: usize = 16;

/// Visual threshold severity for remote CPU utilization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricSeverity {
    Normal,
    Warning,
    Critical,
}

/// Condensed remote telemetry & sparkline history prepared for [`render_status_bar`].
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteMetricsSummary {
    pub cpu_history: Vec<f32>,
    pub cpu_percent: f32,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    pub mem_percent: Option<f32>,
    pub net_rx_bps: u64,
    pub net_tx_bps: u64,
}

impl RemoteMetricsSummary {
    /// Construct a summary from the active SSH session's latest [`RemoteMetrics`] and CPU history.
    pub fn from_snapshot(latest: RemoteMetrics, cpu_history: Vec<f32>) -> Self {
        let cpu_percent = if latest.cpu_percent.is_finite() {
            latest.cpu_percent.clamp(0.0, 100.0)
        } else {
            0.0
        };
        let mem_percent = (latest.mem_total_bytes > 0).then(|| {
            ((latest.mem_used_bytes as f64 / latest.mem_total_bytes as f64) * 100.0)
                .clamp(0.0, 100.0) as f32
        });
        Self {
            cpu_history,
            cpu_percent,
            mem_used_bytes: latest.mem_used_bytes,
            mem_total_bytes: latest.mem_total_bytes,
            mem_percent,
            net_rx_bps: latest.net_rx_bps,
            net_tx_bps: latest.net_tx_bps,
        }
    }
}

/// Classify `cpu_percent` into normal (`<75%`), warning (`75..90%`), or critical (`>=90%`).
pub fn cpu_severity(cpu_percent: f32) -> MetricSeverity {
    if !cpu_percent.is_finite() || cpu_percent < 75.0 {
        MetricSeverity::Normal
    } else if cpu_percent < 90.0 {
        MetricSeverity::Warning
    } else {
        MetricSeverity::Critical
    }
}

/// Normalize the trailing `max_points` samples into `0.0..=1.0` heights suitable for mini sparklines.
pub fn normalize_sparkline_bars(values: &[f32], max_points: usize) -> Vec<f32> {
    if max_points == 0 || values.is_empty() {
        return Vec::new();
    }
    let start = values.len().saturating_sub(max_points);
    values[start..]
        .iter()
        .map(|&v| {
            if v.is_finite() {
                (v / 100.0).clamp(0.0, 1.0)
            } else {
                0.0
            }
        })
        .collect()
}

/// Render up to `max_points` trailing percentage values as a Unicode block sparkline (`▁`..`█`).
pub fn render_sparkline_unicode(values: &[f32], max_points: usize) -> String {
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    normalize_sparkline_bars(values, max_points)
        .into_iter()
        .map(|norm| {
            let idx = (norm * 7.0).round().clamp(0.0, 7.0) as usize;
            BLOCKS[idx]
        })
        .collect()
}

/// Format a byte-per-second throughput rate concisely (`B/s`, `KB/s`, `MB/s`, `GB/s`).
pub fn format_rate_bps(bps: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

    let v = bps as f64;
    if bps < 1024 {
        format!("{bps}B/s")
    } else if v < MIB {
        let kb = v / KIB;
        if kb >= 100.0 {
            format!("{kb:.0}KB/s")
        } else {
            format!("{kb:.1}KB/s")
        }
    } else if v < GIB {
        format!("{:.1}MB/s", v / MIB)
    } else {
        format!("{:.1}GB/s", v / GIB)
    }
}

/// Format compact memory utilization (`MEM 3.2/8.0G (40%)` or `MEM 256/512M (50%)`).
pub fn format_mem_compact(used_bytes: u64, total_bytes: u64) -> String {
    if total_bytes == 0 {
        return "MEM --".to_owned();
    }
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let pct = ((used_bytes as f64 / total_bytes as f64) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8;
    let total_f = total_bytes as f64;
    let used_f = used_bytes as f64;
    if total_f >= GIB {
        format!("MEM {:.1}/{:.1}G ({pct}%)", used_f / GIB, total_f / GIB)
    } else {
        format!("MEM {:.0}/{:.0}M ({pct}%)", used_f / MIB, total_f / MIB)
    }
}

/// Immutable telemetry rendered by [`render_status_bar`].
#[derive(Debug, Clone, PartialEq)]
pub struct StatusBarSnapshot {
    pub os_arch: String,
    pub scale_factor: f32,
    pub active_grid: Option<(usize, usize)>,
    pub active_cwd: Option<String>,
    pub terminal_count: usize,
    pub active_transfers: usize,
    pub left_open: bool,
    pub right_open: bool,
    pub bottom_open: bool,
    pub autocomplete_enabled: bool,
    pub keyword_highlighting_enabled: bool,
    pub session_highlight_count: usize,
    pub recording_format: Option<RecordingFormat>,
    pub zmodem_progress: Option<ZmodemProgress>,
    pub remote_metrics: Option<RemoteMetricsSummary>,
}

fn compact_cwd(cwd: &str, max_chars: usize) -> String {
    let total = cwd.chars().count();
    if total <= max_chars || max_chars <= 1 {
        return cwd.to_owned();
    }
    let tail_chars = max_chars - 1;
    let skip = total - tail_chars;
    let tail: String = cwd.chars().skip(skip).collect();
    format!("…{tail}")
}

fn status_chip(
    label: &'static str,
    active: bool,
    border: Hsla,
    accent: Hsla,
    accent_fg: Hsla,
    muted_fg: Hsla,
    transparent: Hsla,
) -> gpui_kit::Div {
    let (bg, fg) = if active {
        (accent, accent_fg)
    } else {
        (transparent, muted_fg)
    };

    div()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(RADIUS_INPUT))
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_xs()
        .text_color(fg)
        .child(label)
}

fn status_dot_chip(
    label: &'static str,
    active: bool,
    border: Hsla,
    elevated: Hsla,
    success: Hsla,
    muted_fg: Hsla,
    foreground: Hsla,
) -> gpui_kit::Div {
    div()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(RADIUS_INPUT))
        .border_1()
        .border_color(border)
        .bg(elevated)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .text_xs()
        .text_color(foreground)
        .child(
            div()
                .size(px(6.0))
                .rounded_full()
                .bg(if active { success } else { muted_fg }),
        )
        .child(label)
}

fn render_remote_metrics_strip(
    metrics: &RemoteMetricsSummary,
    border: Hsla,
    muted_fg: Hsla,
    danger: Hsla,
) -> gpui_kit::Div {
    let cpu_color: Hsla = match cpu_severity(metrics.cpu_percent) {
        MetricSeverity::Normal => rgb(DIRECTION_A_DEV).into(),
        MetricSeverity::Warning => rgb(DIRECTION_A_STAGING).into(),
        MetricSeverity::Critical => danger,
    };

    let bars = normalize_sparkline_bars(&metrics.cpu_history, SPARKLINE_MAX_BARS);
    let mut sparkline = div()
        .flex()
        .flex_row()
        .items_end()
        .gap(px(1.0))
        .h(px(14.0))
        .px(px(3.0))
        .py(px(1.0))
        .rounded(px(RADIUS_INPUT))
        .border_1()
        .border_color(border);
    for norm in bars {
        let bar_h = 3.0 + norm * 10.0;
        sparkline = sparkline.child(div().w(px(2.0)).h(px(bar_h)).bg(cpu_color));
    }

    let cpu_label = format!("CPU {:.0}%", metrics.cpu_percent.round());
    let mem_label = format_mem_compact(metrics.mem_used_bytes, metrics.mem_total_bytes);
    let net_label = format!(
        "↓{} ↑{}",
        format_rate_bps(metrics.net_rx_bps),
        format_rate_bps(metrics.net_tx_bps)
    );

    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(sparkline)
        .child(div().text_color(cpu_color).child(cpu_label))
        .child(div().w(px(1.0)).h(px(12.0)).bg(border))
        .child(div().text_color(muted_fg).child(mem_label))
        .child(div().w(px(1.0)).h(px(12.0)).bg(border))
        .child(div().text_color(muted_fg).child(net_label))
}

/// Render the slim fixed footer strip beneath the [`gpui_kit::component::dock::DockArea`].
pub fn render_status_bar(
    snapshot: &StatusBarSnapshot,
    cx: &mut Context<WorkspaceView>,
) -> impl IntoElement {
    let theme = cx.theme();
    let status_bar_bg = theme.status_bar;
    let status_bar_border = theme.status_bar_border;
    let muted_fg = theme.muted_foreground;
    let border = theme.border;
    let accent = theme.accent;
    let accent_fg = theme.accent_foreground;
    let transparent = theme.transparent;
    let danger = theme.danger;
    let elevated = theme.muted;
    let success = theme.success_foreground;
    let foreground = theme.foreground;

    let grid_label = match snapshot.active_grid {
        Some((cols, rows)) => format!("{cols}×{rows}"),
        None => "--×--".to_owned(),
    };
    let tabs_word = if snapshot.terminal_count == 1 {
        "tab"
    } else {
        "tabs"
    };
    let cwd_suffix = match &snapshot.active_cwd {
        Some(cwd) if !cwd.is_empty() => format!("  •  {}", compact_cwd(cwd, 42)),
        _ => String::new(),
    };
    let xfer_suffix = if snapshot.active_transfers > 0 {
        format!("  •  {} xfer active", snapshot.active_transfers)
    } else {
        String::new()
    };
    let telemetry = format!(
        "{}  •  {:.2}x HiDPI  •  {}  •  {} {}{}{}",
        snapshot.os_arch,
        snapshot.scale_factor,
        grid_label,
        snapshot.terminal_count,
        tabs_word,
        cwd_suffix,
        xfer_suffix
    );
    let ac_label = "AC";
    let hl_label = "HL";

    let mut left_section = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .child(status_chip(
            "L",
            snapshot.left_open,
            border,
            accent,
            accent_fg,
            muted_fg,
            transparent,
        ))
        .child(status_chip(
            "B",
            snapshot.bottom_open,
            border,
            accent,
            accent_fg,
            muted_fg,
            transparent,
        ))
        .child(status_chip(
            "R",
            snapshot.right_open,
            border,
            accent,
            accent_fg,
            muted_fg,
            transparent,
        ))
        .child(div().w(px(1.0)).h(px(12.0)).mx(px(4.0)).bg(border))
        .child(
            status_dot_chip(
                ac_label,
                snapshot.autocomplete_enabled,
                border,
                elevated,
                success,
                muted_fg,
                foreground,
            )
            .id("statusbar-autocomplete-toggle")
            .cursor_pointer()
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.toggle_autocomplete(cx);
            })),
        )
        .child(
            status_dot_chip(
                hl_label,
                snapshot.keyword_highlighting_enabled,
                border,
                elevated,
                success,
                muted_fg,
                foreground,
            )
            .id("statusbar-highlight-toggle")
            .cursor_pointer()
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.toggle_keyword_highlighting(cx);
            })),
        )
        .child({
            let shell_hl_active = snapshot.session_highlight_count > 0;
            let shell_hl_label = if shell_hl_active {
                format!("Shell HL · {}", snapshot.session_highlight_count)
            } else {
                "Shell HL".to_owned()
            };
            div()
                .id("statusbar-shell-highlight-toggle")
                .cursor_pointer()
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(RADIUS_INPUT))
                .border_1()
                .border_color(if shell_hl_active { accent_fg } else { border })
                .bg(elevated)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .text_xs()
                .text_color(foreground)
                .on_click(cx.listener(|this, _ev, window, cx| {
                    this.toggle_active_shell_highlight_bar(window, cx);
                }))
                .child(div().size(px(6.0)).rounded_full().bg(if shell_hl_active {
                    accent_fg
                } else {
                    muted_fg
                }))
                .child(shell_hl_label)
        })
        .child({
            let is_recording = snapshot.recording_format.is_some();
            let rec_label = match snapshot.recording_format {
                Some(RecordingFormat::AsciinemaV2) => "REC · CAST",
                Some(RecordingFormat::PlainText) => "REC · LOG",
                None => "REC",
            };
            status_dot_chip(
                rec_label,
                is_recording,
                if is_recording { danger } else { border },
                elevated,
                danger,
                muted_fg,
                foreground,
            )
            .id("statusbar-recording-toggle")
            .cursor_pointer()
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.toggle_active_recording(cx);
            }))
        });

    if let Some(zm) = &snapshot.zmodem_progress {
        let arrow = match zm.direction {
            ZmodemDirection::Receive => "↓",
            ZmodemDirection::Send => "↑",
        };
        let pct = zm
            .fraction()
            .map(|f| format!(" {:.0}%", f * 100.0))
            .unwrap_or_default();
        let file = if zm.file_name.trim().is_empty() {
            "ZMODEM".to_owned()
        } else {
            zm.file_name.clone()
        };
        left_section = left_section.child(
            div()
                .id("statusbar-zmodem-cancel")
                .cursor_pointer()
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(RADIUS_INPUT))
                .border_1()
                .border_color(theme.primary)
                .bg(elevated)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .text_xs()
                .text_color(foreground)
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.cancel_active_zmodem(cx);
                }))
                .child(div().size(px(6.0)).rounded_full().bg(theme.primary))
                .child(format!("ZMODEM {arrow} {file}{pct} ×")),
        );
    }

    if let Some(metrics) = &snapshot.remote_metrics {
        left_section = left_section
            .child(div().w(px(1.0)).h(px(12.0)).mx(px(4.0)).bg(border))
            .child(render_remote_metrics_strip(
                metrics, border, muted_fg, danger,
            ));
    }

    div()
        .flex()
        .flex_row()
        .h(px(24.0))
        .px(px(12.0))
        .items_center()
        .justify_between()
        .bg(status_bar_bg)
        .border_t_1()
        .border_color(status_bar_border)
        .text_xs()
        .child(left_section)
        .child(div().text_color(muted_fg).child(telemetry))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparkline_normalization_rate_and_memory_formatting() {
        let bars = normalize_sparkline_bars(&[-5.0, 25.0, 50.0, f32::NAN, 120.0, 75.0], 4);
        assert_eq!(bars, vec![0.5, 0.0, 1.0, 0.75]);

        assert_eq!(render_sparkline_unicode(&[0.0, 50.0, 100.0], 8), "▁▅█");
        assert_eq!(render_sparkline_unicode(&[0.0, 14.0, 50.0, 100.0], 2), "▅█");

        assert_eq!(format_rate_bps(512), "512B/s");
        assert_eq!(format_rate_bps(2_560), "2.5KB/s");
        assert_eq!(format_rate_bps(204_800), "200KB/s");
        assert_eq!(format_rate_bps(5 * 1024 * 1024), "5.0MB/s");
        assert_eq!(format_rate_bps(2 * 1024 * 1024 * 1024), "2.0GB/s");

        assert_eq!(format_mem_compact(0, 0), "MEM --");
        assert_eq!(
            format_mem_compact(256 * 1024 * 1024, 512 * 1024 * 1024),
            "MEM 256/512M (50%)"
        );
        assert_eq!(
            format_mem_compact(4 * 1024 * 1024 * 1024, 8 * 1024 * 1024 * 1024),
            "MEM 4.0/8.0G (50%)"
        );

        assert_eq!(cpu_severity(42.0), MetricSeverity::Normal);
        assert_eq!(cpu_severity(75.0), MetricSeverity::Warning);
        assert_eq!(cpu_severity(89.9), MetricSeverity::Warning);
        assert_eq!(cpu_severity(90.0), MetricSeverity::Critical);

        let summary = RemoteMetricsSummary::from_snapshot(
            RemoteMetrics {
                cpu_percent: 82.4,
                mem_used_bytes: 2 * 1024 * 1024 * 1024,
                mem_total_bytes: 8 * 1024 * 1024 * 1024,
                net_rx_bps: 4096,
                net_tx_bps: 1024,
            },
            vec![10.0, 45.0, 82.4],
        );
        assert_eq!(summary.mem_percent, Some(25.0));
        assert_eq!(summary.cpu_history, vec![10.0, 45.0, 82.4]);
    }
}
