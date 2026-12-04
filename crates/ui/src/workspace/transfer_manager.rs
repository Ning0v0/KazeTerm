//! Concurrent async multi-job SFTP upload/download queue with progress & cancellation.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use core_types::{
    SessionId, SftpClient, TransferDirection, TransferOverwritePolicy, TransferProgress,
    TransportError,
};
use gpui_kit::Global;
use protocol::{TransferOptions, download_file_with_progress, upload_file_with_progress};
use tokio::sync::{Notify, Semaphore};
use uuid::Uuid;

use crate::terminal_view::tokio_handle;

/// Default bounded concurrent SFTP file transfers running simultaneously.
pub const DEFAULT_MAX_CONCURRENT_TRANSFERS: usize = 3;

/// GPUI global sharing the workspace [`TransferManager`] across `SftpExplorerPanel`,
/// `TransferQueuePanel`, and status bar telemetry.
pub(crate) struct WorkspaceTransferHandle {
    pub manager: Arc<TransferManager>,
}

impl Global for WorkspaceTransferHandle {}

/// Lifecycle state of one queued or executing [`TransferManager`] job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferJobStatus {
    Queued,
    Running,
    Completed,
    Skipped,
    Cancelled,
    Failed(String),
}

impl TransferJobStatus {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Skipped | Self::Cancelled | Self::Failed(_)
        )
    }

    pub fn is_active(&self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Queued => "Queued",
            Self::Running => "Running",
            Self::Completed => "Completed",
            Self::Skipped => "Skipped",
            Self::Cancelled => "Cancelled",
            Self::Failed(_) => "Failed",
        }
    }
}

/// Immutable UI snapshot representing one row in [`crate::workspace::transfer_queue::TransferQueuePanel`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferJobSnapshot {
    pub id: Uuid,
    pub session_id: SessionId,
    pub direction: TransferDirection,
    pub local_path: PathBuf,
    pub remote_path: String,
    pub file_name: String,
    pub policy: TransferOverwritePolicy,
    pub status: TransferJobStatus,
    pub progress: TransferProgress,
}

struct TransferJobRecord {
    id: Uuid,
    session_id: SessionId,
    direction: TransferDirection,
    local_path: PathBuf,
    remote_path: String,
    file_name: String,
    policy: TransferOverwritePolicy,
    status: TransferJobStatus,
    progress: TransferProgress,
    cancel_flag: Arc<AtomicBool>,
    sftp: Arc<dyn SftpClient>,
}

impl TransferJobRecord {
    fn snapshot(&self) -> TransferJobSnapshot {
        TransferJobSnapshot {
            id: self.id,
            session_id: self.session_id,
            direction: self.direction,
            local_path: self.local_path.clone(),
            remote_path: self.remote_path.clone(),
            file_name: self.file_name.clone(),
            policy: self.policy,
            status: self.status.clone(),
            progress: self.progress,
        }
    }
}

/// Thread-safe, headless-testable background SFTP transfer orchestrator.
pub struct TransferManager {
    runtime: tokio::runtime::Handle,
    semaphore: Arc<Semaphore>,
    jobs: Arc<Mutex<Vec<TransferJobRecord>>>,
    default_policy: Arc<Mutex<TransferOverwritePolicy>>,
    generation: Arc<AtomicU64>,
    job_notify: Arc<Notify>,
}

impl TransferManager {
    /// Construct a [`TransferManager`] running transfers on `runtime` bounded by `max_concurrent`.
    pub fn new(runtime: tokio::runtime::Handle, max_concurrent: usize) -> Arc<Self> {
        Arc::new(Self {
            runtime,
            semaphore: Arc::new(Semaphore::new(max_concurrent.max(1))),
            jobs: Arc::new(Mutex::new(Vec::new())),
            default_policy: Arc::new(Mutex::new(TransferOverwritePolicy::Overwrite)),
            generation: Arc::new(AtomicU64::new(0)),
            job_notify: Arc::new(Notify::new()),
        })
    }

    /// Construct a [`TransferManager`] backed by KazeTerm's shared background Tokio runtime.
    pub fn with_default_runtime() -> Arc<Self> {
        Self::new(tokio_handle(), DEFAULT_MAX_CONCURRENT_TRANSFERS)
    }

