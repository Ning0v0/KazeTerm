//! M6 Cross-Platform Regression & Endurance Integration Suite (< 5s on all 6 CI targets).
//!
//! 1. Multi-protocol concurrent regression (mock SSH, Telnet + NAWS, Serial pipe, Zmodem loopback,
//!    Expect auto-login, Asciinema v2 / PlainText recording, OSC 133 folding, Regex highlighting).
//! 2. 120Hz ProMotion frame-pacing & dirty-flag coalescing regression (`< 8ms` P95/P99).
//! 3. CJK IME UTF-16 surrogate pairs, preedit autocomplete suppression, `cell.zerowidth`,
//!    and padded-canvas (`12px`) pointer-to-cell mapping across `1.0x`, `1.5x`, `2.0x` HiDPI.
//! 4. Encrypted Vault & Direction A settings / layout persistence round-trip regression.

use std::{
    collections::HashSet,
    hint::black_box,
    io::{self, ErrorKind, Read, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc as std_mpsc,
    },
    time::{Duration, Instant},
};

use core_types::{
    AuthMethod, Bytes, ConnectionState, ExpectResponse, ExpectRule, ProtocolKind, RecordingFormat,
    SecretString, SessionEvent, SessionProfile, SessionTransport, TelnetConfig, TerminalSize,
    TransportError,
};
use gpui_kit::{Bounds, Keystroke, Modifiers, point, px, size};
use intelligence::{ExpectEngine, MAX_EXPECT_BUFFER_BYTES};
use protocol::{
    CANFC32, CANFDX, CANOVIO, ChannelZmodemIo, HostKeyPolicy, OPT_NAWS, OPT_SGA, ReconnectPolicy,
    SerialTransport, SshAuthCredentials, SshByteStream, SshConfig, SshTransport, StreamFactory,
    TELNET_DO, TELNET_IAC, TELNET_WILL, TelnetTransport, ZMODEM_CANCEL_SEQ, ZmodemChannel as _,
    ZmodemDetector, ZmodemHeader, receive_zmodem, send_zmodem,
};
use russh::keys::PrivateKey;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session};
use russh::{Channel, ChannelId, Pty};
use tempfile::tempdir;
use term_engine::{
    CellSide, DEFAULT_SCROLLBACK_LINES, HighlightEngine, MAX_COMMAND_BLOCKS, SessionRecorder,
    TerminalConfig, TerminalEngine,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use ui::terminal_view::{
    BoundedGlyphMap, GLYPH_CACHE_GEN_CAP, ImeState, MAX_GLYPH_CACHE_ENTRIES, TERMINAL_PADDING,
    cell_from_viewport_position, effective_autocomplete_ghost_text, format_cell_cluster,
    grid_size_from_bounds, is_direct_text_keystroke, should_suppress_autocomplete,
    utf16_offset_to_byte, utf16_range_to_utf8,
};
use ui::theme::{
    DIRECTION_A_ACCENT, DIRECTION_A_BAR, DIRECTION_A_BORDER, DIRECTION_A_DEV, DIRECTION_A_ELEVATED,
    DIRECTION_A_MUTED, DIRECTION_A_PANEL, DIRECTION_A_PROD, DIRECTION_A_STAGING,
    DIRECTION_A_TERMINAL, DIRECTION_A_TEXT,
};
use ui::workspace::layout::{WORKSPACE_LAYOUT_VERSION, default_dock_area_state};
use ui::workspace::session_launcher::resolve_expect_rules;
use ui::{
    AppSettings, AppSettingsStore, AutocompletePopupState, PromptInputTracker, TerminalPalette,
    ThemeId, WorkspaceLayoutStore, coalesce_row_backgrounds_with_highlights,
};
use vault::{KdfParams, VaultStore};

fn deterministic_host_key(seed: u8) -> PrivateKey {
    PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]))
}

struct MockSshServer {
    shell_channels: HashSet<ChannelId>,
}

impl server::Handler for MockSshServer {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if user == "regress" && password == "super-secret-ssh-pw" {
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
        session.data(
            channel,
            Bytes::from_static(
                b"\x1b]133;A\x07host$ \x1b]133;B\x07run\r\n\x1b]133;C\x07[ERROR] 10.0.0.10 https://kazeterm.dev/ok 550e8400-e29b-41d4-a716-446655440000\r\n\x1b]133;D;0\x07",
            ),
        )?;
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.shell_channels.contains(&channel) {
            let mut reply = b"SSH:".to_vec();
            reply.extend_from_slice(data);
            session.data(channel, Bytes::from(reply))?;
        }
        Ok(())
    }
}

