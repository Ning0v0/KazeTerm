//! Pure-Rust SSH transport built on top of `russh` (RustCrypto backend).
//!
//! Provides password, private-key (PEM/file with optional passphrase), and SSH agent
//! authentication, host-key verification hooks, SSH agent forwarding, KeepAlive heartbeats,
//! exponential-backoff automatic reconnection, interactive PTY streaming, and multiplexed
//! one-shot command execution over the active [`russh::client::Handle`].

use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use core_types::{
    Bytes, ConnectionState, SecretString, SessionEvent, SessionProfile, SessionTransport,
    SftpClient, TerminalSize, TransportError, TransportResult, async_trait,
};
use russh::client::{self, Handle};
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::AgentClient;
use russh::keys::{Algorithm, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{
    Channel, ChannelMsg, ChannelOpenFailure, ChannelReadHalf, ChannelWriteHalf, Disconnect, Pty,
};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, Notify, RwLock, mpsc};
use tokio::task::JoinHandle;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::forward::{PortForwardManager, RemoteForwardRegistry};
use crate::jump::JumpChainGuard;
use crate::known_hosts::KnownHostsStore;
use crate::local_pty::SessionEventReceiver;
use crate::sftp::RusshSftpClient;

const EVENT_CHANNEL_CAPACITY: usize = 1024;
const EXEC_ONESHOT_MAX_OUTPUT_BYTES: usize = 1024 * 1024;

/// Metadata describing the remote SSH server host key presented during key exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKeyInfo {
    pub host: String,
    pub port: u16,
    pub algorithm: String,
    pub sha256_fingerprint: String,
    pub key_openssh: String,
}

/// Callback implemented by higher layers (e.g., TOFU `known_hosts` or interactive prompt)
/// to approve or reject a server host key.
#[async_trait]
pub trait HostKeyVerifier: Send + Sync {
    async fn verify_host_key(&self, info: &HostKeyInfo) -> TransportResult<bool>;
}

/// Strategy used to validate the remote SSH host key during handshake.
#[derive(Clone, Default)]
pub enum HostKeyPolicy {
    /// Trust on first use (TOFU) backed by KazeTerm's persistent default `known_hosts` store.
    #[default]
    AcceptNew,
    /// Trust on first use (TOFU) backed by an explicit [`KnownHostsStore`] instance.
    AcceptNewWithStore { store: Arc<KnownHostsStore> },
    /// Delegate verification to a caller-supplied [`HostKeyVerifier`].
    Strict { verifier: Arc<dyn HostKeyVerifier> },
    /// Bypass verification unconditionally (intended for automated tests or explicit override).
    InsecureAcceptAll,
}

impl fmt::Debug for HostKeyPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AcceptNew => f.write_str("HostKeyPolicy::AcceptNew"),
            Self::AcceptNewWithStore { .. } => {
                f.write_str("HostKeyPolicy::AcceptNewWithStore { store: .. }")
            }
            Self::Strict { .. } => f.write_str("HostKeyPolicy::Strict { verifier: .. }"),
            Self::InsecureAcceptAll => f.write_str("HostKeyPolicy::InsecureAcceptAll"),
        }
    }
}

/// Exponential-backoff reconnection settings when an active SSH connection drops unexpectedly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconnectPolicy {
    pub enabled: bool,
    pub max_attempts: u32,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
}

impl ReconnectPolicy {
    /// Disabled reconnection policy.
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            max_attempts: 0,
            initial_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(30),
        }
    }

    /// Construct an enabled exponential-backoff reconnection policy.
    pub fn exponential(
        max_attempts: u32,
        initial_backoff: Duration,
        max_backoff: Duration,
    ) -> Self {
        Self {
            enabled: true,
            max_attempts,
            initial_backoff,
            max_backoff: max_backoff.max(initial_backoff),
        }
    }

    /// Sensible default exponential backoff (`1s -> 2s -> 4s -> 8s -> 16s`, capped at `30s`, 5 attempts)
    /// for interactive UI-launched SSH sessions.
    pub fn default_exponential() -> Self {
        Self::exponential(5, Duration::from_secs(1), Duration::from_secs(30))
    }

    /// Compute the delay before 1-based attempt `attempt` (`initial_backoff * 2^(attempt-1)`),
    /// clamped to `max_backoff`.
    pub fn delay_for_attempt(&self, attempt: u32) -> Duration {
        let shift = attempt.saturating_sub(1).min(20);
        let multiplier = 1u32 << shift;
        self.initial_backoff
            .saturating_mul(multiplier)
            .min(self.max_backoff)
    }
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self::disabled()
    }
}

/// Single challenge prompt presented during SSH `keyboard-interactive` authentication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyboardInteractivePrompt {
    pub prompt: String,
    pub echo: bool,
}

/// Interactive challenge payload sent by an SSH server (e.g. 2FA / OTP / PAM prompts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyboardInteractiveRequest {
    pub name: String,
    pub instructions: String,
    pub prompts: Vec<KeyboardInteractivePrompt>,
}

/// Async callback supplying one [`SecretString`] response per [`KeyboardInteractivePrompt`].
pub type KeyboardInteractiveResponder = Arc<
    dyn Fn(
            KeyboardInteractiveRequest,
        ) -> Pin<Box<dyn Future<Output = TransportResult<Vec<SecretString>>> + Send>>
        + Send
        + Sync,
>;

const MAX_KBD_INTERACTIVE_ROUNDS: usize = 16;

/// Authentication credentials for an SSH connection.
///
/// All secret material is zeroized on drop and redacted from `Debug` output.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub enum SshAuthCredentials {
    /// Attempt SSH `none` authentication (rejected by most servers).
    None,
    /// Password authentication.
    Password(SecretString),
    /// OpenSSH or PKCS#8 private key loaded from disk with an optional passphrase.
    PrivateKeyFile {
        #[zeroize(skip)]
        path: PathBuf,
        passphrase: Option<SecretString>,
    },
    /// In-memory OpenSSH or PKCS#8 private key PEM with an optional passphrase.
    PrivateKeyPem {
        private_key_pem: SecretString,
        passphrase: Option<SecretString>,
    },
    /// Interactive challenge-response authentication (`keyboard-interactive`, e.g. 2FA/OTP).
    KeyboardInteractive {
        #[zeroize(skip)]
        responder: KeyboardInteractiveResponder,
    },
    /// Authenticate via the local OS SSH agent (`SSH_AUTH_SOCK` on Unix, OpenSSH pipe / Pageant on Windows).
    Agent,
}

impl SshAuthCredentials {
    /// Build SSH credentials from a [`SessionProfile`] and optional decrypted vault secrets.
    pub fn from_profile(
        profile: &SessionProfile,
        secret: Option<SecretString>,
        passphrase: Option<SecretString>,
    ) -> Self {
        match &profile.auth {
            core_types::AuthMethod::Password => match secret {
                Some(password) => Self::Password(password),
                None => Self::None,
            },
            core_types::AuthMethod::PublicKey { identity_file } => Self::PrivateKeyFile {
                path: identity_file.clone(),
                passphrase,
            },
            core_types::AuthMethod::Agent => Self::Agent,
            core_types::AuthMethod::KeyboardInteractive => match secret {
                Some(password) => Self::KeyboardInteractive {
                    responder: Arc::new(move |req| {
                        let answer = password.clone();
                        Box::pin(async move { Ok(vec![answer; req.prompts.len()]) })
                    }),
                },
                None => Self::Agent,
            },
        }
    }
}

impl fmt::Debug for SshAuthCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("SshAuthCredentials::None"),
            Self::Password(_) => f.write_str("SshAuthCredentials::Password([REDACTED])"),
            Self::PrivateKeyFile { path, passphrase } => f
                .debug_struct("SshAuthCredentials::PrivateKeyFile")
                .field("path", path)
                .field("passphrase", &passphrase.as_ref().map(|_| "[REDACTED]"))
                .finish(),
            Self::PrivateKeyPem { passphrase, .. } => f
                .debug_struct("SshAuthCredentials::PrivateKeyPem")
                .field("private_key_pem", &"[REDACTED]")
                .field("passphrase", &passphrase.as_ref().map(|_| "[REDACTED]"))
                .finish(),
            Self::KeyboardInteractive { .. } => {
                f.write_str("SshAuthCredentials::KeyboardInteractive { responder: .. }")
            }
            Self::Agent => f.write_str("SshAuthCredentials::Agent"),
        }
    }
}

/// Configuration for establishing an [`SshTransport`] session.
#[derive(Debug, Clone)]
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: SshAuthCredentials,
    pub term: String,
    pub size: TerminalSize,
    pub forward_agent: bool,
    pub keepalive_interval: Option<Duration>,
    pub keepalive_max: usize,
    pub connect_timeout: Duration,
    pub host_key_policy: HostKeyPolicy,
    pub reconnect: ReconnectPolicy,
}

