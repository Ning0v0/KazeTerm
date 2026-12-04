//! Pure-Rust multiplexed SFTP client (`russh-sftp`) and pipelined chunked file transfers.

use std::cmp::Ordering;
use std::future::{Future, poll_fn};
use std::io::SeekFrom;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::task::Poll;
use std::time::Instant;

use core_types::{
    Bytes, FilePermissions, SftpClient, SftpEntry, SftpFileType, TransferDirection,
    TransferOverwritePolicy, TransferProgress, TransportError, TransportResult, async_trait,
};
use russh_sftp::client::Config as RusshSftpConfig;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::rawsession::{Limits, RawSftpSession};
use russh_sftp::extensions;
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags, StatusCode};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt};

const DEFAULT_READ_PACKET_LEN: usize = 64 * 1024;
const DEFAULT_WRITE_PACKET_LEN: usize = 32 * 1024;
const MAX_SAFE_WRITE_PACKET_LEN: usize = 240 * 1024;

/// Async SFTP client backed by a multiplexed `russh-sftp` session over an SSH channel stream.
pub struct RusshSftpClient {
    session: Arc<RawSftpSession>,
    max_read_packet: usize,
    max_write_packet: usize,
    supports_posix_rename: bool,
}

impl RusshSftpClient {
    /// Initialize SFTPv3 handshake and negotiate optional OpenSSH extensions over `stream`.
    pub async fn from_stream<S>(stream: S) -> TransportResult<Self>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let mut raw = RawSftpSession::new_with_config(stream, RusshSftpConfig::default());
        let version = raw.init().await.map_err(map_sftp_err)?;

        let supports_posix_rename = version
            .extensions
            .get(extensions::POSIX_RENAME)
            .is_some_and(|ver| ver == "1");

        let mut max_read_packet = DEFAULT_READ_PACKET_LEN;
        let mut max_write_packet = DEFAULT_WRITE_PACKET_LEN;

        if version
            .extensions
            .get(extensions::LIMITS)
            .is_some_and(|ver| ver == "1")
            && let Ok(ext) = raw.limits().await
        {
            let limits = Limits::from(ext);
            raw.set_limits(limits);
            if let Some(read_len) = limits.read_len {
                max_read_packet = usize::try_from(read_len)
                    .unwrap_or(DEFAULT_READ_PACKET_LEN)
                    .clamp(1024, DEFAULT_READ_PACKET_LEN);
            }
            if let Some(write_len) = limits.write_len {
                max_write_packet = usize::try_from(write_len)
                    .unwrap_or(DEFAULT_WRITE_PACKET_LEN)
                    .clamp(1024, MAX_SAFE_WRITE_PACKET_LEN);
            }
        }

        Ok(Self {
            session: Arc::new(raw),
            max_read_packet,
            max_write_packet,
            supports_posix_rename,
        })
    }

    /// Close the underlying multiplexed SFTP channel stream cleanly.
    pub fn close_session(&self) -> TransportResult<()> {
        self.session.close_session().map_err(map_sftp_err)
    }

    async fn read_handle_exact_or_eof(
        &self,
        handle: &russh_sftp::protocol::SftpHandle,
        start_offset: u64,
        max_len: usize,
    ) -> TransportResult<Vec<u8>> {
        let mut buf = Vec::with_capacity(max_len);
        let mut cursor = start_offset;
        while buf.len() < max_len {
            let remaining = max_len - buf.len();
            let ask = u32::try_from(remaining.min(self.max_read_packet)).unwrap_or(u32::MAX);
            match self.session.read(handle.clone(), cursor, ask).await {
                Ok(data) if data.data.is_empty() => break,
                Ok(data) => {
                    let received = data.data.len();
                    cursor = cursor.saturating_add(received as u64);
                    buf.extend_from_slice(&data.data);
                    if received < ask as usize {
                        // Continue until server explicitly reports EOF or `max_len` is reached.
                        continue;
                    }
                }
                Err(SftpError::Status(status)) if status.status_code == StatusCode::Eof => break,
                Err(err) => return Err(map_sftp_err(err)),
            }
        }
        Ok(buf)
    }

    async fn write_handle_slices(
        &self,
        handle: &russh_sftp::protocol::SftpHandle,
        start_offset: u64,
        data: &[u8],
    ) -> TransportResult<()> {
        let mut cursor = start_offset;
        for slice in data.chunks(self.max_write_packet) {
            self.session
                .write(handle.clone(), cursor, slice.to_vec())
                .await
                .map_err(map_sftp_err)?;
            cursor = cursor.saturating_add(slice.len() as u64);
        }
        Ok(())
    }
}

#[async_trait]
impl SftpClient for RusshSftpClient {
    async fn list_dir(&self, path: &str) -> TransportResult<Vec<SftpEntry>> {
        let handle = self
            .session
            .opendir(path)
            .await
            .map_err(map_sftp_err)?
            .handle;

        let mut entries = Vec::new();
        loop {
            match self.session.readdir(handle.clone()).await {
                Ok(name) => {
                    for file in name.files {
                        if file.filename == "." || file.filename == ".." {
                            continue;
                        }
                        let full_path = join_posix_path(path, &file.filename);
                        entries.push(entry_from_attrs(file.filename, full_path, &file.attrs));
                    }
                }
                Err(SftpError::Status(status)) if status.status_code == StatusCode::Eof => break,
                Err(err) => {
                    let _ = self.session.close(handle).await;
                    return Err(map_sftp_err(err));
                }
            }
        }

        self.session.close(handle).await.map_err(map_sftp_err)?;

        entries.sort_by(|a, b| {
            let rank = |ft: SftpFileType| match ft {
                SftpFileType::Directory => 0u8,
                SftpFileType::Symlink => 1u8,
                SftpFileType::File => 2u8,
                SftpFileType::Other => 3u8,
            };
            rank(a.file_type)
                .cmp(&rank(b.file_type))
                .then_with(|| compare_ci(&a.name, &b.name))
                .then_with(|| a.name.cmp(&b.name))
        });

        Ok(entries)
    }

