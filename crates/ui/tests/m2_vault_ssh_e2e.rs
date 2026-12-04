//! Cross-crate M2 end-to-end integration tests bridging:
//! `vault` (encrypted `redb` + OpenSSH config importer)
//!   -> `protocol` (`JumpHopConfig` + `SshTransport` + `PortForwardHandle`)
//!   -> `term-engine` (`TerminalEngine` + `TerminalSnapshot`).

use std::collections::HashSet;
use std::io::ErrorKind;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use core_types::{
    AuthMethod, Bytes, ConnectionState, PortForwardRule, SecretString, SessionEvent,
    SessionTransport, TerminalSize, VaultError,
};
use protocol::{
    HostKeyPolicy, JumpHopConfig, SshAuthCredentials, SshByteStream, SshConfig, SshTransport,
    StreamFactory,
};
use russh::keys::PrivateKey;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::ssh_key::{Cipher, Kdf, LineEnding};
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId, Pty};
use term_engine::{TerminalConfig, TerminalEngine};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use vault::{KdfParams, VaultStatus, VaultStore};

const MASTER_PASSWORD: &str = "vault-master-secret-2026!";
const BASTION_PASSWORD: &str = "bastion-jump-pw-99";
const KEY_PASSPHRASE: &str = "ed25519-key-passphrase-42";

fn deterministic_ed25519_key(seed_byte: u8) -> PrivateKey {
    PrivateKey::from(Ed25519Keypair::from_seed(&[seed_byte; 32]))
}

#[derive(Clone)]
enum MockNodeRole {
    Bastion {
        expected_user: String,
        expected_password: String,
        target_host: String,
        target_port: u32,
        target_node: Arc<MockNodeConfig>,
    },
    Target {
        expected_user: String,
        accepted_pubkey: russh::keys::PublicKey,
        forward_target_host: String,
        forward_target_port: u32,
    },
}

#[derive(Clone)]
struct MockNodeConfig {
    name: &'static str,
    host_key_seed: u8,
    role: MockNodeRole,
    disconnect_order: Arc<StdMutex<Vec<&'static str>>>,
}

struct MockServerHandler {
    node: Arc<MockNodeConfig>,
    shell_channels: HashSet<ChannelId>,
}

impl MockServerHandler {
    fn new(node: Arc<MockNodeConfig>) -> Self {
        Self {
            node,
            shell_channels: HashSet::new(),
        }
    }
}

impl Drop for MockServerHandler {
    fn drop(&mut self) {
        self.node
            .disconnect_order
            .lock()
            .expect("disconnect order lock")
            .push(self.node.name);
    }
}

