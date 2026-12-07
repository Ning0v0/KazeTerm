//! [Layer 1] Depends on core-types: SSH/SFTP/LocalPTY/Serial/Telnet, ProxyJump, port forwarding, remote metrics.

pub mod forward;
pub mod jump;
pub mod known_hosts;
pub mod local_pty;
pub mod metrics;
pub mod serial;
pub mod sftp;
pub mod ssh;
pub mod telnet;
pub mod zmodem;

pub use forward::{PortForwardHandle, PortForwardManager};
pub use jump::{JumpHopConfig, ProxyJumpChain};
pub use known_hosts::{KnownHostRecord, KnownHostsStore, default_known_hosts_path};
pub use local_pty::{LocalPtyConfig, LocalPtyTransport, SessionEventReceiver};
pub use metrics::{
    CpuCounters, CpuSample, DEFAULT_METRICS_HISTORY_CAPACITY, DEFAULT_METRICS_POLL_INTERVAL,
    DEFAULT_METRICS_POLL_TIMEOUT, METRICS_PROBE_CMD, MetricsCalculator, MetricsHistory,
    MetricsSample, RemoteMetricsConfig, RemoteMetricsMonitor, parse_metrics_probe,
};
pub use serial::{
    SerialPortDescriptor, SerialTransport, list_serial_ports, validate_serial_config,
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
pub use telnet::{
    DEFAULT_TELNET_CONNECT_TIMEOUT, OPT_ECHO, OPT_NAWS, OPT_SGA, OPT_TTYPE, TELNET_DO, TELNET_DONT,
    TELNET_IAC, TELNET_SB, TELNET_SE, TELNET_WILL, TELNET_WONT, TelnetParseOutput, TelnetParser,
    TelnetTransport, encode_naws_subnegotiation, escape_telnet_data,
};
pub use zmodem::{
    CANFC32, CANFDX, CANOVIO, ChannelZmodemIo, TransportZmodemChannel, ZBIN, ZBIN32, ZCAN, ZCRCE,
    ZCRCG, ZCRCQ, ZCRCW, ZDLE, ZEOF, ZFILE, ZFIN, ZHEX, ZMODEM_CANCEL_SEQ, ZPAD, ZRINIT, ZRPOS,
    ZRQINIT, ZSKIP, ZmodemChannel, ZmodemDetectOutcome, ZmodemDetected, ZmodemDetector,
    ZmodemHeader, ZmodemProgressCallback, ZmodemReceivedFile, ZmodemSentFile, crc16_zmodem,
    crc32_zmodem, encode_subpacket, receive_zmodem, send_zmodem, zdle_decode, zdle_encode,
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