    /// Monotonically increasing counter bumped on every job status or progress change.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn bump_generation(&self) {
        self.generation.fetch_add(1, Ordering::Release);
    }

    pub fn active_count(&self) -> usize {
        self.jobs
            .lock()
            .expect("transfer jobs lock")
            .iter()
            .filter(|job| job.status.is_active())
            .count()
    }

    pub fn default_policy(&self) -> TransferOverwritePolicy {
        *self.default_policy.lock().expect("transfer policy lock")
    }

    pub fn set_default_policy(&self, policy: TransferOverwritePolicy) {
        *self.default_policy.lock().expect("transfer policy lock") = policy;
        self.bump_generation();
    }

    pub fn snapshot_jobs(&self) -> Vec<TransferJobSnapshot> {
        self.jobs
            .lock()
            .expect("transfer jobs lock")
            .iter()
            .rev()
            .map(TransferJobRecord::snapshot)
            .collect()
    }

    /// Return the current lifecycle status of job `id`, if still present.
    pub fn job_status(&self, id: Uuid) -> Option<TransferJobStatus> {
        self.jobs
            .lock()
            .expect("transfer jobs lock")
            .iter()
            .find(|job| job.id == id)
            .map(|job| job.status.clone())
    }

    /// Suspend asynchronously until job `id` reaches a terminal state or is removed.
    pub async fn wait_for_job(&self, id: Uuid) -> Option<TransferJobStatus> {
        loop {
            let notified = self.job_notify.notified();
            tokio::pin!(notified);
            // Register listener before inspecting `job_status` to avoid missed wakeups.
            notified.as_mut().enable();

            match self.job_status(id) {
                Some(status) if status.is_terminal() => return Some(status),
                None => return None,
                Some(_) => notified.await,
            }
        }
    }

    /// Enqueue a local -> remote file upload executed concurrently on Tokio.
    pub fn enqueue_upload(
        self: &Arc<Self>,
        session_id: SessionId,
        sftp: Arc<dyn SftpClient>,
        local_path: PathBuf,
        remote_path: String,
        policy: TransferOverwritePolicy,
    ) -> Uuid {
        let file_name = local_path
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_owned)
            .unwrap_or_else(|| remote_file_name(&remote_path));
        self.enqueue_job(
            session_id,
            sftp,
            TransferDirection::Upload,
            local_path,
            remote_path,
            file_name,
            policy,
        )
    }

    /// Enqueue a remote -> local file download executed concurrently on Tokio.
    pub fn enqueue_download(
        self: &Arc<Self>,
        session_id: SessionId,
        sftp: Arc<dyn SftpClient>,
        remote_path: String,
        local_path: PathBuf,
        policy: TransferOverwritePolicy,
    ) -> Uuid {
        let file_name = remote_file_name(&remote_path);
        self.enqueue_job(
            session_id,
            sftp,
            TransferDirection::Download,
            local_path,
            remote_path,
            file_name,
            policy,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_job(
        self: &Arc<Self>,
        session_id: SessionId,
        sftp: Arc<dyn SftpClient>,
        direction: TransferDirection,
        local_path: PathBuf,
        remote_path: String,
        file_name: String,
        policy: TransferOverwritePolicy,
    ) -> Uuid {
        let id = Uuid::new_v4();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let record = TransferJobRecord {
            id,
            session_id,
            direction,
            local_path: local_path.clone(),
            remote_path: remote_path.clone(),
            file_name,
            policy,
            status: TransferJobStatus::Queued,
            progress: TransferProgress::default(),
            cancel_flag: Arc::clone(&cancel_flag),
            sftp: Arc::clone(&sftp),
        };

        {
            let mut guard = self.jobs.lock().expect("transfer jobs lock");
            guard.push(record);
        }
        self.bump_generation();

        let manager = Arc::clone(self);
        self.runtime.spawn(async move {
            let Ok(_permit) = manager.semaphore.acquire().await else {
                manager.set_job_status(id, TransferJobStatus::Cancelled);
                return;
            };
            if cancel_flag.load(Ordering::Acquire) {
                manager.set_job_status(id, TransferJobStatus::Cancelled);
                return;
            }

            manager.set_job_status(id, TransferJobStatus::Running);
            let options = TransferOptions {
                policy,
                ..TransferOptions::default()
            };

            let progress_mgr = Arc::clone(&manager);
            let outcome = match direction {
                TransferDirection::Upload => {
                    upload_file_with_progress(
                        sftp.as_ref(),
                        &local_path,
                        &remote_path,
                        options,
                        Arc::clone(&cancel_flag),
                        move |progress| progress_mgr.update_progress(id, progress),
                    )
                    .await
                }
                TransferDirection::Download => {
                    download_file_with_progress(
                        sftp.as_ref(),
                        &remote_path,
                        &local_path,
                        options,
                        Arc::clone(&cancel_flag),
                        move |progress| progress_mgr.update_progress(id, progress),
                    )
                    .await
                }
            };

            match outcome {
                Ok(summary) => {
                    let final_bytes = if summary.skipped {
                        summary.total_bytes
                    } else {
                        summary
                            .resumed_from
                            .saturating_add(summary.bytes_transferred)
                    };
                    manager.update_progress(
                        id,
                        TransferProgress::new(final_bytes, Some(summary.total_bytes), 0),
                    );
                    let final_status = if summary.skipped {
                        TransferJobStatus::Skipped
                    } else {
                        TransferJobStatus::Completed
                    };
                    manager.set_job_status(id, final_status);
                }
                Err(TransportError::Cancelled) => {
                    manager.set_job_status(id, TransferJobStatus::Cancelled);
                }
                Err(err) => {
                    manager.set_job_status(id, TransferJobStatus::Failed(err.to_string()));
                }
            }
        });

        id
    }

    /// Signal cooperative cancellation for job `id`. Queued jobs transition to Cancelled immediately.
    pub fn cancel_job(&self, id: Uuid) -> bool {
        let mut found = false;
        {
            let mut guard = self.jobs.lock().expect("transfer jobs lock");
            if let Some(job) = guard.iter_mut().find(|j| j.id == id) {
                found = true;
                job.cancel_flag.store(true, Ordering::Release);
                if job.status == TransferJobStatus::Queued {
                    job.status = TransferJobStatus::Cancelled;
                }
            }
        }
        if found {
            self.bump_generation();
            self.job_notify.notify_waiters();
        }
        found
    }

    /// Re-enqueue a failed or cancelled transfer using its original [`SftpClient`] handle.
    pub fn retry_job(self: &Arc<Self>, id: Uuid) -> Option<Uuid> {
        let retry_spec = {
            let guard = self.jobs.lock().expect("transfer jobs lock");
            guard.iter().find(|j| j.id == id).and_then(|j| {
                if matches!(
                    j.status,
                    TransferJobStatus::Failed(_) | TransferJobStatus::Cancelled
                ) {
                    Some((
                        j.session_id,
                        Arc::clone(&j.sftp),
                        j.direction,
                        j.local_path.clone(),
                        j.remote_path.clone(),
                        j.policy,
                    ))
                } else {
                    None
                }
            })
        }?;

        let (session_id, sftp, direction, local_path, remote_path, policy) = retry_spec;
        let new_id = match direction {
            TransferDirection::Upload => {
                self.enqueue_upload(session_id, sftp, local_path, remote_path, policy)
            }
            TransferDirection::Download => {
                self.enqueue_download(session_id, sftp, remote_path, local_path, policy)
            }
        };
        Some(new_id)
    }

    /// Remove all terminal jobs (`Completed`, `Skipped`, `Cancelled`, `Failed`), preserving active ones.
    pub fn clear_finished(&self) -> usize {
        let removed;
        {
            let mut guard = self.jobs.lock().expect("transfer jobs lock");
            let before = guard.len();
            guard.retain(|job| !job.status.is_terminal());
            removed = before - guard.len();
        }
        if removed > 0 {
            self.bump_generation();
        }
        removed
    }

    fn set_job_status(&self, id: Uuid, status: TransferJobStatus) {
        let mut updated = false;
        {
            let mut guard = self.jobs.lock().expect("transfer jobs lock");
            if let Some(job) = guard.iter_mut().find(|j| j.id == id)
                && job.status != status
            {
                job.status = status;
                updated = true;
            }
        }
        if updated {
            self.bump_generation();
            self.job_notify.notify_waiters();
        }
    }

    fn update_progress(&self, id: Uuid, progress: TransferProgress) {
        let mut updated = false;
        {
            let mut guard = self.jobs.lock().expect("transfer jobs lock");
            if let Some(job) = guard.iter_mut().find(|j| j.id == id) {
                job.progress = progress;
                updated = true;
            }
        }
        if updated {
            self.bump_generation();
            self.job_notify.notify_waiters();
        }
    }
}

fn remote_file_name(remote_path: &str) -> String {
    remote_path
        .rsplit('/')
        .find(|s| !s.is_empty())
        .unwrap_or("remote-file")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
    use std::time::{Duration, Instant};

    use core_types::{
        Bytes, FilePermissions, SftpEntry, SftpFileType, TransportResult, async_trait,
        new_session_id,
    };
    use tempfile::tempdir;

    use super::*;

    struct TempDirMockSftp {
        root: PathBuf,
        chunk_delay: Duration,
    }

    impl TempDirMockSftp {
        fn new(root: PathBuf, chunk_delay: Duration) -> Self {
            Self { root, chunk_delay }
        }

        fn resolve(&self, raw: &str) -> PathBuf {
            let rel = raw.trim().trim_start_matches('/');
            let mut out = self.root.clone();
            for comp in rel.split('/').filter(|s| !s.is_empty() && *s != ".") {
                out.push(comp);
            }
            out
        }
    }

    #[async_trait]
    impl SftpClient for TempDirMockSftp {
        async fn list_dir(&self, _path: &str) -> TransportResult<Vec<SftpEntry>> {
            Ok(Vec::new())
        }

        async fn stat(&self, path: &str) -> TransportResult<SftpEntry> {
            let resolved = self.resolve(path);
            let meta = std::fs::metadata(&resolved)
                .map_err(|err| TransportError::Sftp(format!("NoSuchFile: {err}")))?;
            Ok(SftpEntry {
                name: remote_file_name(path),
                path: path.to_owned(),
                file_type: if meta.is_dir() {
                    SftpFileType::Directory
                } else {
                    SftpFileType::File
                },
                size: meta.len(),
                permissions: Some(FilePermissions::from_mode(0o644)),
                modified_unix: None,
                uid: None,
                gid: None,
            })
        }

        async fn canonicalize(&self, path: &str) -> TransportResult<String> {
            Ok(path.to_owned())
        }

        async fn read_file(&self, path: &str) -> TransportResult<Bytes> {
            let bytes = std::fs::read(self.resolve(path))
                .map_err(|err| TransportError::Sftp(format!("NoSuchFile: {err}")))?;
            Ok(Bytes::from(bytes))
        }

        async fn write_file(&self, path: &str, data: Bytes) -> TransportResult<()> {
            let resolved = self.resolve(path);
            if let Some(parent) = resolved.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(resolved, &data)?;
            Ok(())
        }

        async fn read_chunk(&self, path: &str, offset: u64, len: usize) -> TransportResult<Bytes> {
            if !self.chunk_delay.is_zero() {
                tokio::time::sleep(self.chunk_delay).await;
            }
            let mut file = OpenOptions::new().read(true).open(self.resolve(path))?;
            let total = file.metadata()?.len();
            if offset >= total {
                return Ok(Bytes::new());
            }
            file.seek(SeekFrom::Start(offset))?;
            let to_read = len.min((total - offset) as usize);
            let mut buf = vec![0u8; to_read];
            file.read_exact(&mut buf)?;
            Ok(Bytes::from(buf))
        }

        async fn write_chunk(
            &self,
            path: &str,
            offset: u64,
            data: Bytes,
            create_if_missing: bool,
            truncate: bool,
        ) -> TransportResult<()> {
            if !self.chunk_delay.is_zero() {
                tokio::time::sleep(self.chunk_delay).await;
            }
            let mut file = OpenOptions::new()
                .write(true)
                .create(create_if_missing)
                .truncate(truncate)
                .open(self.resolve(path))?;
            file.seek(SeekFrom::Start(offset))?;
            file.write_all(&data)?;
            Ok(())
        }

        async fn mkdir(&self, path: &str) -> TransportResult<()> {
            std::fs::create_dir_all(self.resolve(path))?;
            Ok(())
        }

        async fn remove(&self, path: &str) -> TransportResult<()> {
            std::fs::remove_file(self.resolve(path))?;
            Ok(())
        }

        async fn remove_dir(&self, path: &str) -> TransportResult<()> {
            std::fs::remove_dir(self.resolve(path))?;
            Ok(())
        }

        async fn rename(&self, from: &str, to: &str) -> TransportResult<()> {
            std::fs::rename(self.resolve(from), self.resolve(to))?;
            Ok(())
        }

        async fn chmod(&self, _path: &str, _permissions: FilePermissions) -> TransportResult<()> {
            Ok(())
        }
    }

    async fn wait_for_job(manager: &TransferManager, id: Uuid) -> TransferJobSnapshot {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(job) = manager.snapshot_jobs().into_iter().find(|j| j.id == id)
                && job.status.is_terminal()
            {
                return job;
            }
            assert!(Instant::now() < deadline, "timed out waiting for job {id}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_upload_download_skip_and_resume() {
        let remote_dir = tempdir().expect("remote dir");
        let local_dir = tempdir().expect("local dir");
        let sftp: Arc<dyn SftpClient> = Arc::new(TempDirMockSftp::new(
            remote_dir.path().to_path_buf(),
            Duration::ZERO,
        ));
        let mgr = TransferManager::new(tokio::runtime::Handle::current(), 3);
        let session_id = new_session_id();

        let payload: Vec<u8> = (0usize..(512 * 1024))
            .map(|i| (i.wrapping_mul(17) ^ 0x5A) as u8)
            .collect();
        let src_file = local_dir.path().join("payload.bin");
        std::fs::write(&src_file, &payload).expect("write src");

        let gen_before = mgr.generation();
        let up_id = mgr.enqueue_upload(
            session_id,
            Arc::clone(&sftp),
            src_file.clone(),
            "/uploaded.bin".to_owned(),
            TransferOverwritePolicy::Overwrite,
        );
        let up_job = wait_for_job(&mgr, up_id).await;
        assert_eq!(up_job.status, TransferJobStatus::Completed);
        assert_eq!(up_job.progress.transferred_bytes, payload.len() as u64);
        assert!(mgr.generation() > gen_before);
        assert_eq!(
            std::fs::read(remote_dir.path().join("uploaded.bin")).expect("read remote"),
            payload
        );

        // Resume download from half-downloaded local file
        let dl_file = local_dir.path().join("downloaded.bin");
        let half = payload.len() / 2;
        std::fs::write(&dl_file, &payload[..half]).expect("write half local");
        let dl_resume_id = mgr.enqueue_download(
            session_id,
            Arc::clone(&sftp),
            "/uploaded.bin".to_owned(),
            dl_file.clone(),
            TransferOverwritePolicy::Resume,
        );
        let dl_resume = wait_for_job(&mgr, dl_resume_id).await;
        assert_eq!(dl_resume.status, TransferJobStatus::Completed);
        assert_eq!(std::fs::read(&dl_file).expect("read dl"), payload);

        // Skip when already exists
        let skip_id = mgr.enqueue_download(
            session_id,
            Arc::clone(&sftp),
            "/uploaded.bin".to_owned(),
            dl_file,
            TransferOverwritePolicy::Skip,
        );
        let skip_job = wait_for_job(&mgr, skip_id).await;
        assert_eq!(skip_job.status, TransferJobStatus::Skipped);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancel_retry_and_clear_finished_lifecycle() {
        let remote_dir = tempdir().expect("remote dir");
        let local_dir = tempdir().expect("local dir");
        // Slow chunk transfer so cancellation reliably interrupts mid-flight
        let sftp: Arc<dyn SftpClient> = Arc::new(TempDirMockSftp::new(
            remote_dir.path().to_path_buf(),
            Duration::from_millis(25),
        ));
        let mgr = TransferManager::new(tokio::runtime::Handle::current(), 2);
        let session_id = new_session_id();

        let big_payload = vec![0xABu8; 512 * 1024];
        std::fs::write(remote_dir.path().join("slow.bin"), &big_payload)
            .expect("write slow remote");
        let dst_file = local_dir.path().join("slow_dl.bin");

        let dl_id = mgr.enqueue_download(
            session_id,
            Arc::clone(&sftp),
            "/slow.bin".to_owned(),
            dst_file.clone(),
            TransferOverwritePolicy::Overwrite,
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
        assert!(mgr.cancel_job(dl_id));

        let cancelled_job = wait_for_job(&mgr, dl_id).await;
        assert_eq!(cancelled_job.status, TransferJobStatus::Cancelled);

        // Retry creates a new job running to completion
        let retried_id = mgr.retry_job(dl_id).expect("retry cancelled job");
        assert_ne!(retried_id, dl_id);
        let completed = wait_for_job(&mgr, retried_id).await;
        assert_eq!(completed.status, TransferJobStatus::Completed);
        assert_eq!(std::fs::read(&dst_file).expect("read retried"), big_payload);

        let cleared = mgr.clear_finished();
        assert_eq!(cleared, 2);
        assert!(mgr.snapshot_jobs().is_empty());
    }
}
