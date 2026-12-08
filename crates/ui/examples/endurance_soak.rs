//! Multi-connection endurance and memory-leak soak harness (`M6 Task 3`).
//!
//! Run a 30s smoke soak locally:
//! `cargo run --release -p ui --example endurance_soak -- --duration-secs 30 --sessions 8`
//!
//! Run a full 24-hour soak:
//! `cargo run --release -p ui --example endurance_soak -- --duration-secs 86400 --sessions 8`

use std::{
    collections::HashSet,
    hint::black_box,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use core_types::{
    Bytes, ExpectRule, RecordingFormat, SessionEvent, SessionId, SessionTransport, SftpClient,
    TelnetConfig, TerminalSize, TransportError, TransportResult, new_session_id,
};
use intelligence::{
    AutocompleteEngine, ExpectEngine, HistoryRecordRequest, HistoryStore, MAX_EXPECT_BUFFER_BYTES,
};
use memory_stats::memory_stats;
use protocol::{
    HostKeyPolicy, ReconnectPolicy, SshAuthCredentials, SshByteStream, SshConfig, SshTransport,
    StreamFactory, TelnetTransport,
};
use russh::keys::PrivateKey;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session};
use russh::{Channel, ChannelId, Pty};
use serde::Serialize;
use tempfile::tempdir;
use term_engine::{
    DEFAULT_SCROLLBACK_LINES, HighlightEngine, MAX_COMMAND_BLOCKS, SessionRecorder, TerminalConfig,
    TerminalEngine,
};
use ui::{
    BroadcastTargetInfo, SendTarget, TerminalPalette, broadcast_bytes_to_transports,
    coalesce_row_backgrounds_with_highlights,
    terminal_view::{BoundedGlyphMap, GLYPH_CACHE_GEN_CAP, MAX_GLYPH_CACHE_ENTRIES},
};

const HIST_BUCKET_US: u64 = 10;
const HIST_BUCKETS: usize = 2048; // 0..20.47ms in 10µs steps + overflow bin
const MAX_FRAME_PREP_P99_MS: f64 = 8.0;

#[derive(Debug, Clone)]
struct SoakConfig {
    sessions: usize,
    duration_secs: u64,
    sample_interval_secs: u64,
    json_out: Option<PathBuf>,
    max_rss_growth_mib: f64,
}

impl Default for SoakConfig {
    fn default() -> Self {
        Self {
            sessions: 8,
            duration_secs: 60,
            sample_interval_secs: 5,
            json_out: None,
            max_rss_growth_mib: 64.0,
        }
    }
}

fn parse_args() -> SoakConfig {
    let mut cfg = SoakConfig::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if let Some(val) = arg.strip_prefix("--sessions=") {
            cfg.sessions = val.parse().expect("invalid --sessions value");
        } else if arg == "--sessions" {
            let val = args.next().expect("--sessions requires a value");
            cfg.sessions = val.parse().expect("invalid --sessions value");
        } else if let Some(val) = arg.strip_prefix("--duration-secs=") {
            cfg.duration_secs = val.parse().expect("invalid --duration-secs value");
        } else if arg == "--duration-secs" {
            let val = args.next().expect("--duration-secs requires a value");
            cfg.duration_secs = val.parse().expect("invalid --duration-secs value");
        } else if let Some(val) = arg.strip_prefix("--sample-interval-secs=") {
            cfg.sample_interval_secs = val.parse().expect("invalid --sample-interval-secs value");
        } else if arg == "--sample-interval-secs" {
            let val = args
                .next()
                .expect("--sample-interval-secs requires a value");
            cfg.sample_interval_secs = val.parse().expect("invalid --sample-interval-secs value");
        } else if let Some(val) = arg.strip_prefix("--json-out=") {
            cfg.json_out = Some(PathBuf::from(val));
        } else if arg == "--json-out" {
            let val = args.next().expect("--json-out requires a path");
            cfg.json_out = Some(PathBuf::from(val));
        } else if let Some(val) = arg.strip_prefix("--max-rss-growth-mib=") {
            cfg.max_rss_growth_mib = val.parse().expect("invalid --max-rss-growth-mib value");
        } else if arg == "--max-rss-growth-mib" {
            let val = args.next().expect("--max-rss-growth-mib requires a value");
            cfg.max_rss_growth_mib = val.parse().expect("invalid --max-rss-growth-mib value");
        } else if arg == "--help" || arg == "-h" {
            println!(
                "Usage: endurance_soak [--sessions N] [--duration-secs S] [--sample-interval-secs I] [--json-out PATH] [--max-rss-growth-mib F]"
            );
            std::process::exit(0);
        } else {
            eprintln!("unknown argument: {arg}");
            std::process::exit(2);
        }
    }

    assert!(cfg.sessions >= 1, "--sessions must be >= 1");
    assert!(cfg.duration_secs >= 1, "--duration-secs must be >= 1");
    assert!(
        cfg.sample_interval_secs >= 1,
        "--sample-interval-secs must be >= 1"
    );
    cfg
}