    async fn stat(&self, path: &str) -> TransportResult<SftpEntry> {
        let attrs = self.session.stat(path).await.map_err(map_sftp_err)?.attrs;
        let name = path
            .rsplit('/')
            .find(|seg| !seg.is_empty())
            .unwrap_or(path)
            .to_owned();
        Ok(entry_from_attrs(name, path.to_owned(), &attrs))
    }

    async fn canonicalize(&self, path: &str) -> TransportResult<String> {
        let name = self.session.realpath(path).await.map_err(map_sftp_err)?;
        name.files
            .into_iter()
            .next()
            .map(|f| f.filename)
            .ok_or_else(|| TransportError::Sftp(format!("realpath returned no path for '{path}'")))
    }

    async fn read_file(&self, path: &str) -> TransportResult<Bytes> {
        let handle = self
            .session
            .open(path, OpenFlags::READ, FileAttributes::empty())
            .await
            .map_err(map_sftp_err)?
            .handle;

        let mut out = Vec::new();
        let mut cursor = 0u64;
        let result = loop {
            let ask = u32::try_from(self.max_read_packet).unwrap_or(64 * 1024);
            match self.session.read(handle.clone(), cursor, ask).await {
                Ok(data) if data.data.is_empty() => break Ok(()),
                Ok(data) => {
                    cursor = cursor.saturating_add(data.data.len() as u64);
                    out.extend_from_slice(&data.data);
                }
                Err(SftpError::Status(status)) if status.status_code == StatusCode::Eof => {
                    break Ok(());
                }
                Err(err) => break Err(map_sftp_err(err)),
            }
        };

        let close_res = self.session.close(handle).await.map_err(map_sftp_err);
        result?;
        close_res?;
        Ok(Bytes::from(out))
    }

    async fn write_file(&self, path: &str, data: Bytes) -> TransportResult<()> {
        let handle = self
            .session
            .open(
                path,
                OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE,
                FileAttributes::empty(),
            )
            .await
            .map_err(map_sftp_err)?
            .handle;

        let write_res = self.write_handle_slices(&handle, 0, &data).await;
        let close_res = self.session.close(handle).await.map_err(map_sftp_err);
        write_res?;
        close_res?;
        Ok(())
    }

    async fn read_chunk(&self, path: &str, offset: u64, len: usize) -> TransportResult<Bytes> {
        if len == 0 {
            return Ok(Bytes::new());
        }

        let handle = self
            .session
            .open(path, OpenFlags::READ, FileAttributes::empty())
            .await
            .map_err(map_sftp_err)?
            .handle;

        let read_res = self.read_handle_exact_or_eof(&handle, offset, len).await;
        let close_res = self.session.close(handle).await.map_err(map_sftp_err);
        let bytes = read_res?;
        close_res?;
        Ok(Bytes::from(bytes))
    }

    async fn write_chunk(
        &self,
        path: &str,
        offset: u64,
        data: Bytes,
        create_if_missing: bool,
        truncate: bool,
    ) -> TransportResult<()> {
        let mut flags = OpenFlags::WRITE;
        if create_if_missing {
            flags |= OpenFlags::CREATE;
        }
        if truncate {
            flags |= OpenFlags::TRUNCATE;
        }

        let handle = self
            .session
            .open(path, flags, FileAttributes::empty())
            .await
            .map_err(map_sftp_err)?
            .handle;

        let write_res = self.write_handle_slices(&handle, offset, &data).await;
        let close_res = self.session.close(handle).await.map_err(map_sftp_err);
        write_res?;
        close_res?;
        Ok(())
    }

    async fn mkdir(&self, path: &str) -> TransportResult<()> {
        self.session
            .mkdir(path, FileAttributes::empty())
            .await
            .map(|_| ())
            .map_err(map_sftp_err)
    }

    async fn remove(&self, path: &str) -> TransportResult<()> {
        self.session
            .remove(path)
            .await
            .map(|_| ())
            .map_err(map_sftp_err)
    }

    async fn remove_dir(&self, path: &str) -> TransportResult<()> {
        self.session
            .rmdir(path)
            .await
            .map(|_| ())
            .map_err(map_sftp_err)
    }

    async fn rename(&self, from: &str, to: &str) -> TransportResult<()> {
        if self.supports_posix_rename {
            return self
                .session
                .posix_rename(from, to)
                .await
                .map(|_| ())
                .map_err(map_sftp_err);
        }
        self.session
            .rename(from, to)
            .await
            .map(|_| ())
            .map_err(map_sftp_err)
    }

    async fn chmod(&self, path: &str, permissions: FilePermissions) -> TransportResult<()> {
        let attrs = FileAttributes {
            permissions: Some(permissions.mode()),
            ..FileAttributes::empty()
        };
        self.session
            .setstat(path, attrs)
            .await
            .map(|_| ())
            .map_err(map_sftp_err)
    }
}

/// Configuration for chunked & pipelined local <-> remote file transfers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferOptions {
    pub chunk_size: usize,
    pub max_in_flight: usize,
    pub policy: TransferOverwritePolicy,
}

impl Default for TransferOptions {
    fn default() -> Self {
        Self {
            chunk_size: 64 * 1024,
            max_in_flight: 6,
            policy: TransferOverwritePolicy::Overwrite,
        }
    }
}

impl TransferOptions {
    fn sanitized(self) -> (usize, usize, TransferOverwritePolicy) {
        (
            self.chunk_size.clamp(4 * 1024, 1024 * 1024),
            self.max_in_flight.clamp(1, 16),
            self.policy,
        )
    }
}

