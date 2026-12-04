//! Background remote resource telemetry (`CPU %`, Memory, Net RX/TX) over `SessionTransport::exec_oneshot`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use core_types::{RemoteMetrics, SessionTransport, TransportError};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

/// Default polling interval between consecutive `exec_oneshot` telemetry probes (`2s`).
pub const DEFAULT_METRICS_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Default per-probe timeout (`1500ms`) preventing stalled SSH links from piling up channels.
pub const DEFAULT_METRICS_POLL_TIMEOUT: Duration = Duration::from_millis(1_500);

/// Default fixed-capacity sample ring buffer depth (~1 minute at 2s intervals).
pub const DEFAULT_METRICS_HISTORY_CAPACITY: usize = 30;

/// Single POSIX-sh telemetry probe supporting Linux `/proc/*` with macOS and BSD fallbacks.
pub const METRICS_PROBE_CMD: &str = "if [ -r /proc/stat ]; then echo '===KAZE_LINUX==='; head -n 1 /proc/stat; echo '===MEM==='; cat /proc/meminfo; echo '===NET==='; cat /proc/net/dev; elif command -v vm_stat >/dev/null 2>&1; then echo '===KAZE_DARWIN==='; top -l 1 -n 0 2>/dev/null | grep -m1 'CPU usage'; echo '===MEM==='; sysctl -n hw.memsize; vm_stat; echo '===NET==='; netstat -ibn; else echo '===KAZE_BSD==='; sysctl -n kern.cp_time hw.physmem vm.stats.vm.v_page_size vm.stats.vm.v_free_count vm.stats.vm.v_inactive_count 2>/dev/null; echo '===NET==='; netstat -ibn 2>/dev/null; fi";

/// Raw cumulative CPU tick counters parsed from `/proc/stat` or `kern.cp_time`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuCounters {
    pub total: u64,
    pub idle: u64,
}

/// CPU utilization representation in one [`MetricsSample`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CpuSample {
    /// Cumulative jiffies/ticks requiring two consecutive samples to compute percentage delta.
    Counters(CpuCounters),
    /// Point-in-time percentage directly emitted by tools such as macOS `top`.
    DirectPercent(f32),
}

/// Raw snapshot decoded from one [`METRICS_PROBE_CMD`] invocation.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricsSample {
    pub cpu: Option<CpuSample>,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    pub net_rx_bytes: u64,
    pub net_tx_bytes: u64,
}

/// Parse delimited output emitted by [`METRICS_PROBE_CMD`] into a normalized [`MetricsSample`].
pub fn parse_metrics_probe(output: &str) -> Option<MetricsSample> {
    if let Some((_, rest)) = output.split_once("===KAZE_LINUX===") {
        return parse_linux_probe(rest);
    }
    if let Some((_, rest)) = output.split_once("===KAZE_DARWIN===") {
        return parse_darwin_probe(rest);
    }
    if let Some((_, rest)) = output.split_once("===KAZE_BSD===") {
        return parse_bsd_probe(rest);
    }
    None
}

fn parse_linux_probe(body: &str) -> Option<MetricsSample> {
    let (cpu_sec, after_cpu) = body.split_once("===MEM===")?;
    let (mem_sec, net_sec) = after_cpu.split_once("===NET===")?;

    let cpu = parse_proc_stat(cpu_sec).map(CpuSample::Counters);
    let (mem_used_bytes, mem_total_bytes) = parse_proc_meminfo(mem_sec);
    let (net_rx_bytes, net_tx_bytes) = parse_proc_net_dev(net_sec);

    if cpu.is_none() && mem_total_bytes == 0 && net_rx_bytes == 0 && net_tx_bytes == 0 {
        return None;
    }

    Some(MetricsSample {
        cpu,
        mem_used_bytes,
        mem_total_bytes,
        net_rx_bytes,
        net_tx_bytes,
    })
}

