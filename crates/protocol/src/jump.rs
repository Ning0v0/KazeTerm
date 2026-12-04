//! Multi-hop SSH ProxyJump orchestration over `direct-tcpip` channels.
//!
//! Establishes a chain of intermediate SSH bastion connections (`hop[0] -> ... -> hop[N-1]`)
//! and tunnels the final target [`SshTransport`] through `channel_open_direct_tcpip`
//! on the innermost bastion handle, tearing down all hops in reverse order on close.

use std::sync::Arc;
use std::time::Duration;

use core_types::{SecretString, SessionProfile, TransportError, TransportResult};
use russh::Disconnect;
use russh::client::Handle;

use crate::forward::RemoteForwardRegistry;
use crate::local_pty::SessionEventReceiver;
use crate::ssh::{
    HostKeyPolicy, KazeSshClientHandler, SshAuthCredentials, SshByteStream, SshConfig,
    SshTransport, StreamFactory, connect_raw_client, default_tcp_stream_factory,
};

/// Single bastion hop configuration inside a [`ProxyJumpChain`].
#[derive(Debug, Clone)]
pub struct JumpHopConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: SshAuthCredentials,
    pub host_key_policy: HostKeyPolicy,
    pub keepalive_interval: Option<Duration>,
    pub keepalive_max: usize,
    pub connect_timeout: Duration,
}

impl JumpHopConfig {
    /// Construct a bastion hop targeting port 22 with default keepalive and agent credentials.
    pub fn new(host: impl Into<String>, username: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port: 22,
            username: username.into(),
            auth: SshAuthCredentials::Agent,
            host_key_policy: HostKeyPolicy::AcceptNew,
            keepalive_interval: Some(Duration::from_secs(15)),
            keepalive_max: 3,
            connect_timeout: Duration::from_secs(15),
        }
    }

    /// Construct a [`JumpHopConfig`] from a stored [`SessionProfile`] and decrypted vault secrets.
    pub fn from_profile(
        profile: &SessionProfile,
        secret: Option<SecretString>,
        passphrase: Option<SecretString>,
    ) -> Self {
        let port = if profile.port == 0 { 22 } else { profile.port };
        let keepalive_interval = profile
            .keepalive_interval_secs
            .filter(|&secs| secs > 0)
            .map(|secs| Duration::from_secs(u64::from(secs)));

        Self {
            host: profile.host.clone(),
            port,
            username: profile.username.clone().unwrap_or_default(),
            auth: SshAuthCredentials::from_profile(profile, secret, passphrase),
            host_key_policy: HostKeyPolicy::AcceptNew,
            keepalive_interval,
            keepalive_max: 3,
            connect_timeout: Duration::from_secs(15),
        }
    }

    pub fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    pub fn with_auth(mut self, auth: SshAuthCredentials) -> Self {
        self.auth = auth;
        self
    }

    pub fn with_host_key_policy(mut self, policy: HostKeyPolicy) -> Self {
        self.host_key_policy = policy;
        self
    }

    pub fn with_keepalive(mut self, interval: Option<Duration>, max: usize) -> Self {
        self.keepalive_interval = interval;
        self.keepalive_max = max.max(1);
        self
    }

    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    fn to_ssh_config(&self) -> SshConfig {
        SshConfig::new(self.host.clone(), self.username.clone())
            .with_port(self.port)
            .with_auth(self.auth.clone())
            .with_host_key_policy(self.host_key_policy.clone())
            .with_keepalive(self.keepalive_interval, self.keepalive_max)
            .with_connect_timeout(self.connect_timeout)
    }
}

/// Ordered sequence of SSH bastion hops (`hop[0]` = outermost, `hop[last]` = innermost).
#[derive(Debug, Clone, Default)]
pub struct ProxyJumpChain {
    pub hops: Vec<JumpHopConfig>,
}

impl ProxyJumpChain {
    /// Construct a new jump chain from an ordered list of bastion hops.
    pub fn new(hops: Vec<JumpHopConfig>) -> Self {
        Self { hops }
    }

    /// Append a bastion hop onto the end of the chain (innermost position).
    pub fn push(&mut self, hop: JumpHopConfig) {
        self.hops.push(hop);
    }

    pub fn is_empty(&self) -> bool {
        self.hops.is_empty()
    }

    pub fn len(&self) -> usize {
        self.hops.len()
    }

    /// Connect to `target` through every hop in `self`.
    pub async fn connect(
        self,
        target: SshConfig,
    ) -> TransportResult<(SshTransport, SessionEventReceiver)> {
        SshTransport::connect_via_jump_chain(self.hops, target).await
    }
}