impl server::Handler for MockServerHandler {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        match &self.node.role {
            MockNodeRole::Bastion {
                expected_user,
                expected_password,
                ..
            } if user == expected_user && password == expected_password => Ok(Auth::Accept),
            _ => Ok(Auth::reject()),
        }
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        match &self.node.role {
            MockNodeRole::Target {
                expected_user,
                accepted_pubkey,
                ..
            } if user == expected_user
                && accepted_pubkey.key_data() == key.public_key.key_data() =>
            {
                Ok(Auth::Accept)
            }
            _ => Ok(Auth::reject()),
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
            Bytes::from_static(b"\x1b[32mprod-app ready\x1b[0m\r\n"),
        )?;
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if !self.shell_channels.contains(&channel) {
            return Ok(());
        }
        let mut echoed = b"$ ".to_vec();
        echoed.extend_from_slice(data);
        session.data(channel, Bytes::from(echoed))?;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        let cmd = String::from_utf8_lossy(data);
        if cmd == "uname -a" {
            session.data(channel, Bytes::from_static(b"Linux prod-app 6.8.0\n"))?;
            session.exit_status_request(channel, 0)?;
        } else {
            session.extended_data(channel, 1, Bytes::from(format!("unknown: {cmd}")))?;
            session.exit_status_request(channel, 127)?;
        }
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        match &self.node.role {
            MockNodeRole::Bastion {
                target_host,
                target_port,
                target_node,
                ..
            } if host_to_connect == target_host && port_to_connect == *target_port => {
                reply.accept().await;
                let target_cfg = Arc::new(server::Config {
                    inactivity_timeout: None,
                    auth_rejection_time: Duration::from_millis(5),
                    auth_rejection_time_initial: Some(Duration::from_millis(5)),
                    keys: vec![deterministic_ed25519_key(target_node.host_key_seed)],
                    ..Default::default()
                });
                let target_node = Arc::clone(target_node);
                tokio::spawn(async move {
                    let stream = channel.into_stream();
                    let handler = MockServerHandler::new(target_node);
                    if let Ok(session) =
                        russh::server::run_stream(target_cfg, stream, handler).await
                    {
                        let _ = session.await;
                    }
                });
                Ok(())
            }
            MockNodeRole::Target {
                forward_target_host,
                forward_target_port,
                ..
            } if host_to_connect == forward_target_host
                && port_to_connect == *forward_target_port =>
            {
                reply.accept().await;
                tokio::spawn(async move {
                    let mut stream = channel.into_stream();
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = stream.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        let mut resp = b"PG:".to_vec();
                        resp.extend_from_slice(&buf[..n]);
                        if stream.write_all(&resp).await.is_err() {
                            break;
                        }
                        let _ = stream.flush().await;
                    }
                });
                Ok(())
            }
            _ => {
                reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
                Ok(())
            }
        }
    }
}

fn bastion_stream_factory(bastion: Arc<MockNodeConfig>) -> StreamFactory {
    Arc::new(move |_host, _port| {
        let bastion = Arc::clone(&bastion);
        Box::pin(async move {
            let server_cfg = Arc::new(server::Config {
                inactivity_timeout: None,
                auth_rejection_time: Duration::from_millis(5),
                auth_rejection_time_initial: Some(Duration::from_millis(5)),
                keys: vec![deterministic_ed25519_key(bastion.host_key_seed)],
                ..Default::default()
            });
            let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
            tokio::spawn(async move {
                let handler = MockServerHandler::new(bastion);
                if let Ok(session) =
                    russh::server::run_stream(server_cfg, server_stream, handler).await
                {
                    let _ = session.await;
                }
            });
            Ok(Box::new(client_stream) as Box<dyn SshByteStream>)
        })
    })
}

