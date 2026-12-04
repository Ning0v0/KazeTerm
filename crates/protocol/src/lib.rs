//! [Layer 1] Depends on core-types: SSH/SFTP/LocalPTY/Serial/Telnet, ProxyJump, port forwarding, remote metrics.

pub mod forward;
pub mod jump;
pub mod known_hosts;
pub mod local_pty;
pub mod metrics;
pub mod sftp;
pub mod ssh;

pub use forward::{PortForwardHandle, PortForwardManager};
pub use jump::{JumpHopConfig, ProxyJumpChain};
pub use known_hosts::{KnownHostRecord, KnownHostsStore, default_known_hosts_path};
pub use local_pty::{LocalPtyConfig, LocalPtyTransport, SessionEventReceiver};
pub use metrics::{
    CpuCounters, CpuSample, DEFAULT_METRICS_HISTORY_CAPACITY, DEFAULT_METRICS_POLL_INTERVAL,
    DEFAULT_METRICS_POLL_TIMEOUT, METRICS_PROBE_CMD, MetricsCalculator, MetricsHistory,
    MetricsSample, RemoteMetricsConfig, RemoteMetricsMonitor, parse_metrics_probe,
};
pub use sftp::{
    RusshSftpClient, TransferOptions, TransferSummary, download_file_with_progress,
    upload_file_with_progress,
};
pub use ssh::{
    HostKeyInfo, HostKeyPolicy, HostKeyVerifier, KeyboardInteractivePrompt,
    KeyboardInteractiveRequest, KeyboardInteractiveResponder, ReconnectPolicy, SshAuthCredentials,
    SshByteStream, SshConfig, SshTransport, StreamFactory,
};

/// Architectural layer in the workspace DAG (see AGENTS.md §3).
pub const LAYER: u8 = 1;

const _: () = assert!(LAYER > core_types::LAYER);

#[cfg(test)]
mod tests {
    use std::hint::black_box;

    #[test]
    fn layer_sits_above_dependencies() {
        assert!(black_box(super::LAYER) > black_box(core_types::LAYER));
    }
}