fn mock_ssh_stream_factory() -> StreamFactory {
    Arc::new(move |_host, _port| {
        Box::pin(async move {
            let cfg = Arc::new(server::Config {
                inactivity_timeout: None,
                auth_rejection_time: Duration::from_millis(5),
                auth_rejection_time_initial: Some(Duration::from_millis(5)),
                keys: vec![deterministic_host_key(91)],
                ..Default::default()
            });
            let (client, server_stream) = tokio::io::duplex(64 * 1024);
            tokio::spawn(async move {
                if let Ok(session) = russh::server::run_stream(
                    cfg,
                    server_stream,
                    MockSshServer {
                        shell_channels: HashSet::new(),
                    },
                )
                .await
                {
                    let _ = session.await;
                }
            });
            Ok(Box::new(client) as Box<dyn SshByteStream>)
        })
    })
}

struct PipeReader {
    rx: std_mpsc::Receiver<Vec<u8>>,
    pending: Vec<u8>,
    offset: usize,
}

impl Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.offset < self.pending.len() {
            let n = (self.pending.len() - self.offset).min(buf.len());
            buf[..n].copy_from_slice(&self.pending[self.offset..self.offset + n]);
            self.offset += n;
            if self.offset >= self.pending.len() {
                self.pending.clear();
                self.offset = 0;
            }
            return Ok(n);
        }
        match self.rx.recv_timeout(Duration::from_millis(20)) {
            Ok(chunk) => {
                if chunk.is_empty() {
                    return Ok(0);
                }
                let n = chunk.len().min(buf.len());
                buf[..n].copy_from_slice(&chunk[..n]);
                if n < chunk.len() {
                    self.pending = chunk;
                    self.offset = n;
                }
                Ok(n)
            }
            Err(std_mpsc::RecvTimeoutError::Timeout) => Err(ErrorKind::TimedOut.into()),
            Err(std_mpsc::RecvTimeoutError::Disconnected) => Ok(0),
        }
    }
}

struct PipeWriter {
    tx: std_mpsc::SyncSender<Vec<u8>>,
}

