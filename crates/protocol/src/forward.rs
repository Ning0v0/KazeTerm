//! Multiplexed SSH port forwarding (`-L`, `-R`, `-D` RFC 1928 SOCKS5).
//!
//! All forwarded connections multiplex as SSH channels (`direct-tcpip` / `forwarded-tcpip`)
//! over the active [`russh::client::Handle`] owned by [`crate::ssh::SshTransport`].

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use core_types::{PortForwardRule, TransportError, TransportResult};
use russh::client::Handle;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, Notify, RwLock};
use tokio::task::JoinHandle;

use crate::ssh::{KazeSshClientHandler, SshByteStream, SshTransport, StreamFactory};

const SOCKS_VERSION: u8 = 0x05;
const SOCKS_AUTH_NO_AUTH: u8 = 0x00;
const SOCKS_AUTH_NO_ACCEPTABLE: u8 = 0xFF;
const SOCKS_CMD_CONNECT: u8 = 0x01;
const SOCKS_ATYP_IPV4: u8 = 0x01;
const SOCKS_ATYP_DOMAIN: u8 = 0x03;
const SOCKS_ATYP_IPV6: u8 = 0x04;

const SOCKS_REP_SUCCEEDED: u8 = 0x00;
const SOCKS_REP_GENERAL_FAILURE: u8 = 0x01;
const SOCKS_REP_CONNECTION_REFUSED: u8 = 0x05;
const SOCKS_REP_COMMAND_NOT_SUPPORTED: u8 = 0x07;
const SOCKS_REP_ADDRESS_TYPE_NOT_SUPPORTED: u8 = 0x08;

/// Target host and port requested by an RFC 1928 SOCKS5 `CONNECT` client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Socks5Target {
    pub host: String,
    pub port: u16,
}

#[derive(Clone)]
struct RemoteForwardEntry {
    id: u64,
    bind_address: String,
    effective_port: u16,
    target_host: String,
    target_port: u16,
    dialer: StreamFactory,
}

/// Thread-safe registry mapping active server-side `-R` listeners to local dial targets.
#[derive(Default)]
pub(crate) struct RemoteForwardRegistry {
    next_id: AtomicU64,
    entries: RwLock<Vec<RemoteForwardEntry>>,
}

impl RemoteForwardRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) async fn register(
        &self,
        bind_address: String,
        effective_port: u16,
        target_host: String,
        target_port: u16,
        dialer: StreamFactory,
    ) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let entry = RemoteForwardEntry {
            id,
            bind_address,
            effective_port,
            target_host,
            target_port,
            dialer,
        };
        self.entries.write().await.push(entry);
        id
    }

    pub(crate) async fn unregister(&self, id: u64) {
        self.entries.write().await.retain(|entry| entry.id != id);
    }

    pub(crate) async fn resolve(
        &self,
        connected_address: &str,
        connected_port: u32,
    ) -> Option<(String, u16, StreamFactory)> {
        let port = u16::try_from(connected_port).ok()?;
        let guard = self.entries.read().await;
        let found = guard
            .iter()
            .find(|entry| {
                entry.effective_port == port
                    && addresses_match(&entry.bind_address, connected_address)
            })
            .or_else(|| guard.iter().find(|entry| entry.effective_port == port));

        found.map(|entry| {
            (
                entry.target_host.clone(),
                entry.target_port,
                Arc::clone(&entry.dialer),
            )
        })
    }
}

fn addresses_match(configured: &str, incoming: &str) -> bool {
    if configured.eq_ignore_ascii_case(incoming) {
        return true;
    }
    if is_wildcard_bind(configured) || is_wildcard_bind(incoming) {
        return true;
    }
    is_loopback_name(configured) && is_loopback_name(incoming)
}

fn is_wildcard_bind(addr: &str) -> bool {
    matches!(addr.trim(), "" | "0.0.0.0" | "::" | "*")
}

fn is_loopback_name(addr: &str) -> bool {
    matches!(
        addr.trim().to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1"
    )
}

enum ForwardRuntime {
    LocalOrDynamic {
        stop_notify: Arc<Notify>,
        accept_task: Mutex<Option<JoinHandle<()>>>,
    },
    Remote {
        registry_id: u64,
        remote_forwards: Arc<RemoteForwardRegistry>,
        handle_slot: Arc<RwLock<Option<Arc<Handle<KazeSshClientHandler>>>>>,
        bind_address: String,
        effective_port: u16,
    },
}

struct PortForwardInner {
    rule: PortForwardRule,
    bound_addr: Option<SocketAddr>,
    remote_port: Option<u16>,
    stopped: AtomicBool,
    runtime: ForwardRuntime,
}

/// Handle controlling an active Local (`-L`), Remote (`-R`), or Dynamic SOCKS5 (`-D`) forward.
#[derive(Clone)]
pub struct PortForwardHandle {
    inner: Arc<PortForwardInner>,
}

impl std::fmt::Debug for PortForwardHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortForwardHandle")
            .field("rule", &self.inner.rule)
            .field("bound_addr", &self.inner.bound_addr)
            .field("remote_port", &self.inner.remote_port)
            .field("stopped", &self.is_stopped())
            .finish()
    }
}

impl PortForwardHandle {
    /// Original rule passed to [`SshTransport::start_port_forward`].
    pub fn rule(&self) -> &PortForwardRule {
        &self.inner.rule
    }