/// Keeps all intermediate bastion SSH handles alive until the target transport closes.
pub(crate) struct JumpChainGuard {
    hops: Vec<Arc<Handle<KazeSshClientHandler>>>,
}

impl JumpChainGuard {
    /// Disconnect every intermediate bastion session from innermost to outermost (`N-1 -> 0`).
    pub(crate) async fn disconnect_reverse(mut self) {
        while let Some(handle) = self.hops.pop() {
            if !handle.is_closed() {
                let _ = handle
                    .disconnect(Disconnect::ByApplication, "jump chain closed", "en")
                    .await;
                let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
                while !handle.is_closed() && tokio::time::Instant::now() < deadline {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }
        }
    }
}

fn direct_tcpip_stream_factory(parent_handle: Arc<Handle<KazeSshClientHandler>>) -> StreamFactory {
    Arc::new(move |host, port| {
        let parent_handle = Arc::clone(&parent_handle);
        let host = host.to_owned();
        Box::pin(async move {
            let channel = parent_handle
                .channel_open_direct_tcpip(host.clone(), u32::from(port), "127.0.0.1", 0)
                .await
                .map_err(|err| {
                    TransportError::Connection(format!(
                        "ProxyJump direct-tcpip to {host}:{port} failed: {err}"
                    ))
                })?;
            Ok(Box::new(channel.into_stream()) as Box<dyn SshByteStream>)
        })
    })
}

impl SshTransport {
    /// Connect to `target` directly (when `hops` is empty) or through an ordered chain of
    /// intermediate SSH bastion hops (`hop[0] -> ... -> hop[N-1] -> target`).
    pub async fn connect_via_jump_chain(
        hops: Vec<JumpHopConfig>,
        target: SshConfig,
    ) -> TransportResult<(Self, SessionEventReceiver)> {
        Self::connect_via_jump_chain_with_stream_factory(hops, target, default_tcp_stream_factory())
            .await
    }

    /// Connect through `hops` -> `target` using an explicit outermost [`StreamFactory`].
    pub async fn connect_via_jump_chain_with_stream_factory(
        hops: Vec<JumpHopConfig>,
        target: SshConfig,
        outer_factory: StreamFactory,
    ) -> TransportResult<(Self, SessionEventReceiver)> {
        if hops.is_empty() {
            return Self::connect_with_stream_factory(target, outer_factory).await;
        }

        for (idx, hop) in hops.iter().enumerate() {
            if hop.host.trim().is_empty() {
                return Err(TransportError::Connection(format!(
                    "ProxyJump hop {idx} host must not be empty"
                )));
            }
            if hop.username.trim().is_empty() {
                return Err(TransportError::Authentication(format!(
                    "ProxyJump hop {idx} username must not be empty"
                )));
            }
        }

        let mut established: Vec<Arc<Handle<KazeSshClientHandler>>> =
            Vec::with_capacity(hops.len());
        let first_config = hops[0].to_ssh_config();
        let first_handle = connect_raw_client(
            &first_config,
            &outer_factory,
            Arc::new(RemoteForwardRegistry::new()),
        )
        .await?;
        established.push(first_handle);

        for hop in &hops[1..] {
            let prev_handle = established
                .last()
                .map(Arc::clone)
                .ok_or_else(|| TransportError::Connection("missing previous jump hop".into()))?;
            let hop_factory = direct_tcpip_stream_factory(prev_handle);
            let hop_config = hop.to_ssh_config();
            match connect_raw_client(
                &hop_config,
                &hop_factory,
                Arc::new(RemoteForwardRegistry::new()),
            )
            .await
            {
                Ok(handle) => established.push(handle),
                Err(err) => {
                    JumpChainGuard { hops: established }
                        .disconnect_reverse()
                        .await;
                    return Err(err);
                }
            }
        }

        let last_handle = established
            .last()
            .map(Arc::clone)
            .ok_or_else(|| TransportError::Connection("missing final jump hop".into()))?;
        let target_factory = direct_tcpip_stream_factory(last_handle);
        let guard = JumpChainGuard { hops: established };

        Self::connect_with_stream_factory_and_guard(target, target_factory, Some(guard)).await
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Mutex as StdMutex;
    use std::time::Duration;

    use core_types::{Bytes, ConnectionState, SecretString, SessionEvent, SessionTransport};
    use russh::keys::PrivateKey;
    use russh::keys::ssh_key::private::Ed25519Keypair;
    use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session};
    use russh::{Channel, ChannelId, Pty};