/// Fixed-size histogram (O(1) memory even for 24-hour runs).
struct FixedLatencyHistogram {
    buckets: Vec<u64>,
    count: u64,
    max_us: u64,
}

impl FixedLatencyHistogram {
    fn new() -> Self {
        Self {
            buckets: vec![0u64; HIST_BUCKETS],
            count: 0,
            max_us: 0,
        }
    }

    fn record(&mut self, dur: Duration) {
        let us = dur.as_micros().min(u64::MAX as u128) as u64;
        let idx = ((us / HIST_BUCKET_US) as usize).min(HIST_BUCKETS - 1);
        self.buckets[idx] = self.buckets[idx].saturating_add(1);
        self.count = self.count.saturating_add(1);
        self.max_us = self.max_us.max(us);
    }

    fn percentile_ms(&self, pct: f64) -> f64 {
        if self.count == 0 {
            return 0.0;
        }
        let target = ((self.count as f64) * pct).ceil().max(1.0) as u64;
        let mut seen = 0u64;
        for (idx, &bin) in self.buckets.iter().enumerate() {
            seen = seen.saturating_add(bin);
            if seen >= target {
                let us = if idx == HIST_BUCKETS - 1 {
                    self.max_us
                } else {
                    (idx as u64 + 1) * HIST_BUCKET_US
                };
                return (us as f64) / 1000.0;
            }
        }
        (self.max_us as f64) / 1000.0
    }

    fn max_ms(&self) -> f64 {
        (self.max_us as f64) / 1000.0
    }
}

#[derive(Serialize)]
struct SoakReport {
    sessions: usize,
    duration_secs: u64,
    warmup_secs: u64,
    total_bytes: u64,
    throughput_mib_per_sec: f64,
    frames_prepared: u64,
    p50_frame_prep_ms: f64,
    p95_frame_prep_ms: f64,
    p99_frame_prep_ms: f64,
    max_frame_prep_ms: f64,
    ssh_reconnects: u64,
    telnet_reconnects: u64,
    max_scrollback_lines: usize,
    max_command_blocks: usize,
    max_expect_buffer_bytes: usize,
    max_glyph_cache_entries: usize,
    warmup_rss_mib: f64,
    final_rss_mib: f64,
    peak_steady_rss_mib: f64,
    steady_state_rss_delta_mib: f64,
    passed: bool,
}

fn current_rss_bytes() -> u64 {
    memory_stats().map(|m| m.physical_mem as u64).unwrap_or(0)
}

fn bytes_to_mib(bytes: u64) -> f64 {
    (bytes as f64) / (1024.0 * 1024.0)
}

fn deterministic_host_key(seed: u8) -> PrivateKey {
    PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]))
}

struct MockSshHandler {
    shell_channels: HashSet<ChannelId>,
}

impl MockSshHandler {
    fn new() -> Self {
        Self {
            shell_channels: HashSet::new(),
        }
    }
}

impl server::Handler for MockSshHandler {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if user == "soak" && password == "soak-pass" {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _col_width: u32,
        _row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.shell_channels.insert(channel);
        session.channel_success(channel)?;
        session.data(channel, Bytes::from_static(b"SSH_READY\r\n"))?;
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.shell_channels.contains(&channel) {
            let mut reply = b"ACK:".to_vec();
            reply.extend_from_slice(data);
            session.data(channel, Bytes::from(reply))?;
        }
        Ok(())
    }
}