impl SshConfig {
    /// Construct a new SSH configuration targeting port 22 with sensible terminal defaults.
    pub fn new(host: impl Into<String>, username: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port: 22,
            username: username.into(),
            auth: SshAuthCredentials::Agent,
            term: "xterm-256color".to_owned(),
            size: TerminalSize::default(),
            forward_agent: false,
            keepalive_interval: Some(Duration::from_secs(15)),
            keepalive_max: 3,
            connect_timeout: Duration::from_secs(15),
            host_key_policy: HostKeyPolicy::AcceptNew,
            reconnect: ReconnectPolicy::default(),
        }
    }

    /// Construct an [`SshConfig`] from a stored [`SessionProfile`] and decrypted vault secrets.
    pub fn from_profile(
        profile: &SessionProfile,
        secret: Option<SecretString>,
        passphrase: Option<SecretString>,
    ) -> Self {
        let port = if profile.port == 0 { 22 } else { profile.port };
        let username = profile.username.clone().unwrap_or_default();
        let keepalive_interval = profile
            .keepalive_interval_secs
            .filter(|&secs| secs > 0)
            .map(|secs| Duration::from_secs(u64::from(secs)));

        Self {
            host: profile.host.clone(),
            port,
            username,
            auth: SshAuthCredentials::from_profile(profile, secret, passphrase),
            term: "xterm-256color".to_owned(),
            size: TerminalSize::default(),
            forward_agent: profile.forward_agent,
            keepalive_interval,
            keepalive_max: 3,
            connect_timeout: Duration::from_secs(15),
            host_key_policy: HostKeyPolicy::AcceptNew,
            reconnect: ReconnectPolicy::default(),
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

    pub fn with_term(mut self, term: impl Into<String>) -> Self {
        self.term = term.into();
        self
    }

    pub fn with_size(mut self, size: TerminalSize) -> Self {
        self.size = size;
        self
    }

    pub fn with_forward_agent(mut self, forward_agent: bool) -> Self {
        self.forward_agent = forward_agent;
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

    pub fn with_host_key_policy(mut self, policy: HostKeyPolicy) -> Self {
        self.host_key_policy = policy;
        self
    }

    pub fn with_reconnect(mut self, reconnect: ReconnectPolicy) -> Self {
        self.reconnect = reconnect;
        self
    }
}

/// Client handler passed to `russh::client::connect`.
pub(crate) struct KazeSshClientHandler {
    host: String,
    port: u16,
    host_key_policy: HostKeyPolicy,
    host_key_error: Arc<StdMutex<Option<String>>>,
    forward_agent: bool,
    remote_forwards: Arc<RemoteForwardRegistry>,
}

impl KazeSshClientHandler {
    fn new(
        config: &SshConfig,
        remote_forwards: Arc<RemoteForwardRegistry>,
        host_key_error: Arc<StdMutex<Option<String>>>,
    ) -> Self {
        Self {
            host: config.host.clone(),
            port: config.port,
            host_key_policy: config.host_key_policy.clone(),
            host_key_error,
            forward_agent: config.forward_agent,
            remote_forwards,
        }
    }
}

impl client::Handler for KazeSshClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let public_key = server_public_key.public_key();
        let info = HostKeyInfo {
            host: self.host.clone(),
            port: self.port,
            algorithm: public_key.algorithm().as_str().to_owned(),
            sha256_fingerprint: public_key.fingerprint(HashAlg::Sha256).to_string(),
            key_openssh: public_key.to_openssh().unwrap_or_default(),
        };

        match &self.host_key_policy {
            HostKeyPolicy::AcceptNew => {
                let store = KnownHostsStore::global_default();
                match store.verify_or_trust(&info) {
                    Ok(()) => Ok(true),
                    Err(msg) => {
                        *self.host_key_error.lock().expect("host_key_error lock") = Some(msg);
                        Ok(false)
                    }
                }
            }
            HostKeyPolicy::AcceptNewWithStore { store } => match store.verify_or_trust(&info) {
                Ok(()) => Ok(true),
                Err(msg) => {
                    *self.host_key_error.lock().expect("host_key_error lock") = Some(msg);
                    Ok(false)
                }
            },
            HostKeyPolicy::Strict { verifier } => {
                let accepted = verifier.verify_host_key(&info).await.map_err(|err| {
                    russh::Error::IO(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        err.to_string(),
                    ))
                })?;
                if !accepted {
                    *self.host_key_error.lock().expect("host_key_error lock") = Some(format!(
                        "strict host key verification rejected key for {}:{} ({} {})",
                        info.host, info.port, info.algorithm, info.sha256_fingerprint
                    ));
                }
                Ok(accepted)
            }
            HostKeyPolicy::InsecureAcceptAll => Ok(true),
        }
    }

    async fn server_channel_open_agent_forward(
        &mut self,
        channel: Channel<client::Msg>,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        if !self.forward_agent {
            reply
                .reject(ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return Ok(());
        }

        reply.accept().await;
        tokio::spawn(async move {
            let _ = relay_agent_channel(channel).await;
        });
        Ok(())
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<client::Msg>,
        connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let Some((target_host, target_port, dialer)) = self
            .remote_forwards
            .resolve(connected_address, connected_port)
            .await
        else {
            reply
                .reject(ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return Ok(());
        };

        reply.accept().await;
        tokio::spawn(async move {
            if let Ok(mut target_stream) = dialer(target_host.as_str(), target_port).await {
                let mut channel_stream = channel.into_stream();
                let _ =
                    tokio::io::copy_bidirectional(&mut channel_stream, &mut target_stream).await;
            }
        });
        Ok(())
    }
}

async fn relay_agent_channel(channel: Channel<client::Msg>) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let sock_path = std::env::var("SSH_AUTH_SOCK").map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "SSH_AUTH_SOCK is not set")
        })?;
        let mut agent_stream = tokio::net::UnixStream::connect(sock_path).await?;
        let mut channel_stream = channel.into_stream();
        tokio::io::copy_bidirectional(&mut channel_stream, &mut agent_stream).await?;
        Ok(())
    }

    #[cfg(windows)]
    {
        let mut agent_stream = tokio::net::windows::named_pipe::ClientOptions::new()
            .open(r"\\.\pipe\openssh-ssh-agent")?;
        let mut channel_stream = channel.into_stream();
        tokio::io::copy_bidirectional(&mut channel_stream, &mut agent_stream).await?;
        Ok(())
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = channel;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "SSH agent forwarding is not supported on this platform",
        ))
    }
}

struct OpenedSshSession {
    handle: Arc<Handle<KazeSshClientHandler>>,
    write_half: ChannelWriteHalf<client::Msg>,
    read_half: ChannelReadHalf,
}

/// Async bidirectional byte stream usable as an underlying SSH transport channel.
pub trait SshByteStream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}

impl<T> SshByteStream for T where T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}

/// Async connector returning a boxed [`SshByteStream`] for `(host, port)`.
pub type StreamFactory = Arc<
    dyn Fn(
            &str,
            u16,
        ) -> Pin<Box<dyn Future<Output = TransportResult<Box<dyn SshByteStream>>> + Send>>
        + Send
        + Sync,
>;

pub(crate) fn default_tcp_stream_factory() -> StreamFactory {
    Arc::new(|host, port| {
        let host = host.to_owned();
        Box::pin(async move {
            let stream = TcpStream::connect((host.as_str(), port))
                .await
                .map_err(|err| {
                    TransportError::Connection(format!(
                        "TCP connect to {host}:{port} failed: {err}"
                    ))
                })?;
            let _ = stream.set_nodelay(true);
            Ok(Box::new(stream) as Box<dyn SshByteStream>)
        })
    })
}

/// Pure-Rust interactive SSH transport with multiplexed channel support.
pub struct SshTransport {
    config: SshConfig,
    handle: Arc<RwLock<Option<Arc<Handle<KazeSshClientHandler>>>>>,
    shell_writer: Arc<Mutex<Option<ChannelWriteHalf<client::Msg>>>>,
    remote_forwards: Arc<RemoteForwardRegistry>,
    forward_manager: Arc<PortForwardManager>,
    jump_chain: Mutex<Option<JumpChainGuard>>,
    closed: Arc<AtomicBool>,
    close_notify: Arc<Notify>,
    supervisor_task: Mutex<Option<JoinHandle<()>>>,
}

impl SshTransport {
    /// Connect, verify host key, authenticate, and open an interactive PTY shell over SSH.
    pub async fn connect(config: SshConfig) -> TransportResult<(Self, SessionEventReceiver)> {
        Self::connect_with_stream_factory(config, default_tcp_stream_factory()).await
    }

    /// Connect and open a PTY shell using a caller-provided [`StreamFactory`] (useful for
    /// ProxyJump tunnels or in-memory test streams).
    pub async fn connect_with_stream_factory(
        config: SshConfig,
        stream_factory: StreamFactory,
    ) -> TransportResult<(Self, SessionEventReceiver)> {
        Self::connect_with_stream_factory_and_guard(config, stream_factory, None).await
    }