#[tokio::test]
async fn vault_import_jump_ssh_terminal_engine_and_local_forward_e2e() {
    let dir = tempfile::tempdir().expect("temp dir");

    // Create a passphrase-encrypted OpenSSH Ed25519 key on disk for `prod-app`.
    let client_key = deterministic_ed25519_key(77);
    let client_pubkey = client_key.public_key().clone();
    let encrypted_key = client_key
        .encrypt_with(
            Cipher::Aes256Ctr,
            Kdf::Bcrypt {
                salt: vec![0x5A; 16],
                rounds: 1,
            },
            0x1234_5678,
            KEY_PASSPHRASE,
        )
        .expect("encrypt test key");
    let encrypted_pem = encrypted_key
        .to_openssh(LineEnding::LF)
        .expect("encode encrypted openssh key");
    let key_path = dir.path().join("prod_id_ed25519");
    std::fs::write(&key_path, encrypted_pem.as_bytes()).expect("write encrypted key");

    // 1. Vault init, OpenSSH config import, secret storage, lock & unlock cycle.
    let vault_path = dir.path().join("vault.redb");
    let vault =
        VaultStore::open_with_kdf(&vault_path, KdfParams::for_testing()).expect("open vault");
    let master_pw = SecretString::new(MASTER_PASSWORD);
    vault.initialize(&master_pw).expect("initialize vault");

    let openssh_config = format!(
        "\
Host bastion
    HostName 127.0.0.1
    Port 2201
    User jumpops
    ServerAliveInterval 15

Host prod-app
    HostName 10.42.0.10
    Port 2222
    User deploy
    ProxyJump bastion
    IdentityFile \"{}\"
    LocalForward 127.0.0.1:0 10.42.0.50:5432
    DynamicForward 127.0.0.1:0
    ForwardAgent yes
    ServerAliveInterval 20
",
        key_path.display()
    );

    let report = vault
        .import_openssh_config(&openssh_config, Some("Production"))
        .expect("import OpenSSH config");
    assert_eq!(report.imported_sessions.len(), 2);

    let mut bastion_profile = vault
        .list_sessions()
        .expect("list sessions")
        .into_iter()
        .find(|p| p.name == "bastion")
        .expect("bastion profile");
    bastion_profile.auth = AuthMethod::Password;
    vault
        .upsert_session(&bastion_profile)
        .expect("persist password auth mode on bastion");

    let prod_profile = vault
        .list_sessions()
        .expect("list sessions")
        .into_iter()
        .find(|p| p.name == "prod-app")
        .expect("prod-app profile");
    assert_eq!(prod_profile.jump_hosts, vec![bastion_profile.id]);
    assert!(prod_profile.port_forwards.iter().any(|r| {
        matches!(
            r,
            PortForwardRule::Local {
                target_host,
                target_port: 5432,
                ..
            } if target_host == "10.42.0.50"
        )
    }));
    assert!(
        prod_profile
            .port_forwards
            .iter()
            .any(|r| matches!(r, PortForwardRule::Dynamic { .. }))
    );

    vault
        .put_secret(bastion_profile.id, &SecretString::new(BASTION_PASSWORD))
        .expect("store bastion password");
    vault
        .put_secret(prod_profile.id, &SecretString::new(KEY_PASSPHRASE))
        .expect("store key passphrase");

    vault.lock();
    assert_eq!(vault.status().expect("vault status"), VaultStatus::Locked);
    assert!(matches!(
        vault.get_secret(bastion_profile.id),
        Err(VaultError::Locked)
    ));
    assert!(matches!(
        vault.unlock(&SecretString::new("wrong-master")),
        Err(VaultError::InvalidMasterPassword)
    ));
    vault
        .unlock(&master_pw)
        .expect("unlock with master password");
    assert_eq!(vault.status().expect("vault status"), VaultStatus::Unlocked);

    // 2. Hydrate ProxyJump hop + target SshConfig from VaultStore & connect through mock SSH chain.
    let loaded_target = vault
        .get_session(prod_profile.id)
        .expect("load prod-app")
        .expect("prod-app present");
    let mut jump_hops = Vec::with_capacity(loaded_target.jump_hosts.len());
    for hop_id in &loaded_target.jump_hosts {
        let hop_profile = vault
            .get_session(*hop_id)
            .expect("load hop profile")
            .expect("hop profile exists");
        let hop_secret = vault.get_secret(*hop_id).expect("decrypt hop secret");
        let hop_cfg = JumpHopConfig::from_profile(&hop_profile, hop_secret, None)
            .with_host_key_policy(HostKeyPolicy::InsecureAcceptAll);
        jump_hops.push(hop_cfg);
    }

    let key_passphrase = vault
        .get_secret(loaded_target.id)
        .expect("decrypt key passphrase");
    let target_cfg = SshConfig::from_profile(&loaded_target, None, key_passphrase)
        .with_size(TerminalSize::new(100, 30))
        .with_host_key_policy(HostKeyPolicy::InsecureAcceptAll);

    let disconnect_order = Arc::new(StdMutex::new(Vec::new()));
    let target_node = Arc::new(MockNodeConfig {
        name: "prod-app",
        host_key_seed: 22,
        role: MockNodeRole::Target {
            expected_user: "deploy".to_owned(),
            accepted_pubkey: client_pubkey,
            forward_target_host: "10.42.0.50".to_owned(),
            forward_target_port: 5432,
        },
        disconnect_order: Arc::clone(&disconnect_order),
    });
    let bastion_node = Arc::new(MockNodeConfig {
        name: "bastion",
        host_key_seed: 11,
        role: MockNodeRole::Bastion {
            expected_user: "jumpops".to_owned(),
            expected_password: BASTION_PASSWORD.to_owned(),
            target_host: "10.42.0.10".to_owned(),
            target_port: 2222,
            target_node: Arc::clone(&target_node),
        },
        disconnect_order: Arc::clone(&disconnect_order),
    });

    let (transport, mut events) = tokio::time::timeout(
        Duration::from_secs(5),
        SshTransport::connect_via_jump_chain_with_stream_factory(
            jump_hops,
            target_cfg,
            bastion_stream_factory(bastion_node),
        ),
    )
    .await
    .expect("ProxyJump E2E connect timeout")
    .expect("ProxyJump E2E connect succeeds");

    assert!(matches!(
        events.recv().await,
        Some(SessionEvent::StateChanged(ConnectionState::Connecting))
    ));
    assert!(matches!(
        events.recv().await,
        Some(SessionEvent::StateChanged(ConnectionState::Connected))
    ));

    // 3. Stream SSH output into TerminalEngine and verify snapshot + dirty flag + interactive input.
    let engine = TerminalEngine::new(TerminalConfig::default());
    engine.resize(TerminalSize::new(100, 30));

    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(SessionEvent::Output(chunk)) = events.recv().await {
                engine.feed_bytes(&chunk);
                let snap = engine.snapshot();
                let has_banner = (0..snap.rows).any(|row| {
                    snap.line_text(row)
                        .is_some_and(|line| line.contains("prod-app ready"))
                });
                if has_banner {
                    break;
                }
            }
        }
    })
    .await
    .expect("TerminalEngine receives prod-app banner");
    assert!(engine.take_dirty());

    transport
        .send_input(Bytes::from_static(b"uptime\n"))
        .await
        .expect("send interactive command");

    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(SessionEvent::Output(chunk)) = events.recv().await {
                engine.feed_bytes(&chunk);
                let snap = engine.snapshot();
                let has_uptime = (0..snap.rows).any(|row| {
                    snap.line_text(row)
                        .is_some_and(|line| line.contains("uptime"))
                });
                if has_uptime {
                    break;
                }
            }
        }
    })
    .await
    .expect("TerminalEngine reflects interactive SSH command echo");
    assert!(engine.take_dirty());

    // 4. Multiplexed exec_oneshot alongside live PTY.
    let uname = tokio::time::timeout(Duration::from_secs(3), transport.exec_oneshot("uname -a"))
        .await
        .expect("exec_oneshot timeout")
        .expect("exec_oneshot succeeds");
    assert_eq!(uname, "Linux prod-app 6.8.0\n");

    // 5. Start imported Local & Dynamic port-forwarding rules and verify tunnel payload.
    let local_rule = loaded_target
        .port_forwards
        .iter()
        .find(|r| matches!(r, PortForwardRule::Local { .. }))
        .cloned()
        .expect("imported local forward rule");
    let dynamic_rule = loaded_target
        .port_forwards
        .iter()
        .find(|r| matches!(r, PortForwardRule::Dynamic { .. }))
        .cloned()
        .expect("imported dynamic forward rule");

    let local_fwd = transport
        .start_port_forward(local_rule)
        .await
        .expect("start local forward");
    let local_bound = local_fwd.bound_addr().expect("bound local socket");
    assert_ne!(local_bound.port(), 0);

    let dynamic_fwd = transport
        .start_port_forward(dynamic_rule)
        .await
        .expect("start dynamic forward");
    assert_ne!(
        dynamic_fwd
            .bound_addr()
            .expect("bound socks5 socket")
            .port(),
        0
    );

    // Attempt direct TCP connect to the local forward listener first; inside sandboxed macOS
    // environments where outbound loopback TCP returns EPERM, verify the identical multiplexed
    // `direct-tcpip` tunnel path through `relay_direct_tcpip_stream`.
    match tokio::time::timeout(
        Duration::from_secs(2),
        tokio::net::TcpStream::connect(local_bound),
    )
    .await
    {
        Ok(Ok(mut tcp)) => {
            tcp.write_all(b"SELECT 42;").await.expect("tcp write");
            tcp.flush().await.expect("tcp flush");
            let mut buf = [0u8; 64];
            let n = tokio::time::timeout(Duration::from_secs(2), tcp.read(&mut buf))
                .await
                .expect("tcp read timeout")
                .expect("tcp read");
            assert_eq!(&buf[..n], b"PG:SELECT 42;");
        }
        Ok(Err(err)) if err.kind() == ErrorKind::PermissionDenied => {
            let (mut client_end, relay_end) = tokio::io::duplex(8192);
            let relay_fut = transport.relay_direct_tcpip_stream(relay_end, "10.42.0.50", 5432);
            let client_fut = async move {
                client_end
                    .write_all(b"SELECT 42;")
                    .await
                    .expect("duplex write");
                client_end.flush().await.expect("duplex flush");
                let mut buf = [0u8; 64];
                let n = client_end.read(&mut buf).await.expect("duplex read");
                assert_eq!(&buf[..n], b"PG:SELECT 42;");
                drop(client_end);
            };
            let (relay_res, ()) = tokio::time::timeout(Duration::from_secs(3), async {
                tokio::join!(relay_fut, client_fut)
            })
            .await
            .expect("duplex relay timeout");
            relay_res.expect("duplex direct-tcpip relay");
        }
        Ok(Err(err)) => panic!("unexpected local forward TCP connect error: {err}"),
        Err(_) => panic!("timed out connecting to local forward socket"),
    }

    // 6. Clean idempotent close and reverse-order teardown verification.
    transport.close().await.expect("first close");
    transport.close().await.expect("second idempotent close");
    assert!(local_fwd.is_stopped());
    assert!(dynamic_fwd.is_stopped());

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if disconnect_order.lock().expect("lock").len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both prod-app and bastion disconnect");

    let order = disconnect_order.lock().expect("lock").clone();
    let idx_target = order
        .iter()
        .position(|n| *n == "prod-app")
        .expect("prod-app closed");
    let idx_bastion = order
        .iter()
        .position(|n| *n == "bastion")
        .expect("bastion closed");
    assert!(
        idx_target < idx_bastion,
        "prod-app must disconnect before bastion: {order:?}"
    );
}