fn mock_ssh_factory() -> StreamFactory {
    Arc::new(move |_host, _port| {
        Box::pin(async move {
            let server_cfg = Arc::new(server::Config {
                inactivity_timeout: None,
                auth_rejection_time: Duration::from_millis(5),
                auth_rejection_time_initial: Some(Duration::from_millis(5)),
                keys: vec![deterministic_host_key(42)],
                ..Default::default()
            });
            let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
            tokio::spawn(async move {
                if let Ok(session) =
                    russh::server::run_stream(server_cfg, server_stream, MockSshHandler::new())
                        .await
                {
                    let _ = session.await;
                }
            });
            Ok(Box::new(client_stream) as Box<dyn SshByteStream>)
        })
    })
}

async fn run_one_ssh_reconnect_cycle() -> TransportResult<()> {
    let cfg = SshConfig::new("mock-soak-ssh", "soak")
        .with_auth(SshAuthCredentials::Password("soak-pass".into()))
        .with_host_key_policy(HostKeyPolicy::InsecureAcceptAll)
        .with_reconnect(ReconnectPolicy::disabled());

    let (transport, mut events) =
        SshTransport::connect_with_stream_factory(cfg, mock_ssh_factory()).await?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(200), events.recv()).await {
            Ok(Some(SessionEvent::Output(bytes)))
                if bytes.windows(9).any(|w| w == b"SSH_READY") =>
            {
                break;
            }
            Ok(None) => return Err(TransportError::Closed),
            _ => {}
        }
    }

    transport.resize(TerminalSize::new(132, 42)).await?;
    transport.send_input(Bytes::from_static(b"ping\r")).await?;
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(evt) = events.recv().await {
            if let SessionEvent::Output(bytes) = evt
                && bytes.windows(8).any(|w| w == b"ACK:ping")
            {
                break;
            }
        }
    })
    .await;
    transport.close().await?;
    Ok(())
}

async fn run_one_telnet_reconnect_cycle() -> TransportResult<()> {
    use protocol::{OPT_NAWS, OPT_SGA, TELNET_DO, TELNET_IAC, TELNET_WILL};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;

    let server_task = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let _ = sock
                .write_all(&[
                    TELNET_IAC,
                    TELNET_WILL,
                    OPT_SGA,
                    TELNET_IAC,
                    TELNET_DO,
                    OPT_NAWS,
                ])
                .await;
            let _ = sock.write_all(b"TELNET_READY\r\n").await;
            let _ = sock.flush().await;
            let mut buf = [0u8; 512];
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while tokio::time::Instant::now() < deadline {
                match tokio::time::timeout(Duration::from_millis(100), sock.read(&mut buf)).await {
                    Ok(Ok(0)) | Err(_) => break,
                    Ok(Ok(n)) => {
                        if buf[..n].windows(4).any(|w| w == b"pong") {
                            let _ = sock.write_all(b"TEL_ACK\r\n").await;
                            let _ = sock.flush().await;
                            break;
                        }
                    }
                    Ok(Err(_)) => break,
                }
            }
        }
    });

    let cfg = TelnetConfig::new(addr.ip().to_string()).with_port(addr.port());
    let (transport, mut events) = TelnetTransport::connect(cfg, TerminalSize::new(80, 24)).await?;

    let mut ready = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(100), events.recv()).await {
            Ok(Some(SessionEvent::Output(bytes)))
                if bytes.windows(12).any(|w| w == b"TELNET_READY") =>
            {
                ready = true;
                break;
            }
            Ok(None) => break,
            _ => {}
        }
    }
    if !ready {
        let _ = transport.close().await;
        let _ = server_task.await;
        return Err(TransportError::Protocol(
            "telnet mock did not emit greeting".to_owned(),
        ));
    }

    transport.resize(TerminalSize::new(110, 36)).await?;
    transport.send_input(Bytes::from_static(b"pong\r")).await?;
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        while let Some(evt) = events.recv().await {
            if let SessionEvent::Output(bytes) = evt
                && bytes.windows(7).any(|w| w == b"TEL_ACK")
            {
                break;
            }
        }
    })
    .await;

    transport.close().await?;
    let _ = server_task.await;
    Ok(())
}