    pub(crate) async fn connect_with_stream_factory_and_guard(
        config: SshConfig,
        stream_factory: StreamFactory,
        jump_chain: Option<JumpChainGuard>,
    ) -> TransportResult<(Self, SessionEventReceiver)> {
        if config.host.trim().is_empty() {
            if let Some(guard) = jump_chain {
                guard.disconnect_reverse().await;
            }
            return Err(TransportError::Connection(
                "SSH host must not be empty".into(),
            ));
        }
        if config.username.trim().is_empty() {
            if let Some(guard) = jump_chain {
                guard.disconnect_reverse().await;
            }
            return Err(TransportError::Authentication(
                "SSH username must not be empty".into(),
            ));
        }

        let (event_tx, event_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        let _ = event_tx
            .send(SessionEvent::StateChanged(ConnectionState::Connecting))
            .await;

        let remote_forwards = Arc::new(RemoteForwardRegistry::new());
        let opened = match connect_and_open_shell(&config, &stream_factory, &remote_forwards).await
        {
            Ok(opened) => opened,
            Err(err) => {
                if let Some(guard) = jump_chain {
                    guard.disconnect_reverse().await;
                }
                let _ = event_tx
                    .send(SessionEvent::StateChanged(ConnectionState::Disconnected {
                        reason: err.to_string(),
                    }))
                    .await;
                return Err(err);
            }
        };

        let _ = event_tx
            .send(SessionEvent::StateChanged(ConnectionState::Connected))
            .await;

        let handle = Arc::new(RwLock::new(Some(opened.handle)));
        let shell_writer = Arc::new(Mutex::new(Some(opened.write_half)));
        let forward_manager = Arc::new(PortForwardManager::new());
        let closed = Arc::new(AtomicBool::new(false));
        let disconnected_emitted = Arc::new(AtomicBool::new(false));
        let close_notify = Arc::new(Notify::new());

        let supervisor_task = tokio::spawn(run_session_supervisor(SupervisorArgs {
            config: config.clone(),
            stream_factory,
            remote_forwards: Arc::clone(&remote_forwards),
            forward_manager: Arc::clone(&forward_manager),
            initial_read_half: opened.read_half,
            handle: Arc::clone(&handle),
            shell_writer: Arc::clone(&shell_writer),
            closed: Arc::clone(&closed),
            disconnected_emitted: Arc::clone(&disconnected_emitted),
            close_notify: Arc::clone(&close_notify),
            event_tx,
        }));

        let transport = Self {
            config,
            handle,
            shell_writer,
            remote_forwards,
            forward_manager,
            jump_chain: Mutex::new(jump_chain),
            closed,
            close_notify,
            supervisor_task: Mutex::new(Some(supervisor_task)),
        };

        Ok((transport, SessionEventReceiver::new(event_rx)))
    }

    /// Borrow the active multiplexed [`russh::client::Handle`] for auxiliary channels
    /// such as ProxyJump tunneling, port forwarding, or SFTP.
    pub(crate) async fn active_handle(&self) -> TransportResult<Arc<Handle<KazeSshClientHandler>>> {
        if self.closed.load(Ordering::Acquire) {
            return Err(TransportError::Closed);
        }

        let guard = self.handle.read().await;
        match guard.as_ref() {
            Some(handle) if !handle.is_closed() => Ok(Arc::clone(handle)),
            _ if self.closed.load(Ordering::Acquire) => Err(TransportError::Closed),
            _ => Err(TransportError::Connection(
                "SSH connection is currently unavailable".into(),
            )),
        }
    }

    pub(crate) fn handle_slot(&self) -> Arc<RwLock<Option<Arc<Handle<KazeSshClientHandler>>>>> {
        Arc::clone(&self.handle)
    }

    pub(crate) fn remote_forwards(&self) -> Arc<RemoteForwardRegistry> {
        Arc::clone(&self.remote_forwards)
    }

    pub(crate) fn forward_manager(&self) -> Arc<PortForwardManager> {
        Arc::clone(&self.forward_manager)
    }

    /// Returns the immutable configuration used by this transport.
    pub fn config(&self) -> &SshConfig {
        &self.config
    }

    /// Whether [`SessionTransport::close`] has been invoked.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

struct SupervisorArgs {
    config: SshConfig,
    stream_factory: StreamFactory,
    remote_forwards: Arc<RemoteForwardRegistry>,
    forward_manager: Arc<PortForwardManager>,
    initial_read_half: ChannelReadHalf,
    handle: Arc<RwLock<Option<Arc<Handle<KazeSshClientHandler>>>>>,
    shell_writer: Arc<Mutex<Option<ChannelWriteHalf<client::Msg>>>>,
    closed: Arc<AtomicBool>,
    disconnected_emitted: Arc<AtomicBool>,
    close_notify: Arc<Notify>,
    event_tx: mpsc::Sender<SessionEvent>,
}

async fn run_session_supervisor(args: SupervisorArgs) {
    let mut current_read_half = args.initial_read_half;

    loop {
        let exit_reason = pump_shell_channel(
            &mut current_read_half,
            &args.event_tx,
            &args.closed,
            &args.close_notify,
        )
        .await;

        if args.closed.load(Ordering::Acquire) {
            emit_disconnected_once(
                &args.event_tx,
                &args.disconnected_emitted,
                "closed by client".to_owned(),
            )
            .await;
            return;
        }

        // Clear stale active handles once the active channel ends.
        {
            let mut writer_guard = args.shell_writer.lock().await;
            *writer_guard = None;
        }
        {
            let mut handle_guard = args.handle.write().await;
            *handle_guard = None;
        }

        let should_reconnect = !exit_reason.clean_shell_exit
            && args.config.reconnect.enabled
            && args.config.reconnect.max_attempts > 0;

        if !should_reconnect {
            emit_disconnected_once(
                &args.event_tx,
                &args.disconnected_emitted,
                exit_reason.reason,
            )
            .await;
            return;
        }

        let mut reconnected_half = None;
        let mut last_error = exit_reason.reason;

        for attempt in 1..=args.config.reconnect.max_attempts {
            if args.closed.load(Ordering::Acquire) {
                emit_disconnected_once(
                    &args.event_tx,
                    &args.disconnected_emitted,
                    "closed by client".to_owned(),
                )
                .await;
                return;
            }

            if args
                .event_tx
                .send(SessionEvent::StateChanged(ConnectionState::Reconnecting {
                    attempt,
                }))
                .await
                .is_err()
            {
                return;
            }

            let delay = args.config.reconnect.delay_for_attempt(attempt);
            if !delay.is_zero() {
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = args.close_notify.notified() => {
                        emit_disconnected_once(
                            &args.event_tx,
                            &args.disconnected_emitted,
                            "closed by client".to_owned(),
                        )
                        .await;
                        return;
                    }
                }
            }

            if args.closed.load(Ordering::Acquire) {
                emit_disconnected_once(
                    &args.event_tx,
                    &args.disconnected_emitted,
                    "closed by client".to_owned(),
                )
                .await;
                return;
            }

            match connect_and_open_shell(&args.config, &args.stream_factory, &args.remote_forwards)
                .await
            {
                Ok(opened) => {
                    let reconnected_handle = Arc::clone(&opened.handle);
                    {
                        let mut handle_guard = args.handle.write().await;
                        *handle_guard = Some(opened.handle);
                    }
                    {
                        let mut writer_guard = args.shell_writer.lock().await;
                        *writer_guard = Some(opened.write_half);
                    }
                    args.forward_manager
                        .reregister_remote_forwards(&reconnected_handle)
                        .await;
                    if args
                        .event_tx
                        .send(SessionEvent::StateChanged(ConnectionState::Connected))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    reconnected_half = Some(opened.read_half);
                    break;
                }
                Err(err @ TransportError::Authentication(_)) => {
                    last_error = err.to_string();
                    break;
                }
                Err(err) => {
                    last_error = err.to_string();
                }
            }
        }

        match reconnected_half {
            Some(next_half) => current_read_half = next_half,
            None => {
                emit_disconnected_once(&args.event_tx, &args.disconnected_emitted, last_error)
                    .await;
                return;
            }
        }
    }
}

struct ShellPumpExit {
    clean_shell_exit: bool,
    reason: String,
}

async fn pump_shell_channel(
    read_half: &mut ChannelReadHalf,
    event_tx: &mpsc::Sender<SessionEvent>,
    closed: &AtomicBool,
    close_notify: &Notify,
) -> ShellPumpExit {
    let mut saw_eof = false;
    let mut exit_code: Option<u32> = None;

    loop {
        tokio::select! {
            _ = close_notify.notified() => {
                return ShellPumpExit {
                    clean_shell_exit: true,
                    reason: "closed by client".to_owned(),
                };
            }
            msg = read_half.wait() => {
                match msg {
                    Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                        if !data.is_empty() && event_tx.send(SessionEvent::Output(data)).await.is_err() {
                            return ShellPumpExit {
                                clean_shell_exit: true,
                                reason: "event receiver dropped".to_owned(),
                            };
                        }
                    }
                    Some(ChannelMsg::Eof) => {
                        saw_eof = true;
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        exit_code = Some(exit_status);
                    }
                    Some(ChannelMsg::ExitSignal { signal_name, .. }) => {
                        return ShellPumpExit {
                            clean_shell_exit: true,
                            reason: format!("remote shell killed by signal {signal_name:?}"),
                        };
                    }
                    Some(ChannelMsg::Close) | None => {
                        if closed.load(Ordering::Acquire) {
                            return ShellPumpExit {
                                clean_shell_exit: true,
                                reason: "closed by client".to_owned(),
                            };
                        }
                        if let Some(code) = exit_code {
                            return ShellPumpExit {
                                clean_shell_exit: true,
                                reason: format!("remote shell exited with status {code}"),
                            };
                        }
                        if saw_eof {
                            return ShellPumpExit {
                                clean_shell_exit: true,
                                reason: "remote shell reached EOF".to_owned(),
                            };
                        }
                        return ShellPumpExit {
                            clean_shell_exit: false,
                            reason: "SSH connection dropped unexpectedly".to_owned(),
                        };
                    }
                    Some(_) => {}
                }
            }
        }
    }
}

