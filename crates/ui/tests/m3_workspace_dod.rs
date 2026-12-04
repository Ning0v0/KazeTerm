//! M3 Definition-of-Done integration tests:
//! 1. Full workspace restart persistence round-trip (`layout.json`, `settings.json`,
//!    `keybindings.json`, and `vault.redb` populated via OpenSSH + PuTTY + Xshell importers).
//! 2. 12 simultaneous live SSH + TerminalEngine sessions streaming concurrently with rapid
//!    tab switching (`< 8ms` P99 snapshot + row-coalescing frame-prep latency) and clean close.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use core_types::{Bytes, SecretString, SessionTransport, TerminalSize};
use gpui_kit::Axis;
use gpui_kit::component::dock::{DockPlacement, DockState, PanelInfo, PanelState};
use gpui_kit::px;
use protocol::{
    HostKeyPolicy, SshAuthCredentials, SshByteStream, SshConfig, SshTransport, StreamFactory,
};
use russh::keys::PrivateKey;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session};
use russh::{Channel, ChannelId, Pty};
use tempfile::tempdir;
use term_engine::{TerminalConfig, TerminalEngine};
use ui::workspace::command_palette::{build_command_and_theme_entries, build_session_entries};
use ui::workspace::layout::{DOCK_AREA_ID, WORKSPACE_LAYOUT_VERSION, default_dock_area_state};
use ui::workspace::panels::{build_terminal_panel_state, parse_terminal_panel_payload};
use ui::workspace::session_manager::build_session_rows;
use ui::{
    AppSettings, AppSettingsStore, CommandId, ImportSource, KeybindingStore, PaletteEntryKind,
    ThemeId, WorkspaceLayoutStore, coalesce_row_backgrounds, rank_palette_entries,
    resolve_ssh_launch_plan, spawn_session_pump,
};
use vault::{KdfParams, VaultStatus, VaultStore};

fn deterministic_host_key(seed_byte: u8) -> PrivateKey {
    PrivateKey::from(Ed25519Keypair::from_seed(&[seed_byte; 32]))
}