fn parse_proc_stat(section: &str) -> Option<CpuCounters> {
    for line in section.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("cpu") else {
            continue;
        };
        if !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let cols: Vec<u64> = rest
            .split_whitespace()
            .take(8)
            .filter_map(|tok| tok.parse::<u64>().ok())
            .collect();
        if cols.len() < 4 {
            return None;
        }
        let idle = cols[3].saturating_add(*cols.get(4).unwrap_or(&0));
        let total = cols.iter().copied().fold(0u64, u64::saturating_add);
        return Some(CpuCounters { total, idle });
    }
    None
}

fn parse_proc_meminfo(section: &str) -> (u64, u64) {
    let mut mem_total_kib: Option<u64> = None;
    let mut mem_available_kib: Option<u64> = None;
    let mut mem_free_kib = 0u64;
    let mut buffers_kib = 0u64;
    let mut cached_kib = 0u64;
    let mut sreclaimable_kib = 0u64;

    for line in section.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(val_kib) = rest
            .split_whitespace()
            .next()
            .and_then(|tok| tok.parse::<u64>().ok())
        else {
            continue;
        };
        match key.trim() {
            "MemTotal" => mem_total_kib = Some(val_kib),
            "MemAvailable" => mem_available_kib = Some(val_kib),
            "MemFree" => mem_free_kib = val_kib,
            "Buffers" => buffers_kib = val_kib,
            "Cached" => cached_kib = val_kib,
            "SReclaimable" => sreclaimable_kib = val_kib,
            _ => {}
        }
    }

    let Some(total_kib) = mem_total_kib else {
        return (0, 0);
    };
    let avail_kib = mem_available_kib.unwrap_or_else(|| {
        mem_free_kib
            .saturating_add(buffers_kib)
            .saturating_add(cached_kib)
            .saturating_add(sreclaimable_kib)
    });
    let total_bytes = total_kib.saturating_mul(1024);
    let avail_bytes = avail_kib.saturating_mul(1024);
    (total_bytes.saturating_sub(avail_bytes), total_bytes)
}

fn parse_proc_net_dev(section: &str) -> (u64, u64) {
    let mut rx_total = 0u64;
    let mut tx_total = 0u64;

    for line in section.lines() {
        let Some((iface_raw, rest)) = line.split_once(':') else {
            continue;
        };
        let iface = iface_raw.trim();
        if iface.is_empty() || iface == "lo" || iface.starts_with("lo:") {
            continue;
        }
        let fields: Vec<&str> = rest.split_whitespace().collect();
        if fields.len() < 9 {
            continue;
        }
        if let (Ok(rx), Ok(tx)) = (fields[0].parse::<u64>(), fields[8].parse::<u64>()) {
            rx_total = rx_total.saturating_add(rx);
            tx_total = tx_total.saturating_add(tx);
        }
    }

    (rx_total, tx_total)
}

fn parse_darwin_probe(body: &str) -> Option<MetricsSample> {
    let (cpu_sec, after_cpu) = body.split_once("===MEM===")?;
    let (mem_sec, net_sec) = after_cpu.split_once("===NET===")?;

    let cpu = parse_darwin_cpu(cpu_sec).map(CpuSample::DirectPercent);
    let (mem_used_bytes, mem_total_bytes) = parse_darwin_mem(mem_sec);
    let (net_rx_bytes, net_tx_bytes) = parse_netstat_ibn(net_sec);

    if cpu.is_none() && mem_total_bytes == 0 && net_rx_bytes == 0 && net_tx_bytes == 0 {
        return None;
    }

    Some(MetricsSample {
        cpu,
        mem_used_bytes,
        mem_total_bytes,
        net_rx_bytes,
        net_tx_bytes,
    })
}