async fn emit_disconnected_once(
    event_tx: &mpsc::Sender<SessionEvent>,
    emitted: &AtomicBool,
    reason: String,
) {
    if !emitted.swap(true, Ordering::AcqRel) {
        let _ = event_tx
            .send(SessionEvent::StateChanged(ConnectionState::Disconnected {
                reason,
            }))
            .await;
    }
}

pub(crate) async fn connect_raw_client(
    config: &SshConfig,
    stream_factory: &StreamFactory,
    remote_forwards: Arc<RemoteForwardRegistry>,
) -> TransportResult<Arc<Handle<KazeSshClientHandler>>> {
    let connect_fut = async {
        let client_config = Arc::new(client::Config {
            keepalive_interval: config.keepalive_interval,
            keepalive_max: config.keepalive_max,
            nodelay: true,
            ..Default::default()
        });

        let stream = stream_factory(config.host.as_str(), config.port).await?;

        let host_key_error = Arc::new(StdMutex::new(None));
        let handler =
            KazeSshClientHandler::new(config, remote_forwards, Arc::clone(&host_key_error));
        let mut handle = client::connect_stream(client_config, stream, handler)
            .await
            .map_err(|err| map_russh_connect_error(err, &host_key_error))?;

        authenticate_session(&mut handle, &config.username, &config.auth).await?;
        Ok(Arc::new(handle))
    };

    tokio::time::timeout(config.connect_timeout, connect_fut)
        .await
        .map_err(|_| TransportError::Timeout)?
}

async fn connect_and_open_shell(
    config: &SshConfig,
    stream_factory: &StreamFactory,
    remote_forwards: &Arc<RemoteForwardRegistry>,
) -> TransportResult<OpenedSshSession> {
    let connect_fut = async {
        let client_config = Arc::new(client::Config {
            keepalive_interval: config.keepalive_interval,
            keepalive_max: config.keepalive_max,
            nodelay: true,
            ..Default::default()
        });

        let stream = stream_factory(config.host.as_str(), config.port).await?;

        let host_key_error = Arc::new(StdMutex::new(None));
        let handler = KazeSshClientHandler::new(
            config,
            Arc::clone(remote_forwards),
            Arc::clone(&host_key_error),
        );
        let mut handle = client::connect_stream(client_config, stream, handler)
            .await
            .map_err(|err| map_russh_connect_error(err, &host_key_error))?;

        authenticate_session(&mut handle, &config.username, &config.auth).await?;

        let channel = handle.channel_open_session().await.map_err(|err| {
            TransportError::Protocol(format!("failed to open SSH session channel: {err}"))
        })?;

        let terminal_modes: [(Pty, u32); 0] = [];
        channel
            .request_pty(
                true,
                &config.term,
                u32::from(config.size.cols),
                u32::from(config.size.rows),
                u32::from(config.size.cols) * u32::from(config.size.cell_width),
                u32::from(config.size.rows) * u32::from(config.size.cell_height),
                &terminal_modes,
            )
            .await
            .map_err(|err| TransportError::Protocol(format!("SSH PTY request failed: {err}")))?;

        if config.forward_agent {
            channel.agent_forward(false).await.map_err(|err| {
                TransportError::Protocol(format!("SSH agent forwarding request failed: {err}"))
            })?;
        }

        channel
            .request_shell(true)
            .await
            .map_err(|err| TransportError::Protocol(format!("SSH shell request failed: {err}")))?;

        let (read_half, write_half) = channel.split();
        Ok(OpenedSshSession {
            handle: Arc::new(handle),
            write_half,
            read_half,
        })
    };

    tokio::time::timeout(config.connect_timeout, connect_fut)
        .await
        .map_err(|_| TransportError::Timeout)?
}

fn map_russh_connect_error(
    err: russh::Error,
    host_key_error: &StdMutex<Option<String>>,
) -> TransportError {
    match err {
        russh::Error::UnknownKey => {
            let msg = host_key_error
                .lock()
                .ok()
                .and_then(|mut g| g.take())
                .unwrap_or_else(|| "remote SSH host key verification rejected".to_owned());
            TransportError::Connection(msg)
        }
        russh::Error::NotAuthenticated => {
            TransportError::Authentication("SSH session not authenticated".into())
        }
        other => TransportError::Connection(format!("SSH handshake failed: {other}")),
    }
}

async fn authenticate_session(
    handle: &mut Handle<KazeSshClientHandler>,
    username: &str,
    credentials: &SshAuthCredentials,
) -> TransportResult<()> {
    match credentials {
        SshAuthCredentials::None => {
            let res = handle.authenticate_none(username).await.map_err(|err| {
                TransportError::Authentication(format!("SSH 'none' auth failed: {err}"))
            })?;
            if res.success() {
                Ok(())
            } else {
                Err(TransportError::Authentication(format!(
                    "SSH server rejected unauthenticated login for user `{username}`"
                )))
            }
        }
        SshAuthCredentials::Password(password) => {
            let res = handle
                .authenticate_password(username, password.expose_secret())
                .await
                .map_err(|err| {
                    TransportError::Authentication(format!(
                        "SSH password authentication error: {err}"
                    ))
                })?;
            if res.success() {
                Ok(())
            } else {
                Err(TransportError::Authentication(format!(
                    "SSH password authentication rejected for user `{username}`"
                )))
            }
        }
        SshAuthCredentials::PrivateKeyFile { path, passphrase } => {
            let key_contents = Zeroizing::new(std::fs::read_to_string(path).map_err(|err| {
                TransportError::Authentication(format!(
                    "failed to read SSH private key `{}`: {err}",
                    path.display()
                ))
            })?);
            let key = russh::keys::decode_secret_key(
                &key_contents,
                passphrase.as_ref().map(SecretString::expose_secret),
            )
            .map_err(|err| {
                TransportError::Authentication(format!(
                    "failed to decode SSH private key `{}`: {err}",
                    path.display()
                ))
            })?;
            authenticate_with_private_key(handle, username, key).await
        }
        SshAuthCredentials::PrivateKeyPem {
            private_key_pem,
            passphrase,
        } => {
            let key = russh::keys::decode_secret_key(
                private_key_pem.expose_secret(),
                passphrase.as_ref().map(SecretString::expose_secret),
            )
            .map_err(|err| {
                TransportError::Authentication(format!(
                    "failed to decode in-memory SSH private key: {err}"
                ))
            })?;
            authenticate_with_private_key(handle, username, key).await
        }
        SshAuthCredentials::KeyboardInteractive { responder } => {
            authenticate_with_keyboard_interactive(handle, username, responder).await
        }
        SshAuthCredentials::Agent => authenticate_with_agent(handle, username).await,
    }
}

async fn authenticate_with_keyboard_interactive(
    handle: &mut Handle<KazeSshClientHandler>,
    username: &str,
    responder: &KeyboardInteractiveResponder,
) -> TransportResult<()> {
    let mut state = handle
        .authenticate_keyboard_interactive_start(username, None)
        .await
        .map_err(|err| {
            TransportError::Authentication(format!(
                "SSH keyboard-interactive authentication failed to start: {err}"
            ))
        })?;

    for _round in 0..MAX_KBD_INTERACTIVE_ROUNDS {
        match state {
            client::KeyboardInteractiveAuthResponse::Success => return Ok(()),
            client::KeyboardInteractiveAuthResponse::Failure {
                remaining_methods,
                partial_success,
            } => {
                return Err(TransportError::Authentication(format!(
                    "SSH keyboard-interactive authentication rejected for user `{username}` (partial_success={partial_success}, remaining={remaining_methods:?})"
                )));
            }
            client::KeyboardInteractiveAuthResponse::InfoRequest {
                name,
                instructions,
                prompts,
            } => {
                let expected_len = prompts.len();
                let req = KeyboardInteractiveRequest {
                    name,
                    instructions,
                    prompts: prompts
                        .into_iter()
                        .map(|p| KeyboardInteractivePrompt {
                            prompt: p.prompt,
                            echo: p.echo,
                        })
                        .collect(),
                };
                let secrets = responder(req).await?;
                if secrets.len() != expected_len {
                    return Err(TransportError::Authentication(format!(
                        "keyboard-interactive responder returned {} answer(s), expected {expected_len}",
                        secrets.len()
                    )));
                }
                let raw_answers: Vec<Zeroizing<String>> = secrets
                    .iter()
                    .map(|s| Zeroizing::new(s.expose_secret().to_owned()))
                    .collect();
                drop(secrets);
                let plain: Vec<String> = raw_answers.iter().map(|s| (**s).clone()).collect();
                drop(raw_answers);

                state = handle
                    .authenticate_keyboard_interactive_respond(plain)
                    .await
                    .map_err(|err| {
                        TransportError::Authentication(format!(
                            "SSH keyboard-interactive response failed: {err}"
                        ))
                    })?;
            }
        }
    }

    Err(TransportError::Authentication(
        "SSH keyboard-interactive exceeded maximum challenge rounds".to_owned(),
    ))
}