impl Write for PipeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tx
            .send(buf.to_vec())
            .map_err(|_| io::Error::new(ErrorKind::BrokenPipe, "pipe closed"))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn m6_multi_protocol_concurrent_regression() {
    let dir = tempdir().expect("tempdir");
    let cast_path = dir.path().join("session.cast");
    let log_path = dir.path().join("session.log");

    // 1. Mock SSH session -> TerminalEngine + OSC 133 folding + HighlightEngine + Recorder
    let ssh_fut = async {
        let secret_ssh_pw = "super-secret-ssh-pw";
        let creds = SshAuthCredentials::Password(secret_ssh_pw.into());
        assert!(!format!("{creds:?}").contains(secret_ssh_pw));

        let cfg = SshConfig::new("regress-ssh", "regress")
            .with_auth(creds)
            .with_host_key_policy(HostKeyPolicy::InsecureAcceptAll)
            .with_reconnect(ReconnectPolicy::disabled());

        let (transport, mut events) =
            SshTransport::connect_with_stream_factory(cfg, mock_ssh_stream_factory())
                .await
                .expect("connect mock ssh");

        let engine = TerminalEngine::new(
            TerminalConfig::new(TerminalSize::new(100, 30))
                .with_scrollback(DEFAULT_SCROLLBACK_LINES),
        );
        let cast_rec = SessionRecorder::start(
            &cast_path,
            RecordingFormat::AsciinemaV2,
            100,
            30,
            Some("m6".to_owned()),
        )
        .expect("start cast recorder");
        let txt_rec = SessionRecorder::start(&log_path, RecordingFormat::PlainText, 100, 30, None)
            .expect("start text recorder");

        tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(evt) = events.recv().await {
                if let SessionEvent::Output(bytes) = evt {
                    engine.feed_bytes(&bytes);
                    cast_rec.record_output(&bytes).expect("record cast");
                    txt_rec.record_output(&bytes).expect("record txt");
                    if let Some(block) = engine.command_blocks().first()
                        && block.end_line.is_some()
                    {
                        break;
                    }
                }
            }
        })
        .await
        .expect("ssh output timeout");

        engine.resize(TerminalSize::new(120, 36));
        cast_rec.record_resize(120, 36).expect("record resize");
        transport
            .send_input(Bytes::from_static(b"ok\r"))
            .await
            .expect("send ssh input");
        tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(evt) = events.recv().await {
                if let SessionEvent::Output(bytes) = evt
                    && bytes.windows(6).any(|w| w == b"SSH:ok")
                {
                    engine.feed_bytes(&bytes);
                    break;
                }
            }
        })
        .await
        .expect("ssh echo timeout");

        let blocks = engine.command_blocks();
        assert!(!blocks.is_empty() && blocks.len() <= MAX_COMMAND_BLOCKS);
        assert!(engine.toggle_fold_block(blocks[0].id));
        assert!(engine.set_all_blocks_folded(false) >= 1);

        let snap = engine.snapshot();
        let highlighter = HighlightEngine::with_defaults();
        let all_spans: usize = snap
            .lines
            .iter()
            .map(|row| highlighter.match_row(row).len())
            .sum();
        assert!(
            all_spans >= 4,
            "expected built-in ERROR/IPv4/URL/UUID highlights, got {all_spans}"
        );
        assert!(engine.history_size() <= DEFAULT_SCROLLBACK_LINES);

        cast_rec.finish().expect("finish cast");
        txt_rec.finish().expect("finish txt");
        transport.close().await.expect("close ssh");
    };

    // 2. Mock Telnet with NAWS resize + ExpectEngine secret redaction
    let telnet_fut = async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind telnet");
        let addr = listener.local_addr().expect("addr");
        let saw_naws_resize = Arc::new(AtomicBool::new(false));
        let saw_naws_srv = Arc::clone(&saw_naws_resize);
        let saw_expect_pw = Arc::new(AtomicBool::new(false));
        let saw_pw_srv = Arc::clone(&saw_expect_pw);

        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept telnet");
            sock.write_all(&[
                TELNET_IAC,
                TELNET_WILL,
                OPT_SGA,
                TELNET_IAC,
                TELNET_DO,
                OPT_NAWS,
            ])
            .await
            .expect("write neg");
            sock.write_all(b"\x1b[33mPas").await.expect("chunk 1");
            tokio::time::sleep(Duration::from_millis(10)).await;
            sock.write_all(b"sword:\x1b[0m ").await.expect("chunk 2");
            sock.flush().await.expect("flush prompt");

            let mut acc = Vec::new();
            let mut buf = [0u8; 256];
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            while tokio::time::Instant::now() < deadline {
                if let Ok(Ok(n)) =
                    tokio::time::timeout(Duration::from_millis(100), sock.read(&mut buf)).await
                {
                    if n == 0 {
                        break;
                    }
                    acc.extend_from_slice(&buf[..n]);
                    if acc
                        .windows(9)
                        .any(|w| w == [TELNET_IAC, 250, OPT_NAWS, 0, 100, 0, 30, TELNET_IAC, 240])
                    {
                        saw_naws_srv.store(true, Ordering::Release);
                    }
                    if acc.windows(16).any(|w| w == b"expect-secret-pw") {
                        saw_pw_srv.store(true, Ordering::Release);
                    }
                    if saw_naws_srv.load(Ordering::Acquire) && saw_pw_srv.load(Ordering::Acquire) {
                        sock.write_all(b"AUTH_OK\r\n").await.expect("write AUTH_OK");
                        sock.flush().await.expect("flush AUTH_OK");
                        break;
                    }
                }
            }
        });

        let cfg = TelnetConfig::new(addr.ip().to_string()).with_port(addr.port());
        let (transport, mut events) = TelnetTransport::connect(cfg, TerminalSize::new(80, 24))
            .await
            .expect("connect telnet");

        let expect_secret = "expect-secret-pw";
        let rule = ExpectRule::new("Password:", expect_secret);
        assert!(!format!("{rule:?}").contains(expect_secret));
        let mut expect = ExpectEngine::new(vec![rule]).expect("compile expect");
        assert!(!format!("{expect:?}").contains(expect_secret));

        transport
            .resize(TerminalSize::new(100, 30))
            .await
            .expect("telnet resize");

        let mut got_auth_ok = false;
        tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(evt) = events.recv().await {
                if let SessionEvent::Output(bytes) = evt {
                    for action in expect.feed_bytes(&bytes) {
                        assert!(!format!("{action:?}").contains(expect_secret));
                        transport
                            .send_input(Bytes::copy_from_slice(action.expose_bytes()))
                            .await
                            .expect("send expect payload");
                    }
                    if bytes.windows(7).any(|w| w == b"AUTH_OK") {
                        got_auth_ok = true;
                        break;
                    }
                }
            }
        })
        .await
        .expect("telnet expect timeout");

        assert!(got_auth_ok);
        assert!(expect.buffer_len() <= MAX_EXPECT_BUFFER_BYTES);
        assert!(saw_naws_resize.load(Ordering::Acquire));
        assert!(saw_expect_pw.load(Ordering::Acquire));

        transport.close().await.expect("close telnet");
        srv.await.expect("join telnet server");
    };

    // 3. In-memory SerialTransport pipe regression
    let serial_fut = async {
        let (in_tx, in_rx) = std_mpsc::sync_channel::<Vec<u8>>(16);
        let (out_tx, out_rx) = std_mpsc::sync_channel::<Vec<u8>>(16);
        let reader = PipeReader {
            rx: in_rx,
            pending: Vec::new(),
            offset: 0,
        };
        let writer = PipeWriter { tx: out_tx };

        let (transport, mut events) =
            SerialTransport::from_io(reader, writer).expect("serial from_io");
        assert!(matches!(
            events.recv().await,
            Some(SessionEvent::StateChanged(ConnectionState::Connected))
        ));

        in_tx.send(b"UART_READY\r\n".to_vec()).expect("send uart");
        let evt = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("serial output timeout");
        assert!(matches!(
            evt,
            Some(SessionEvent::Output(ref b)) if b.as_ref() == b"UART_READY\r\n"
        ));

        transport
            .send_input(Bytes::from_static(b"ATZ\r"))
            .await
            .expect("send ATZ");
        let sent = out_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("recv serial tx");
        assert_eq!(sent, b"ATZ\r");
        assert!(transport.open_sftp().await.expect("sftp none").is_none());
        transport.close().await.expect("close serial");
        transport.close().await.expect("idempotent close serial");
    };

    // 4. Pure-Rust Zmodem loopback + CAN*5 cancel
    let zmodem_fut = async {
        let payload: Vec<u8> = (0..16_384).map(|i| ((i * 31) & 0xFF) as u8).collect();
        let src = dir.path().join("zmodem-regress.bin");
        let dl_dir = dir.path().join("downloads");
        tokio::fs::write(&src, &payload).await.expect("write src");

        let (mut sender_io, mut receiver_io) = ChannelZmodemIo::pair(32);
        let zrq = ZmodemHeader::from_position(protocol::ZRQINIT, 0, false).encode_hex();
        let mut detector = ZmodemDetector::new();
        let det = detector
            .feed(&zrq[..7])
            .detected
            .expect("detect split zrqinit");
        let mut initial = det.trigger_bytes;
        initial.extend_from_slice(&zrq[7..]);

        let cancel = Arc::new(AtomicBool::new(false));
        let (send_res, recv_res) = tokio::join!(
            send_zmodem(&mut sender_io, &[], &src, &cancel, None),
            receive_zmodem(&mut receiver_io, &initial, &dl_dir, &cancel, None)
        );
        assert_eq!(send_res.expect("zmodem send").bytes, payload.len() as u64);
        let recvd = recv_res.expect("zmodem recv");
        assert_eq!(
            tokio::fs::read(&recvd[0].saved_path).await.expect("read"),
            payload
        );

        // Verify cancel (`CAN * 5`)
        let (mut rz_remote, mut rz_local) = ChannelZmodemIo::pair(8);
        let zrinit = ZmodemHeader::new(
            protocol::ZRINIT,
            [0, 0, 0, CANFDX | CANOVIO | CANFC32],
            false,
        );
        let cancel_flag = Arc::new(AtomicBool::new(true));
        let err = send_zmodem(
            &mut rz_local,
            &zrinit.encode_hex(),
            &src,
            &cancel_flag,
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, TransportError::Cancelled));
        assert_eq!(
            rz_remote
                .recv_chunk()
                .await
                .expect("recv cancel")
                .as_deref(),
            Some(ZMODEM_CANCEL_SEQ)
        );
    };

    tokio::join!(ssh_fut, telnet_fut, serial_fut, zmodem_fut);

    // Validate Asciinema v2 JSONL and ANSI-stripped PlainText outputs
    let cast_text = std::fs::read_to_string(&cast_path).expect("read cast");
    let lines: Vec<&str> = cast_text.lines().collect();
    assert!(lines.len() >= 3, "expected header + output + resize events");
    let header: serde_json::Value = serde_json::from_str(lines[0]).expect("parse cast header");
    assert_eq!(header["version"], 2);
    assert!(lines.iter().any(|l| l.contains(r#""r""#)));
    let plain_text = std::fs::read_to_string(&log_path).expect("read log");
    assert!(!plain_text.contains("\x1b["));
    assert!(plain_text.contains("[ERROR] 10.0.0.10"));

    // Validate bounded glyph cache cap
    let mut cache: BoundedGlyphMap<u32, u32> = BoundedGlyphMap::new(GLYPH_CACHE_GEN_CAP);
    for k in 0..(MAX_GLYPH_CACHE_ENTRIES as u32 + 500) {
        cache.insert(k, k);
    }
    assert!(cache.len() <= MAX_GLYPH_CACHE_ENTRIES);
}

#[test]
fn m6_120hz_promotion_frame_pacing_regression() {
    let engine =
        TerminalEngine::new(TerminalConfig::new(TerminalSize::new(100, 30)).with_scrollback(5_000));
    let _ = engine.take_dirty();

    // Multiple burst feeds coalesce into one dirty flag flip.
    for i in 0..20 {
        let line = format!("\x1b[31m[ERROR]\x1b[0m burst line {i} 高吞吐 192.168.1.{i}\r\n");
        engine.feed_bytes(line.as_bytes());
    }
    assert!(engine.take_dirty(), "burst should set dirty flag");
    assert!(!engine.take_dirty(), "take_dirty must reset dirty flag");

    let palette = TerminalPalette::one_dark();
    let highlighter = HighlightEngine::with_defaults();
    let mut timings_us = Vec::with_capacity(60);

    for frame in 0..60u32 {
        let burst = format!(
            "\x1b[32m[INFO]\x1b[0m frame={frame:04} https://kazeterm.dev/frame/{frame} uuid=550e8400-e29b-41d4-a716-446655440000\r\n"
        );
        engine.feed_bytes(burst.as_bytes());
        assert!(engine.take_dirty());

        let t0 = Instant::now();
        let snap = engine.snapshot();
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
        }
        timings_us.push(t0.elapsed().as_micros() as u64);
    }

    timings_us.sort_unstable();
    let p99_idx = ((timings_us.len() as f64) * 0.99).ceil() as usize - 1;
    let p99_ms = (timings_us[p99_idx] as f64) / 1000.0;
    assert!(
        p99_ms < 8.0,
        "120Hz ProMotion frame prep P99 exceeded 8.0ms budget: {p99_ms:.3}ms"
    );
    assert!(engine.history_size() <= 5_000);
}

#[test]
fn m6_cjk_ime_zerowidth_and_hidpi_mapping_regression() {
    // 1. UTF-16 surrogate pair & CJK BMP math in ImeState
    let mut ime = ImeState::new();
    let mixed = "a🚀你"; // utf16 lengths: 'a'=1, '🚀'=2, '你'=1 => total 4
    ime.set_marked(mixed, Some(1..3));
    assert!(ime.is_composing());
    assert_eq!(ime.marked_range_utf16(), Some(0..4));
    assert_eq!(ime.selected_range_utf16().range, 1..3);
    assert_eq!(
        ime.text_for_range_utf16(1..4),
        Some((1..4, "🚀你".to_owned()))
    );
    assert_eq!(utf16_offset_to_byte(mixed, 3), 1 + '🚀'.len_utf8());
    let (adj, bytes) = utf16_range_to_utf8(mixed, 0..99);
    assert_eq!(adj, 0..4);
    assert_eq!(&mixed[bytes], "a🚀你");

    // 2. Direct keystroke filtering & preedit suppression of autocomplete + ghost text
    let plain_key = Keystroke {
        modifiers: Modifiers::none(),
        key: "k".to_owned(),
        key_char: Some("k".to_owned()),
    };
    let enter_key = Keystroke {
        modifiers: Modifiers::none(),
        key: "enter".to_owned(),
        key_char: None,
    };
    let ctrl_key = Keystroke {
        modifiers: Modifiers {
            control: true,
            ..Modifiers::none()
        },
        key: "c".to_owned(),
        key_char: None,
    };
    assert!(is_direct_text_keystroke(&plain_key));
    assert!(!is_direct_text_keystroke(&enter_key));
    assert!(!is_direct_text_keystroke(&ctrl_key));

    let mut prompt = PromptInputTracker::new();
    prompt.insert_str("git");
    let mut popup = AutocompletePopupState::default();
    popup.update(
        "git",
        vec![intelligence::CompletionCandidate {
            text: "git status".to_owned(),
            insert_text: "git status".to_owned(),
            description: "status".to_owned(),
            kind: intelligence::CompletionKind::Command,
            score: 100,
        }],
    );

    assert!(should_suppress_autocomplete(true, false, &ime, &prompt));
    assert_eq!(
        effective_autocomplete_ghost_text(&ime, &popup, &prompt),
        None
    );

    assert_eq!(ime.commit("你好"), "你好");
    assert!(!should_suppress_autocomplete(true, false, &ime, &prompt));
    assert_eq!(
        effective_autocomplete_ghost_text(&ime, &popup, &prompt).as_deref(),
        Some(" status")
    );

    // 3. Combining marks (`cell.zerowidth`) & Emoji ZWJ formatting + TerminalEngine snapshot
    assert_eq!(format_cell_cluster('e', Some(&['\u{0301}'])), "e\u{0301}");
    assert_eq!(
        format_cell_cluster('👩', Some(&['\u{200D}', '🔬'])),
        "👩\u{200D}🔬"
    );
    let eng = TerminalEngine::new(TerminalConfig::new(TerminalSize::new(20, 4)));
    eng.feed_bytes("e\u{0301}".as_bytes());
    let snap = eng.snapshot();
    assert_eq!(snap.lines[0][0].c, 'e');
    assert_eq!(
        snap.lines[0][0].zerowidth.as_deref(),
        Some(&['\u{0301}'][..])
    );

    // 4. Padded canvas (12px) pointer-to-cell mapping across 1.0x, 1.5x, 2.0x HiDPI scales
    for scale in [1.0_f32, 1.5_f32, 2.0_f32] {
        let cell_w = px(9.0 * scale);
        let cell_h = px(18.0 * scale);
        let bounds = Bounds::new(
            point(px(TERMINAL_PADDING * scale), px(TERMINAL_PADDING * scale)),
            size(px(9.0 * scale * 80.0), px(18.0 * scale * 24.0)),
        );
        assert_eq!(grid_size_from_bounds(bounds, cell_w, cell_h), (80, 24));
        assert_eq!(
            cell_from_viewport_position(point(px(0.0), px(0.0)), bounds, cell_w, cell_h, 80, 24),
            (0, 0, CellSide::Left)
        );
        let target_x = (TERMINAL_PADDING + 5.0 * 9.0 + 7.0) * scale;
        let target_y = (TERMINAL_PADDING + 2.0 * 18.0 + 4.0) * scale;
        assert_eq!(
            cell_from_viewport_position(
                point(px(target_x), px(target_y)),
                bounds,
                cell_w,
                cell_h,
                80,
                24
            ),
            (2, 5, CellSide::Right)
        );
    }
}

#[test]
fn m6_vault_and_direction_a_persistence_regression() {
    let dir = tempdir().expect("tempdir");
    let vault_path = dir.path().join("vault.redb");
    let master = SecretString::new("regress-master-pass-1".to_owned());

    let mut ssh_prof = SessionProfile::new("prod-ssh", ProtocolKind::Ssh, "10.0.0.5");
    ssh_prof.username = Some("ops".to_owned());
    ssh_prof.auth = AuthMethod::Password;
    let expect_secret = "rule-secret-42";
    let mut rule = ExpectRule::new("OTP:", ExpectResponse::from(expect_secret));
    rule.has_stored_response = true;
    ssh_prof.expect_rules.push(rule.clone());

    let local_prof = SessionProfile::new("local-sh", ProtocolKind::LocalPty, "");
    let serial_prof = SessionProfile::new("uart0", ProtocolKind::Serial, "/dev/ttyUSB0");
    let telnet_prof = SessionProfile::new("core-sw", ProtocolKind::Telnet, "10.0.0.1");

    // Plain JSON serialization must never leak ExpectResponse plaintext.
    let profile_json = serde_json::to_string(&ssh_prof).expect("serialize profile");
    assert!(!profile_json.contains(expect_secret));
    let deserialized_prof: SessionProfile =
        serde_json::from_str(&profile_json).expect("deserialize profile");
    assert_eq!(deserialized_prof.expect_rules.len(), 1);
    assert!(deserialized_prof.expect_rules[0].response.is_empty());

    let vault = VaultStore::open_with_kdf(
        &vault_path,
        KdfParams {
            m_cost_kib: 1024,
            t_cost: 1,
            p_cost: 1,
        },
    )
    .expect("open vault");
    vault.initialize(&master).expect("init vault");
    vault
        .put_secret(rule.id, &SecretString::new(expect_secret.to_owned()))
        .expect("store expect secret");
    for prof in [&ssh_prof, &local_prof, &serial_prof, &telnet_prof] {
        vault.upsert_session(prof).expect("upsert session");
    }
    drop(vault);

    let reopened = VaultStore::open(&vault_path).expect("reopen vault");
    reopened.unlock(&master).expect("unlock vault");
    let loaded_ssh = reopened
        .get_session(ssh_prof.id)
        .expect("get ssh")
        .expect("present");
    let resolved_rules = resolve_expect_rules(&reopened, &loaded_ssh).expect("resolve rules");
    assert_eq!(resolved_rules.len(), 1);
    assert_eq!(resolved_rules[0].response.expose_secret(), expect_secret);

    assert_eq!(reopened.list_sessions().expect("list").len(), 4);

    // Direction A tokens & AppSettings round-trip
    assert_eq!(DIRECTION_A_TERMINAL, 0x0D1017);
    assert_eq!(DIRECTION_A_PANEL, 0x131720);
    assert_eq!(DIRECTION_A_BAR, 0x10141C);
    assert_eq!(DIRECTION_A_ELEVATED, 0x191F2C);
    assert_eq!(DIRECTION_A_BORDER, 0x232A39);
    assert_eq!(DIRECTION_A_ACCENT, 0x4F8BFF);
    assert_eq!(DIRECTION_A_PROD, 0xF85149);
    assert_eq!(DIRECTION_A_STAGING, 0xE5C07B);
    assert_eq!(DIRECTION_A_DEV, 0x3FB950);
    assert_eq!(DIRECTION_A_TEXT, 0xD7DBE0);
    assert_eq!(DIRECTION_A_MUTED, 0x8B93A3);

    let settings_path = dir.path().join("settings.json");
    let settings_store = AppSettingsStore::at_path(&settings_path);
    for theme in ThemeId::ALL {
        let s = AppSettings {
            theme,
            vault_auto_lock_secs: 0,
            ..AppSettings::default()
        };
        settings_store.save(&s).expect("save settings");
        let loaded = settings_store.load().expect("load settings");
        assert_eq!(loaded.theme, theme);
        assert_eq!(loaded.vault_auto_lock_secs, 0);
    }

    // Legacy settings JSON without vault_auto_lock_secs falls back to 900s.
    std::fs::write(&settings_path, r#"{"theme":"one_dark"}"#).expect("write legacy");
    assert_eq!(
        settings_store
            .load()
            .expect("load legacy settings")
            .vault_auto_lock_secs,
        900
    );

    // Layout store persistence & corrupt-file fallback
    let layout_path = dir.path().join("layout.json");
    let layout_store = WorkspaceLayoutStore::at_path(&layout_path);
    let default_layout = default_dock_area_state();
    layout_store.save(&default_layout).expect("save layout");
    let loaded_layout = layout_store.load().expect("load layout");
    assert_eq!(loaded_layout.version, Some(WORKSPACE_LAYOUT_VERSION));

    std::fs::write(&layout_path, "{corrupt json").expect("write corrupt");
    assert!(layout_store.load().is_none());
}

#[test]
fn v012_ux_fixes_line_numbers_shell_highlight_and_autocomplete_regression() {
    use intelligence::{AutocompleteEngine, HistoryRecordRequest, HistoryStore};
    use term_engine::{HighlightRgb, HighlightRgba, HighlightStyle};
    use ui::workspace::panels::next_available_local_shell_title;
    use ui::{
        AutocompletePopupPlacement, CommandId, KeybindingConfig, LayeredCellHighlight,
        coalesce_row_backgrounds_with_layered_highlights, compute_accept_delta,
        compute_autocomplete_popup_placement, compute_line_number_gutter_width,
        format_viewport_line_number, rgba_bytes,
    };

    // 1. Local Shell tab numbering reuses the lowest closed index.
    assert_eq!(
        next_available_local_shell_title(Vec::<&str>::new()),
        "Local Shell 1"
    );
    assert_eq!(
        next_available_local_shell_title(["Local Shell 1"]),
        "Local Shell 2"
    );
    assert_eq!(
        next_available_local_shell_title(["Local Shell 1", "prod-ssh"]),
        "Local Shell 2"
    );
    assert_eq!(
        next_available_local_shell_title(["Local Shell 2"]),
        "Local Shell 1"
    );
    assert_eq!(
        next_available_local_shell_title(["prod-ssh", "staging-ssh"]),
        "Local Shell 1"
    );

    // 2. Keybindings remain conflict-free across macOS and Windows/Linux with new v0.1.2 actions.
    for is_macos in [true, false] {
        let kb = KeybindingConfig::defaults_for_os(is_macos);
        assert!(kb.detect_conflicts().is_empty() || is_macos != cfg!(target_os = "macos"));
        assert!(!kb.bindings_for(CommandId::OpenSettings).is_empty());
        assert!(!kb.bindings_for(CommandId::OpenKeybindings).is_empty());
        assert!(!kb.bindings_for(CommandId::ToggleShellHighlight).is_empty());
        assert!(!kb.bindings_for(CommandId::ResetLayout).is_empty());
    }

    // 3. AppSettings persists show_line_numbers and defaults legacy JSON to false.
    let dir = tempdir().expect("tempdir");
    let settings_path = dir.path().join("settings.json");
    let settings_store = AppSettingsStore::at_path(&settings_path);
    settings_store
        .save(&AppSettings {
            show_line_numbers: true,
            ..AppSettings::default()
        })
        .expect("save settings");
    assert!(
        settings_store
            .load()
            .expect("load settings")
            .show_line_numbers
    );
    std::fs::write(&settings_path, r#"{"theme":"one_dark"}"#).expect("write legacy");
    assert!(
        !settings_store
            .load()
            .expect("load legacy")
            .show_line_numbers
    );

    // 4. Shell line numbers across scrollback, folded OSC 133 summary row, and alt-screen.
    let engine = TerminalEngine::new(TerminalConfig::new(TerminalSize::new(60, 6)));
    engine.feed_bytes(
        b"\x1b]133;A\x07$ \x1b]133;B\x07cmd1\r\n\x1b]133;C\x07out1\r\nout2\r\nout3\r\nout4\r\nout5\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ ",
    );
    let block_id = engine.command_blocks()[0].id;
    assert!(engine.toggle_fold_block(block_id));
    let folded_snap = engine.snapshot();
    assert!(
        compute_line_number_gutter_width(true, folded_snap.history_size, folded_snap.rows, 8.0)
            > 0.0
    );
    assert_eq!(
        compute_line_number_gutter_width(false, folded_snap.history_size, folded_snap.rows, 8.0),
        0.0
    );
    let summary_row = folded_snap
        .fold_markers()
        .iter()
        .find(|m| m.is_summary_row)
        .expect("folded summary row")
        .viewport_row;
    assert_eq!(
        format_viewport_line_number(&folded_snap, summary_row),
        "···"
    );

    // 5. Per-shell ephemeral highlight works on primary AND alt-screen (`less`/`watch` simulation).
    let mut shell_hl = HighlightEngine::empty();
    let kw_style = HighlightStyle {
        fg: Some(HighlightRgb::new(255, 224, 102)),
        bg: Some(HighlightRgba::new(255, 212, 59, 86)),
        bold: true,
    };
    shell_hl
        .add_keyword_rule("kw.err", "timeout", false, false, kw_style)
        .expect("literal rule");
    shell_hl
        .add_keyword_rule("kw.ip", "10.0.0.1", false, true, kw_style)
        .expect("escaped ip rule");
    assert!(
        shell_hl
            .add_keyword_rule("kw.bad", "[broken", true, false, kw_style)
            .is_err()
    );
    assert_eq!(shell_hl.rule_count(), 2);

    // Enter alt-screen (`less` / `watch` frame 1 -> frame 2)
    engine.feed_bytes(b"\x1b[?1049h\x1b[H\x1b[41mTIMEOUT on 10.0.0.1\x1b[0m\r\n10X0X0X1 ok\r\n");
    let alt_snap = engine.snapshot();
    assert!(alt_snap.is_alt_screen());
    assert_eq!(format_viewport_line_number(&alt_snap, 0), "1");
    let spans = shell_hl.match_row(&alt_snap.lines[0]);
    assert_eq!(spans.len(), 2, "expected TIMEOUT + 10.0.0.1 in alt-screen");
    assert!(
        shell_hl.match_row(&alt_snap.lines[1]).is_empty(),
        "escaped 10.0.0.1 must not match 10X0X0X1"
    );

    // Verify Selection > per-shell force_override > ANSI background.
    let palette = TerminalPalette::one_dark();
    let layered: Vec<Option<LayeredCellHighlight>> = shell_hl
        .resolve_row_styles(&alt_snap.lines[0])
        .into_iter()
        .map(|s| {
            s.map(|style| LayeredCellHighlight {
                style,
                force_override: true,
            })
        })
        .collect();
    let runs = coalesce_row_backgrounds_with_layered_highlights(
        &alt_snap.lines[0],
        alt_snap.row_grid_line(0),
        None,
        &layered,
        &palette,
    );
    assert_eq!(runs[0].color, rgba_bytes(255, 212, 59, 86));

    // Dynamic page update (simulating `less` PageDown / flashing output) highlights immediately.
    engine.feed_bytes(b"\x1b[2J\x1b[Hline after page down: timeout\r\n");
    let alt_snap_2 = engine.snapshot();
    assert_eq!(shell_hl.match_row(&alt_snap_2.lines[0]).len(), 1);
    shell_hl.clear_rules();
    assert!(shell_hl.is_empty());

    // 6. Autocomplete rejects unrelated long history commands, filters exact no-op delta,
    //    and never overlaps the active cursor row across all rows 0..24.
    let history = Arc::new(HistoryStore::open_in_memory().expect("in-memory history"));
    history
        .record(
            HistoryRecordRequest::new(
                "TOKEN=$(sed -n 's/^dns_cloudflare_api_token *= *//p' /etc/letsencrypt/cf.ini)",
            )
            .with_executed_at(1_700_000_000),
        )
        .expect("record long history");
    let ac = AutocompleteEngine::new(history);
    let hits = ac.complete_at("apt install", 11, 8, 1_700_000_000);
    assert!(hits.iter().all(|c| !c.text.starts_with("TOKEN=")));
    let filtered: Vec<_> = hits
        .into_iter()
        .filter(|cand| {
            !matches!(
                compute_accept_delta("apt install", 11, cand),
                Some(d) if d.backspaces == 0 && d.insert_text.is_empty()
            )
        })
        .collect();
    assert!(
        filtered.iter().all(|c| c.text != "apt install"),
        "exact no-op 'apt install' must be filtered out"
    );

    let cell_h = 20.0_f32;
    let container_h = TERMINAL_PADDING * 2.0 + 24.0 * cell_h;
    for gutter_w in [0.0_f32, 46.0_f32] {
        for cursor_row in 0..24usize {
            let cursor_top = TERMINAL_PADDING + (cursor_row as f32) * cell_h;
            let cursor_bottom = cursor_top + cell_h;
            let placement = compute_autocomplete_popup_placement(
                900.0,
                container_h,
                gutter_w,
                cursor_row,
                12,
                8.0,
                cell_h,
                460.0,
                180.0,
            );
            match placement {
                AutocompletePopupPlacement::Below { top, .. } => {
                    assert!(
                        top >= cursor_bottom,
                        "row {cursor_row} gutter {gutter_w}: Below top {top} < cursor_bottom {cursor_bottom}"
                    );
                }
                AutocompletePopupPlacement::Above { bottom, .. } => {
                    let popup_bottom = container_h - bottom;
                    assert!(
                        popup_bottom <= cursor_top,
                        "row {cursor_row} gutter {gutter_w}: Above bottom {popup_bottom} > cursor_top {cursor_top}"
                    );
                }
            }
        }
    }
}