fn parse_darwin_cpu(section: &str) -> Option<f32> {
    for line in section.lines() {
        let lower = line.to_ascii_lowercase();
        if !lower.contains("cpu usage") {
            continue;
        }
        let mut user: Option<f32> = None;
        let mut sys: Option<f32> = None;
        let mut idle: Option<f32> = None;

        for part in lower.split(',') {
            let nums_and_pct = part.trim();
            if let Some(pct) = extract_first_percent(nums_and_pct) {
                if nums_and_pct.contains("user") {
                    user = Some(pct);
                } else if nums_and_pct.contains("sys") {
                    sys = Some(pct);
                } else if nums_and_pct.contains("idle") {
                    idle = Some(pct);
                }
            }
        }

        if let (Some(u), Some(s)) = (user, sys) {
            return Some((u + s).clamp(0.0, 100.0));
        }
        if let Some(i) = idle {
            return Some((100.0 - i).clamp(0.0, 100.0));
        }
    }
    None
}

fn extract_first_percent(text: &str) -> Option<f32> {
    let pct_idx = text.find('%')?;
    let before = text[..pct_idx].trim();
    let num_tok = before.split_whitespace().last()?;
    let val = num_tok.parse::<f32>().ok()?;
    val.is_finite().then_some(val)
}

fn parse_darwin_mem(section: &str) -> (u64, u64) {
    let mut lines = section.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(total_bytes) = lines.next().and_then(|l| l.parse::<u64>().ok()) else {
        return (0, 0);
    };

    let mut page_size = 4096u64;
    let mut active = 0u64;
    let mut wired = 0u64;
    let mut compressor = 0u64;
    let mut free = 0u64;
    let mut inactive = 0u64;
    let mut speculative = 0u64;
    let mut saw_used_fields = false;

    for line in lines {
        if let Some(idx) = line.find("page size of ") {
            let after = &line[idx + "page size of ".len()..];
            if let Some(ps) = after
                .split_whitespace()
                .next()
                .and_then(|t| t.parse::<u64>().ok())
                && ps > 0
            {
                page_size = ps;
            }
            continue;
        }
        let Some((label, value_str)) = line.split_once(':') else {
            continue;
        };
        let Some(pages) = value_str.trim().trim_end_matches('.').parse::<u64>().ok() else {
            continue;
        };
        match label.trim() {
            "Pages active" => {
                active = pages;
                saw_used_fields = true;
            }
            "Pages wired down" => {
                wired = pages;
                saw_used_fields = true;
            }
            "Pages occupied by compressor" => {
                compressor = pages;
                saw_used_fields = true;
            }
            "Pages free" => free = pages,
            "Pages inactive" => inactive = pages,
            "Pages speculative" => speculative = pages,
            _ => {}
        }
    }

    let used = if saw_used_fields {
        active
            .saturating_add(wired)
            .saturating_add(compressor)
            .saturating_mul(page_size)
    } else {
        let avail = free
            .saturating_add(inactive)
            .saturating_add(speculative)
            .saturating_mul(page_size);
        total_bytes.saturating_sub(avail)
    };

    (used.min(total_bytes), total_bytes)
}

fn parse_bsd_probe(body: &str) -> Option<MetricsSample> {
    let (sys_sec, net_sec) = body.split_once("===NET===")?;
    let mut lines = sys_sec.lines().map(str::trim).filter(|l| !l.is_empty());

    let cpu = lines.next().and_then(|cp_line| {
        let vals: Vec<u64> = cp_line
            .split_whitespace()
            .take(5)
            .filter_map(|t| t.parse::<u64>().ok())
            .collect();
        if vals.len() < 5 {
            return None;
        }
        let total = vals.iter().copied().fold(0u64, u64::saturating_add);
        Some(CpuSample::Counters(CpuCounters {
            total,
            idle: vals[4],
        }))
    });

    let physmem = lines
        .next()
        .and_then(|l| l.parse::<u64>().ok())
        .unwrap_or(0);
    let page_size = lines
        .next()
        .and_then(|l| l.parse::<u64>().ok())
        .unwrap_or(4096);
    let free_pages = lines
        .next()
        .and_then(|l| l.parse::<u64>().ok())
        .unwrap_or(0);
    let inactive_pages = lines
        .next()
        .and_then(|l| l.parse::<u64>().ok())
        .unwrap_or(0);
    let avail = free_pages
        .saturating_add(inactive_pages)
        .saturating_mul(page_size);
    let mem_used_bytes = physmem.saturating_sub(avail);
    let (net_rx_bytes, net_tx_bytes) = parse_netstat_ibn(net_sec);

    if cpu.is_none() && physmem == 0 && net_rx_bytes == 0 && net_tx_bytes == 0 {
        return None;
    }

    Some(MetricsSample {
        cpu,
        mem_used_bytes,
        mem_total_bytes: physmem,
        net_rx_bytes,
        net_tx_bytes,
    })
}