struct SinkBroadcastTransport;

#[async_trait]
impl SessionTransport for SinkBroadcastTransport {
    async fn send_input(&self, data: Bytes) -> TransportResult<()> {
        black_box(data);
        Ok(())
    }

    async fn resize(&self, _size: TerminalSize) -> TransportResult<()> {
        Ok(())
    }

    async fn open_sftp(&self) -> TransportResult<Option<Box<dyn SftpClient>>> {
        Ok(None)
    }

    async fn exec_oneshot(&self, _cmd: &str) -> TransportResult<String> {
        Err(TransportError::Unsupported("sink"))
    }

    async fn close(&self) -> TransportResult<()> {
        Ok(())
    }
}

fn build_session_burst(session_idx: usize, seq: u64) -> Vec<u8> {
    let sev = match seq % 3 {
        0 => "ERROR",
        1 => "WARN",
        _ => "INFO",
    };
    let uuid = format!(
        "{:08x}-1234-4abc-8def-{:012x}",
        (seq as u32).wrapping_add(session_idx as u32),
        seq.saturating_add(1)
    );
    let mut out = String::with_capacity(1024);
    for i in 0..8u64 {
        let step = seq.saturating_mul(8).saturating_add(i);
        if i == 0 {
            out.push_str(&format!(
                "\x1b]7;file://soak-host/var/log/svc-{session_idx}\x07\x1b]133;A\x07soak$ \x1b]133;B\x07cmd-{step}\r\n\x1b]133;C\x07"
            ));
        }
        let suffix = if i.is_multiple_of(2) {
            format!("url=https://kazeterm.dev/s/{step}")
        } else {
            format!("uuid={uuid}")
        };
        out.push_str(&format!(
            "\x1b[38;2;{};{};{}m[{sev}] s{session_idx} ip=10.0.{}.{} {suffix} 高吞吐测试\x1b[0m\r\n",
            ((step * 29) & 0xFF) as u8,
            ((step * 53) & 0xFF) as u8,
            ((step * 97) & 0xFF) as u8,
            (session_idx % 250) + 1,
            (step % 250) + 1,
        ));
        if i == 7 {
            out.push_str("\x1b]133;D;0\x07");
        }
    }
    out.into_bytes()
}

