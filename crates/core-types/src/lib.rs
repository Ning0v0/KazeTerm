//! [Layer 0] Shared data types, IDs, config, event enums, errors (zero I/O or UI deps).
//!
//! This crate must stay runtime-free: no tokio, russh, redb, gpui, or any C-backed crate.

pub mod error;
pub mod event;
pub mod secret;
pub mod session;
pub mod transport;

pub use error::{CoreError, CoreResult, TransportError, TransportResult, VaultError, VaultResult};
pub use event::{PromptMarkKind, RemoteMetrics, SessionEvent};
pub use secret::{ExpectResponse, SecretString};
pub use session::{
    AuthMethod, COMMON_SERIAL_BAUD_RATES, ConnectionState, DEFAULT_SERIAL_BAUD_RATE,
    DEFAULT_TELNET_PORT, DEFAULT_TELNET_TERM_TYPE, ExpectRule, PortForwardRule, ProtocolKind,
    RecordingFormat, RecordingMetadata, RecordingStatus, SerialConfig, SerialDataBits,
    SerialFlowControl, SerialParity, SerialStopBits, SessionId, SessionProfile, TabColor,
    TelnetConfig, TerminalSize, ZmodemDirection, ZmodemProgress, ZmodemState, new_session_id,
};
pub use transport::{
    FilePermissions, SessionTransport, SftpClient, SftpEntry, SftpFileType, TransferDirection,
    TransferOverwritePolicy, TransferProgress,
};

/// Re-exported so implementors use the exact macro / byte-buffer versions of this contract.
pub use async_trait::async_trait;
pub use bytes::Bytes;

/// Architectural layer in the workspace DAG (see AGENTS.md §3).
pub const LAYER: u8 = 0;

#[cfg(test)]
mod tests {
    use std::hint::black_box;

    #[test]
    fn layer_is_zero() {
        assert_eq!(black_box(super::LAYER), 0);
    }
}