fn parse_netstat_ibn(section: &str) -> (u64, u64) {
    let mut rx_total = 0u64;
    let mut tx_total = 0u64;
    let header_has_idrop = section.lines().any(|l| l.contains("Idrop"));

    for line in section.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let Some(&iface) = fields.first() else {
            continue;
        };
        let iface_clean = iface.trim_end_matches('*');
        if iface_clean == "lo" || iface_clean.starts_with("lo0") {
            continue;
        }
        let Some(link_idx) = fields.iter().position(|tok| tok.starts_with("<Link#")) else {
            continue;
        };
        let Some(next_tok) = fields.get(link_idx + 1) else {
            continue;
        };
        let ipkts_idx = if next_tok.bytes().all(|b| b.is_ascii_digit()) {
            link_idx + 1
        } else {
            link_idx + 2
        };
        let remaining = fields.len().saturating_sub(ipkts_idx);
        let (rx_off, tx_off) = if header_has_idrop || remaining >= 8 {
            (3, 6)
        } else {
            (2, 5)
        };
        let Some(rx_tok) = fields.get(ipkts_idx + rx_off) else {
            continue;
        };
        let Some(tx_tok) = fields.get(ipkts_idx + tx_off) else {
            continue;
        };
        if let (Ok(rx), Ok(tx)) = (rx_tok.parse::<u64>(), tx_tok.parse::<u64>()) {
            rx_total = rx_total.saturating_add(rx);
            tx_total = tx_total.saturating_add(tx);
        }
    }

    (rx_total, tx_total)
}

/// Stateful rate & CPU percentage delta calculator converting consecutive [`MetricsSample`]s
/// into [`RemoteMetrics`] values.
#[derive(Debug, Default)]
pub struct MetricsCalculator {
    prev_cpu: Option<CpuCounters>,
    prev_net: Option<(u64, u64, Instant)>,
}

impl MetricsCalculator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Push a newly parsed [`MetricsSample`] captured at `now` and return computed [`RemoteMetrics`].
    pub fn push_sample(&mut self, sample: MetricsSample, now: Instant) -> RemoteMetrics {
        let cpu_percent = match sample.cpu {
            Some(CpuSample::DirectPercent(pct)) => {
                self.prev_cpu = None;
                if pct.is_finite() {
                    pct.clamp(0.0, 100.0)
                } else {
                    0.0
                }
            }
            Some(CpuSample::Counters(curr)) => {
                let pct = match self.prev_cpu {
                    Some(prev) if curr.total > prev.total => {
                        let d_total = curr.total - prev.total;
                        let d_idle = curr.idle.saturating_sub(prev.idle).min(d_total);
                        let d_busy = d_total - d_idle;
                        ((d_busy as f64 / d_total as f64) * 100.0).clamp(0.0, 100.0) as f32
                    }
                    _ => 0.0,
                };
                self.prev_cpu = Some(curr);
                pct
            }
            None => 0.0,
        };

        let (net_rx_bps, net_tx_bps) = match self.prev_net {
            Some((prev_rx, prev_tx, prev_at)) => {
                let elapsed = now.saturating_duration_since(prev_at).as_secs_f64();
                if elapsed > 0.0 {
                    let rx_bps = sample
                        .net_rx_bytes
                        .checked_sub(prev_rx)
                        .map(|delta| (delta as f64 / elapsed).round() as u64)
                        .unwrap_or(0);
                    let tx_bps = sample
                        .net_tx_bytes
                        .checked_sub(prev_tx)
                        .map(|delta| (delta as f64 / elapsed).round() as u64)
                        .unwrap_or(0);
                    (rx_bps, tx_bps)
                } else {
                    (0, 0)
                }
            }
            None => (0, 0),
        };

        self.prev_net = Some((sample.net_rx_bytes, sample.net_tx_bytes, now));

        RemoteMetrics {
            cpu_percent,
            mem_used_bytes: sample.mem_used_bytes,
            mem_total_bytes: sample.mem_total_bytes,
            net_rx_bps,
            net_tx_bps,
        }
    }
}