async fn resolve_hash_alg(
    handle: &Handle<KazeSshClientHandler>,
    algorithm: Algorithm,
    cached_rsa_hash: &mut Option<Option<HashAlg>>,
) -> TransportResult<Option<HashAlg>> {
    if matches!(algorithm, Algorithm::Rsa { .. }) {
        if let Some(cached) = *cached_rsa_hash {
            return Ok(cached);
        }
        let best = handle
            .best_supported_rsa_hash()
            .await
            .map_err(|err| {
                TransportError::Authentication(format!(
                    "failed to negotiate RSA signature hash algorithm: {err}"
                ))
            })?
            .flatten();
        *cached_rsa_hash = Some(best);
        Ok(best)
    } else {
        Ok(None)
    }
}

async fn authenticate_with_private_key(
    handle: &mut Handle<KazeSshClientHandler>,
    username: &str,
    key: PrivateKey,
) -> TransportResult<()> {
    let mut cached_rsa_hash = None;
    let hash_alg = resolve_hash_alg(handle, key.algorithm(), &mut cached_rsa_hash).await?;
    let auth_res = handle
        .authenticate_publickey(
            username,
            PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg),
        )
        .await
        .map_err(|err| {
            TransportError::Authentication(format!("SSH public-key authentication error: {err}"))
        })?;

    if auth_res.success() {
        Ok(())
    } else {
        Err(TransportError::Authentication(format!(
            "SSH public key rejected for user `{username}`"
        )))
    }
}

async fn connect_platform_agent()
-> TransportResult<AgentClient<Box<dyn russh::keys::agent::client::AgentStream + Send + Unpin>>> {
    #[cfg(unix)]
    {
        AgentClient::connect_env()
            .await
            .map(AgentClient::dynamic)
            .map_err(|err| {
                TransportError::Authentication(format!("failed to connect to SSH agent: {err}"))
            })
    }

    #[cfg(windows)]
    {
        match AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
            Ok(client) => Ok(client.dynamic()),
            Err(_) => AgentClient::connect_pageant()
                .await
                .map(AgentClient::dynamic)
                .map_err(|err| {
                    TransportError::Authentication(format!(
                        "failed to connect to Windows OpenSSH agent or Pageant: {err}"
                    ))
                }),
        }
    }

    #[cfg(not(any(unix, windows)))]
    {
        Err(TransportError::Unsupported(
            "SSH agent authentication is not supported on this platform",
        ))
    }
}

async fn authenticate_with_agent(
    handle: &mut Handle<KazeSshClientHandler>,
    username: &str,
) -> TransportResult<()> {
    let mut agent = connect_platform_agent().await?;
    let identities = agent.request_identities().await.map_err(|err| {
        TransportError::Authentication(format!("failed to list SSH agent identities: {err}"))
    })?;

    if identities.is_empty() {
        return Err(TransportError::Authentication(
            "SSH agent returned zero identities".into(),
        ));
    }

    let mut cached_rsa_hash = None;

    for identity in identities {
        match identity {
            AgentIdentity::PublicKey { key, .. } => {
                let hash_alg =
                    resolve_hash_alg(handle, key.algorithm(), &mut cached_rsa_hash).await?;
                if let Ok(res) = handle
                    .authenticate_publickey_with(username, key, hash_alg, &mut agent)
                    .await
                    && res.success()
                {
                    return Ok(());
                }
            }
            AgentIdentity::Certificate { certificate, .. } => {
                let hash_alg = resolve_hash_alg(
                    handle,
                    certificate.public_key().algorithm(),
                    &mut cached_rsa_hash,
                )
                .await?;
                if let Ok(res) = handle
                    .authenticate_certificate_with(username, certificate, hash_alg, &mut agent)
                    .await
                    && res.success()
                {
                    return Ok(());
                }
            }
        }
    }

    Err(TransportError::Authentication(format!(
        "SSH agent identities rejected for user `{username}`"
    )))
}

#[async_trait]
impl SessionTransport for SshTransport {
    async fn send_input(&self, data: Bytes) -> TransportResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(TransportError::Closed);
        }
        if data.is_empty() {
            return Ok(());
        }

        let writer_guard = self.shell_writer.lock().await;
        let writer = writer_guard.as_ref().ok_or_else(|| {
            if self.closed.load(Ordering::Acquire) {
                TransportError::Closed
            } else {
                TransportError::Connection("SSH shell channel is not active".into())
            }
        })?;

        writer
            .data_bytes(data)
            .await
            .map_err(|err| TransportError::Protocol(format!("failed to send SSH input: {err}")))
    }

    async fn resize(&self, size: TerminalSize) -> TransportResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(TransportError::Closed);
        }

        let writer_guard = self.shell_writer.lock().await;
        let writer = writer_guard.as_ref().ok_or_else(|| {
            if self.closed.load(Ordering::Acquire) {
                TransportError::Closed
            } else {
                TransportError::Connection("SSH shell channel is not active".into())
            }
        })?;

        writer
            .window_change(
                u32::from(size.cols),
                u32::from(size.rows),
                u32::from(size.cols) * u32::from(size.cell_width),
                u32::from(size.rows) * u32::from(size.cell_height),
            )
            .await
            .map_err(|err| TransportError::Protocol(format!("SSH window-change failed: {err}")))
    }

    async fn open_sftp(&self) -> TransportResult<Option<Box<dyn SftpClient>>> {
        let handle = self.active_handle().await?;
        let channel = handle.channel_open_session().await.map_err(|err| {
            TransportError::Sftp(format!("failed to open SFTP session channel: {err}"))
        })?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|err| {
                TransportError::Sftp(format!("failed to start SFTP subsystem: {err}"))
            })?;
        let client = RusshSftpClient::from_stream(channel.into_stream()).await?;
        Ok(Some(Box::new(client)))
    }

    async fn exec_oneshot(&self, cmd: &str) -> TransportResult<String> {
        let handle = self.active_handle().await?;
        let mut channel = handle.channel_open_session().await.map_err(|err| {
            TransportError::Protocol(format!("failed to open SSH exec channel: {err}"))
        })?;

        channel
            .exec(true, cmd.as_bytes().to_vec())
            .await
            .map_err(|err| {
                TransportError::Protocol(format!("failed to execute remote SSH command: {err}"))
            })?;

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut total_bytes = 0usize;
        let mut exit_code: Option<i32> = None;
        let mut signal: Option<String> = None;

        while let Some(msg) = channel.wait().await {
            match msg {
                ChannelMsg::Data { data } => {
                    append_bounded(&mut stdout, &mut total_bytes, &data);
                }
                ChannelMsg::ExtendedData { data, .. } => {
                    append_bounded(&mut stderr, &mut total_bytes, &data);
                }
                ChannelMsg::ExitStatus { exit_status } => {
                    exit_code = Some(exit_status as i32);
                }
                ChannelMsg::ExitSignal { signal_name, .. } => {
                    signal = Some(format!("{signal_name:?}"));
                }
                ChannelMsg::Failure => {
                    return Err(TransportError::Protocol(
                        "remote SSH server rejected exec request".into(),
                    ));
                }
                ChannelMsg::Close => break,
                _ => {}
            }
        }

        if let Some(sig) = signal {
            return Err(TransportError::RemoteCommand {
                exit_code,
                message: format!("remote command terminated by signal {sig}"),
            });
        }

        if let Some(code) = exit_code
            && code != 0
        {
            let err_text = String::from_utf8_lossy(&stderr).trim().to_owned();
            return Err(TransportError::RemoteCommand {
                exit_code: Some(code),
                message: if err_text.is_empty() {
                    format!("remote command exited with status {code}")
                } else {
                    err_text
                },
            });
        }

        Ok(String::from_utf8_lossy(&stdout).into_owned())
    }

    async fn close(&self) -> TransportResult<()> {
        if self.closed.swap(true, Ordering::AcqRel) {
            return Ok(());
        }

        // Stop active forwards first while the multiplexed SSH handle is still alive
        // so server-side `cancel_tcpip_forward` requests complete cleanly.
        self.forward_manager.stop_all().await;

        self.close_notify.notify_waiters();

        let writer = self.shell_writer.lock().await.take();
        if let Some(writer) = writer {
            let _ = writer.eof().await;
            let _ = writer.close().await;
        }

        let handle = self.handle.write().await.take();
        if let Some(handle) = handle {
            let _ = handle
                .disconnect(Disconnect::ByApplication, "closed by client", "en")
                .await;
        }

        if let Some(task) = self.supervisor_task.lock().await.take() {
            let _ = task.await;
        }

        if let Some(guard) = self.jump_chain.lock().await.take() {
            guard.disconnect_reverse().await;
        }

        Ok(())
    }
}

impl Drop for SshTransport {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        self.forward_manager.abort_all_sync();
        self.close_notify.notify_waiters();
        if let Ok(mut task_guard) = self.supervisor_task.try_lock()
            && let Some(task) = task_guard.take()
        {
            task.abort();
        }
    }
}

