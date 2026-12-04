//! Strongly-typed error enums shared across layers. Messages must never contain secrets.

use thiserror::Error;

/// Errors raised by session transports (SSH / LocalPTY / Serial / Telnet) and SFTP clients.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum TransportError {
    #[error("connection failed: {0}")]
    Connection(String),
    /// Authentication was rejected. The message must not include credentials.
    #[error("authentication failed: {0}")]
    Authentication(String),
    #[error("transport channel closed")]
    Closed,
    #[error("operation timed out")]
    Timeout,
    #[error("operation cancelled")]
    Cancelled,
    #[error("operation not supported: {0}")]
    Unsupported(&'static str),
    #[error("remote command failed (exit code {exit_code:?}): {message}")]
    RemoteCommand {
        exit_code: Option<i32>,
        message: String,
    },
    #[error("SFTP error: {0}")]
    Sftp(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Errors raised by the encrypted vault.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum VaultError {
    #[error("vault is locked")]
    Locked,
    #[error("vault is not initialized")]
    NotInitialized,
    #[error("vault is already initialized")]
    AlreadyInitialized,
    #[error("invalid master password")]
    InvalidMasterPassword,
    #[error("entry not found: {0}")]
    NotFound(String),
    /// Deliberately carries no detail, so crypto internals don't leak.
    #[error("cryptographic operation failed")]
    Crypto,
    #[error("storage error: {0}")]
    Storage(String),
    #[error("data corruption detected: {0}")]
    Corrupted(String),
    #[error("import failed: {0}")]
    Import(String),
}

/// Top-level error aggregating all layer errors.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CoreError {
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error(transparent)]
    Vault(#[from] VaultError),
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
    #[error("serialization error: {0}")]
    Serialization(String),
}

pub type TransportResult<T> = Result<T, TransportError>;
pub type VaultResult<T> = Result<T, VaultError>;
pub type CoreResult<T> = Result<T, CoreError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_wrapping_and_crypto_display() {
        assert_eq!(
            CoreError::from(TransportError::Timeout).to_string(),
            "operation timed out"
        );
        assert!(matches!(
            CoreError::from(VaultError::Locked),
            CoreError::Vault(VaultError::Locked)
        ));
        assert_eq!(
            VaultError::Crypto.to_string(),
            "cryptographic operation failed"
        );
    }
}
