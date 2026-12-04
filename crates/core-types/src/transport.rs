//! Dyn-compatible async transport and SFTP contracts implemented by `crates/protocol`.
//!
//! Remote SFTP paths use POSIX `&str` / `String` rather than `PathBuf` to preserve `/` separators
//! on Windows clients.

use async_trait::async_trait;
use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::error::TransportResult;
use crate::session::TerminalSize;

/// POSIX file permission bits (masked to `0o7777`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FilePermissions(u32);

impl FilePermissions {
    /// Construct permissions from a raw POSIX mode, masking off file-type bits.
    pub const fn from_mode(mode: u32) -> Self {
        Self(mode & 0o7777)
    }

    /// Return the underlying masked mode (`0o7777`).
    pub const fn mode(self) -> u32 {
        self.0
    }

    /// Render the 9-character `rwxr-xr-x` symbolic representation for user, group, and other.
    /// Setuid/setgid/sticky bits are preserved in `mode()` but are not rendered here.
    pub fn to_symbolic(self) -> String {
        const BITS: [(u32, char); 9] = [
            (0o400, 'r'),
            (0o200, 'w'),
            (0o100, 'x'),
            (0o040, 'r'),
            (0o020, 'w'),
            (0o010, 'x'),
            (0o004, 'r'),
            (0o002, 'w'),
            (0o001, 'x'),
        ];
        BITS.iter()
            .map(|&(mask, ch)| if self.0 & mask != 0 { ch } else { '-' })
            .collect()
    }
}

/// Entry kind returned by SFTP directory listings and `stat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SftpFileType {
    File,
    Directory,
    Symlink,
    Other,
}

/// Metadata for a single remote filesystem entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SftpEntry {
    pub name: String,
    /// Absolute POSIX remote path.
    pub path: String,
    pub file_type: SftpFileType,
    pub size: u64,
    pub permissions: Option<FilePermissions>,
    pub modified_unix: Option<u64>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
}

/// Conflict handling policy for file transfers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferOverwritePolicy {
    #[default]
    Overwrite,
    Skip,
    Resume,
}

/// Direction of an SFTP file transfer task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferDirection {
    Upload,
    Download,
}

/// Progress snapshot used by the M4 Transfer Queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TransferProgress {
    pub transferred_bytes: u64,
    pub total_bytes: Option<u64>,
    #[serde(default)]
    pub speed_bytes_per_sec: u64,
}

impl TransferProgress {
    /// Construct a [`TransferProgress`] sample with throughput rate in bytes/sec.
    pub const fn new(
        transferred_bytes: u64,
        total_bytes: Option<u64>,
        speed_bytes_per_sec: u64,
    ) -> Self {
        Self {
            transferred_bytes,
            total_bytes,
            speed_bytes_per_sec,
        }
    }

    /// Completion ratio in `0.0..=1.0`, or `None` when total size is unknown.
    pub fn fraction(&self) -> Option<f64> {
        let total = self.total_bytes?;
        if total == 0 {
            Some(1.0)
        } else {
            Some(self.transferred_bytes.min(total) as f64 / total as f64)
        }
    }
}

/// Unified abstraction across all transport types (SSH / LocalPTY / Serial / Telnet).
/// Output and lifecycle events are delivered via a channel supplied at construction time.
#[async_trait]
pub trait SessionTransport: Send + Sync {
    async fn send_input(&self, data: Bytes) -> TransportResult<()>;
    async fn resize(&self, size: TerminalSize) -> TransportResult<()>;
    /// Multiplex an SFTP channel over the existing connection; `Ok(None)` if unsupported.
    async fn open_sftp(&self) -> TransportResult<Option<Box<dyn SftpClient>>>;
    /// Run a one-shot command on a lightweight exec channel of the same connection.
    async fn exec_oneshot(&self, cmd: &str) -> TransportResult<String>;
    async fn close(&self) -> TransportResult<()>;
}

/// Async SFTP filesystem client using POSIX path strings.
#[async_trait]
pub trait SftpClient: Send + Sync {
    async fn list_dir(&self, path: &str) -> TransportResult<Vec<SftpEntry>>;
    async fn stat(&self, path: &str) -> TransportResult<SftpEntry>;
    async fn canonicalize(&self, path: &str) -> TransportResult<String>;
    async fn read_file(&self, path: &str) -> TransportResult<Bytes>;
    async fn write_file(&self, path: &str, data: Bytes) -> TransportResult<()>;
    async fn read_chunk(&self, path: &str, offset: u64, len: usize) -> TransportResult<Bytes>;
    async fn write_chunk(
        &self,
        path: &str,
        offset: u64,
        data: Bytes,
        create_if_missing: bool,
        truncate: bool,
    ) -> TransportResult<()>;
    async fn mkdir(&self, path: &str) -> TransportResult<()>;
    async fn remove(&self, path: &str) -> TransportResult<()>;
    async fn remove_dir(&self, path: &str) -> TransportResult<()>;
    async fn rename(&self, from: &str, to: &str) -> TransportResult<()>;
    async fn chmod(&self, path: &str, permissions: FilePermissions) -> TransportResult<()>;
}

#[cfg(test)]
mod tests {
    use std::{
        future::Future,
        pin::pin,
        sync::Arc,
        task::{Context, Poll, Waker},
    };