fn encode_utf16le_with_bom(text: &str) -> Vec<u8> {
    let mut out = vec![0xFF, 0xFE];
    for unit in text.replace('\n', "\r\n").encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

#[test]
fn m3_full_workspace_restart_persistence_round_trip() {
    let dir = tempdir().expect("tempdir");

    // 1. Persist layout.json (split panes + colored tabs + right/bottom states)
    let layout_path = dir.path().join("layout.json");
    let layout_store = WorkspaceLayoutStore::at_path(&layout_path);
    let mut layout = default_dock_area_state();
    layout.center = PanelState {
        panel_name: "StackPanel".to_owned(),
        children: vec![
            PanelState {
                panel_name: "TabPanel".to_owned(),
                children: vec![build_terminal_panel_state(
                    "prod-db",
                    Some(core_types::TabColor::PROD_RED),
                )],
                info: PanelInfo::tabs(0),
            },
            PanelState {
                panel_name: "TabPanel".to_owned(),
                children: vec![build_terminal_panel_state(
                    "staging-api",
                    Some(core_types::TabColor::STAGING_YELLOW),
                )],
                info: PanelInfo::tabs(0),
            },
        ],
        info: PanelInfo::stack(vec![px(0.5), px(0.5)], Axis::Horizontal),
    };
    layout.right_dock = Some(DockState::new(
        PanelState {
            panel_name: "TabPanel".to_owned(),
            children: vec![],
            info: PanelInfo::tabs(0),
        },
        DockPlacement::Right,
        px(280.0),
        true,
    ));
    layout_store.save(&layout).expect("save layout");

    // 2. Persist settings.json (Dracula theme)
    let settings_path = dir.path().join("settings.json");
    let settings_store = AppSettingsStore::at_path(&settings_path);
    settings_store
        .save(&AppSettings {
            theme: ThemeId::Dracula,
            ..AppSettings::default()
        })
        .expect("save settings");

    // 3. Persist customized keybindings.json without conflicts
    let kb_path = dir.path().join("keybindings.json");
    let kb_store = KeybindingStore::at_path(&kb_path);
    let mut kb_cfg = kb_store.load_or_default();
    let custom_split = if cfg!(target_os = "macos") {
        "cmd-alt-s"
    } else {
        "ctrl-alt-s"
    };
    kb_cfg
        .set_binding(CommandId::SplitRight, custom_split)
        .expect("set custom SplitRight");
    assert!(kb_cfg.detect_conflicts().is_empty());
    kb_store.save(&kb_cfg).expect("save keybindings");

    // 4. Initialize VaultStore + store secret + import OpenSSH, UTF-16LE PuTTY .reg, and nested Xshell dir
    let vault_path = dir.path().join("vault.redb");
    let master_pw = SecretString::new("m3-dod-master-pw-!");
    let session_secret = SecretString::new("ssh-passphrase-or-pw-99");
    let putty_reg_path = dir.path().join("putty_sessions.reg");
    std::fs::write(
        &putty_reg_path,
        encode_utf16le_with_bom(
            r#"Windows Registry Editor Version 5.00

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\Edge%20Router]
"HostName"="admin@192.168.10.1"
"PortNumber"=dword:00000016
"Protocol"="ssh"
"AgentFwd"=dword:00000001
"#,
        ),
    )
    .expect("write putty reg");

    let xsh_dir = dir.path().join("xshell_export");
    std::fs::create_dir_all(xsh_dir.join("Cloud/EU")).expect("mkdir xshell");
    std::fs::write(
        xsh_dir.join("Cloud/EU/analytics.xsh"),
        "[CONNECTION]\nHost=analytics.eu.internal\nPort=2222\nProtocol=SSH\n[CONNECTION:AUTHENTICATION]\nUserName=etl\nMethod=Password\nPassword=should-never-be-stored\n",
    )
    .expect("write xsh");

    let analytics_id;
    {
        let store =
            VaultStore::open_with_kdf(&vault_path, KdfParams::for_testing()).expect("open vault");
        store.initialize(&master_pw).expect("init vault");

        let openssh_report = store
            .import_openssh_config(
                "Host bastion\n  HostName jump.corp\n  User ops\n",
                Some("OpenSSH"),
            )
            .expect("openssh import");
        assert_eq!(openssh_report.imported_sessions.len(), 1);

        let putty_report = store
            .import_putty_reg_file(&putty_reg_path, None)
            .expect("putty import");
        assert_eq!(putty_report.imported_sessions.len(), 1);

        let xshell_report = store
            .import_xshell_dir(&xsh_dir, Some("Xshell"))
            .expect("xshell import");
        assert_eq!(xshell_report.imported_sessions.len(), 1);
        assert_eq!(xshell_report.warnings.len(), 1);

        analytics_id = xshell_report.imported_sessions[0].id;
        store
            .put_secret(analytics_id, &session_secret)
            .expect("put secret");
    }

    // 5. Simulated restart: re-open every store cleanly from disk
    let reloaded_layout = WorkspaceLayoutStore::at_path(&layout_path)
        .load()
        .expect("reload layout");
    assert_eq!(reloaded_layout.version, Some(WORKSPACE_LAYOUT_VERSION));
    assert_eq!(reloaded_layout.center.children.len(), 2);
    let first_tab =
        parse_terminal_panel_payload(&reloaded_layout.center.children[0].children[0].info)
            .expect("tab1");
    assert_eq!(first_tab.title, "prod-db");
    assert_eq!(first_tab.tab_color, Some(core_types::TabColor::PROD_RED));
    assert_ne!(DOCK_AREA_ID, "");

    let reloaded_settings = AppSettingsStore::at_path(&settings_path)
        .load()
        .expect("reload settings");
    assert_eq!(reloaded_settings.theme, ThemeId::Dracula);

    let reloaded_kb = KeybindingStore::at_path(&kb_path)
        .load()
        .expect("reload keybindings");
    assert_eq!(
        reloaded_kb.primary_binding(CommandId::SplitRight),
        Some(custom_split)
    );

    let reopened_vault =
        VaultStore::open_with_kdf(&vault_path, KdfParams::for_testing()).expect("reopen vault");
    assert_eq!(
        reopened_vault.status().expect("status"),
        VaultStatus::Locked
    );
    reopened_vault.unlock(&master_pw).expect("unlock vault");

    let sessions = reopened_vault.list_sessions().expect("list sessions");
    assert_eq!(sessions.len(), 3);
    let rows = build_session_rows(&reopened_vault, "", None, &HashSet::new()).expect("rows");
    assert!(!rows.is_empty());

    let plan = resolve_ssh_launch_plan(&reopened_vault, analytics_id).expect("resolve xsh session");
    assert_eq!(plan.target.host, "analytics.eu.internal");
    assert_eq!(plan.target.port, 2222);

    // Command Palette ranking finds imported commands, themes, and imported PuTTY/Xshell sessions
    let mut palette_entries = build_command_and_theme_entries(&reloaded_kb);
    palette_entries.extend(build_session_entries(&sessions));
    let putty_palette = rank_palette_entries(&palette_entries, "Import PuTTY");
    assert_eq!(
        putty_palette.first().map(|e| &e.kind),
        Some(&PaletteEntryKind::Import(ImportSource::Putty))
    );
    let router_hits = rank_palette_entries(&palette_entries, "Edge Router");
    assert!(matches!(
        router_hits.first().map(|e| &e.kind),
        Some(PaletteEntryKind::SavedSession { .. })
    ));
}