fn append_bounded(target: &mut Vec<u8>, total_bytes: &mut usize, chunk: &[u8]) {
    let remaining = EXEC_ONESHOT_MAX_OUTPUT_BYTES.saturating_sub(*total_bytes);
    if remaining == 0 {
        return;
    }
    let take = chunk.len().min(remaining);
    target.extend_from_slice(&chunk[..take]);
    *total_bytes += take;
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::AtomicU32;

    use russh::keys::ssh_key::LineEnding;
    use russh::keys::ssh_key::private::Ed25519Keypair;
    use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session, VerifiedPublicKey};
    use russh::{Channel, ChannelId};

    use super::*;

    fn deterministic_ed25519_key(byte_seed: u8) -> PrivateKey {
        let seed = [byte_seed; 32];
        PrivateKey::from(Ed25519Keypair::from_seed(&seed))
    }

    #[derive(Clone)]
    struct MockSshServerState {
        expected_user: String,
        expected_password: Option<String>,
        accepted_pubkey: Option<russh::keys::PublicKey>,
        exec_outputs: HashMap<String, (i32, String)>,
        last_resize: Arc<StdMutex<Option<(u32, u32)>>>,
        open_sessions: Arc<AtomicU32>,
    }

    struct MockSshHandler {
        state: MockSshServerState,
    }

    impl server::Handler for MockSshHandler {
        type Error = russh::Error;

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
            let matches = user == self.state.expected_user
                && self
                    .state
                    .expected_password
                    .as_deref()
                    .is_some_and(|expected| expected == password);
            if matches {
                Ok(Auth::Accept)
            } else {
                Ok(Auth::reject())
            }
        }

        async fn auth_publickey(
            &mut self,
            user: &str,
            key: VerifiedPublicKey<'_>,
        ) -> Result<Auth, Self::Error> {
            let matches = user == self.state.expected_user
                && self
                    .state
                    .accepted_pubkey
                    .as_ref()
                    .is_some_and(|expected| expected.key_data() == key.public_key.key_data());
            if matches {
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
            self.state.open_sessions.fetch_add(1, Ordering::AcqRel);
            reply.accept().await;
            Ok(())
        }

        async fn pty_request(
            &mut self,
            channel: ChannelId,
            _term: &str,
            col_width: u32,
            row_height: u32,
            _pix_width: u32,
            _pix_height: u32,
            _modes: &[(Pty, u32)],
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            *self.state.last_resize.lock().expect("resize lock") = Some((col_width, row_height));
            session.channel_success(channel)?;
            Ok(())
        }

        async fn window_change_request(
            &mut self,
            _channel: ChannelId,
            col_width: u32,
            row_height: u32,
            _pix_width: u32,
            _pix_height: u32,
            _session: &mut Session,
        ) -> Result<(), Self::Error> {
            *self.state.last_resize.lock().expect("resize lock") = Some((col_width, row_height));
            Ok(())
        }

        async fn shell_request(
            &mut self,
            channel: ChannelId,
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            session.channel_success(channel)?;
            session.data(channel, Bytes::from_static(b"welcome-shell\r\n"))?;
            Ok(())
        }

        async fn data(
            &mut self,
            channel: ChannelId,
            data: &[u8],
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            if data == b"__DROP__" {
                session.close(channel)?;
                return Ok(());
            }
            let mut echoed = b"ECHO:".to_vec();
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
            let cmd = String::from_utf8_lossy(data).into_owned();
            let (code, output) = self
                .state
                .exec_outputs
                .get(&cmd)
                .cloned()
                .unwrap_or((127, format!("unknown command: {cmd}")));
            if code == 0 {
                session.data(channel, Bytes::from(output))?;
            } else {
                session.extended_data(channel, 1, Bytes::from(output))?;
            }
            session.exit_status_request(channel, code as u32)?;
            session.eof(channel)?;
            session.close(channel)?;
            Ok(())
        }
    }

    struct TestServerHandle {
        port: u16,
        last_resize: Arc<StdMutex<Option<(u32, u32)>>>,
        open_sessions: Arc<AtomicU32>,
        factory: StreamFactory,
    }

    impl TestServerHandle {
        async fn connect(
            &self,
            config: SshConfig,
        ) -> TransportResult<(SshTransport, SessionEventReceiver)> {
            SshTransport::connect_with_stream_factory(config, Arc::clone(&self.factory)).await
        }
    }

    async fn spawn_mock_server_with_key_seed(
        state: MockSshServerState,
        key_seed: u8,
    ) -> TestServerHandle {
        let server_config = Arc::new(server::Config {
            inactivity_timeout: None,
            auth_rejection_time: Duration::from_millis(5),
            auth_rejection_time_initial: Some(Duration::from_millis(5)),
            keys: vec![deterministic_ed25519_key(key_seed)],
            ..Default::default()
        });

        let last_resize = Arc::clone(&state.last_resize);
        let open_sessions = Arc::clone(&state.open_sessions);

        let factory: StreamFactory = Arc::new(move |_host, _port| {
            let server_config = Arc::clone(&server_config);
            let state = state.clone();
            Box::pin(async move {
                let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
                tokio::spawn(async move {
                    let handler = MockSshHandler { state };
                    if let Ok(session) =
                        russh::server::run_stream(server_config, server_stream, handler).await
                    {
                        let _ = session.await;
                    }
                });
                Ok(Box::new(client_stream) as Box<dyn SshByteStream>)
            })
        });

        TestServerHandle {
            port: 2222,
            last_resize,
            open_sessions,
            factory,
        }
    }

    async fn spawn_mock_server(state: MockSshServerState) -> TestServerHandle {
        spawn_mock_server_with_key_seed(state, 7).await
    }

    struct RejectAllHostKeys;

    #[async_trait]
    impl HostKeyVerifier for RejectAllHostKeys {
        async fn verify_host_key(&self, _info: &HostKeyInfo) -> TransportResult<bool> {
            Ok(false)
        }
    }

    #[test]
    fn reconnect_backoff_scales_and_caps() {
        let policy =
            ReconnectPolicy::exponential(5, Duration::from_millis(100), Duration::from_millis(500));
        assert_eq!(policy.delay_for_attempt(1), Duration::from_millis(100));
        assert_eq!(policy.delay_for_attempt(2), Duration::from_millis(200));
        assert_eq!(policy.delay_for_attempt(3), Duration::from_millis(400));
        assert_eq!(policy.delay_for_attempt(4), Duration::from_millis(500));
        assert_eq!(policy.delay_for_attempt(10), Duration::from_millis(500));
    }

    #[test]
    fn credentials_debug_redacts_secrets() {
        let pwd = SshAuthCredentials::Password(SecretString::new("super-secret-password"));
        let pem = SshAuthCredentials::PrivateKeyPem {
            private_key_pem: SecretString::new("-----BEGIN OPENSSH PRIVATE KEY-----SECRET"),
            passphrase: Some(SecretString::new("key-passphrase-123")),
        };
        let pwd_dbg = format!("{pwd:?}");
        let pem_dbg = format!("{pem:?}");
        assert!(!pwd_dbg.contains("super-secret-password"));
        assert!(!pem_dbg.contains("SECRET"));
        assert!(!pem_dbg.contains("key-passphrase-123"));
        assert!(pwd_dbg.contains("[REDACTED]"));
        assert!(pem_dbg.contains("[REDACTED]"));
    }

    #[tokio::test]
    async fn password_auth_pty_resize_exec_and_close() {
        let mut exec_outputs = HashMap::new();
        exec_outputs.insert("uname -s".to_owned(), (0, "Linux\n".to_owned()));
        exec_outputs.insert("fail-cmd".to_owned(), (42, "boom".to_owned()));

        let server = spawn_mock_server(MockSshServerState {
            expected_user: "kazeterm".to_owned(),
            expected_password: Some("hunter2".to_owned()),
            accepted_pubkey: None,
            exec_outputs,
            last_resize: Arc::new(StdMutex::new(None)),
            open_sessions: Arc::new(AtomicU32::new(0)),
        })
        .await;

        let config = SshConfig::new("127.0.0.1", "kazeterm")
            .with_port(server.port)
            .with_auth(SshAuthCredentials::Password(SecretString::new("hunter2")))
            .with_size(TerminalSize::new(100, 30))
            .with_keepalive(Some(Duration::from_secs(5)), 2)
            .with_host_key_policy(HostKeyPolicy::InsecureAcceptAll);

        let (transport, mut events) = server
            .connect(config)
            .await
            .expect("SSH password connection should succeed");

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
            while !String::from_utf8_lossy(&output_buf).contains("welcome-shell") {
                if let Some(SessionEvent::Output(chunk)) = events.recv().await {
                    output_buf.extend_from_slice(&chunk);
                }
            }
        })
        .await
        .expect("should receive initial welcome banner");

        transport
            .send_input(Bytes::from_static(b"hello-pty"))
            .await
            .expect("send_input");

        tokio::time::timeout(Duration::from_secs(3), async {
            while !String::from_utf8_lossy(&output_buf).contains("ECHO:hello-pty") {
                if let Some(SessionEvent::Output(chunk)) = events.recv().await {
                    output_buf.extend_from_slice(&chunk);
                }
            }
        })
        .await
        .expect("should receive echoed input");

        transport
            .resize(TerminalSize::new(132, 48))
            .await
            .expect("resize should succeed");
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert_eq!(
            *server.last_resize.lock().expect("resize lock"),
            Some((132, 48))
        );

        let uname = transport
            .exec_oneshot("uname -s")
            .await
            .expect("exec_oneshot should multiplex cleanly");
        assert_eq!(uname, "Linux\n");

        let err = transport
            .exec_oneshot("fail-cmd")
            .await
            .expect_err("non-zero exit should yield RemoteCommand");
        assert!(matches!(
            err,
            TransportError::RemoteCommand {
                exit_code: Some(42),
                ..
            }
        ));

        assert!(matches!(
            transport.open_sftp().await,
            Err(TransportError::Sftp(_))
        ));

        transport.close().await.expect("first close");
        transport.close().await.expect("idempotent second close");
        assert!(matches!(transport.close().await, Ok(())));
        assert!(matches!(
            transport.send_input(Bytes::from_static(b"x")).await,
            Err(TransportError::Closed)
        ));

        let mut saw_disconnected = false;
        while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(2), events.recv()).await {
            if matches!(
                ev,
                SessionEvent::StateChanged(ConnectionState::Disconnected { .. })
            ) {
                saw_disconnected = true;
                break;
            }
        }
        assert!(saw_disconnected, "should emit Disconnected after close");
    }

    #[tokio::test]
    async fn ed25519_public_key_auth_pem_and_file() {
        let client_key = deterministic_ed25519_key(42);
        let client_pub = client_key.public_key().clone();
        let pem = client_key
            .to_openssh(LineEnding::LF)
            .expect("encode OpenSSH private key")
            .to_string();

        let mut exec_outputs = HashMap::new();
        exec_outputs.insert("whoami".to_owned(), (0, "alice\n".to_owned()));

        let server = spawn_mock_server(MockSshServerState {
            expected_user: "alice".to_owned(),
            expected_password: None,
            accepted_pubkey: Some(client_pub),
            exec_outputs,
            last_resize: Arc::new(StdMutex::new(None)),
            open_sessions: Arc::new(AtomicU32::new(0)),
        })
        .await;

        let config = SshConfig::new("127.0.0.1", "alice")
            .with_port(server.port)
            .with_host_key_policy(HostKeyPolicy::InsecureAcceptAll)
            .with_auth(SshAuthCredentials::PrivateKeyPem {
                private_key_pem: SecretString::new(pem.clone()),
                passphrase: None,
            });
        let (transport, _events) = server
            .connect(config)
            .await
            .expect("Ed25519 PEM authentication should succeed");
        assert_eq!(
            transport.exec_oneshot("whoami").await.expect("whoami"),
            "alice\n"
        );
        transport.close().await.expect("close");

        let temp = tempfile::NamedTempFile::new().expect("temp key file");
        std::fs::write(temp.path(), pem.as_bytes()).expect("write key");

        let file_config = SshConfig::new("127.0.0.1", "alice")
            .with_port(server.port)
            .with_host_key_policy(HostKeyPolicy::InsecureAcceptAll)
            .with_auth(SshAuthCredentials::PrivateKeyFile {
                path: temp.path().to_path_buf(),
                passphrase: None,
            });
        let (file_transport, _events) = server
            .connect(file_config)
            .await
            .expect("Ed25519 key file authentication should succeed");
        assert_eq!(
            file_transport.exec_oneshot("whoami").await.expect("whoami"),
            "alice\n"
        );
        file_transport.close().await.expect("close");
    }

    #[tokio::test]
    async fn wrong_password_and_strict_host_key_rejection_fail_cleanly() {
        let server = spawn_mock_server(MockSshServerState {
            expected_user: "bob".to_owned(),
            expected_password: Some("correct-horse".to_owned()),
            accepted_pubkey: None,
            exec_outputs: HashMap::new(),
            last_resize: Arc::new(StdMutex::new(None)),
            open_sessions: Arc::new(AtomicU32::new(0)),
        })
        .await;

        let wrong_pw = SshConfig::new("127.0.0.1", "bob")
            .with_port(server.port)
            .with_host_key_policy(HostKeyPolicy::InsecureAcceptAll)
            .with_auth(SshAuthCredentials::Password(SecretString::new("wrong")));
        let err = match server.connect(wrong_pw).await {
            Ok(_) => panic!("wrong password must fail"),
            Err(err) => err,
        };
        assert!(matches!(err, TransportError::Authentication(_)));

        let strict_reject = SshConfig::new("127.0.0.1", "bob")
            .with_port(server.port)
            .with_auth(SshAuthCredentials::Password(SecretString::new(
                "correct-horse",
            )))
            .with_host_key_policy(HostKeyPolicy::Strict {
                verifier: Arc::new(RejectAllHostKeys),
            });
        let hk_err = match server.connect(strict_reject).await {
            Ok(_) => panic!("rejected host key must abort handshake"),
            Err(err) => err,
        };
        assert!(matches!(hk_err, TransportError::Connection(_)));
    }

    #[tokio::test]
    async fn auto_reconnects_after_unexpected_session_drop() {
        let mut exec_outputs = HashMap::new();
        exec_outputs.insert("ping".to_owned(), (0, "pong\n".to_owned()));

        let server = spawn_mock_server(MockSshServerState {
            expected_user: "recon".to_owned(),
            expected_password: Some("pw".to_owned()),
            accepted_pubkey: None,
            exec_outputs,
            last_resize: Arc::new(StdMutex::new(None)),
            open_sessions: Arc::new(AtomicU32::new(0)),
        })
        .await;

        let config = SshConfig::new("127.0.0.1", "recon")
            .with_port(server.port)
            .with_host_key_policy(HostKeyPolicy::InsecureAcceptAll)
            .with_auth(SshAuthCredentials::Password(SecretString::new("pw")))
            .with_reconnect(ReconnectPolicy::exponential(
                3,
                Duration::from_millis(20),
                Duration::from_millis(80),
            ));

        let (transport, mut events) = server
            .connect(config)
            .await
            .expect("initial connection should succeed");

        // Drain initial Connecting + Connected + banner.
        tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(ev) = events.recv().await {
                if matches!(ev, SessionEvent::Output(_)) {
                    break;
                }
            }
        })
        .await
        .expect("banner received");

        // Ask the mock server to drop the channel abruptly without ExitStatus/EOF
        // so the client observes an unexpected drop and runs exponential reconnect.
        transport
            .send_input(Bytes::from_static(b"__DROP__"))
            .await
            .expect("trigger unexpected drop");

        let mut saw_reconnecting = false;
        let mut saw_reconnected = false;
        tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(ev) = events.recv().await {
                match ev {
                    SessionEvent::StateChanged(ConnectionState::Reconnecting { attempt: 1 }) => {
                        saw_reconnecting = true;
                    }
                    SessionEvent::StateChanged(ConnectionState::Connected) if saw_reconnecting => {
                        saw_reconnected = true;
                        break;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("should observe Reconnecting then Connected");

        assert!(saw_reconnecting && saw_reconnected);
        assert!(server.open_sessions.load(Ordering::Acquire) >= 2);
        assert_eq!(
            transport.exec_oneshot("ping").await.expect("ping"),
            "pong\n"
        );
        transport.close().await.expect("close");
    }

    #[tokio::test]
    async fn accept_new_tofu_accepts_first_verifies_match_and_rejects_changed_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let kh_store = Arc::new(KnownHostsStore::at_path(dir.path().join("known_hosts")));

        let state = MockSshServerState {
            expected_user: "tofu".to_owned(),
            expected_password: Some("pw".to_owned()),
            accepted_pubkey: None,
            exec_outputs: HashMap::new(),
            last_resize: Arc::new(StdMutex::new(None)),
            open_sessions: Arc::new(AtomicU32::new(0)),
        };

        let server1 = spawn_mock_server_with_key_seed(state.clone(), 7).await;
        let cfg = || {
            SshConfig::new("tofu.internal", "tofu")
                .with_port(server1.port)
                .with_auth(SshAuthCredentials::Password(SecretString::new("pw")))
                .with_host_key_policy(HostKeyPolicy::AcceptNewWithStore {
                    store: Arc::clone(&kh_store),
                })
        };

        // 1. First connection: trust on first use & persist.
        let (t1, _ev1) = server1
            .connect(cfg())
            .await
            .expect("first TOFU connection should trust and succeed");
        assert_eq!(kh_store.len(), 1);
        t1.close().await.expect("close t1");

        // 2. Reconnect with same key after reloading store from disk: succeeds.
        let reloaded_store = Arc::new(KnownHostsStore::at_path(dir.path().join("known_hosts")));
        let cfg_reloaded = SshConfig::new("tofu.internal", "tofu")
            .with_port(server1.port)
            .with_auth(SshAuthCredentials::Password(SecretString::new("pw")))
            .with_host_key_policy(HostKeyPolicy::AcceptNewWithStore {
                store: Arc::clone(&reloaded_store),
            });
        let (t2, _ev2) = server1
            .connect(cfg_reloaded)
            .await
            .expect("reconnect with matching trusted key should succeed");
        t2.close().await.expect("close t2");

        // 3. Different key on same host & port: rejected as potential MITM with both fingerprints.
        let server_mitm = spawn_mock_server_with_key_seed(state, 99).await;
        let cfg_mitm = SshConfig::new("tofu.internal", "tofu")
            .with_port(server_mitm.port)
            .with_auth(SshAuthCredentials::Password(SecretString::new("pw")))
            .with_host_key_policy(HostKeyPolicy::AcceptNewWithStore {
                store: reloaded_store,
            });
        let err = match server_mitm.connect(cfg_mitm).await {
            Ok(_) => panic!("changed server host key must be rejected"),
            Err(err) => err,
        };
        let msg = err.to_string();
        assert!(
            matches!(err, TransportError::Connection(_)) && msg.contains("CHANGED"),
            "expected MITM host key change error, got: {err:?}"
        );
        assert!(msg.contains("expected fingerprint"));
        assert!(msg.contains("presented fingerprint"));
    }

    #[tokio::test]
    async fn kbd_interactive_2fa_succeeds_and_wrong_otp_rejects() {
        use std::borrow::Cow;

        #[derive(Clone)]
        struct TwoFactorServerState {
            expected_user: String,
            expected_password: String,
            expected_otp: String,
        }

        struct TwoFactorHandler {
            state: TwoFactorServerState,
            stage: u8,
        }

        impl server::Handler for TwoFactorHandler {
            type Error = russh::Error;

            async fn auth_keyboard_interactive<'a>(
                &'a mut self,
                user: &str,
                _submethods: &str,
                mut response: Option<server::Response<'a>>,
            ) -> Result<Auth, Self::Error> {
                if user != self.state.expected_user {
                    return Ok(Auth::reject());
                }
                match (self.stage, response.as_mut()) {
                    (0, None) => {
                        self.stage = 1;
                        Ok(Auth::Partial {
                            name: Cow::Borrowed("KazeTerm 2FA"),
                            instructions: Cow::Borrowed("Enter password and authenticator OTP"),
                            prompts: Cow::Owned(vec![
                                (Cow::Borrowed("Password: "), false),
                                (Cow::Borrowed("OTP code: "), true),
                            ]),
                        })
                    }
                    (1, Some(resp)) => {
                        let pw = resp.next().unwrap_or_default();
                        let otp = resp.next().unwrap_or_default();
                        if pw.as_ref() == self.state.expected_password.as_bytes()
                            && otp.as_ref() == self.state.expected_otp.as_bytes()
                        {
                            Ok(Auth::Accept)
                        } else {
                            Ok(Auth::reject())
                        }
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
                session.channel_success(channel)?;
                session.data(channel, Bytes::from_static(b"2fa-ok\r\n"))?;
                Ok(())
            }
        }

        let state = TwoFactorServerState {
            expected_user: "secops".to_owned(),
            expected_password: "first-factor".to_owned(),
            expected_otp: "654321".to_owned(),
        };
        let server_config = Arc::new(server::Config {
            inactivity_timeout: None,
            auth_rejection_time: Duration::from_millis(5),
            auth_rejection_time_initial: Some(Duration::from_millis(5)),
            keys: vec![deterministic_ed25519_key(21)],
            ..Default::default()
        });
        let factory: StreamFactory = Arc::new(move |_h, _p| {
            let server_config = Arc::clone(&server_config);
            let state = state.clone();
            Box::pin(async move {
                let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
                tokio::spawn(async move {
                    let handler = TwoFactorHandler { state, stage: 0 };
                    if let Ok(session) =
                        russh::server::run_stream(server_config, server_stream, handler).await
                    {
                        let _ = session.await;
                    }
                });
                Ok(Box::new(client_stream) as Box<dyn SshByteStream>)
            })
        });

        let ok_responder: KeyboardInteractiveResponder = Arc::new(|req| {
            Box::pin(async move {
                assert_eq!(req.prompts.len(), 2);
                Ok(vec![
                    SecretString::new("first-factor"),
                    SecretString::new("654321"),
                ])
            })
        });
        let ok_cfg = SshConfig::new("2fa.internal", "secops")
            .with_host_key_policy(HostKeyPolicy::InsecureAcceptAll)
            .with_auth(SshAuthCredentials::KeyboardInteractive {
                responder: ok_responder,
            });
        let (transport, mut events) =
            SshTransport::connect_with_stream_factory(ok_cfg, Arc::clone(&factory))
                .await
                .expect("2FA keyboard-interactive auth should succeed");

        let mut out = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), async {
            while !String::from_utf8_lossy(&out).contains("2fa-ok") {
                if let Some(SessionEvent::Output(chunk)) = events.recv().await {
                    out.extend_from_slice(&chunk);
                }
            }
        })
        .await
        .expect("should receive shell output after 2FA");
        transport.close().await.expect("close");

        let bad_responder: KeyboardInteractiveResponder = Arc::new(|_req| {
            Box::pin(async move {
                Ok(vec![
                    SecretString::new("first-factor"),
                    SecretString::new("000000"),
                ])
            })
        });
        let bad_cfg = SshConfig::new("2fa.internal", "secops")
            .with_host_key_policy(HostKeyPolicy::InsecureAcceptAll)
            .with_auth(SshAuthCredentials::KeyboardInteractive {
                responder: bad_responder,
            });
        let err = match SshTransport::connect_with_stream_factory(bad_cfg, factory).await {
            Ok(_) => panic!("wrong OTP must fail keyboard-interactive auth"),
            Err(err) => err,
        };
        assert!(matches!(err, TransportError::Authentication(_)));
    }

    #[tokio::test]
    async fn auto_reconnect_reregisters_remote_port_forwards() {
        let tcpip_forward_calls = Arc::new(AtomicU32::new(0));

        #[derive(Clone)]
        struct FwdReconnectState {
            calls: Arc<AtomicU32>,
        }

        struct FwdReconnectHandler {
            state: FwdReconnectState,
        }

        impl server::Handler for FwdReconnectHandler {
            type Error = russh::Error;

            async fn auth_password(&mut self, user: &str, pw: &str) -> Result<Auth, Self::Error> {
                if user == "fwd" && pw == "pw" {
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
                _w: u32,
                _h: u32,
                _pw: u32,
                _ph: u32,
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
                session.channel_success(channel)?;
                session.data(channel, Bytes::from_static(b"ready\r\n"))?;
                Ok(())
            }

            async fn data(
                &mut self,
                channel: ChannelId,
                data: &[u8],
                session: &mut Session,
            ) -> Result<(), Self::Error> {
                if data == b"__DROP__" {
                    session.close(channel)?;
                }
                Ok(())
            }

            async fn tcpip_forward(
                &mut self,
                _address: &str,
                port: &mut u32,
                _session: &mut Session,
            ) -> Result<bool, Self::Error> {
                self.state.calls.fetch_add(1, Ordering::AcqRel);
                if *port == 0 {
                    *port = 9000;
                }
                Ok(true)
            }
        }

        let state = FwdReconnectState {
            calls: Arc::clone(&tcpip_forward_calls),
        };
        let server_config = Arc::new(server::Config {
            inactivity_timeout: None,
            auth_rejection_time: Duration::from_millis(5),
            auth_rejection_time_initial: Some(Duration::from_millis(5)),
            keys: vec![deterministic_ed25519_key(31)],
            ..Default::default()
        });
        let factory: StreamFactory = Arc::new(move |_h, _p| {
            let server_config = Arc::clone(&server_config);
            let state = state.clone();
            Box::pin(async move {
                let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
                tokio::spawn(async move {
                    let handler = FwdReconnectHandler { state };
                    if let Ok(session) =
                        russh::server::run_stream(server_config, server_stream, handler).await
                    {
                        let _ = session.await;
                    }
                });
                Ok(Box::new(client_stream) as Box<dyn SshByteStream>)
            })
        });

        let config = SshConfig::new("127.0.0.1", "fwd")
            .with_host_key_policy(HostKeyPolicy::InsecureAcceptAll)
            .with_auth(SshAuthCredentials::Password(SecretString::new("pw")))
            .with_reconnect(ReconnectPolicy::exponential(
                3,
                Duration::from_millis(20),
                Duration::from_millis(60),
            ));
        let (transport, mut events) = SshTransport::connect_with_stream_factory(config, factory)
            .await
            .expect("connect");

        let _fwd = transport
            .start_port_forward(core_types::PortForwardRule::Remote {
                bind_address: "127.0.0.1".to_owned(),
                bind_port: 19000,
                target_host: "127.0.0.1".to_owned(),
                target_port: 8080,
            })
            .await
            .expect("start remote forward");
        assert_eq!(tcpip_forward_calls.load(Ordering::Acquire), 1);

        tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(ev) = events.recv().await {
                if matches!(ev, SessionEvent::Output(_)) {
                    break;
                }
            }
        })
        .await
        .expect("initial banner");

        transport
            .send_input(Bytes::from_static(b"__DROP__"))
            .await
            .expect("drop trigger");

        let mut saw_reconnecting = false;
        let mut saw_reconnected = false;
        tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(ev) = events.recv().await {
                match ev {
                    SessionEvent::StateChanged(ConnectionState::Reconnecting { .. }) => {
                        saw_reconnecting = true;
                    }
                    SessionEvent::StateChanged(ConnectionState::Connected) if saw_reconnecting => {
                        saw_reconnected = true;
                        break;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("reconnected");

        assert!(saw_reconnecting && saw_reconnected);
        assert!(
            tcpip_forward_calls.load(Ordering::Acquire) >= 2,
            "remote forward must be re-registered on reconnect, calls={}",
            tcpip_forward_calls.load(Ordering::Acquire)
        );
        transport.close().await.expect("close");
    }
}