    /// Actual local socket address bound by `Local` or `Dynamic` listeners (useful when `bind_port == 0`).
    pub fn bound_addr(&self) -> Option<SocketAddr> {
        self.inner.bound_addr
    }

    /// Server-assigned remote listening port for `Remote` (`-R`) forwards, if applicable.
    pub fn remote_port(&self) -> Option<u16> {
        self.inner.remote_port
    }

    /// Returns `true` after [`Self::stop`] (or transport close) has stopped this forward.
    pub fn is_stopped(&self) -> bool {
        self.inner.stopped.load(Ordering::Acquire)
    }

    /// Stop accepting new forwarded connections and cancel server-side listeners cleanly (idempotent).
    pub async fn stop(&self) -> TransportResult<()> {
        if self.inner.stopped.swap(true, Ordering::AcqRel) {
            return Ok(());
        }

        match &self.inner.runtime {
            ForwardRuntime::LocalOrDynamic {
                stop_notify,
                accept_task,
            } => {
                stop_notify.notify_waiters();
                if let Some(task) = accept_task.lock().await.take() {
                    let _ = task.await;
                }
                Ok(())
            }
            ForwardRuntime::Remote {
                registry_id,
                remote_forwards,
                handle_slot,
                bind_address,
                effective_port,
            } => {
                remote_forwards.unregister(*registry_id).await;
                let maybe_handle = { handle_slot.read().await.as_ref().map(Arc::clone) };
                if let Some(handle) = maybe_handle
                    && !handle.is_closed()
                {
                    handle
                        .cancel_tcpip_forward(bind_address.clone(), u32::from(*effective_port))
                        .await
                        .map_err(|err| {
                            TransportError::Protocol(format!(
                                "failed to cancel remote port forward {bind_address}:{effective_port}: {err}"
                            ))
                        })?;
                }
                Ok(())
            }
        }
    }

    fn abort_sync(&self) {
        self.inner.stopped.store(true, Ordering::Release);
        if let ForwardRuntime::LocalOrDynamic {
            stop_notify,
            accept_task,
        } = &self.inner.runtime
        {
            stop_notify.notify_waiters();
            if let Ok(mut guard) = accept_task.try_lock()
                && let Some(task) = guard.take()
            {
                task.abort();
            }
        }
    }
}

/// Tracks active port-forwarding tunnels bound to an [`SshTransport`].
#[derive(Default)]
pub struct PortForwardManager {
    handles: Mutex<Vec<PortForwardHandle>>,
}

impl std::fmt::Debug for PortForwardManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortForwardManager").finish_non_exhaustive()
    }
}

impl PortForwardManager {
    /// Create an empty port-forward manager.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a forward handle for automatic cleanup on session close.
    pub async fn register(&self, handle: PortForwardHandle) {
        let mut guard = self.handles.lock().await;
        guard.retain(|existing| !existing.is_stopped());
        guard.push(handle);
    }

    /// Number of currently active (non-stopped) forward handles.
    pub async fn active_count(&self) -> usize {
        let mut guard = self.handles.lock().await;
        guard.retain(|existing| !existing.is_stopped());
        guard.len()
    }

    /// Stop all active port forwards gracefully (best effort, returns on completion).
    pub async fn stop_all(&self) {
        let drained = {
            let mut guard = self.handles.lock().await;
            std::mem::take(&mut *guard)
        };
        for handle in drained {
            let _ = handle.stop().await;
        }
    }

    /// Re-register active remote (`-R`) forwards on a freshly reconnected SSH handle.
    pub(crate) async fn reregister_remote_forwards(
        &self,
        new_handle: &Handle<KazeSshClientHandler>,
    ) {
        let remote_targets: Vec<(String, u16)> = {
            let mut guard = self.handles.lock().await;
            guard.retain(|existing| !existing.is_stopped());
            guard
                .iter()
                .filter_map(|handle| match &handle.inner.runtime {
                    ForwardRuntime::Remote {
                        bind_address,
                        effective_port,
                        ..
                    } => Some((bind_address.clone(), *effective_port)),
                    ForwardRuntime::LocalOrDynamic { .. } => None,
                })
                .collect()
        };

        for (bind_address, effective_port) in remote_targets {
            if let Err(err) = new_handle
                .tcpip_forward(bind_address.clone(), u32::from(effective_port))
                .await
            {
                eprintln!(
                    "warn: failed to re-register remote port forward {bind_address}:{effective_port} after SSH reconnect: {err}"
                );
            }
        }
    }

    pub(crate) fn abort_all_sync(&self) {
        if let Ok(mut guard) = self.handles.try_lock() {
            for handle in guard.drain(..) {
                handle.abort_sync();
            }
        }
    }
}