struct MultiSessionMockHandler {
    expected_user: String,
    session_idx: usize,
    shell_channels: HashSet<ChannelId>,
    disconnect_count: Arc<AtomicUsize>,
}

impl Drop for MultiSessionMockHandler {
    fn drop(&mut self) {
        self.disconnect_count.fetch_add(1, Ordering::SeqCst);
    }
}

impl server::Handler for MultiSessionMockHandler {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if user == self.expected_user && password == "dod-pass-12" {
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
        let idx = self.session_idx;
        let banner = format!("\x1b[38;2;80;250;123mSESS-{idx:02}-READY\x1b[0m\r\n");
        session.data(channel, Bytes::from(banner))?;
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.shell_channels.contains(&channel) {
            session.data(channel, Bytes::copy_from_slice(data))?;
        }
        Ok(())
    }
}

fn spawn_in_memory_ssh_factory(
    session_idx: usize,
    expected_user: String,
    host_key: PrivateKey,
    disconnect_count: Arc<AtomicUsize>,
) -> StreamFactory {
    Arc::new(move |_host, _port| {
        let expected_user = expected_user.clone();
        let host_key = host_key.clone();
        let disconnect_count = Arc::clone(&disconnect_count);
        Box::pin(async move {
            let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
            let cfg = Arc::new(server::Config {
                inactivity_timeout: None,
                auth_rejection_time: Duration::from_millis(5),
                auth_rejection_time_initial: Some(Duration::from_millis(5)),
                keys: vec![host_key],
                ..Default::default()
            });
            let handler = MultiSessionMockHandler {
                expected_user,
                session_idx,
                shell_channels: HashSet::new(),
                disconnect_count,
            };
            tokio::spawn(async move {
                if let Ok(session) = russh::server::run_stream(cfg, server_stream, handler).await {
                    let _ = session.await;
                }
            });
            Ok(Box::new(client_stream) as Box<dyn SshByteStream>)
        })
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m3_twelve_simultaneous_live_sessions_switching_and_frame_latency() {
    const SESSION_COUNT: usize = 12;
    let disconnect_count = Arc::new(AtomicUsize::new(0));
    let host_key = deterministic_host_key(77);

    let mut connect_futs = Vec::with_capacity(SESSION_COUNT);
    for idx in 0..SESSION_COUNT {
        let factory = spawn_in_memory_ssh_factory(
            idx,
            format!("user{idx}"),
            host_key.clone(),
            Arc::clone(&disconnect_count),
        );
        let mut cfg = SshConfig::new(format!("node-{idx:02}.internal"), format!("user{idx}"));
        cfg.auth = SshAuthCredentials::Password(SecretString::new("dod-pass-12"));
        cfg.host_key_policy = HostKeyPolicy::InsecureAcceptAll;
        cfg.keepalive_interval = None;
        cfg.size = TerminalSize::new(100, 32);

        connect_futs.push(tokio::spawn(async move {
            let (transport, events) = SshTransport::connect_with_stream_factory(cfg, factory)
                .await
                .expect("connect mock ssh");
            let engine = Arc::new(TerminalEngine::new(TerminalConfig::default()));
            engine.resize(TerminalSize::new(100, 32));
            let transport: Arc<dyn SessionTransport> = Arc::new(transport);
            let pump = spawn_session_pump(Arc::clone(&engine), Arc::clone(&transport), events);
            (idx, transport, engine, pump)
        }));
    }

    let mut sessions = Vec::with_capacity(SESSION_COUNT);
    for fut in connect_futs {
        let joined = tokio::time::timeout(Duration::from_secs(15), fut)
            .await
            .expect("connect timeout")
            .expect("connect join");
        sessions.push(joined);
    }

    // Stream an echoed marker on each of the 12 concurrent connections
    for (idx, transport, _, _) in &sessions {
        let line = format!("\x1b[48;2;30;40;60mACTIVE-TAB-{idx:02}\x1b[0m\r\n");
        tokio::time::timeout(
            Duration::from_secs(5),
            transport.send_input(Bytes::from(line)),
        )
        .await
        .expect("send timeout")
        .expect("send_input");
    }

    // Wait until all 12 engines render both SESS-XX-READY and ACTIVE-TAB-XX
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let all_ready = sessions.iter().all(|(idx, _, engine, _)| {
            let snap = engine.snapshot();
            let text: String = (0..snap.rows)
                .filter_map(|r| snap.line_text(r))
                .collect::<Vec<_>>()
                .join("\n");
            text.contains(&format!("SESS-{idx:02}-READY"))
                && text.contains(&format!("ACTIVE-TAB-{idx:02}"))
        });
        if all_ready {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for all 12 SSH session TerminalEngines"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Rapidly switch across all 12 sessions for 10 passes (120 switches), switching theme halfway
    let one_dark_palette = ThemeId::OneDark.spec().terminal_palette;
    let dracula_palette = ThemeId::Dracula.spec().terminal_palette;
    let mut switch_latencies = Vec::with_capacity(SESSION_COUNT * 10);

    for pass in 0..10 {
        let palette = if pass < 5 {
            &one_dark_palette
        } else {
            &dracula_palette
        };
        for (_, _, engine, _) in &sessions {
            let t0 = Instant::now();
            let snap = engine.snapshot();
            let mut total_runs = 0usize;
            for (row, cells) in snap.lines.iter().enumerate() {
                total_runs += coalesce_row_backgrounds(
                    cells,
                    row,
                    snap.display_offset,
                    snap.selection,
                    palette,
                )
                .len();
            }
            std::hint::black_box(total_runs);
            switch_latencies.push(t0.elapsed());
        }
    }

    switch_latencies.sort_unstable();
    let p99 = switch_latencies[(switch_latencies.len() * 99) / 100];
    println!(
        "12-session tab-switch frame prep ({} switches): P99={:?}, max={:?}",
        switch_latencies.len(),
        p99,
        switch_latencies.last()
    );
    assert!(
        p99 < Duration::from_millis(8),
        "12-session tab-switch P99 exceeded 8ms budget: {:?}",
        p99
    );

    // Tear down all 12 transports and ensure pumps & mock handlers exit cleanly
    for (_, transport, _, _) in &sessions {
        tokio::time::timeout(Duration::from_secs(5), transport.close())
            .await
            .expect("close timeout")
            .expect("close transport");
    }
    for (_, _, _, pump) in sessions {
        let _ = tokio::time::timeout(Duration::from_secs(5), pump)
            .await
            .expect("pump exit timeout");
    }

    let drop_deadline = Instant::now() + Duration::from_secs(5);
    while disconnect_count.load(Ordering::SeqCst) < SESSION_COUNT {
        assert!(
            Instant::now() < drop_deadline,
            "expected {SESSION_COUNT} clean disconnects, observed {}",
            disconnect_count.load(Ordering::SeqCst)
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert_eq!(disconnect_count.load(Ordering::SeqCst), SESSION_COUNT);
}