    use super::*;

    fn test_key(seed_byte: u8) -> PrivateKey {
        PrivateKey::from(Ed25519Keypair::from_seed(&[seed_byte; 32]))
    }

    #[derive(Clone)]
    struct NodeConfig {
        name: String,
        expected_user: String,
        expected_password: String,
        key_seed: u8,
        direct_route: Option<Arc<NodeConfig>>,
        forwarded_targets: Arc<StdMutex<Vec<(String, u32)>>>,
        disconnect_order: Arc<StdMutex<Vec<String>>>,
    }

    struct NodeHandler {
        node: Arc<NodeConfig>,
        shell_channels: HashSet<ChannelId>,
    }

    impl NodeHandler {
        fn new(node: Arc<NodeConfig>) -> Self {
            Self {
                node,
                shell_channels: HashSet::new(),
            }
        }
    }

    impl Drop for NodeHandler {
        fn drop(&mut self) {
            self.node
                .disconnect_order
                .lock()
                .expect("disconnect order lock")
                .push(self.node.name.clone());
        }
    }

    impl server::Handler for NodeHandler {
        type Error = russh::Error;

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
            if user == self.node.expected_user && password == self.node.expected_password {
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
                Bytes::from(format!("banner:{}\r\n", self.node.name)),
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
            let mut resp = format!("JUMP-ECHO({}):", self.node.name).into_bytes();
            resp.extend_from_slice(data);
            session.data(channel, Bytes::from(resp))?;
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
            session.data(channel, Bytes::from(format!("{}::{cmd}", self.node.name)))?;
            session.exit_status_request(channel, 0)?;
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
            self.node
                .forwarded_targets
                .lock()
                .expect("targets lock")
                .push((host_to_connect.to_owned(), port_to_connect));

            let Some(next_node) = self.node.direct_route.as_ref().map(Arc::clone) else {
                reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
                return Ok(());
            };

            reply.accept().await;
            let next_cfg = Arc::new(server::Config {
                inactivity_timeout: None,
                auth_rejection_time: Duration::from_millis(5),
                auth_rejection_time_initial: Some(Duration::from_millis(5)),
                keys: vec![test_key(next_node.key_seed)],
                ..Default::default()
            });

            tokio::spawn(async move {
                let ssh_stream = channel.into_stream();
                let handler = NodeHandler::new(next_node);
                if let Ok(session) = russh::server::run_stream(next_cfg, ssh_stream, handler).await
                {
                    let _ = session.await;
                }
            });
            Ok(())
        }
    }