/// Fixed-capacity ring buffer of recent [`RemoteMetrics`] telemetry for one active session.
#[derive(Debug, Clone)]
pub struct MetricsHistory {
    samples: VecDeque<RemoteMetrics>,
    capacity: usize,
    generation: u64,
}

impl MetricsHistory {
    /// Construct an empty history ring buffer retaining up to `capacity.max(1)` samples.
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            samples: VecDeque::with_capacity(cap),
            capacity: cap,
            generation: 0,
        }
    }

    /// Push a new telemetry sample, evicting the oldest if at capacity.
    pub fn push(&mut self, metrics: RemoteMetrics) {
        if self.samples.len() >= self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(metrics);
        self.generation = self.generation.saturating_add(1);
    }

    pub fn latest(&self) -> Option<RemoteMetrics> {
        self.samples.back().copied()
    }

    pub fn samples(&self) -> &VecDeque<RemoteMetrics> {
        &self.samples
    }

    /// Return ordered CPU utilization percentages (`0.0..=100.0`) from oldest to newest.
    pub fn cpu_series(&self) -> Vec<f32> {
        self.samples.iter().map(|m| m.cpu_percent).collect()
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }
}

/// Configuration for [`RemoteMetricsMonitor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteMetricsConfig {
    pub poll_interval: Duration,
    pub poll_timeout: Duration,
    pub history_capacity: usize,
}

impl Default for RemoteMetricsConfig {
    fn default() -> Self {
        Self {
            poll_interval: DEFAULT_METRICS_POLL_INTERVAL,
            poll_timeout: DEFAULT_METRICS_POLL_TIMEOUT,
            history_capacity: DEFAULT_METRICS_HISTORY_CAPACITY,
        }
    }
}

/// Cancellation-safe background poller executing [`METRICS_PROBE_CMD`] on an active session transport.
pub struct RemoteMetricsMonitor {
    history: Arc<Mutex<MetricsHistory>>,
    running: Arc<AtomicBool>,
    cancel: Arc<Notify>,
    task: JoinHandle<()>,
}

impl RemoteMetricsMonitor {
    /// Spawn a background monitor on `handle` using custom [`RemoteMetricsConfig`].
    pub fn spawn(
        handle: &tokio::runtime::Handle,
        transport: Arc<dyn SessionTransport>,
        config: RemoteMetricsConfig,
    ) -> Self {
        let history = Arc::new(Mutex::new(MetricsHistory::new(config.history_capacity)));
        let running = Arc::new(AtomicBool::new(true));
        let cancel = Arc::new(Notify::new());

        let task_history = Arc::clone(&history);
        let task_running = Arc::clone(&running);
        let task_cancel = Arc::clone(&cancel);

        let task = handle.spawn(async move {
            run_metrics_loop(transport, config, task_history, task_running, task_cancel).await;
        });

        Self {
            history,
            running,
            cancel,
            task,
        }
    }

    /// Spawn a background monitor on `handle` with default `2s` polling and `30`-sample capacity.
    pub fn spawn_default(
        handle: &tokio::runtime::Handle,
        transport: Arc<dyn SessionTransport>,
    ) -> Self {
        Self::spawn(handle, transport, RemoteMetricsConfig::default())
    }