    use super::*;
    use crate::error::TransportError;

    fn assert_send_sync<T: ?Sized + Send + Sync>() {}

    fn ready<F: Future>(fut: F) -> F::Output {
        let mut fut = pin!(fut);
        let mut cx = Context::from_waker(Waker::noop());
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(v) => v,
            Poll::Pending => panic!("mock future must complete immediately"),
        }
    }

    struct NullSftp;

    #[async_trait]
    impl SftpClient for NullSftp {
        async fn list_dir(&self, _path: &str) -> TransportResult<Vec<SftpEntry>> {
            Err(TransportError::Unsupported("null sftp"))
        }

        async fn stat(&self, _path: &str) -> TransportResult<SftpEntry> {
            Err(TransportError::Unsupported("null sftp"))
        }

        async fn canonicalize(&self, _path: &str) -> TransportResult<String> {
            Err(TransportError::Unsupported("null sftp"))
        }

        async fn read_file(&self, _path: &str) -> TransportResult<Bytes> {
            Err(TransportError::Unsupported("null sftp"))
        }

        async fn write_file(&self, _path: &str, _data: Bytes) -> TransportResult<()> {
            Err(TransportError::Unsupported("null sftp"))
        }

        async fn read_chunk(
            &self,
            _path: &str,
            _offset: u64,
            _len: usize,
        ) -> TransportResult<Bytes> {
            Err(TransportError::Unsupported("null sftp"))
        }

        async fn write_chunk(
            &self,
            _path: &str,
            _offset: u64,
            _data: Bytes,
            _create_if_missing: bool,
            _truncate: bool,
        ) -> TransportResult<()> {
            Err(TransportError::Unsupported("null sftp"))
        }

        async fn mkdir(&self, _path: &str) -> TransportResult<()> {
            Err(TransportError::Unsupported("null sftp"))
        }

        async fn remove(&self, _path: &str) -> TransportResult<()> {
            Err(TransportError::Unsupported("null sftp"))
        }

        async fn remove_dir(&self, _path: &str) -> TransportResult<()> {
            Err(TransportError::Unsupported("null sftp"))
        }

        async fn rename(&self, _from: &str, _to: &str) -> TransportResult<()> {
            Err(TransportError::Unsupported("null sftp"))
        }

        async fn chmod(&self, _path: &str, _permissions: FilePermissions) -> TransportResult<()> {
            Err(TransportError::Unsupported("null sftp"))
        }
    }

    struct EchoTransport;

    #[async_trait]
    impl SessionTransport for EchoTransport {
        async fn send_input(&self, _data: Bytes) -> TransportResult<()> {
            Ok(())
        }

        async fn resize(&self, _size: TerminalSize) -> TransportResult<()> {
            Ok(())
        }

        async fn open_sftp(&self) -> TransportResult<Option<Box<dyn SftpClient>>> {
            Ok(Some(Box::new(NullSftp)))
        }

        async fn exec_oneshot(&self, cmd: &str) -> TransportResult<String> {
            Ok(cmd.to_owned())
        }

        async fn close(&self) -> TransportResult<()> {
            Ok(())
        }
    }

    #[test]
    fn trait_objects_are_send_sync_and_dyn_compatible() {
        assert_send_sync::<Arc<dyn SessionTransport>>();
        assert_send_sync::<Box<dyn SftpClient>>();

        let t: Arc<dyn SessionTransport> = Arc::new(EchoTransport);
        assert_eq!(ready(t.exec_oneshot("uname")).expect("exec"), "uname");
        ready(t.resize(TerminalSize::new(100, 30))).expect("resize");
        let sftp = ready(t.open_sftp()).expect("open_sftp").expect("sftp");
        assert!(matches!(
            ready(sftp.stat("/")),
            Err(TransportError::Unsupported(_))
        ));
        ready(t.close()).expect("close");
    }

    #[test]
    fn file_permissions_symbolic() {
        assert_eq!(FilePermissions::from_mode(0o755).to_symbolic(), "rwxr-xr-x");
        assert_eq!(FilePermissions::from_mode(0o640).to_symbolic(), "rw-r-----");
        assert_eq!(FilePermissions::from_mode(0o104_755).mode(), 0o4755);
    }

    #[test]
    fn transfer_progress_fraction() {
        assert_eq!(TransferProgress::new(50, None, 1024).fraction(), None);
        assert_eq!(
            TransferProgress::new(50, Some(200), 1024).fraction(),
            Some(0.25)
        );
        assert_eq!(TransferProgress::new(0, Some(0), 0).fraction(), Some(1.0));
        assert_eq!(
            TransferProgress::new(300, Some(200), 0).fraction(),
            Some(1.0)
        );
    }

    #[test]
    fn sftp_entry_round_trip() {
        let entry = SftpEntry {
            name: "nginx.conf".to_owned(),
            path: "/etc/nginx/nginx.conf".to_owned(),
            file_type: SftpFileType::File,
            size: 2048,
            permissions: Some(FilePermissions::from_mode(0o644)),
            modified_unix: Some(1_700_000_000),
            uid: Some(0),
            gid: Some(0),
        };
        let json = serde_json::to_string(&entry).expect("serialize entry");
        let decoded: SftpEntry = serde_json::from_str(&json).expect("deserialize entry");
        assert_eq!(decoded, entry);
    }
}