    fn node_stream_factory(node: Arc<NodeConfig>) -> StreamFactory {
        Arc::new(move |_host, _port| {
            let node = Arc::clone(&node);
            Box::pin(async move {
                let server_cfg = Arc::new(server::Config {
                    inactivity_timeout: None,
                    auth_rejection_time: Duration::from_millis(5),
                    auth_rejection_time_initial: Some(Duration::from_millis(5)),
                    keys: vec![test_key(node.key_seed)],
                    ..Default::default()
                });
                let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
                tokio::spawn(async move {
                    let handler = NodeHandler::new(node);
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
    async fn two_hop_proxy_jump_pty_exec_and_reverse_teardown() {
        let disconnect_order = Arc::new(StdMutex::new(Vec::new()));
        let b1_forwards = Arc::new(StdMutex::new(Vec::new()));
        let b2_forwards = Arc::new(StdMutex::new(Vec::new()));
        let target_forwards = Arc::new(StdMutex::new(Vec::new()));

        let target_node = Arc::new(NodeConfig {
            name: "target".to_owned(),
            expected_user: "app".to_owned(),
            expected_password: "pw-target".to_owned(),
            key_seed: 31,
            direct_route: None,
            forwarded_targets: target_forwards,
            disconnect_order: Arc::clone(&disconnect_order),
        });
        let bastion2 = Arc::new(NodeConfig {
            name: "bastion2".to_owned(),
            expected_user: "jump2".to_owned(),
            expected_password: "pw-2".to_owned(),
            key_seed: 21,
            direct_route: Some(Arc::clone(&target_node)),
            forwarded_targets: Arc::clone(&b2_forwards),
            disconnect_order: Arc::clone(&disconnect_order),
        });
        let bastion1 = Arc::new(NodeConfig {
            name: "bastion1".to_owned(),
            expected_user: "jump1".to_owned(),
            expected_password: "pw-1".to_owned(),
            key_seed: 11,
            direct_route: Some(Arc::clone(&bastion2)),
            forwarded_targets: Arc::clone(&b1_forwards),
            disconnect_order: Arc::clone(&disconnect_order),
        });

        let hops = vec![
            JumpHopConfig::new("bastion1.example", "jump1")
                .with_port(22)
                .with_host_key_policy(HostKeyPolicy::InsecureAcceptAll)
                .with_auth(SshAuthCredentials::Password(SecretString::new("pw-1"))),
            JumpHopConfig::new("bastion2.internal", "jump2")
                .with_port(2222)
                .with_host_key_policy(HostKeyPolicy::InsecureAcceptAll)
                .with_auth(SshAuthCredentials::Password(SecretString::new("pw-2"))),
        ];
        let target = SshConfig::new("10.20.30.40", "app")
            .with_port(22)
            .with_host_key_policy(HostKeyPolicy::InsecureAcceptAll)
            .with_auth(SshAuthCredentials::Password(SecretString::new("pw-target")));

        let (transport, mut events) = tokio::time::timeout(
            Duration::from_secs(5),
            SshTransport::connect_via_jump_chain_with_stream_factory(
                hops,
                target,
                node_stream_factory(bastion1),
            ),
        )
        .await
        .expect("jump connect timeout")
        .expect("two-hop jump connection should succeed");

        assert!(matches!(
            events.recv().await,
            Some(SessionEvent::StateChanged(ConnectionState::Connecting))
        ));
        assert!(matches!(
            events.recv().await,
            Some(SessionEvent::StateChanged(ConnectionState::Connected))
        ));

        let mut output_buf = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), async {
            while !String::from_utf8_lossy(&output_buf).contains("banner:target") {
                if let Some(SessionEvent::Output(chunk)) = events.recv().await {
                    output_buf.extend_from_slice(&chunk);
                }
            }
        })
        .await
        .expect("target PTY banner");

        transport
            .send_input(Bytes::from_static(b"cmd"))
            .await
            .expect("send_input through chain");
        tokio::time::timeout(Duration::from_secs(3), async {
            while !String::from_utf8_lossy(&output_buf).contains("JUMP-ECHO(target):cmd") {
                if let Some(SessionEvent::Output(chunk)) = events.recv().await {
                    output_buf.extend_from_slice(&chunk);
                }
            }
        })
        .await
        .expect("target PTY echo");

        let exec_res = transport
            .exec_oneshot("hostname")
            .await
            .expect("exec_oneshot through jump chain");
        assert_eq!(exec_res, "target::hostname");

        assert_eq!(
            *b1_forwards.lock().expect("b1 lock"),
            vec![("bastion2.internal".to_owned(), 2222)]
        );
        assert_eq!(
            *b2_forwards.lock().expect("b2 lock"),
            vec![("10.20.30.40".to_owned(), 22)]
        );

        transport.close().await.expect("close jump transport");
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if disconnect_order.lock().expect("lock").len() >= 3 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("all 3 SSH nodes disconnected");

        let order = disconnect_order.lock().expect("lock").clone();
        let idx_target = order
            .iter()
            .position(|n| n == "target")
            .expect("target closed");
        let idx_b2 = order
            .iter()
            .position(|n| n == "bastion2")
            .expect("bastion2 closed");
        let idx_b1 = order
            .iter()
            .position(|n| n == "bastion1")
            .expect("bastion1 closed");
        assert!(
            idx_target < idx_b2,
            "target must close before bastion2: {order:?}"
        );
        assert!(
            idx_b2 < idx_b1,
            "bastion2 must close before bastion1: {order:?}"
        );
    }

    #[tokio::test]
    async fn empty_jump_chain_connects_directly() {
        let disconnect_order = Arc::new(StdMutex::new(Vec::new()));
        let direct = Arc::new(NodeConfig {
            name: "direct".to_owned(),
            expected_user: "u".to_owned(),
            expected_password: "p".to_owned(),
            key_seed: 41,
            direct_route: None,
            forwarded_targets: Arc::new(StdMutex::new(Vec::new())),
            disconnect_order,
        });

        let target = SshConfig::new("direct.local", "u")
            .with_host_key_policy(HostKeyPolicy::InsecureAcceptAll)
            .with_auth(SshAuthCredentials::Password(SecretString::new("p")));

        let (transport, _events) = SshTransport::connect_via_jump_chain_with_stream_factory(
            Vec::new(),
            target,
            node_stream_factory(direct),
        )
        .await
        .expect("empty chain direct connection");

        assert_eq!(
            transport.exec_oneshot("id").await.expect("exec"),
            "direct::id"
        );
        transport.close().await.expect("close");
    }
}