impl SshTransport {
    /// Start a multiplexed Local (`-L`), Remote (`-R`), or Dynamic SOCKS5 (`-D`) port forward
    /// on this SSH connection.
    pub async fn start_port_forward(
        &self,
        rule: PortForwardRule,
    ) -> TransportResult<PortForwardHandle> {
        if self.is_closed() {
            return Err(TransportError::Closed);
        }
        // Fail fast if the transport is not connected.
        let _ = self.active_handle().await?;

        match &rule {
            PortForwardRule::Local {
                bind_address,
                bind_port,
                target_host,
                target_port,
            } => {
                let bind_host = normalize_local_bind_host(bind_address);
                let listener = TcpListener::bind((bind_host.as_str(), *bind_port))
                    .await
                    .map_err(|err| {
                        TransportError::Connection(format!(
                            "failed to bind local forward {bind_host}:{bind_port}: {err}"
                        ))
                    })?;
                let bound_addr = listener.local_addr()?;
                let stop_notify = Arc::new(Notify::new());
                let handle_slot = self.handle_slot();
                let target_host = target_host.clone();
                let target_port = *target_port;
                let stop_notify_task = Arc::clone(&stop_notify);

                let accept_task = tokio::spawn(async move {
                    run_local_accept_loop(
                        listener,
                        stop_notify_task,
                        handle_slot,
                        target_host,
                        target_port,
                    )
                    .await;
                });

                let handle = PortForwardHandle {
                    inner: Arc::new(PortForwardInner {
                        rule,
                        bound_addr: Some(bound_addr),
                        remote_port: None,
                        stopped: AtomicBool::new(false),
                        runtime: ForwardRuntime::LocalOrDynamic {
                            stop_notify,
                            accept_task: Mutex::new(Some(accept_task)),
                        },
                    }),
                };
                self.forward_manager().register(handle.clone()).await;
                Ok(handle)
            }
            PortForwardRule::Dynamic {
                bind_address,
                bind_port,
            } => {
                let bind_host = normalize_local_bind_host(bind_address);
                let listener = TcpListener::bind((bind_host.as_str(), *bind_port))
                    .await
                    .map_err(|err| {
                        TransportError::Connection(format!(
                            "failed to bind SOCKS5 forward {bind_host}:{bind_port}: {err}"
                        ))
                    })?;
                let bound_addr = listener.local_addr()?;
                let stop_notify = Arc::new(Notify::new());
                let handle_slot = self.handle_slot();
                let stop_notify_task = Arc::clone(&stop_notify);

                let accept_task = tokio::spawn(async move {
                    run_socks5_accept_loop(listener, stop_notify_task, handle_slot).await;
                });

                let handle = PortForwardHandle {
                    inner: Arc::new(PortForwardInner {
                        rule,
                        bound_addr: Some(bound_addr),
                        remote_port: None,
                        stopped: AtomicBool::new(false),
                        runtime: ForwardRuntime::LocalOrDynamic {
                            stop_notify,
                            accept_task: Mutex::new(Some(accept_task)),
                        },
                    }),
                };
                self.forward_manager().register(handle.clone()).await;
                Ok(handle)
            }
            PortForwardRule::Remote {
                bind_address,
                bind_port,
                target_host,
                target_port,
            } => {
                self.start_remote_forward_with_dialer(
                    rule.clone(),
                    bind_address.clone(),
                    *bind_port,
                    target_host.clone(),
                    *target_port,
                    default_remote_target_dialer(),
                )
                .await
            }
        }
    }

    /// Tunnel an arbitrary bidirectional byte stream through a multiplexed `direct-tcpip`
    /// channel opened on this SSH connection.
    pub async fn relay_direct_tcpip_stream<S>(
        &self,
        stream: S,
        target_host: impl Into<String>,
        target_port: u16,
    ) -> TransportResult<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let handle = self.active_handle().await?;
        handle_local_forward_stream(
            handle,
            stream,
            target_host.into(),
            target_port,
            "127.0.0.1".to_owned(),
            0,
        )
        .await
    }

    pub(crate) async fn start_remote_forward_with_dialer(
        &self,
        rule: PortForwardRule,
        bind_address: String,
        bind_port: u16,
        target_host: String,
        target_port: u16,
        dialer: StreamFactory,
    ) -> TransportResult<PortForwardHandle> {
        let ssh_handle = self.active_handle().await?;
        let returned_port = ssh_handle
            .tcpip_forward(bind_address.clone(), u32::from(bind_port))
            .await
            .map_err(|err| {
                TransportError::Protocol(format!(
                    "SSH tcpip-forward {bind_address}:{bind_port} failed: {err}"
                ))
            })?;

        let effective_port = if returned_port == 0 {
            bind_port
        } else {
            u16::try_from(returned_port).map_err(|_| {
                TransportError::Protocol(format!(
                    "SSH server returned out-of-range forward port {returned_port}"
                ))
            })?
        };

        let remote_forwards = self.remote_forwards();
        let registry_id = remote_forwards
            .register(
                bind_address.clone(),
                effective_port,
                target_host,
                target_port,
                dialer,
            )
            .await;

        let handle = PortForwardHandle {
            inner: Arc::new(PortForwardInner {
                rule,
                bound_addr: None,
                remote_port: Some(effective_port),
                stopped: AtomicBool::new(false),
                runtime: ForwardRuntime::Remote {
                    registry_id,
                    remote_forwards,
                    handle_slot: self.handle_slot(),
                    bind_address,
                    effective_port,
                },
            }),
        };
        self.forward_manager().register(handle.clone()).await;
        Ok(handle)
    }
}