    /// Spawn a background monitor on the current Tokio runtime context.
    pub fn spawn_on_current(
        transport: Arc<dyn SessionTransport>,
        config: RemoteMetricsConfig,
    ) -> Self {
        Self::spawn(&tokio::runtime::Handle::current(), transport, config)
    }

    /// Monotonically increasing generation counter incremented whenever a new sample arrives.
    pub fn generation(&self) -> u64 {
        self.history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .generation()
    }

    /// Return the most recent [`RemoteMetrics`] reading, if at least one probe succeeded.
    pub fn latest(&self) -> Option<RemoteMetrics> {
        self.history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .latest()
    }

    /// Atomically snapshot `(latest, cpu_series)` under one lock acquisition.
    pub fn snapshot(&self) -> (Option<RemoteMetrics>, Vec<f32>) {
        let guard = self.history.lock().unwrap_or_else(|e| e.into_inner());
        (guard.latest(), guard.cpu_series())
    }

    /// Return `true` while the background probe task is active.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// Stop background polling immediately.
    pub fn stop(&self) {
        self.running.store(false, Ordering::Release);
        self.cancel.notify_waiters();
        self.task.abort();
    }
}

impl Drop for RemoteMetricsMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn run_metrics_loop(
    transport: Arc<dyn SessionTransport>,
    config: RemoteMetricsConfig,
    history: Arc<Mutex<MetricsHistory>>,
    running: Arc<AtomicBool>,
    cancel: Arc<Notify>,
) {
    let mut calculator = MetricsCalculator::new();
    let mut consecutive_failures: u32 = 0;

    while running.load(Ordering::Acquire) {
        let cancelled = cancel.notified();
        let probe_fut = tokio::time::timeout(
            config.poll_timeout,
            transport.exec_oneshot(METRICS_PROBE_CMD),
        );

        let result = tokio::select! {
            _ = cancelled => break,
            res = probe_fut => res,
        };

        match result {
            Ok(Ok(output)) => {
                consecutive_failures = 0;
                if let Some(sample) = parse_metrics_probe(&output) {
                    let metrics = calculator.push_sample(sample, Instant::now());
                    history
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(metrics);
                }
            }
            Ok(Err(TransportError::Unsupported(_))) | Ok(Err(TransportError::Closed)) => {
                break;
            }
            Ok(Err(_)) | Err(_) => {
                consecutive_failures = consecutive_failures.saturating_add(1);
            }
        }

        if !running.load(Ordering::Acquire) {
            break;
        }

        let backoff_mult = consecutive_failures.clamp(1, 4);
        let sleep_dur = config.poll_interval.saturating_mul(backoff_mult);
        tokio::select! {
            _ = cancel.notified() => break,
            _ = tokio::time::sleep(sleep_dur) => {}
        }
    }

    running.store(false, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use core_types::{Bytes, SftpClient, TerminalSize, TransportResult, async_trait};

    use super::*;

    const LINUX_SAMPLE_1: &str = "\
===KAZE_LINUX===
cpu  1000 0 500 8500 0 0 0 0 0 0
===MEM===
MemTotal:        8192000 kB
MemFree:         2000000 kB
MemAvailable:    4096000 kB
Buffers:          200000 kB
Cached:          1800000 kB
===NET===
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 9999999   100    0    0    0     0          0         0  9999999   100    0    0    0     0       0          0
  eth0: 1000000    10    0    0    0     0          0         0   200000     5    0    0    0     0       0          0
  eth1:  500000     5    0    0    0     0          0         0    50000     2    0    0    0     0       0          0
";

    const LINUX_SAMPLE_2: &str = "\
===KAZE_LINUX===
cpu  1400 0 600 9000 0 0 0 0 0 0
===MEM===
MemTotal:        8192000 kB
MemFree:         1500000 kB
MemAvailable:    3072000 kB
===NET===
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 99999999  200    0    0    0     0          0         0 99999999   200    0    0    0     0       0          0
  eth0: 1200000    12    0    0    0     0          0         0   280000     7    0    0    0     0       0          0
  eth1:  540000     6    0    0    0     0          0         0    70000     3    0    0    0     0       0          0
";

    #[test]
    fn linux_proc_probe_two_sample_delta_and_loopback_exclusion() {
        let s1 = parse_metrics_probe(LINUX_SAMPLE_1).expect("parse sample 1");
        let s2 = parse_metrics_probe(LINUX_SAMPLE_2).expect("parse sample 2");

        // Total non-lo RX = 1_500_000 -> 1_740_000 (+240_000); TX = 250_000 -> 350_000 (+100_000).
        assert_eq!(s1.net_rx_bytes, 1_500_000);
        assert_eq!(s1.net_tx_bytes, 250_000);
        assert_eq!(s2.net_rx_bytes, 1_740_000);
        assert_eq!(s2.net_tx_bytes, 350_000);

        let mut calc = MetricsCalculator::new();
        let t0 = Instant::now();
        let m1 = calc.push_sample(s1, t0);
        assert_eq!(m1.cpu_percent, 0.0);
        assert_eq!(m1.net_rx_bps, 0);
        assert_eq!(m1.mem_total_bytes, 8_192_000 * 1024);
        assert_eq!(m1.mem_used_bytes, 4_096_000 * 1024);

        // Delta over 2 seconds: CPU total +1000, idle +500 => 50.0%
        // RX +240_000 / 2s = 120_000 B/s; TX +100_000 / 2s = 50_000 B/s
        let t1 = t0 + Duration::from_secs(2);
        let m2 = calc.push_sample(s2, t1);
        assert!((m2.cpu_percent - 50.0).abs() < 0.01);
        assert_eq!(m2.net_rx_bps, 120_000);
        assert_eq!(m2.net_tx_bps, 50_000);
        assert_eq!(m2.mem_used_bytes, 5_120_000 * 1024);

        // Counter wraparound / reset yields safe 0 rates & 0 CPU instead of underflow.
        let reset = MetricsSample {
            cpu: Some(CpuSample::Counters(CpuCounters {
                total: 100,
                idle: 80,
            })),
            mem_used_bytes: 1000,
            mem_total_bytes: 2000,
            net_rx_bytes: 50,
            net_tx_bytes: 10,
        };
        let m3 = calc.push_sample(reset, t1 + Duration::from_secs(2));
        assert_eq!(m3.cpu_percent, 0.0);
        assert_eq!(m3.net_rx_bps, 0);
        assert_eq!(m3.net_tx_bps, 0);
    }

    #[test]
    fn darwin_and_bsd_fallback_and_malformed_resilience() {
        let darwin_probe = "\
===KAZE_DARWIN===
CPU usage: 18.25% user, 6.75% sys, 75.00% idle
===MEM===
17179869184
Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                              100000.
Pages active:                            250000.
Pages inactive:                          150000.
Pages wired down:                        100000.
Pages occupied by compressor:             50000.
===NET===
Name       Mtu   Network       Address            Ipkts Ierrs     Ibytes    Opkts Oerrs     Obytes  Coll
lo0        16384 <Link#1>                         99999     0    8888888    99999     0    8888888     0
en0        1500  <Link#14>     14:7d:da:11:22:33  10000     0    2000000     8000     0    1000000     0
utun4      1380  <Link#18>                          500     0     250000      400     0     150000     0
en0        1500  192.168.1/24  192.168.1.25       10000     -    2000000     8000     -    1000000     -
";

        let ds = parse_metrics_probe(darwin_probe).expect("parse darwin");
        assert_eq!(ds.cpu, Some(CpuSample::DirectPercent(25.0)));
        assert_eq!(ds.mem_total_bytes, 17_179_869_184);
        assert_eq!(ds.mem_used_bytes, 400_000 * 16_384);
        // Only `<Link#` non-loopback rows counted once each (`en0` MAC + `utun4` non-MAC).
        assert_eq!(ds.net_rx_bytes, 2_250_000);
        assert_eq!(ds.net_tx_bytes, 1_150_000);

        let bsd_probe = "\
===KAZE_BSD===
1000 50 450 10 8490
8589934592
4096
500000
200000
===NET===
Name    Mtu Network       Address              Ipkts Ierrs Idrop     Ibytes    Opkts Oerrs     Obytes  Coll
lo0   16384 <Link#2>      lo0                   1000     0     0      64000     1000     0      64000     0
em0    1500 <Link#1>      00:0c:29:aa:bb:cc     2000     0     0     900000     1000     0     300000     0
";
        let bs = parse_metrics_probe(bsd_probe).expect("parse bsd");
        assert_eq!(
            bs.cpu,
            Some(CpuSample::Counters(CpuCounters {
                total: 10_000,
                idle: 8_490
            }))
        );
        assert_eq!(bs.mem_total_bytes, 8_589_934_592);
        assert_eq!(bs.mem_used_bytes, 8_589_934_592 - 700_000 * 4096);
        assert_eq!(bs.net_rx_bytes, 900_000);
        assert_eq!(bs.net_tx_bytes, 300_000);

        // Malformed / empty output never panics and returns None.
        assert_eq!(parse_metrics_probe(""), None);
        assert_eq!(parse_metrics_probe("not a valid telemetry frame"), None);
        assert_eq!(
            parse_metrics_probe("===KAZE_LINUX===\nbroken\n===MEM===\n===NET===\n"),
            None
        );
    }

    struct MockMetricsTransport {
        calls: AtomicUsize,
        unsupported: bool,
    }

    #[async_trait]
    impl SessionTransport for MockMetricsTransport {
        async fn send_input(&self, _data: Bytes) -> TransportResult<()> {
            Ok(())
        }

        async fn resize(&self, _size: TerminalSize) -> TransportResult<()> {
            Ok(())
        }

        async fn open_sftp(&self) -> TransportResult<Option<Box<dyn SftpClient>>> {
            Ok(None)
        }

        async fn exec_oneshot(&self, _cmd: &str) -> TransportResult<String> {
            if self.unsupported {
                return Err(TransportError::Unsupported("local PTY unsupported"));
            }
            let n = self.calls.fetch_add(1, Ordering::Relaxed);
            if n == 0 {
                Ok(LINUX_SAMPLE_1.to_owned())
            } else {
                Ok(LINUX_SAMPLE_2.to_owned())
            }
        }

        async fn close(&self) -> TransportResult<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn remote_metrics_monitor_polls_mock_transport_and_stops_cleanly() {
        let transport: Arc<dyn SessionTransport> = Arc::new(MockMetricsTransport {
            calls: AtomicUsize::new(0),
            unsupported: false,
        });
        let monitor = RemoteMetricsMonitor::spawn_on_current(
            transport,
            RemoteMetricsConfig {
                poll_interval: Duration::from_millis(20),
                poll_timeout: Duration::from_millis(500),
                history_capacity: 5,
            },
        );

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if monitor.generation() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(monitor.generation() >= 2);
        let (latest, series) = monitor.snapshot();
        let latest = latest.expect("latest metrics present");
        assert!((latest.cpu_percent - 50.0).abs() < 0.01);
        assert!(series.len() >= 2);
        assert!(monitor.is_running());

        monitor.stop();
        assert!(!monitor.is_running());
        drop(monitor);

        // Unsupported transports stop background polling automatically on the first probe.
        let unsupported_transport: Arc<dyn SessionTransport> = Arc::new(MockMetricsTransport {
            calls: AtomicUsize::new(0),
            unsupported: true,
        });
        let unsupported_monitor = RemoteMetricsMonitor::spawn_on_current(
            unsupported_transport,
            RemoteMetricsConfig {
                poll_interval: Duration::from_millis(20),
                poll_timeout: Duration::from_millis(500),
                history_capacity: 5,
            },
        );
        let stop_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < stop_deadline {
            if !unsupported_monitor.is_running() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!unsupported_monitor.is_running());
        assert_eq!(unsupported_monitor.latest(), None);
    }
}