/// Outcome returned when [`download_file_with_progress`] or [`upload_file_with_progress`] completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferSummary {
    pub direction: TransferDirection,
    pub bytes_transferred: u64,
    pub total_bytes: u64,
    pub resumed_from: u64,
    pub skipped: bool,
}

/// Download a remote file into `local_path` using bounded concurrent chunk requests, progress
/// telemetry, resume offset support, and cooperative cancellation.
pub async fn download_file_with_progress<F>(
    client: &dyn SftpClient,
    remote_path: &str,
    local_path: &Path,
    options: TransferOptions,
    cancel: Arc<AtomicBool>,
    mut on_progress: F,
) -> TransportResult<TransferSummary>
where
    F: FnMut(TransferProgress) + Send,
{
    if cancel.load(AtomicOrdering::Acquire) {
        return Err(TransportError::Cancelled);
    }

    let (chunk_size, max_in_flight, policy) = options.sanitized();
    let remote_meta = client.stat(remote_path).await?;
    let total_bytes = remote_meta.size;

    let mut resumed_from = 0u64;
    let existing_meta = tokio::fs::metadata(local_path).await.ok();
    if let Some(meta) = &existing_meta {
        match policy {
            TransferOverwritePolicy::Skip => {
                on_progress(TransferProgress::new(meta.len(), Some(total_bytes), 0));
                return Ok(TransferSummary {
                    direction: TransferDirection::Download,
                    bytes_transferred: 0,
                    total_bytes,
                    resumed_from: meta.len(),
                    skipped: true,
                });
            }
            TransferOverwritePolicy::Resume => {
                let len = meta.len();
                if len >= total_bytes {
                    on_progress(TransferProgress::new(total_bytes, Some(total_bytes), 0));
                    return Ok(TransferSummary {
                        direction: TransferDirection::Download,
                        bytes_transferred: 0,
                        total_bytes,
                        resumed_from: len,
                        skipped: true,
                    });
                }
                resumed_from = len;
            }
            TransferOverwritePolicy::Overwrite => {}
        }
    }

    if let Some(parent) = local_path.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent).await?;
    }

    let mut local_file = if resumed_from > 0 {
        tokio::fs::OpenOptions::new()
            .write(true)
            .open(local_path)
            .await?
    } else {
        tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(local_path)
            .await?
    };

    on_progress(TransferProgress::new(resumed_from, Some(total_bytes), 0));
    if resumed_from >= total_bytes {
        local_file.flush().await?;
        return Ok(TransferSummary {
            direction: TransferDirection::Download,
            bytes_transferred: 0,
            total_bytes,
            resumed_from,
            skipped: false,
        });
    }

    let started = Instant::now();
    let mut next_offset = resumed_from;
    let mut transferred_this_run = 0u64;
    let mut in_flight: Vec<ChunkFuture<'_, (u64, TransportResult<Bytes>)>> =
        Vec::with_capacity(max_in_flight);

    loop {
        if cancel.load(AtomicOrdering::Acquire) {
            return Err(TransportError::Cancelled);
        }

        while in_flight.len() < max_in_flight && next_offset < total_bytes {
            let offset = next_offset;
            let len = ((total_bytes - offset) as usize).min(chunk_size);
            next_offset = offset.saturating_add(len as u64);
            let path_owned = remote_path.to_owned();
            in_flight.push(Box::pin(async move {
                let res = client.read_chunk(&path_owned, offset, len).await;
                (offset, res)
            }));
        }

        if in_flight.is_empty() {
            break;
        }

        let (offset, chunk_res) = poll_next_ready(&mut in_flight).await;
        if cancel.load(AtomicOrdering::Acquire) {
            return Err(TransportError::Cancelled);
        }
        let chunk = chunk_res?;
        if !chunk.is_empty() {
            local_file.seek(SeekFrom::Start(offset)).await?;
            local_file.write_all(&chunk).await?;
            transferred_this_run = transferred_this_run.saturating_add(chunk.len() as u64);
        }

        let speed = compute_speed_bps(transferred_this_run, started);
        on_progress(TransferProgress::new(
            (resumed_from + transferred_this_run).min(total_bytes),
            Some(total_bytes),
            speed,
        ));
    }

    local_file.flush().await?;
    local_file.sync_all().await?;

    Ok(TransferSummary {
        direction: TransferDirection::Download,
        bytes_transferred: transferred_this_run,
        total_bytes,
        resumed_from,
        skipped: false,
    })
}