fn main() {
    let cfg = parse_args();
    let total_dur = Duration::from_secs(cfg.duration_secs);
    let sample_interval = Duration::from_secs(cfg.sample_interval_secs);
    let warmup_secs = (cfg.duration_secs / 4).clamp(2, 10);
    let warmup_dur = Duration::from_secs(warmup_secs);

    let temp_dir = tempdir().expect("create soak temp dir");
    let history_store =
        Arc::new(HistoryStore::open(temp_dir.path().join("history.redb")).expect("open history"));
    for cmd in [
        "cargo test --workspace",
        "git status --short",
        "kubectl get pods -A",
        "docker compose ps",
    ] {
        let _ = history_store.record(HistoryRecordRequest::new(cmd));
    }
    let autocomplete = Arc::new(AutocompleteEngine::new(Arc::clone(&history_store)));

    let engines: Vec<Arc<TerminalEngine>> = (0..cfg.sessions)
        .map(|_| {
            Arc::new(TerminalEngine::new(
                TerminalConfig::new(TerminalSize::new(120, 40))
                    .with_scrollback(DEFAULT_SCROLLBACK_LINES),
            ))
        })
        .collect();

    // Pre-warm bounded scrollback ringbuffers & OSC 133 command blocks before measuring RSS.
    std::thread::scope(|scope| {
        for (idx, engine) in engines.iter().enumerate() {
            scope.spawn(move || {
                let mut seq = 0u64;
                while engine.history_size() < DEFAULT_SCROLLBACK_LINES
                    || engine.command_blocks().len() < MAX_COMMAND_BLOCKS
                {
                    let burst = build_session_burst(idx, seq);
                    engine.feed_bytes(&burst);
                    seq = seq.saturating_add(1);
                }
                for (cols, rows) in [(124, 42), (116, 38), (120, 40)] {
                    engine.resize(TerminalSize::new(cols, rows));
                }
                let _ = engine.take_dirty();
            });
        }
    });
    thread::sleep(Duration::from_millis(500));

    let session_ids: Vec<SessionId> = (0..cfg.sessions).map(|_| new_session_id()).collect();
    let broadcast_tabs: Vec<BroadcastTargetInfo> = session_ids
        .iter()
        .enumerate()
        .map(|(i, &id)| BroadcastTargetInfo {
            session_id: id,
            tab_color: None,
            is_active: i == 0,
            is_connected: true,
        })
        .collect();
    let broadcast_transports: Vec<(SessionId, Option<Arc<dyn SessionTransport>>)> = session_ids
        .iter()
        .map(|&id| {
            (
                id,
                Some(Arc::new(SinkBroadcastTransport) as Arc<dyn SessionTransport>),
            )
        })
        .collect();

    let stop = Arc::new(AtomicBool::new(false));
    let total_bytes = Arc::new(AtomicU64::new(0));
    let ssh_reconnects = Arc::new(AtomicU64::new(0));
    let telnet_reconnects = Arc::new(AtomicU64::new(0));
    let max_expect_buf = Arc::new(AtomicUsize::new(0));
    let max_glyph_cache = Arc::new(AtomicUsize::new(0));

    // Dedicated 120Hz frame-prep thread maintaining bounded GlyphCache and latency histogram.
    let ui_stop = Arc::clone(&stop);
    let ui_engines = engines.clone();
    let ui_max_glyph = Arc::clone(&max_glyph_cache);
    let frame_thread = thread::Builder::new()
        .name("soak-frame-prep".to_owned())
        .spawn(move || {
            let palette = TerminalPalette::one_dark();
            let highlighter = HighlightEngine::with_defaults();
            let mut glyph_cache: BoundedGlyphMap<(char, bool, bool), u32> =
                BoundedGlyphMap::new(GLYPH_CACHE_GEN_CAP);
            let mut hist = FixedLatencyHistogram::new();
            let mut frames = 0u64;
            let mut cursor = 0usize;

            while !ui_stop.load(Ordering::Acquire) {
                for offset in 0..ui_engines.len() {
                    let idx = (cursor + offset) % ui_engines.len();
                    if ui_engines[idx].take_dirty() {
                        let t0 = Instant::now();
                        let snap = ui_engines[idx].snapshot();
                        for (row_idx, row_cells) in snap.lines.iter().enumerate() {
                            let styles = highlighter.resolve_row_styles(row_cells);
                            let grid_line = Some(row_idx as i32 - snap.display_offset as i32);
                            let runs = coalesce_row_backgrounds_with_highlights(
                                row_cells,
                                grid_line,
                                snap.selection,
                                &styles,
                                &palette,
                            );
                            black_box(runs);
                            for cell in row_cells {
                                let key = (cell.c, cell.flags.is_bold(), cell.flags.is_italic());
                                if glyph_cache.get(&key).is_none() {
                                    glyph_cache.insert(key, cell.c as u32);
                                }
                            }
                        }
                        hist.record(t0.elapsed());
                        ui_max_glyph.fetch_max(glyph_cache.len(), Ordering::AcqRel);
                        frames = frames.saturating_add(1);
                        cursor = (idx + 1) % ui_engines.len();
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(8));
            }

            (frames, hist)
        })
        .expect("spawn frame prep thread");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("build soak tokio runtime");

    let start = Instant::now();
    let rec_root = temp_dir.path().to_path_buf();

    rt.block_on(async {
        let mut handles = Vec::new();
        for (idx, engine) in engines.iter().cloned().enumerate() {
            let stop_w = Arc::clone(&stop);
            let bytes_w = Arc::clone(&total_bytes);
            let max_exp_w = Arc::clone(&max_expect_buf);
            let ac_w = Arc::clone(&autocomplete);
            let rec_dir = rec_root.clone();
            let b_tabs = broadcast_tabs.clone();
            let b_txs = broadcast_transports.clone();

            handles.push(tokio::spawn(async move {
                let rules = vec![
                    ExpectRule::new("login:", "soak-user"),
                    ExpectRule::new(r"confirm \[[yY]/[nN]\]", "y").with_regex(true),
                ];
                let mut expect = ExpectEngine::new_lossy(rules);
                let mut format = RecordingFormat::AsciinemaV2;
                let mut rec_seq = 0u64;
                let mut rec_path = rec_dir.join(format!("s{idx}_{rec_seq}.cast"));
                let mut recorder =
                    SessionRecorder::start(&rec_path, format, 120, 40, Some("soak".to_owned()))
                        .expect("start recorder");
                let sizes = [
                    TerminalSize::new(120, 40),
                    TerminalSize::new(116, 38),
                    TerminalSize::new(124, 42),
                ];

                let mut seq = 0u64;
                while !stop_w.load(Ordering::Acquire) {
                    let burst = build_session_burst(idx, seq);
                    engine.feed_bytes(&burst);
                    bytes_w.fetch_add(burst.len() as u64, Ordering::AcqRel);

                    let _ = recorder.record_output(&burst);
                    if seq.is_multiple_of(30) {
                        let prompt: &[u8] = if seq.is_multiple_of(60) {
                            b"\x1b[33mlogin:\x1b[0m "
                        } else {
                            b"Proceed? confirm [y/N] "
                        };
                        let _ = black_box(expect.feed_bytes(prompt));
                    } else {
                        let _ = black_box(expect.feed_bytes(&burst[..burst.len().min(256)]));
                    }
                    max_exp_w.fetch_max(expect.buffer_len(), Ordering::AcqRel);

                    // Realistic staggered interactive resize cadence (~every 10-12s per session).
                    let staggered = seq.saturating_add((idx as u64) * 625);
                    if staggered > 0 && staggered.is_multiple_of(5000) {
                        let size = sizes[((seq as usize) / 5000) % sizes.len()];
                        engine.resize(size);
                        let _ = recorder.record_resize(size.cols, size.rows);
                    }
                    if seq.is_multiple_of(120) {
                        let blocks = engine.command_blocks();
                        if let Some(first) = blocks.first() {
                            let _ = engine.toggle_fold_block(first.id);
                            let _ = engine.set_all_blocks_folded(false);
                        }
                        let _ = black_box(ac_w.complete("git st", 6, 6));
                        if idx == 0 {
                            let _ = broadcast_bytes_to_transports(
                                &b_txs,
                                &b_tabs,
                                SendTarget::AllTabs,
                                Bytes::from_static(b"uptime\n"),
                            )
                            .await;
                        }
                    }

                    // Rotate and remove old temp recording files so disk usage stays bounded.
                    if seq > 0 && seq.is_multiple_of(200) {
                        let _ = recorder.finish();
                        let _ = std::fs::remove_file(&rec_path);
                        rec_seq += 1;
                        format = match format {
                            RecordingFormat::AsciinemaV2 => RecordingFormat::PlainText,
                            RecordingFormat::PlainText => RecordingFormat::AsciinemaV2,
                        };
                        let ext = match format {
                            RecordingFormat::AsciinemaV2 => "cast",
                            RecordingFormat::PlainText => "log",
                        };
                        rec_path = rec_dir.join(format!("s{idx}_{rec_seq}.{ext}"));
                        recorder = SessionRecorder::start(
                            &rec_path,
                            format,
                            120,
                            40,
                            Some("soak".to_owned()),
                        )
                        .expect("rotate recorder");
                    }

                    seq = seq.saturating_add(1);
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }

                let _ = recorder.finish();
                let _ = std::fs::remove_file(&rec_path);
            }));
        }

        // Mock SSH + Telnet reconnect worker
        let stop_r = Arc::clone(&stop);
        let ssh_cnt = Arc::clone(&ssh_reconnects);
        let tel_cnt = Arc::clone(&telnet_reconnects);
        let reconnect_handle = tokio::spawn(async move {
            while !stop_r.load(Ordering::Acquire) {
                if run_one_ssh_reconnect_cycle().await.is_ok() {
                    ssh_cnt.fetch_add(1, Ordering::AcqRel);
                }
                if run_one_telnet_reconnect_cycle().await.is_ok() {
                    tel_cnt.fetch_add(1, Ordering::AcqRel);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });

        let mut warmup_rss_bytes: Option<u64> = None;
        let mut peak_steady_rss_bytes = 0u64;
        let mut last_rss_bytes = current_rss_bytes();
        let mut max_scrollback_seen = 0usize;
        let mut max_blocks_seen = 0usize;

        println!(
            "Starting KazeTerm endurance soak: sessions={}, duration={}s, warmup={}s, sample_interval={}s",
            cfg.sessions, cfg.duration_secs, warmup_secs, cfg.sample_interval_secs
        );
        println!(
            "{:>8} | {:>10} | {:>10} | {:>10} | {:>10} | {:>8} | {:>8}",
            "elapsed", "rss_mib", "delta_mib", "scrollback", "cmd_blocks", "ssh_cyc", "tel_cyc"
        );

        loop {
            let remaining = total_dur.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                break;
            }
            tokio::time::sleep(remaining.min(sample_interval)).await;

            let elapsed = start.elapsed();
            let rss = current_rss_bytes();
            last_rss_bytes = rss;
            if elapsed >= warmup_dur {
                let baseline = *warmup_rss_bytes.get_or_insert(rss);
                peak_steady_rss_bytes = peak_steady_rss_bytes.max(rss);
                let delta_mib = (rss as f64 - baseline as f64) / (1024.0 * 1024.0);
                let sb = engines.iter().map(|e| e.history_size()).max().unwrap_or(0);
                let blks = engines
                    .iter()
                    .map(|e| e.command_blocks().len())
                    .max()
                    .unwrap_or(0);
                max_scrollback_seen = max_scrollback_seen.max(sb);
                max_blocks_seen = max_blocks_seen.max(blks);
                println!(
                    "{:>7}s | {:>10.2} | {:>+10.2} | {:>10} | {:>10} | {:>8} | {:>8}",
                    elapsed.as_secs(),
                    bytes_to_mib(rss),
                    delta_mib,
                    sb,
                    blks,
                    ssh_reconnects.load(Ordering::Acquire),
                    telnet_reconnects.load(Ordering::Acquire),
                );
            } else {
                let sb = engines.iter().map(|e| e.history_size()).max().unwrap_or(0);
                let blks = engines
                    .iter()
                    .map(|e| e.command_blocks().len())
                    .max()
                    .unwrap_or(0);
                max_scrollback_seen = max_scrollback_seen.max(sb);
                max_blocks_seen = max_blocks_seen.max(blks);
                println!(
                    "{:>7}s | {:>10.2} | {:>10} | {:>10} | {:>10} | {:>8} | {:>8}",
                    elapsed.as_secs(),
                    bytes_to_mib(rss),
                    "warmup",
                    sb,
                    blks,
                    ssh_reconnects.load(Ordering::Acquire),
                    telnet_reconnects.load(Ordering::Acquire),
                );
            }
        }

        let final_rss = current_rss_bytes().max(last_rss_bytes);

        stop.store(true, Ordering::Release);
        for h in handles {
            let _ = h.await;
        }
        let _ = reconnect_handle.await;

        let (frames_prepared, hist) = frame_thread.join().expect("join frame prep thread");
        let elapsed_secs = start.elapsed().as_secs_f64().max(0.001);
        let bytes_total = total_bytes.load(Ordering::Acquire);
        let throughput_mib_per_sec = bytes_to_mib(bytes_total) / elapsed_secs;
        let baseline = warmup_rss_bytes.unwrap_or(last_rss_bytes);
        let peak_steady = peak_steady_rss_bytes.max(final_rss);
        let steady_delta_mib = (final_rss as f64 - baseline as f64) / (1024.0 * 1024.0);

        let p50 = hist.percentile_ms(0.50);
        let p95 = hist.percentile_ms(0.95);
        let p99 = hist.percentile_ms(0.99);
        let max_ms = hist.max_ms();
        let max_exp = max_expect_buf.load(Ordering::Acquire);
        let max_glyph = max_glyph_cache.load(Ordering::Acquire);
        let ssh_cyc = ssh_reconnects.load(Ordering::Acquire);
        let tel_cyc = telnet_reconnects.load(Ordering::Acquire);

        let caps_ok = max_scrollback_seen <= DEFAULT_SCROLLBACK_LINES
            && max_blocks_seen <= MAX_COMMAND_BLOCKS
            && max_exp <= MAX_EXPECT_BUFFER_BYTES
            && max_glyph <= MAX_GLYPH_CACHE_ENTRIES;
        let latency_ok = p99 < MAX_FRAME_PREP_P99_MS;
        let rss_ok = steady_delta_mib <= cfg.max_rss_growth_mib;
        let reconnects_ok = ssh_cyc > 0 && tel_cyc > 0;
        let passed = caps_ok && latency_ok && rss_ok && reconnects_ok;

        let report = SoakReport {
            sessions: cfg.sessions,
            duration_secs: cfg.duration_secs,
            warmup_secs,
            total_bytes: bytes_total,
            throughput_mib_per_sec,
            frames_prepared,
            p50_frame_prep_ms: p50,
            p95_frame_prep_ms: p95,
            p99_frame_prep_ms: p99,
            max_frame_prep_ms: max_ms,
            ssh_reconnects: ssh_cyc,
            telnet_reconnects: tel_cyc,
            max_scrollback_lines: max_scrollback_seen,
            max_command_blocks: max_blocks_seen,
            max_expect_buffer_bytes: max_exp,
            max_glyph_cache_entries: max_glyph,
            warmup_rss_mib: bytes_to_mib(baseline),
            final_rss_mib: bytes_to_mib(final_rss),
            peak_steady_rss_mib: bytes_to_mib(peak_steady),
            steady_state_rss_delta_mib: steady_delta_mib,
            passed,
        };

        println!("\n=== KazeTerm Endurance Soak Summary ===");
        println!(
            "Throughput: {:.2} MiB ({:.2} MiB/s across {} sessions in {:.1}s)",
            bytes_to_mib(bytes_total),
            throughput_mib_per_sec,
            cfg.sessions,
            elapsed_secs
        );
        println!(
            "Frame prep (120Hz budget < 8.0ms): frames={} p50={:.3}ms p95={:.3}ms p99={:.3}ms max={:.3}ms",
            frames_prepared, p50, p95, p99, max_ms
        );
        println!(
            "Reconnect cycles: SSH={} Telnet={}",
            ssh_cyc, tel_cyc
        );
        println!(
            "Memory RSS: warmup={:.2} MiB final={:.2} MiB peak_steady={:.2} MiB delta={:+.2} MiB (limit <= {:.2} MiB)",
            report.warmup_rss_mib,
            report.final_rss_mib,
            report.peak_steady_rss_mib,
            report.steady_state_rss_delta_mib,
            cfg.max_rss_growth_mib
        );
        println!(
            "Bounded caps: scrollback={}/{} blocks={}/{} expect_buf={}/{} glyph_cache={}/{}",
            max_scrollback_seen,
            DEFAULT_SCROLLBACK_LINES,
            max_blocks_seen,
            MAX_COMMAND_BLOCKS,
            max_exp,
            MAX_EXPECT_BUFFER_BYTES,
            max_glyph,
            MAX_GLYPH_CACHE_ENTRIES
        );

        if let Some(ref json_path) = cfg.json_out {
            let json = serde_json::to_string_pretty(&report).expect("serialize soak report");
            std::fs::write(json_path, json).expect("write --json-out report");
            println!("Wrote JSON report to {}", json_path.display());
        }

        if !passed {
            eprintln!(
                "SOAK FAILED: caps_ok={caps_ok}, latency_ok={latency_ok}, rss_ok={rss_ok}, reconnects_ok={reconnects_ok}"
            );
            std::process::exit(1);
        }
    });
}