fn normalize_local_bind_host(bind_address: &str) -> String {
    let trimmed = bind_address.trim();
    if trimmed.is_empty() {
        "127.0.0.1".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn default_remote_target_dialer() -> StreamFactory {
    Arc::new(|host, port| {
        let host = host.to_owned();
        Box::pin(async move {
            let stream = TcpStream::connect((host.as_str(), port))
                .await
                .map_err(|err| {
                    TransportError::Connection(format!(
                        "remote forward dial {host}:{port} failed: {err}"
                    ))
                })?;
            let _ = stream.set_nodelay(true);
            Ok(Box::new(stream) as Box<dyn SshByteStream>)
        })
    })
}

async fn run_local_accept_loop(
    listener: TcpListener,
    stop_notify: Arc<Notify>,
    handle_slot: Arc<RwLock<Option<Arc<Handle<KazeSshClientHandler>>>>>,
    target_host: String,
    target_port: u16,
) {
    loop {
        tokio::select! {
            _ = stop_notify.notified() => break,
            accepted = listener.accept() => {
                let Ok((stream, peer_addr)) = accepted else {
                    break;
                };
                let _ = stream.set_nodelay(true);
                let maybe_handle = { handle_slot.read().await.as_ref().map(Arc::clone) };
                let Some(handle) = maybe_handle else {
                    continue;
                };
                let target_host = target_host.clone();
                tokio::spawn(async move {
                    let _ = handle_local_forward_stream(
                        handle,
                        stream,
                        target_host,
                        target_port,
                        peer_addr.ip().to_string(),
                        peer_addr.port(),
                    )
                    .await;
                });
            }
        }
    }
}

async fn run_socks5_accept_loop(
    listener: TcpListener,
    stop_notify: Arc<Notify>,
    handle_slot: Arc<RwLock<Option<Arc<Handle<KazeSshClientHandler>>>>>,
) {
    loop {
        tokio::select! {
            _ = stop_notify.notified() => break,
            accepted = listener.accept() => {
                let Ok((stream, peer_addr)) = accepted else {
                    break;
                };
                let _ = stream.set_nodelay(true);
                let maybe_handle = { handle_slot.read().await.as_ref().map(Arc::clone) };
                let Some(handle) = maybe_handle else {
                    continue;
                };
                tokio::spawn(async move {
                    let _ = handle_socks5_stream(
                        handle,
                        stream,
                        peer_addr.ip().to_string(),
                        peer_addr.port(),
                    )
                    .await;
                });
            }
        }
    }
}

pub(crate) async fn handle_local_forward_stream<S>(
    handle: Arc<Handle<KazeSshClientHandler>>,
    mut stream: S,
    target_host: String,
    target_port: u16,
    originator_addr: String,
    originator_port: u16,
) -> TransportResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let channel = handle
        .channel_open_direct_tcpip(
            target_host.clone(),
            u32::from(target_port),
            originator_addr,
            u32::from(originator_port),
        )
        .await
        .map_err(|err| {
            TransportError::Protocol(format!(
                "direct-tcpip channel to {target_host}:{target_port} failed: {err}"
            ))
        })?;

    let mut ssh_stream = channel.into_stream();
    tokio::io::copy_bidirectional(&mut stream, &mut ssh_stream).await?;
    Ok(())
}

pub(crate) async fn handle_socks5_stream<S>(
    handle: Arc<Handle<KazeSshClientHandler>>,
    mut stream: S,
    originator_addr: String,
    originator_port: u16,
) -> TransportResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let target = socks5_handshake(&mut stream).await?;
    let channel = match handle
        .channel_open_direct_tcpip(
            target.host.clone(),
            u32::from(target.port),
            originator_addr,
            u32::from(originator_port),
        )
        .await
    {
        Ok(channel) => channel,
        Err(err) => {
            let reply_code = match err {
                russh::Error::ChannelOpenFailure(_) => SOCKS_REP_CONNECTION_REFUSED,
                _ => SOCKS_REP_GENERAL_FAILURE,
            };
            let _ = send_socks5_reply(&mut stream, reply_code, None).await;
            return Err(TransportError::Protocol(format!(
                "SOCKS5 direct-tcpip to {}:{} failed: {err}",
                target.host, target.port
            )));
        }
    };

    send_socks5_reply(&mut stream, SOCKS_REP_SUCCEEDED, None).await?;
    let mut ssh_stream = channel.into_stream();
    tokio::io::copy_bidirectional(&mut stream, &mut ssh_stream).await?;
    Ok(())
}