/// Upload `local_path` to `remote_path` using bounded concurrent chunk writes, progress telemetry,
/// resume offset support, and cooperative cancellation.
pub async fn upload_file_with_progress<F>(
    client: &dyn SftpClient,
    local_path: &Path,
    remote_path: &str,
    options: TransferOptions,
    cancel: Arc<AtomicBool>,
    mut on_progress: F,
) -> TransportResult<TransferSummary>
where
    F: FnMut(TransferProgress) + Send,
{
    if cancel.load(AtomicOrdering::Acquire) {
        return Err(TransportError::Cancelled);
    }

    let (chunk_size, max_in_flight, policy) = options.sanitized();
    let local_meta = tokio::fs::metadata(local_path).await?;
    let total_bytes = local_meta.len();

    let mut resumed_from = 0u64;
    match policy {
        TransferOverwritePolicy::Overwrite => {}
        TransferOverwritePolicy::Skip | TransferOverwritePolicy::Resume => {
            match client.stat(remote_path).await {
                Ok(remote_meta) => {
                    if policy == TransferOverwritePolicy::Skip {
                        on_progress(TransferProgress::new(
                            remote_meta.size,
                            Some(total_bytes),
                            0,
                        ));
                        return Ok(TransferSummary {
                            direction: TransferDirection::Upload,
                            bytes_transferred: 0,
                            total_bytes,
                            resumed_from: remote_meta.size,
                            skipped: true,
                        });
                    }
                    if remote_meta.size >= total_bytes {
                        on_progress(TransferProgress::new(total_bytes, Some(total_bytes), 0));
                        return Ok(TransferSummary {
                            direction: TransferDirection::Upload,
                            bytes_transferred: 0,
                            total_bytes,
                            resumed_from: remote_meta.size,
                            skipped: true,
                        });
                    }
                    resumed_from = remote_meta.size;
                }
                Err(err) if is_not_found_error(&err) => {
                    resumed_from = 0;
                }
                Err(err) => return Err(err),
            }
        }
    }

    // Create/truncate destination upfront when starting at 0 so parallel chunk writes never race on TRUNCATE.
    if resumed_from == 0 {
        client.write_file(remote_path, Bytes::new()).await?;
    }

    on_progress(TransferProgress::new(resumed_from, Some(total_bytes), 0));
    if resumed_from >= total_bytes {
        return Ok(TransferSummary {
            direction: TransferDirection::Upload,
            bytes_transferred: 0,
            total_bytes,
            resumed_from,
            skipped: false,
        });
    }

    let mut local_file = tokio::fs::OpenOptions::new()
        .read(true)
        .open(local_path)
        .await?;
    local_file.seek(SeekFrom::Start(resumed_from)).await?;

    let started = Instant::now();
    let mut next_offset = resumed_from;
    let mut transferred_this_run = 0u64;
    let mut in_flight: Vec<ChunkFuture<'_, (usize, TransportResult<()>)>> =
        Vec::with_capacity(max_in_flight);

    loop {
        if cancel.load(AtomicOrdering::Acquire) {
            return Err(TransportError::Cancelled);
        }

        while in_flight.len() < max_in_flight && next_offset < total_bytes {
            let to_read = ((total_bytes - next_offset) as usize).min(chunk_size);
            let mut buf = vec![0u8; to_read];
            let mut read_total = 0usize;
            while read_total < to_read {
                let n = local_file.read(&mut buf[read_total..]).await?;
                if n == 0 {
                    break;
                }
                read_total += n;
            }
            if read_total == 0 {
                next_offset = total_bytes;
                break;
            }
            buf.truncate(read_total);

            let offset = next_offset;
            next_offset = next_offset.saturating_add(read_total as u64);
            let chunk_len = read_total;
            let data = Bytes::from(buf);
            let path_owned = remote_path.to_owned();

            in_flight.push(Box::pin(async move {
                let res = client
                    .write_chunk(&path_owned, offset, data, false, false)
                    .await;
                (chunk_len, res)
            }));
        }

        if in_flight.is_empty() {
            break;
        }

        let (chunk_len, write_res) = poll_next_ready(&mut in_flight).await;
        if cancel.load(AtomicOrdering::Acquire) {
            return Err(TransportError::Cancelled);
        }
        write_res?;

        transferred_this_run = transferred_this_run.saturating_add(chunk_len as u64);
        let speed = compute_speed_bps(transferred_this_run, started);
        on_progress(TransferProgress::new(
            (resumed_from + transferred_this_run).min(total_bytes),
            Some(total_bytes),
            speed,
        ));
    }

    Ok(TransferSummary {
        direction: TransferDirection::Upload,
        bytes_transferred: transferred_this_run,
        total_bytes,
        resumed_from,
        skipped: false,
    })
}

type ChunkFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

async fn poll_next_ready<'a, T>(futures: &mut Vec<ChunkFuture<'a, T>>) -> T {
    poll_fn(|cx| {
        for idx in 0..futures.len() {
            if let Poll::Ready(val) = futures[idx].as_mut().poll(cx) {
                let _completed = futures.swap_remove(idx);
                return Poll::Ready(val);
            }
        }
        Poll::Pending
    })
    .await
}

fn compute_speed_bps(bytes: u64, started: Instant) -> u64 {
    let secs = started.elapsed().as_secs_f64();
    if secs <= 0.000_001 {
        0
    } else {
        (bytes as f64 / secs) as u64
    }
}

fn is_not_found_error(err: &TransportError) -> bool {
    matches!(err, TransportError::Sftp(msg) if msg.contains("No such file") || msg.contains("NoSuchFile"))
}

fn map_sftp_err(err: SftpError) -> TransportError {
    match err {
        SftpError::Timeout => TransportError::Timeout,
        SftpError::Status(status) => TransportError::Sftp(format!(
            "{:?}: {}",
            status.status_code, status.error_message
        )),
        other => TransportError::Sftp(other.to_string()),
    }
}

fn join_posix_path(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{name}")
    } else if dir == "." || dir.is_empty() {
        name.to_owned()
    } else {
        format!("{}/{}", dir.trim_end_matches('/'), name)
    }
}

fn entry_from_attrs(name: String, path: String, attrs: &FileAttributes) -> SftpEntry {
    let file_type = match attrs.file_type() {
        FileType::Dir => SftpFileType::Directory,
        FileType::File => SftpFileType::File,
        FileType::Symlink => SftpFileType::Symlink,
        FileType::Other => SftpFileType::Other,
    };
    SftpEntry {
        name,
        path,
        file_type,
        size: attrs.size.unwrap_or(0),
        permissions: attrs.permissions.map(FilePermissions::from_mode),
        modified_unix: attrs.mtime.map(u64::from),
        uid: attrs.uid,
        gid: attrs.gid,
    }
}