#[test]
fn secret_hygiene_redacts_all_credentials_in_debug() {
    let dir = tempfile::tempdir().expect("temp dir");
    let vault = VaultStore::open_with_kdf(dir.path().join("v.redb"), KdfParams::for_testing())
        .expect("open vault");
    let master = SecretString::new(MASTER_PASSWORD);
    let bastion_pw = SecretString::new(BASTION_PASSWORD);
    let key_pass = SecretString::new(KEY_PASSPHRASE);

    let hop_cfg = JumpHopConfig::new("bastion.internal", "jumpops")
        .with_auth(SshAuthCredentials::Password(bastion_pw.clone()));
    let target_cfg =
        SshConfig::new("10.42.0.10", "deploy").with_auth(SshAuthCredentials::PrivateKeyPem {
            private_key_pem: SecretString::new("-----BEGIN OPENSSH PRIVATE KEY-----\nTOPSECRET"),
            passphrase: Some(key_pass.clone()),
        });

    let combined_debug = format!(
        "{vault:?} | {master:?} | {bastion_pw:?} | {key_pass:?} | {hop_cfg:?} | {target_cfg:?}"
    );
    assert!(!combined_debug.contains(MASTER_PASSWORD));
    assert!(!combined_debug.contains(BASTION_PASSWORD));
    assert!(!combined_debug.contains(KEY_PASSPHRASE));
    assert!(!combined_debug.contains("TOPSECRET"));
    assert!(combined_debug.contains("[REDACTED]"));
}