/// Execute the RFC 1928 SOCKS5 server greeting (`NO AUTH`) and `CONNECT` request negotiation.
pub(crate) async fn socks5_handshake<S>(stream: &mut S) -> TransportResult<Socks5Target>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut greeting = [0u8; 2];
    stream.read_exact(&mut greeting).await?;
    if greeting[0] != SOCKS_VERSION {
        return Err(TransportError::Protocol(format!(
            "unsupported SOCKS version {:#04x}",
            greeting[0]
        )));
    }
    let nmethods = usize::from(greeting[1]);
    if nmethods == 0 {
        return Err(TransportError::Protocol(
            "SOCKS5 greeting offered zero authentication methods".into(),
        ));
    }

    let mut methods = vec![0u8; nmethods];
    stream.read_exact(&mut methods).await?;
    if !methods.contains(&SOCKS_AUTH_NO_AUTH) {
        let _ = stream
            .write_all(&[SOCKS_VERSION, SOCKS_AUTH_NO_ACCEPTABLE])
            .await;
        let _ = stream.flush().await;
        return Err(TransportError::Unsupported(
            "SOCKS5 client does not support NO AUTHENTICATION REQUIRED",
        ));
    }

    stream
        .write_all(&[SOCKS_VERSION, SOCKS_AUTH_NO_AUTH])
        .await?;
    stream.flush().await?;

    let mut header = [0u8; 4];
    stream.read_exact(&mut header).await?;
    if header[0] != SOCKS_VERSION {
        return Err(TransportError::Protocol(format!(
            "invalid SOCKS5 request version {:#04x}",
            header[0]
        )));
    }
    if header[2] != 0x00 {
        return Err(TransportError::Protocol(format!(
            "invalid SOCKS5 reserved byte {:#04x}",
            header[2]
        )));
    }
    if header[1] != SOCKS_CMD_CONNECT {
        let _ = send_socks5_reply(stream, SOCKS_REP_COMMAND_NOT_SUPPORTED, None).await;
        return Err(TransportError::Unsupported(
            "only SOCKS5 CONNECT command is supported",
        ));
    }

    let host = match header[3] {
        SOCKS_ATYP_IPV4 => {
            let mut octets = [0u8; 4];
            stream.read_exact(&mut octets).await?;
            Ipv4Addr::from(octets).to_string()
        }
        SOCKS_ATYP_DOMAIN => {
            let len = usize::from(stream.read_u8().await?);
            if len == 0 {
                let _ = send_socks5_reply(stream, SOCKS_REP_GENERAL_FAILURE, None).await;
                return Err(TransportError::Protocol(
                    "SOCKS5 domain name must not be empty".into(),
                ));
            }
            let mut domain = vec![0u8; len];
            stream.read_exact(&mut domain).await?;
            String::from_utf8(domain).map_err(|_| {
                TransportError::Protocol("SOCKS5 domain name is not valid UTF-8".into())
            })?
        }
        SOCKS_ATYP_IPV6 => {
            let mut octets = [0u8; 16];
            stream.read_exact(&mut octets).await?;
            Ipv6Addr::from(octets).to_string()
        }
        _ => {
            let _ = send_socks5_reply(stream, SOCKS_REP_ADDRESS_TYPE_NOT_SUPPORTED, None).await;
            return Err(TransportError::Unsupported(
                "unsupported SOCKS5 address type",
            ));
        }
    };

    let mut port_bytes = [0u8; 2];
    stream.read_exact(&mut port_bytes).await?;
    let port = u16::from_be_bytes(port_bytes);
    if port == 0 {
        let _ = send_socks5_reply(stream, SOCKS_REP_GENERAL_FAILURE, None).await;
        return Err(TransportError::Protocol(
            "SOCKS5 target port must be non-zero".into(),
        ));
    }

    Ok(Socks5Target { host, port })
}

/// Encode an RFC 1928 SOCKS5 reply packet.
pub(crate) fn encode_socks5_reply(reply_code: u8, bind_addr: Option<SocketAddr>) -> Vec<u8> {
    let mut out = Vec::with_capacity(22);
    out.push(SOCKS_VERSION);
    out.push(reply_code);
    out.push(0x00);
    match bind_addr {
        Some(SocketAddr::V4(v4)) => {
            out.push(SOCKS_ATYP_IPV4);
            out.extend_from_slice(&v4.ip().octets());
            out.extend_from_slice(&v4.port().to_be_bytes());
        }
        Some(SocketAddr::V6(v6)) => {
            out.push(SOCKS_ATYP_IPV6);
            out.extend_from_slice(&v6.ip().octets());
            out.extend_from_slice(&v6.port().to_be_bytes());
        }
        None => {
            out.push(SOCKS_ATYP_IPV4);
            out.extend_from_slice(&[0, 0, 0, 0]);
            out.extend_from_slice(&[0, 0]);
        }
    }
    out
}