fn compare_ci(a: &str, b: &str) -> Ordering {
    a.to_ascii_lowercase()
        .cmp(&b.to_ascii_lowercase())
        .then_with(|| a.cmp(b))
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::fs::OpenOptions;
    use std::io::{Read as _, Seek as _, Write as _};
    use std::path::PathBuf;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use core_types::{SecretString, SessionEvent, SessionTransport};
    use russh::keys::PrivateKey;
    use russh::keys::ssh_key::private::Ed25519Keypair;
    use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session};
    use russh::{Channel, ChannelId, Pty};
    use russh_sftp::protocol::{
        Attrs, Data, File as WireFile, FileAttributes, FileMode, Handle, Name, OpenFlags, Status,
        StatusCode, Version,
    };
    use russh_sftp::server::{Handler as SftpServerHandler, StatusReply};
    use tempfile::tempdir;

    use super::*;
    use crate::ssh::{
        HostKeyPolicy, SshAuthCredentials, SshByteStream, SshConfig, SshTransport, StreamFactory,
    };

    fn deterministic_key() -> PrivateKey {
        PrivateKey::from(Ed25519Keypair::from_seed(&[33u8; 32]))
    }

    struct OpenDirState {
        entries: Vec<(String, FileAttributes)>,
        sent: bool,
    }

    struct TempDirSftpServer {
        root: PathBuf,
        next_handle: u64,
        open_files: HashMap<Vec<u8>, PathBuf>,
        open_dirs: HashMap<Vec<u8>, OpenDirState>,
    }

    impl TempDirSftpServer {
        fn new(root: PathBuf) -> Self {
            Self {
                root,
                next_handle: 1,
                open_files: HashMap::new(),
                open_dirs: HashMap::new(),
            }
        }

        fn alloc_handle(&mut self) -> Vec<u8> {
            let id = self.next_handle;
            self.next_handle += 1;
            id.to_le_bytes().to_vec()
        }

        fn resolve(&self, raw: &str) -> PathBuf {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed == "." || trimmed == "/" {
                return self.root.clone();
            }
            let rel = trimmed.trim_start_matches('/');
            let mut out = self.root.clone();
            for comp in rel.split('/').filter(|s| !s.is_empty() && *s != ".") {
                if comp == ".." {
                    out.pop();
                } else {
                    out.push(comp);
                }
            }
            out
        }

        fn to_posix_virtual(&self, path: &Path) -> String {
            let Ok(rel) = path.strip_prefix(&self.root) else {
                return "/".to_owned();
            };
            let joined = rel
                .components()
                .filter_map(|c| c.as_os_str().to_str())
                .collect::<Vec<_>>()
                .join("/");
            if joined.is_empty() {
                "/".to_owned()
            } else {
                format!("/{joined}")
            }
        }

        fn attrs_for(meta: &std::fs::Metadata) -> FileAttributes {
            let mut attrs = FileAttributes::from(meta);
            if meta.is_dir() {
                attrs.set_type(FileMode::DIR);
            } else if meta.is_file() {
                attrs.set_type(FileMode::REG);
            }
            if attrs.mtime.is_none() {
                attrs.mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as u32);
            }
            attrs
        }

        fn ok_status(id: u32) -> Status {
            Status {
                id,
                status_code: StatusCode::Ok,
                error_message: "Ok".to_owned(),
                language_tag: "en-US".to_owned(),
            }
        }
    }

    impl SftpServerHandler for TempDirSftpServer {
        type Error = StatusReply;

        fn unimplemented(&self) -> Self::Error {
            StatusReply::new(StatusCode::OpUnsupported)
        }

        async fn init(
            &mut self,
            _version: u32,
            _extensions: HashMap<String, String>,
        ) -> Result<Version, Self::Error> {
            Ok(Version::new())
        }

        async fn open(
            &mut self,
            id: u32,
            filename: String,
            pflags: OpenFlags,
            _attrs: FileAttributes,
        ) -> Result<Handle, Self::Error> {
            let path = self.resolve(&filename);
            let mut opts = OpenOptions::new();
            let wants_write = pflags.contains(OpenFlags::WRITE)
                || pflags.contains(OpenFlags::CREATE)
                || pflags.contains(OpenFlags::TRUNCATE)
                || pflags.contains(OpenFlags::APPEND);
            opts.read(pflags.contains(OpenFlags::READ) || !wants_write);
            opts.write(wants_write);
            opts.create(pflags.contains(OpenFlags::CREATE));
            opts.truncate(pflags.contains(OpenFlags::TRUNCATE));
            opts.append(pflags.contains(OpenFlags::APPEND));

            let _file = opts.open(&path).map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    StatusReply::new(StatusCode::NoSuchFile).with_message(err.to_string())
                } else {
                    StatusReply::new(StatusCode::Failure).with_message(err.to_string())
                }
            })?;

            let handle_bytes = self.alloc_handle();
            self.open_files.insert(handle_bytes.clone(), path);
            Ok(Handle {
                id,
                handle: handle_bytes.into(),
            })
        }

        async fn close(
            &mut self,
            id: u32,
            handle: russh_sftp::protocol::SftpHandle,
        ) -> Result<Status, Self::Error> {
            let bytes = handle.into_bytes();
            self.open_files.remove(&bytes);
            self.open_dirs.remove(&bytes);
            Ok(Self::ok_status(id))
        }

        async fn read(
            &mut self,
            id: u32,
            handle: russh_sftp::protocol::SftpHandle,
            offset: u64,
            len: u32,
        ) -> Result<Data, Self::Error> {
            let path = self
                .open_files
                .get(handle.as_bytes())
                .cloned()
                .ok_or_else(|| StatusReply::new(StatusCode::Failure))?;
            let mut file = OpenOptions::new()
                .read(true)
                .open(&path)
                .map_err(|_| StatusReply::new(StatusCode::NoSuchFile))?;
            let file_len = file
                .metadata()
                .map_err(|_| StatusReply::new(StatusCode::Failure))?
                .len();
            if offset >= file_len {
                return Err(StatusReply::new(StatusCode::Eof));
            }
            file.seek(SeekFrom::Start(offset))
                .map_err(|_| StatusReply::new(StatusCode::Failure))?;
            let mut buf = vec![0u8; (len as usize).min((file_len - offset) as usize)];
            file.read_exact(&mut buf)
                .map_err(|_| StatusReply::new(StatusCode::Failure))?;
            Ok(Data { id, data: buf })
        }

        async fn write(
            &mut self,
            id: u32,
            handle: russh_sftp::protocol::SftpHandle,
            offset: u64,
            data: Vec<u8>,
        ) -> Result<Status, Self::Error> {
            let path = self
                .open_files
                .get(handle.as_bytes())
                .cloned()
                .ok_or_else(|| StatusReply::new(StatusCode::Failure))?;
            let mut file = OpenOptions::new()
                .write(true)
                .open(&path)
                .map_err(|_| StatusReply::new(StatusCode::Failure))?;
            file.seek(SeekFrom::Start(offset))
                .map_err(|_| StatusReply::new(StatusCode::Failure))?;
            file.write_all(&data)
                .map_err(|_| StatusReply::new(StatusCode::Failure))?;
            Ok(Self::ok_status(id))
        }

        async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
            self.stat(id, path).await
        }

        async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
            let resolved = self.resolve(&path);
            let meta = std::fs::metadata(&resolved).map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    StatusReply::new(StatusCode::NoSuchFile)
                } else {
                    StatusReply::new(StatusCode::Failure).with_message(err.to_string())
                }
            })?;
            Ok(Attrs {
                id,
                attrs: Self::attrs_for(&meta),
            })
        }

        async fn setstat(
            &mut self,
            id: u32,
            path: String,
            attrs: FileAttributes,
        ) -> Result<Status, Self::Error> {
            let resolved = self.resolve(&path);
            #[cfg(unix)]
            if let Some(mode) = attrs.permissions {
                use std::os::unix::fs::PermissionsExt;
                let perms = std::fs::Permissions::from_mode(mode & 0o7777);
                std::fs::set_permissions(&resolved, perms).map_err(|err| {
                    StatusReply::new(StatusCode::Failure).with_message(err.to_string())
                })?;
            }
            let _ = (&resolved, &attrs, UNIX_EPOCH, SystemTime::now());
            Ok(Self::ok_status(id))
        }

        async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
            let resolved = self.resolve(&path);
            let read_dir = std::fs::read_dir(&resolved)
                .map_err(|_| StatusReply::new(StatusCode::NoSuchFile))?;
            let mut list = vec![
                (
                    ".".to_owned(),
                    Self::attrs_for(&std::fs::metadata(&resolved).unwrap()),
                ),
                ("..".to_owned(), FileAttributes::dummy()),
            ];
            for item in read_dir.flatten() {
                if let Ok(meta) = item.metadata() {
                    list.push((
                        item.file_name().to_string_lossy().into_owned(),
                        Self::attrs_for(&meta),
                    ));
                }
            }
            let handle_bytes = self.alloc_handle();
            self.open_dirs.insert(
                handle_bytes.clone(),
                OpenDirState {
                    entries: list,
                    sent: false,
                },
            );
            Ok(Handle {
                id,
                handle: handle_bytes.into(),
            })
        }

        async fn readdir(
            &mut self,
            id: u32,
            handle: russh_sftp::protocol::SftpHandle,
        ) -> Result<Name, Self::Error> {
            let entry = self
                .open_dirs
                .get_mut(handle.as_bytes())
                .ok_or_else(|| StatusReply::new(StatusCode::Failure))?;
            if entry.sent {
                return Err(StatusReply::new(StatusCode::Eof));
            }
            entry.sent = true;
            let files = entry
                .entries
                .iter()
                .map(|(name, attrs)| WireFile::new(name.clone(), attrs.clone()))
                .collect();
            Ok(Name { id, files })
        }

        async fn remove(&mut self, id: u32, filename: String) -> Result<Status, Self::Error> {
            let resolved = self.resolve(&filename);
            std::fs::remove_file(&resolved)
                .map_err(|_| StatusReply::new(StatusCode::NoSuchFile))?;
            Ok(Self::ok_status(id))
        }

        async fn mkdir(
            &mut self,
            id: u32,
            path: String,
            _attrs: FileAttributes,
        ) -> Result<Status, Self::Error> {
            let resolved = self.resolve(&path);
            std::fs::create_dir(&resolved).map_err(|err| {
                StatusReply::new(StatusCode::Failure).with_message(err.to_string())
            })?;
            Ok(Self::ok_status(id))
        }

        async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, Self::Error> {
            let resolved = self.resolve(&path);
            std::fs::remove_dir(&resolved).map_err(|err| {
                StatusReply::new(StatusCode::Failure).with_message(err.to_string())
            })?;
            Ok(Self::ok_status(id))
        }

        async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
            let resolved = self.resolve(&path);
            let posix = self.to_posix_virtual(&resolved);
            Ok(Name {
                id,
                files: vec![WireFile::dummy(posix)],
            })
        }

        async fn rename(
            &mut self,
            id: u32,
            oldpath: String,
            newpath: String,
        ) -> Result<Status, Self::Error> {
            let from = self.resolve(&oldpath);
            let to = self.resolve(&newpath);
            std::fs::rename(&from, &to).map_err(|err| {
                StatusReply::new(StatusCode::Failure).with_message(err.to_string())
            })?;
            Ok(Self::ok_status(id))
        }
    }

    struct MockSshWithSftpHandler {
        sftp_root: PathBuf,
        auth_count: Arc<AtomicUsize>,
        channels: Arc<StdMutex<HashMap<ChannelId, Channel<Msg>>>>,
        shell_channels: HashSet<ChannelId>,
    }

    impl server::Handler for MockSshWithSftpHandler {
        type Error = russh::Error;

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
            if user == "tester" && password == "sftp-secret" {
                self.auth_count.fetch_add(1, AtomicOrdering::SeqCst);
                Ok(Auth::Accept)
            } else {
                Ok(Auth::reject())
            }
        }

        async fn channel_open_session(
            &mut self,
            channel: Channel<Msg>,
            reply: ChannelOpenHandle,
            _session: &mut Session,
        ) -> Result<(), Self::Error> {
            self.channels
                .lock()
                .expect("channels lock")
                .insert(channel.id(), channel);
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
            session.data(channel, Bytes::from_static(b"ssh-shell-ready\r\n"))?;
            Ok(())
        }

        async fn subsystem_request(
            &mut self,
            channel_id: ChannelId,
            name: &str,
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            if name == "sftp"
                && let Some(channel) = self
                    .channels
                    .lock()
                    .expect("channels lock")
                    .remove(&channel_id)
            {
                session.channel_success(channel_id)?;
                let handler = TempDirSftpServer::new(self.sftp_root.clone());
                tokio::spawn(async move {
                    let _ = russh_sftp::server::run(channel.into_stream(), handler).await;
                });
                return Ok(());
            }
            session.channel_failure(channel_id)?;
            Ok(())
        }

        async fn data(
            &mut self,
            channel: ChannelId,
            data: &[u8],
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            if self.shell_channels.contains(&channel) {
                let mut echoed = b"ECHO:".to_vec();
                echoed.extend_from_slice(data);
                session.data(channel, Bytes::from(echoed))?;
            }
            Ok(())
        }
    }

    fn spawn_sftp_ssh_factory(sftp_root: PathBuf, auth_count: Arc<AtomicUsize>) -> StreamFactory {
        Arc::new(move |_host, _port| {
            let sftp_root = sftp_root.clone();
            let auth_count = Arc::clone(&auth_count);
            Box::pin(async move {
                let (client_stream, server_stream) = tokio::io::duplex(256 * 1024);
                let cfg = Arc::new(server::Config {
                    inactivity_timeout: None,
                    auth_rejection_time: Duration::from_millis(5),
                    auth_rejection_time_initial: Some(Duration::from_millis(5)),
                    keys: vec![deterministic_key()],
                    ..Default::default()
                });
                let handler = MockSshWithSftpHandler {
                    sftp_root,
                    auth_count,
                    channels: Arc::new(StdMutex::new(HashMap::new())),
                    shell_channels: HashSet::new(),
                };
                tokio::spawn(async move {
                    if let Ok(session) =
                        russh::server::run_stream(cfg, server_stream, handler).await
                    {
                        let _ = session.await;
                    }
                });
                Ok(Box::new(client_stream) as Box<dyn SshByteStream>)
            })
        })
    }

    async fn connect_mock_ssh(
        sftp_root: PathBuf,
        auth_count: Arc<AtomicUsize>,
    ) -> (SshTransport, crate::SessionEventReceiver) {
        let mut cfg = SshConfig::new("sftp.mock.internal", "tester");
        cfg.auth = SshAuthCredentials::Password(SecretString::new("sftp-secret"));
        cfg.host_key_policy = HostKeyPolicy::InsecureAcceptAll;
        cfg.keepalive_interval = None;
        SshTransport::connect_with_stream_factory(
            cfg,
            spawn_sftp_ssh_factory(sftp_root, auth_count),
        )
        .await
        .expect("connect mock ssh+sftp")
    }

    #[tokio::test]
    async fn multiplexed_open_sftp_reuses_single_auth_and_runs_full_crud() {
        let remote_dir = tempdir().expect("remote dir");
        let auth_count = Arc::new(AtomicUsize::new(0));
        let (transport, mut events) =
            connect_mock_ssh(remote_dir.path().to_path_buf(), Arc::clone(&auth_count)).await;

        assert_eq!(auth_count.load(AtomicOrdering::SeqCst), 1);

        let sftp = tokio::time::timeout(Duration::from_secs(5), transport.open_sftp())
            .await
            .expect("open_sftp timeout")
            .expect("open_sftp result")
            .expect("sftp subsystem present");

        // Opening multiplexed SFTP channel MUST NOT trigger a second authentication!
        assert_eq!(auth_count.load(AtomicOrdering::SeqCst), 1);

        // Canonicalize & directory CRUD
        assert_eq!(sftp.canonicalize(".").await.expect("canonicalize"), "/");
        sftp.mkdir("/workspace").await.expect("mkdir");
        sftp.write_file(
            "/workspace/hello.txt",
            Bytes::from_static(b"hello kaze sftp"),
        )
        .await
        .expect("write_file");

        let stat = sftp.stat("/workspace/hello.txt").await.expect("stat");
        assert_eq!(stat.file_type, SftpFileType::File);
        assert_eq!(stat.size, 15);

        let entries = sftp.list_dir("/workspace").await.expect("list_dir");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "hello.txt");
        assert_eq!(entries[0].path, "/workspace/hello.txt");

        sftp.chmod("/workspace/hello.txt", FilePermissions::from_mode(0o640))
            .await
            .expect("chmod");
        #[cfg(unix)]
        {
            let restat = sftp.stat("/workspace/hello.txt").await.expect("restat");
            assert_eq!(restat.permissions.map(|p| p.mode()), Some(0o640));
        }

        sftp.rename("/workspace/hello.txt", "/workspace/renamed.txt")
            .await
            .expect("rename");
        assert_eq!(
            sftp.read_file("/workspace/renamed.txt")
                .await
                .expect("read_file"),
            Bytes::from_static(b"hello kaze sftp")
        );

        sftp.remove("/workspace/renamed.txt").await.expect("remove");
        sftp.remove_dir("/workspace").await.expect("remove_dir");

        // Verify shell PTY remained live throughout without extra auth
        transport
            .send_input(Bytes::from_static(b"ping-pty\n"))
            .await
            .expect("send_input");
        let mut echoed = String::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !echoed.contains("ECHO:ping-pty") {
            if let Ok(Some(SessionEvent::Output(bytes))) =
                tokio::time::timeout(Duration::from_millis(500), events.recv()).await
            {
                echoed.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
        assert!(echoed.contains("ECHO:ping-pty"));
        assert_eq!(auth_count.load(AtomicOrdering::SeqCst), 1);

        transport.close().await.expect("close");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn chunked_4mib_upload_download_resume_cancel_and_concurrent_pty() {
        let remote_dir = tempdir().expect("remote dir");
        let local_dir = tempdir().expect("local dir");
        let auth_count = Arc::new(AtomicUsize::new(0));
        let (transport, mut events) =
            connect_mock_ssh(remote_dir.path().to_path_buf(), Arc::clone(&auth_count)).await;

        let sftp = tokio::time::timeout(Duration::from_secs(5), transport.open_sftp())
            .await
            .expect("open_sftp timeout")
            .expect("open_sftp")
            .expect("Some(sftp)");

        // Generate deterministic 4 MiB payload
        const SIZE: usize = 4 * 1024 * 1024;
        let payload: Vec<u8> = (0..SIZE)
            .map(|i| (i.wrapping_mul(31) ^ (i >> 8)) as u8)
            .collect();
        let src_path = local_dir.path().join("upload_4mib.bin");
        std::fs::write(&src_path, &payload).expect("write src");

        // Upload 4 MiB in parallel with interactive PTY traffic
        let cancel_none = Arc::new(AtomicBool::new(false));
        let mut up_progress = Vec::new();
        let opts = TransferOptions {
            chunk_size: 64 * 1024,
            max_in_flight: 6,
            policy: TransferOverwritePolicy::Overwrite,
        };

        let (_, up_res) = tokio::join!(
            transport.send_input(Bytes::from_static(b"concurrent-pty-ok\n")),
            upload_file_with_progress(
                sftp.as_ref(),
                &src_path,
                "/remote_4mib.bin",
                opts,
                Arc::clone(&cancel_none),
                |p| up_progress.push(p),
            )
        );
        let up_summary = up_res.expect("upload 4MiB");
        assert_eq!(up_summary.bytes_transferred, SIZE as u64);
        assert_eq!(up_summary.resumed_from, 0);
        assert!(!up_summary.skipped);
        assert_eq!(
            up_progress.last().map(|p| p.transferred_bytes),
            Some(SIZE as u64)
        );

        let mut pty_text = String::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !pty_text.contains("ECHO:concurrent-pty-ok") {
            if let Ok(Some(SessionEvent::Output(b))) =
                tokio::time::timeout(Duration::from_millis(500), events.recv()).await
            {
                pty_text.push_str(&String::from_utf8_lossy(&b));
            }
        }
        assert!(pty_text.contains("ECHO:concurrent-pty-ok"));

        // Partial download + Resume from half-written local file
        let dst_path = local_dir.path().join("download_4mib.bin");
        let half = SIZE / 2;
        std::fs::write(&dst_path, &payload[..half]).expect("write half local file");

        let mut dl_progress = Vec::new();
        let dl_summary = download_file_with_progress(
            sftp.as_ref(),
            "/remote_4mib.bin",
            &dst_path,
            TransferOptions {
                chunk_size: 64 * 1024,
                max_in_flight: 6,
                policy: TransferOverwritePolicy::Resume,
            },
            Arc::clone(&cancel_none),
            |p| dl_progress.push(p),
        )
        .await
        .expect("resume download");
        assert_eq!(dl_summary.resumed_from, half as u64);
        assert_eq!(dl_summary.bytes_transferred, (SIZE - half) as u64);
        assert!(!dl_summary.skipped);
        assert_eq!(std::fs::read(&dst_path).expect("read dst"), payload);

        // Skip when already present & complete
        let skip_summary = download_file_with_progress(
            sftp.as_ref(),
            "/remote_4mib.bin",
            &dst_path,
            TransferOptions {
                policy: TransferOverwritePolicy::Skip,
                ..opts
            },
            Arc::clone(&cancel_none),
            |_| {},
        )
        .await
        .expect("skip download");
        assert!(skip_summary.skipped);

        // Resume upload from 1 MiB partial remote file
        let quarter = SIZE / 4;
        std::fs::write(
            remote_dir.path().join("resumed_up.bin"),
            &payload[..quarter],
        )
        .expect("write quarter remote");
        let resume_up = upload_file_with_progress(
            sftp.as_ref(),
            &src_path,
            "/resumed_up.bin",
            TransferOptions {
                policy: TransferOverwritePolicy::Resume,
                ..opts
            },
            Arc::clone(&cancel_none),
            |_| {},
        )
        .await
        .expect("resume upload");
        assert_eq!(resume_up.resumed_from, quarter as u64);
        assert_eq!(resume_up.bytes_transferred, (SIZE - quarter) as u64);
        assert_eq!(
            std::fs::read(remote_dir.path().join("resumed_up.bin")).expect("read remote resumed"),
            payload
        );

        // Mid-transfer cooperative cancellation leaves SFTP session healthy
        let cancel_mid = Arc::new(AtomicBool::new(false));
        let cancel_trigger = Arc::clone(&cancel_mid);
        let cancel_path = local_dir.path().join("cancelled.bin");
        let cancel_res = download_file_with_progress(
            sftp.as_ref(),
            "/remote_4mib.bin",
            &cancel_path,
            TransferOptions {
                chunk_size: 32 * 1024,
                max_in_flight: 1,
                policy: TransferOverwritePolicy::Overwrite,
            },
            cancel_mid,
            move |p| {
                if p.transferred_bytes > 0 {
                    cancel_trigger.store(true, AtomicOrdering::Release);
                }
            },
        )
        .await;
        assert!(matches!(cancel_res, Err(TransportError::Cancelled)));

        // Subsequent SFTP metadata query still succeeds cleanly on the same multiplexed channel
        let after_cancel_stat = sftp
            .stat("/remote_4mib.bin")
            .await
            .expect("stat after cancel");
        assert_eq!(after_cancel_stat.size, SIZE as u64);
        assert_eq!(auth_count.load(AtomicOrdering::SeqCst), 1);

        transport.close().await.expect("close");
    }
}