async fn send_socks5_reply<S>(
    stream: &mut S,
    reply_code: u8,
    bind_addr: Option<SocketAddr>,
) -> TransportResult<()>
where
    S: AsyncWrite + Unpin,
{
    let frame = encode_socks5_reply(reply_code, bind_addr);
    stream.write_all(&frame).await?;
    stream.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use core_types::{Bytes, SecretString, SessionTransport};
    use russh::Channel;
    use russh::keys::PrivateKey;
    use russh::keys::ssh_key::private::Ed25519Keypair;
    use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session};

    use super::*;
    use crate::ssh::{HostKeyPolicy, SshAuthCredentials, SshConfig};

    fn test_ed25519_key(seed_byte: u8) -> PrivateKey {
        PrivateKey::from(Ed25519Keypair::from_seed(&[seed_byte; 32]))
    }

    #[derive(Clone, Default)]
    struct ForwardMockState {
        direct_tcpip_targets: Arc<Mutex<Vec<(String, u32)>>>,
        server_session_handles: Arc<Mutex<Vec<server::Handle>>>,
        canceled_forwards: Arc<Mutex<Vec<(String, u32)>>>,
    }

    struct ForwardMockHandler {
        state: ForwardMockState,
    }

    impl server::Handler for ForwardMockHandler {
        type Error = russh::Error;

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
            if user == "fwd" && password == "pw" {
                Ok(Auth::Accept)
            } else {
                Ok(Auth::reject())
            }
        }

        async fn channel_open_session(
            &mut self,
            _channel: Channel<Msg>,
            reply: ChannelOpenHandle,
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            self.state
                .server_session_handles
                .lock()
                .await
                .push(session.handle());
            reply.accept().await;
            Ok(())
        }

        async fn pty_request(
            &mut self,
            channel: russh::ChannelId,
            _term: &str,
            _col_width: u32,
            _row_height: u32,
            _pix_width: u32,
            _pix_height: u32,
            _modes: &[(russh::Pty, u32)],
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            session.channel_success(channel)?;
            Ok(())
        }

        async fn shell_request(
            &mut self,
            channel: russh::ChannelId,
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            session.channel_success(channel)?;
            session.data(channel, Bytes::from_static(b"ready\r\n"))?;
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
            let target = (host_to_connect.to_owned(), port_to_connect);
            self.state
                .direct_tcpip_targets
                .lock()
                .await
                .push(target.clone());
            reply.accept().await;
            tokio::spawn(async move {
                let mut stream = channel.into_stream();
                let mut buf = [0u8; 4096];
                while let Ok(n) = stream.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let mut resp = format!("TUN[{}:{}]:", target.0, target.1).into_bytes();
                    resp.extend_from_slice(&buf[..n]);
                    if stream.write_all(&resp).await.is_err() {
                        break;
                    }
                    let _ = stream.flush().await;
                }
            });
            Ok(())
        }

        async fn tcpip_forward(
            &mut self,
            _address: &str,
            port: &mut u32,
            _session: &mut Session,
        ) -> Result<bool, Self::Error> {
            if *port == 0 {
                *port = 41000;
            }
            Ok(true)
        }

        async fn cancel_tcpip_forward(
            &mut self,
            address: &str,
            port: u32,
            _session: &mut Session,
        ) -> Result<bool, Self::Error> {
            self.state
                .canceled_forwards
                .lock()
                .await
                .push((address.to_owned(), port));
            Ok(true)
        }
    }

    async fn connect_mock_ssh(
        state: ForwardMockState,
    ) -> (SshTransport, crate::SessionEventReceiver) {
        let server_config = Arc::new(server::Config {
            inactivity_timeout: None,
            auth_rejection_time: Duration::from_millis(5),
            auth_rejection_time_initial: Some(Duration::from_millis(5)),
            keys: vec![test_ed25519_key(9)],
            ..Default::default()
        });

        let factory: StreamFactory = Arc::new(move |_host, _port| {
            let server_config = Arc::clone(&server_config);
            let state = state.clone();
            Box::pin(async move {
                let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
                tokio::spawn(async move {
                    let handler = ForwardMockHandler { state };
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
            .with_auth(SshAuthCredentials::Password(SecretString::new("pw")))
            .with_host_key_policy(HostKeyPolicy::InsecureAcceptAll);

        SshTransport::connect_with_stream_factory(config, factory)
            .await
            .expect("mock ssh connect")
    }

    #[tokio::test]
    async fn socks5_parses_ipv4_domain_and_ipv6_connect_requests() {
        // 1. IPv4 CONNECT 10.1.2.3:8080
        let (mut client, mut server) = tokio::io::duplex(1024);
        let srv_task = tokio::spawn(async move { socks5_handshake(&mut server).await });
        client
            .write_all(&[0x05, 0x01, 0x00])
            .await
            .expect("greeting");
        let mut choice = [0u8; 2];
        client.read_exact(&mut choice).await.expect("method reply");
        assert_eq!(choice, [0x05, 0x00]);
        client
            .write_all(&[0x05, 0x01, 0x00, 0x01, 10, 1, 2, 3, 0x1F, 0x90])
            .await
            .expect("ipv4 req");
        let target = srv_task.await.expect("join").expect("ipv4 target");
        assert_eq!(
            target,
            Socks5Target {
                host: "10.1.2.3".to_owned(),
                port: 8080,
            }
        );

        // 2. Domain CONNECT db.internal:5432
        let (mut client, mut server) = tokio::io::duplex(1024);
        let srv_task = tokio::spawn(async move { socks5_handshake(&mut server).await });
        client
            .write_all(&[0x05, 0x02, 0x02, 0x00])
            .await
            .expect("greeting");
        client.read_exact(&mut choice).await.expect("method reply");
        assert_eq!(choice, [0x05, 0x00]);
        let mut domain_req = vec![0x05, 0x01, 0x00, 0x03, b"db.internal".len() as u8];
        domain_req.extend_from_slice(b"db.internal");
        domain_req.extend_from_slice(&5432u16.to_be_bytes());
        client.write_all(&domain_req).await.expect("domain req");
        let target = srv_task.await.expect("join").expect("domain target");
        assert_eq!(
            target,
            Socks5Target {
                host: "db.internal".to_owned(),
                port: 5432,
            }
        );

        // 3. IPv6 CONNECT [2001:db8::1]:443
        let (mut client, mut server) = tokio::io::duplex(1024);
        let srv_task = tokio::spawn(async move { socks5_handshake(&mut server).await });
        client
            .write_all(&[0x05, 0x01, 0x00])
            .await
            .expect("greeting");
        client.read_exact(&mut choice).await.expect("method reply");
        assert_eq!(choice, [0x05, 0x00]);
        let ipv6: Ipv6Addr = "2001:db8::1".parse().expect("ipv6");
        let mut v6_req = vec![0x05, 0x01, 0x00, 0x04];
        v6_req.extend_from_slice(&ipv6.octets());
        v6_req.extend_from_slice(&443u16.to_be_bytes());
        client.write_all(&v6_req).await.expect("ipv6 req");
        let target = srv_task.await.expect("join").expect("ipv6 target");
        assert_eq!(
            target,
            Socks5Target {
                host: "2001:db8::1".to_owned(),
                port: 443,
            }
        );
    }

    #[tokio::test]
    async fn socks5_rejects_unsupported_auth_method_and_commands() {
        // Unsupported auth method (username/password only = 0x02) -> server replies 0xFF
        let (mut client, mut server) = tokio::io::duplex(1024);
        let srv_task = tokio::spawn(async move { socks5_handshake(&mut server).await });
        client
            .write_all(&[0x05, 0x01, 0x02])
            .await
            .expect("greeting");
        let mut choice = [0u8; 2];
        client.read_exact(&mut choice).await.expect("method reject");
        assert_eq!(choice, [0x05, 0xFF]);
        assert!(matches!(
            srv_task.await.expect("join"),
            Err(TransportError::Unsupported(_))
        ));

        // Unsupported command BIND (0x02) -> server replies REP=0x07
        let (mut client, mut server) = tokio::io::duplex(1024);
        let srv_task = tokio::spawn(async move { socks5_handshake(&mut server).await });
        client
            .write_all(&[0x05, 0x01, 0x00])
            .await
            .expect("greeting");
        client.read_exact(&mut choice).await.expect("method reply");
        client
            .write_all(&[0x05, 0x02, 0x00, 0x01, 127, 0, 0, 1, 0, 80])
            .await
            .expect("bind req");
        let mut reply = [0u8; 10];
        client.read_exact(&mut reply).await.expect("cmd reject");
        assert_eq!(reply[1], SOCKS_REP_COMMAND_NOT_SUPPORTED);
        assert!(matches!(
            srv_task.await.expect("join"),
            Err(TransportError::Unsupported(_))
        ));

        // Unsupported ATYP (0x09) -> server replies REP=0x08
        let (mut client, mut server) = tokio::io::duplex(1024);
        let srv_task = tokio::spawn(async move { socks5_handshake(&mut server).await });
        client
            .write_all(&[0x05, 0x01, 0x00])
            .await
            .expect("greeting");
        client.read_exact(&mut choice).await.expect("method reply");
        client
            .write_all(&[0x05, 0x01, 0x00, 0x09])
            .await
            .expect("bad atyp");
        client.read_exact(&mut reply).await.expect("atyp reject");
        assert_eq!(reply[1], SOCKS_REP_ADDRESS_TYPE_NOT_SUPPORTED);
        assert!(matches!(
            srv_task.await.expect("join"),
            Err(TransportError::Unsupported(_))
        ));
    }

    #[tokio::test]
    async fn local_forward_tunnels_payload_and_reports_bound_addr() {
        let state = ForwardMockState::default();
        let (transport, _events) = connect_mock_ssh(state.clone()).await;

        let handle = transport
            .start_port_forward(PortForwardRule::Local {
                bind_address: "127.0.0.1".to_owned(),
                bind_port: 0,
                target_host: "db.internal".to_owned(),
                target_port: 5432,
            })
            .await
            .expect("start local forward");

        let bound = handle.bound_addr().expect("bound_addr for Local");
        assert_ne!(bound.port(), 0);
        assert!(handle.remote_port().is_none());

        let active_ssh = transport.active_handle().await.expect("active handle");
        let (mut client_stream, relay_stream) = tokio::io::duplex(8192);
        let relay_task = tokio::spawn(async move {
            handle_local_forward_stream(
                active_ssh,
                relay_stream,
                "db.internal".to_owned(),
                5432,
                "127.0.0.1".to_owned(),
                bound.port(),
            )
            .await
        });

        tokio::time::timeout(Duration::from_secs(3), async {
            client_stream.write_all(b"SELECT 1;").await.expect("write");
            client_stream.flush().await.expect("flush");
            let mut buf = [0u8; 64];
            let n = client_stream.read(&mut buf).await.expect("read");
            assert_eq!(&buf[..n], b"TUN[db.internal:5432]:SELECT 1;");
        })
        .await
        .expect("local forward payload round-trip");

        drop(client_stream);
        let _ = tokio::time::timeout(Duration::from_secs(2), relay_task).await;

        assert!(
            state
                .direct_tcpip_targets
                .lock()
                .await
                .contains(&("db.internal".to_owned(), 5432))
        );

        handle.stop().await.expect("first stop");
        handle.stop().await.expect("idempotent second stop");
        assert!(handle.is_stopped());
        transport.close().await.expect("close transport");
    }

    #[tokio::test]
    async fn remote_forward_relays_incoming_connection_and_cancels_on_stop() {
        let state = ForwardMockState::default();
        let (transport, _events) = connect_mock_ssh(state.clone()).await;

        let local_dialer: StreamFactory = Arc::new(|host, port| {
            let host = host.to_owned();
            Box::pin(async move {
                let (client_end, mut server_end) = tokio::io::duplex(8192);
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    while let Ok(n) = server_end.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        let mut reply = format!("LOCAL[{host}:{port}]:").into_bytes();
                        reply.extend_from_slice(&buf[..n]);
                        if server_end.write_all(&reply).await.is_err() {
                            break;
                        }
                        let _ = server_end.flush().await;
                    }
                });
                Ok(Box::new(client_end) as Box<dyn SshByteStream>)
            })
        });

        let rule = PortForwardRule::Remote {
            bind_address: "127.0.0.1".to_owned(),
            bind_port: 0,
            target_host: "localhost".to_owned(),
            target_port: 3000,
        };
        let handle = transport
            .start_remote_forward_with_dialer(
                rule,
                "127.0.0.1".to_owned(),
                0,
                "localhost".to_owned(),
                3000,
                local_dialer,
            )
            .await
            .expect("start remote forward");

        assert_eq!(handle.remote_port(), Some(41000));

        let server_session = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(h) = state.server_session_handles.lock().await.first().cloned() {
                    return h;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("server session handle ready");

        let forwarded_chan = tokio::time::timeout(
            Duration::from_secs(3),
            server_session.channel_open_forwarded_tcpip("127.0.0.1", 41000, "203.0.113.9", 55123),
        )
        .await
        .expect("forwarded-tcpip open timeout")
        .expect("forwarded-tcpip open");

        let mut forwarded_stream = forwarded_chan.into_stream();
        tokio::time::timeout(Duration::from_secs(3), async {
            forwarded_stream
                .write_all(b"GET /health")
                .await
                .expect("write forwarded");
            forwarded_stream.flush().await.expect("flush forwarded");
            let mut buf = [0u8; 64];
            let n = forwarded_stream
                .read(&mut buf)
                .await
                .expect("read forwarded");
            assert_eq!(&buf[..n], b"LOCAL[localhost:3000]:GET /health");
        })
        .await
        .expect("remote forward round-trip");
        drop(forwarded_stream);

        handle.stop().await.expect("stop remote forward");
        assert!(handle.is_stopped());
        assert_eq!(
            *state.canceled_forwards.lock().await,
            vec![("127.0.0.1".to_owned(), 41000)]
        );
        transport.close().await.expect("close transport");
    }

    #[tokio::test]
    async fn dynamic_socks5_forward_tunnels_domain_and_ipv4() {
        let state = ForwardMockState::default();
        let (transport, _events) = connect_mock_ssh(state.clone()).await;

        let handle = transport
            .start_port_forward(PortForwardRule::Dynamic {
                bind_address: "127.0.0.1".to_owned(),
                bind_port: 0,
            })
            .await
            .expect("start socks5 forward");

        let bound = handle.bound_addr().expect("bound_addr for Dynamic");
        assert_ne!(bound.port(), 0);
        assert_eq!(transport.forward_manager().active_count().await, 1);

        // Domain request through SOCKS5 -> direct-tcpip
        let active_ssh = transport.active_handle().await.expect("active handle");
        let (mut client, proxy) = tokio::io::duplex(8192);
        let relay = tokio::spawn(async move {
            handle_socks5_stream(active_ssh, proxy, "127.0.0.1".to_owned(), bound.port()).await
        });

        tokio::time::timeout(Duration::from_secs(3), async {
            client
                .write_all(&[0x05, 0x01, 0x00])
                .await
                .expect("greeting");
            let mut method_resp = [0u8; 2];
            client.read_exact(&mut method_resp).await.expect("method");
            assert_eq!(method_resp, [0x05, 0x00]);

            let mut req = vec![0x05, 0x01, 0x00, 0x03, b"api.internal".len() as u8];
            req.extend_from_slice(b"api.internal");
            req.extend_from_slice(&8443u16.to_be_bytes());
            client.write_all(&req).await.expect("connect");

            let mut conn_resp = [0u8; 10];
            client.read_exact(&mut conn_resp).await.expect("reply");
            assert_eq!(&conn_resp[..2], &[0x05, 0x00]);

            client.write_all(b"ping-socks5").await.expect("payload");
            client.flush().await.expect("flush");
            let mut buf = [0u8; 64];
            let n = client.read(&mut buf).await.expect("echo");
            assert_eq!(&buf[..n], b"TUN[api.internal:8443]:ping-socks5");
        })
        .await
        .expect("SOCKS5 domain tunnel round-trip");
        drop(client);
        let _ = tokio::time::timeout(Duration::from_secs(2), relay).await;

        // IPv4 request through SOCKS5 -> direct-tcpip
        let active_ssh = transport.active_handle().await.expect("active handle");
        let (mut client, proxy) = tokio::io::duplex(8192);
        let relay = tokio::spawn(async move {
            handle_socks5_stream(active_ssh, proxy, "127.0.0.1".to_owned(), bound.port()).await
        });
        tokio::time::timeout(Duration::from_secs(3), async {
            client
                .write_all(&[0x05, 0x01, 0x00])
                .await
                .expect("greeting");
            let mut method_resp = [0u8; 2];
            client.read_exact(&mut method_resp).await.expect("method");
            client
                .write_all(&[0x05, 0x01, 0x00, 0x01, 10, 0, 0, 42, 0x00, 0x50])
                .await
                .expect("connect v4");
            let mut conn_resp = [0u8; 10];
            client.read_exact(&mut conn_resp).await.expect("reply v4");
            assert_eq!(&conn_resp[..2], &[0x05, 0x00]);

            client.write_all(b"v4").await.expect("payload v4");
            client.flush().await.expect("flush v4");
            let mut buf = [0u8; 64];
            let n = client.read(&mut buf).await.expect("echo v4");
            assert_eq!(&buf[..n], b"TUN[10.0.0.42:80]:v4");
        })
        .await
        .expect("SOCKS5 IPv4 tunnel round-trip");
        drop(client);
        let _ = tokio::time::timeout(Duration::from_secs(2), relay).await;

        assert!(
            state
                .direct_tcpip_targets
                .lock()
                .await
                .contains(&("api.internal".to_owned(), 8443))
        );
        assert!(
            state
                .direct_tcpip_targets
                .lock()
                .await
                .contains(&("10.0.0.42".to_owned(), 80))
        );

        // SshTransport::close() automatically stops registered forwards.
        transport.close().await.expect("close transport");
        assert!(handle.is_stopped());
        assert_eq!(transport.forward_manager().active_count().await, 0);
    }
}
