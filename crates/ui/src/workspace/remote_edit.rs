//! Live remote file editing via private temp staging, OS editor launch, `notify` watching, and auto-upload.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use core_types::{SessionId, SftpClient, TransferOverwritePolicy};
use gpui_kit::Global;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::terminal_view::tokio_handle;
use crate::workspace::sftp_explorer::normalize_remote_path;
use crate::workspace::transfer_manager::{TransferJobStatus, TransferManager};

/// Default filesystem event coalescing window before triggering an automatic SFTP upload.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(300);

const MAX_DEBOUNCE_BURST: Duration = Duration::from_secs(2);
const FINGERPRINT_CHUNK_BYTES: usize = 64 * 1024;

/// GPUI global sharing the workspace [`RemoteEditManager`] across `SftpExplorerPanel` and tab cleanup hooks.
pub(crate) struct WorkspaceRemoteEditHandle {
    pub manager: Arc<RemoteEditManager>,
}

impl Global for WorkspaceRemoteEditHandle {}

/// Abstraction for opening a staged local temp file in the user's editor.
pub trait LocalFileOpener: Send + Sync {
    /// Launch a local editor for `path` without blocking the caller thread.
    fn open_file(&self, path: &Path) -> Result<(), String>;
}

/// Default cross-platform opener invoking OS file association handlers non-blockingly.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemFileOpener;

/// Return the ordered macOS `/usr/bin/open` command argument lists to launch a text editor.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn macos_editor_fallback_commands(
    path: &Path,
) -> Vec<(&'static str, Vec<std::ffi::OsString>)> {
    let p = path.as_os_str().to_os_string();
    vec![
        ("/usr/bin/open", vec!["-t".into(), p.clone()]),
        ("/usr/bin/open", vec!["-e".into(), p]),
    ]
}

impl LocalFileOpener for SystemFileOpener {
    fn open_file(&self, path: &Path) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            let mut last_err = String::new();
            for (prog, args) in macos_editor_fallback_commands(path) {
                match Command::new(prog).args(&args).output() {
                    Ok(output) if output.status.success() => return Ok(()),
                    Ok(output) => {
                        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                        last_err = if stderr.is_empty() {
                            format!("{prog} exited with status {}", output.status)
                        } else {
                            format!("{prog} failed: {stderr}")
                        };
                    }
                    Err(err) => {
                        last_err = format!("Failed to invoke {prog}: {err}");
                    }
                }
            }
            Err(format!(
                "Failed to open editor for {}: {last_err}",
                path.display()
            ))
        }

        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let mut cmd = Command::new("cmd");
            cmd.args(["/C", "start", ""]).arg(path);
            cmd.creation_flags(CREATE_NO_WINDOW);
            cmd.spawn()
                .map(|_child| ())
                .map_err(|err| format!("Failed to open editor for {}: {err}", path.display()))
        }

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let mut cmd = Command::new("xdg-open");
            cmd.arg(path);
            cmd.spawn()
                .map(|_child| ())
                .map_err(|err| format!("Failed to open editor for {}: {err}", path.display()))
        }
    }
}

/// Lifecycle state of an active live-edited remote file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteEditStatus {
    Downloading,
    Watching,
    Uploading,
    Synced,
    Error(String),
}

impl RemoteEditStatus {
    /// Human-readable short badge label for the Explorer status strip.
    pub fn label(&self) -> &str {
        match self {
            Self::Downloading => "Downloading",
            Self::Watching => "Watching",
            Self::Uploading => "Syncing",
            Self::Synced => "Synced",
            Self::Error(_) => "Error",
        }
    }
}

/// Immutable UI snapshot representing one active live-edit watch entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEditSnapshot {
    pub id: Uuid,
    pub session_id: SessionId,
    pub remote_path: String,
    pub file_name: String,
    pub local_path: PathBuf,
    pub status: RemoteEditStatus,
    pub upload_count: u64,
}

/// Return the default local root directory used to stage remotely edited files.
pub fn default_remote_edit_root() -> PathBuf {
    std::env::temp_dir().join("kazeterm-remote-edit")
}

/// Extract and sanitize a remote POSIX file basename while preserving its extension.
pub fn sanitize_remote_filename(remote_path: &str) -> String {
    let raw_name = remote_path.rsplit('/').next().unwrap_or(remote_path).trim();
    if raw_name.is_empty() || raw_name == "." || raw_name == ".." {
        return "remote-file".to_owned();
    }
    let sanitized: String = raw_name
        .chars()
        .map(|c| {
            if matches!(
                c,
                '/' | '\\' | '\0' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
            ) || c.is_control()
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    if sanitized.is_empty() || sanitized == "." || sanitized == ".." {
        "remote-file".to_owned()
    } else {
        sanitized
    }
}

/// Compute a deterministic 16-hex-char FNV-1a short hash of a normalized POSIX remote path.
pub fn remote_path_short_hash(remote_path: &str) -> String {
    let norm = normalize_remote_path(remote_path);
    const OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const PRIME: u64 = 0x00000100000001b3;
    let mut hash = OFFSET_BASIS;
    for byte in norm.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    format!("{hash:016x}")
}

/// Compute the collision-free local staging file path for `(session_id, remote_path)`.
pub fn staging_path_for(root: &Path, session_id: SessionId, remote_path: &str) -> PathBuf {
    let norm = normalize_remote_path(remote_path);
    let hash = remote_path_short_hash(&norm);
    let file_name = sanitize_remote_filename(&norm);
    root.join(session_id.to_string()).join(hash).join(file_name)
}

fn ensure_private_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|err| {
        format!(
            "Failed to create private directory {}: {err}",
            path.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o700);
        fs::set_permissions(path, perms).map_err(|err| {
            format!(
                "Failed to enforce 0o700 permissions on {}: {err}",
                path.display()
            )
        })?;
    }
    Ok(())
}

fn prepare_private_staging_dirs(
    root: &Path,
    session_id: SessionId,
    hash: &str,
) -> Result<PathBuf, String> {
    ensure_private_dir(root)?;
    let session_dir = root.join(session_id.to_string());
    ensure_private_dir(&session_dir)?;
    let file_dir = session_dir.join(hash);
    ensure_private_dir(&file_dir)?;
    Ok(fs::canonicalize(&file_dir).unwrap_or(file_dir))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ContentFingerprint {
    len: u64,
    h1: u64,
    h2: u64,
}

fn fingerprint_file(path: &Path) -> io::Result<ContentFingerprint> {
    let mut file = File::open(path)?;
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    let mut len: u64 = 0;
    let mut buf = [0u8; FINGERPRINT_CHUNK_BYTES];

    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        len = len.saturating_add(n as u64);
        for &b in &buf[..n] {
            h1 ^= u64::from(b);
            h1 = h1.wrapping_mul(0x00000100000001b3);
            h2 = h2.wrapping_mul(0x9e3779b97f4a7c15) ^ u64::from(b).wrapping_add(1);
        }
    }

    Ok(ContentFingerprint { len, h1, h2 })
}

struct RemoteEditEntry {
    seq: u64,
    id: Uuid,
    session_id: SessionId,
    remote_path: String,
    file_name: String,
    local_path: PathBuf,
    status: RemoteEditStatus,
    upload_count: u64,
    watcher: Option<RecommendedWatcher>,
    task: Option<JoinHandle<()>>,
}

impl RemoteEditEntry {
    fn snapshot(&self) -> RemoteEditSnapshot {
        RemoteEditSnapshot {
            id: self.id,
            session_id: self.session_id,
            remote_path: self.remote_path.clone(),
            file_name: self.file_name.clone(),
            local_path: self.local_path.clone(),
            status: self.status.clone(),
            upload_count: self.upload_count,
        }
    }
}

#[derive(Default)]
struct RemoteEditState {
    next_seq: u64,
    entries: HashMap<Uuid, RemoteEditEntry>,
    by_key: HashMap<(SessionId, String), Uuid>,
}

/// Manages temporary local staging, file watching (`notify`), editor launch, and auto-upload.
pub struct RemoteEditManager {
    staging_root: PathBuf,
    runtime: tokio::runtime::Handle,
    opener: Arc<dyn LocalFileOpener>,
    debounce: Duration,
    state: Arc<Mutex<RemoteEditState>>,
    generation: Arc<AtomicU64>,
}

impl RemoteEditManager {
    /// Construct a [`RemoteEditManager`] using the default temp staging root, runtime, and OS opener.
    ///
    /// Lazily defers creating directories and watchers until a remote file is opened so
    /// `--smoke-check` and startup stay disk-free.
    pub fn with_default_runtime() -> Arc<Self> {
        Self::with_root(
            default_remote_edit_root(),
            tokio_handle(),
            Arc::new(SystemFileOpener),
        )
    }

    /// Construct a [`RemoteEditManager`] with an explicit staging root and injectable opener.
    pub fn with_root(
        staging_root: PathBuf,
        runtime: tokio::runtime::Handle,
        opener: Arc<dyn LocalFileOpener>,
    ) -> Arc<Self> {
        Self::with_root_and_debounce(staging_root, runtime, opener, DEFAULT_DEBOUNCE)
    }

    /// Construct a [`RemoteEditManager`] with an explicit staging root, opener, and debounce interval.
    pub fn with_root_and_debounce(
        staging_root: PathBuf,
        runtime: tokio::runtime::Handle,
        opener: Arc<dyn LocalFileOpener>,
        debounce: Duration,
    ) -> Arc<Self> {
        Arc::new(Self {
            staging_root,
            runtime,
            opener,
            debounce: debounce.max(Duration::from_millis(20)),
            state: Arc::new(Mutex::new(RemoteEditState::default())),
            generation: Arc::new(AtomicU64::new(0)),
        })
    }

    /// Monotonically increasing counter bumped whenever tracked edit state or snapshots change.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn bump_generation(&self) {
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Return snapshots of active live-edited files, optionally filtered to `session_id`.
    pub fn snapshot_edits(&self, session_id: Option<SessionId>) -> Vec<RemoteEditSnapshot> {
        let guard = self.state.lock().expect("remote edit state lock");
        let mut items: Vec<(u64, RemoteEditSnapshot)> = guard
            .entries
            .values()
            .filter(|entry| session_id.is_none_or(|sid| entry.session_id == sid))
            .map(|entry| (entry.seq, entry.snapshot()))
            .collect();
        items.sort_by_key(|(seq, _)| *seq);
        items.into_iter().map(|(_, snap)| snap).collect()
    }

    /// Download `remote_path` into a private staged file, open it in the editor, and auto-upload saves.
    ///
    /// If `(session_id, normalized_remote_path)` is already active and not in `Error`, re-focuses/re-opens
    /// the existing staged local file without creating a duplicate watcher.
    pub fn open_remote_file(
        self: &Arc<Self>,
        session_id: SessionId,
        sftp: Arc<dyn SftpClient>,
        transfer_manager: Arc<TransferManager>,
        remote_path: String,
    ) -> Uuid {
        let norm_path = normalize_remote_path(&remote_path);
        let key = (session_id, norm_path.clone());

        let existing_to_reopen = {
            let guard = self.state.lock().expect("remote edit state lock");
            guard
                .by_key
                .get(&key)
                .and_then(|id| guard.entries.get(id))
                .map(|entry| {
                    (
                        entry.id,
                        entry.local_path.clone(),
                        matches!(entry.status, RemoteEditStatus::Error(_)),
                    )
                })
        };

        if let Some((existing_id, local_path, is_error)) = existing_to_reopen {
            if !is_error {
                let opener = Arc::clone(&self.opener);
                let weak_mgr = Arc::downgrade(self);
                self.runtime.spawn(async move {
                    let res =
                        tokio::task::spawn_blocking(move || opener.open_file(&local_path)).await;
                    match res {
                        Ok(Ok(())) => {}
                        Ok(Err(err)) => {
                            if let Some(mgr) = weak_mgr.upgrade() {
                                mgr.set_status(existing_id, RemoteEditStatus::Error(err));
                            }
                        }
                        Err(err) => {
                            if let Some(mgr) = weak_mgr.upgrade() {
                                mgr.set_status(
                                    existing_id,
                                    RemoteEditStatus::Error(format!(
                                        "Editor launch task failed: {err}"
                                    )),
                                );
                            }
                        }
                    }
                });
                return existing_id;
            }
            self.stop_edit(existing_id);
        }

        let edit_id = Uuid::new_v4();
        let file_name = sanitize_remote_filename(&norm_path);
        let initial_local_path = staging_path_for(&self.staging_root, session_id, &norm_path);

        {
            let mut guard = self.state.lock().expect("remote edit state lock");
            guard.next_seq = guard.next_seq.saturating_add(1);
            let seq = guard.next_seq;
            guard.by_key.insert(key.clone(), edit_id);
            guard.entries.insert(
                edit_id,
                RemoteEditEntry {
                    seq,
                    id: edit_id,
                    session_id,
                    remote_path: norm_path.clone(),
                    file_name: file_name.clone(),
                    local_path: initial_local_path.clone(),
                    status: RemoteEditStatus::Downloading,
                    upload_count: 0,
                    watcher: None,
                    task: None,
                },
            );
        }
        self.bump_generation();

        let weak_mgr = Arc::downgrade(self);
        let staging_root = self.staging_root.clone();
        let opener = Arc::clone(&self.opener);
        let debounce = self.debounce;
        let path_hash = remote_path_short_hash(&norm_path);

        let handle = self.runtime.spawn(async move {
            run_remote_edit_lifecycle(
                weak_mgr,
                edit_id,
                session_id,
                sftp,
                transfer_manager,
                staging_root,
                path_hash,
                file_name,
                norm_path,
                opener,
                debounce,
            )
            .await;
        });

        let mut removed_immediately = false;
        {
            let mut guard = self.state.lock().expect("remote edit state lock");
            if let Some(entry) = guard.entries.get_mut(&edit_id) {
                entry.task = Some(handle);
            } else {
                handle.abort();
                removed_immediately = true;
            }
        }
        if removed_immediately {
            self.bump_generation();
        }

        edit_id
    }

    /// Stop watching `edit_id`, delete its private staged directory, and remove it from active state.
    pub fn stop_edit(&self, edit_id: Uuid) -> bool {
        let removed = {
            let mut guard = self.state.lock().expect("remote edit state lock");
            let Some(mut entry) = guard.entries.remove(&edit_id) else {
                return false;
            };
            guard
                .by_key
                .remove(&(entry.session_id, entry.remote_path.clone()));
            if let Some(task) = entry.task.take() {
                task.abort();
            }
            drop(entry.watcher.take());
            entry
        };

        if let Some(parent_dir) = removed.local_path.parent() {
            let _ = fs::remove_dir_all(parent_dir);
        }
        let non_canonical =
            staging_path_for(&self.staging_root, removed.session_id, &removed.remote_path);
        if let Some(parent_dir) = non_canonical.parent() {
            let _ = fs::remove_dir_all(parent_dir);
        }
        let session_dir = self.staging_root.join(removed.session_id.to_string());
        let _ = fs::remove_dir(session_dir);

        self.bump_generation();
        true
    }

    /// Stop all live-edit watchers belonging to `session_id` and remove its staged temp directory.
    pub fn close_session(&self, session_id: SessionId) -> usize {
        let removed_entries = {
            let mut guard = self.state.lock().expect("remote edit state lock");
            let ids: Vec<Uuid> = guard
                .entries
                .values()
                .filter(|entry| entry.session_id == session_id)
                .map(|entry| entry.id)
                .collect();
            let mut removed = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(mut entry) = guard.entries.remove(&id) {
                    guard
                        .by_key
                        .remove(&(entry.session_id, entry.remote_path.clone()));
                    if let Some(task) = entry.task.take() {
                        task.abort();
                    }
                    drop(entry.watcher.take());
                    removed.push(entry);
                }
            }
            removed
        };

        let count = removed_entries.len();
        let session_dir = self.staging_root.join(session_id.to_string());
        if session_dir.exists() {
            let _ = fs::remove_dir_all(&session_dir);
        }
        if let Ok(canon_root) = fs::canonicalize(&self.staging_root) {
            let canon_session_dir = canon_root.join(session_id.to_string());
            if canon_session_dir.exists() {
                let _ = fs::remove_dir_all(canon_session_dir);
            }
        }
        for entry in removed_entries {
            if let Some(parent) = entry.local_path.parent()
                && parent.exists()
            {
                let _ = fs::remove_dir_all(parent);
            }
        }

        if count > 0 {
            self.bump_generation();
        }
        count
    }

    /// Abort all active watchers and remove all tracked temp staging directories.
    pub fn cleanup_all(&self) {
        let removed_entries = {
            let mut guard = self.state.lock().expect("remote edit state lock");
            guard.by_key.clear();
            let mut removed = Vec::with_capacity(guard.entries.len());
            for (_, mut entry) in guard.entries.drain() {
                if let Some(task) = entry.task.take() {
                    task.abort();
                }
                drop(entry.watcher.take());
                removed.push(entry);
            }
            removed
        };

        let mut removed_sessions = Vec::new();
        for entry in removed_entries {
            if !removed_sessions.contains(&entry.session_id) {
                removed_sessions.push(entry.session_id);
                let session_dir = self.staging_root.join(entry.session_id.to_string());
                if session_dir.exists() {
                    let _ = fs::remove_dir_all(&session_dir);
                }
            }
            if let Some(parent) = entry.local_path.parent()
                && parent.exists()
            {
                let _ = fs::remove_dir_all(parent);
            }
        }
        self.bump_generation();
    }

    fn contains_entry(&self, edit_id: Uuid) -> bool {
        self.state
            .lock()
            .expect("remote edit state lock")
            .entries
            .contains_key(&edit_id)
    }

    fn set_local_path(&self, edit_id: Uuid, local_path: PathBuf) -> bool {
        let mut guard = self.state.lock().expect("remote edit state lock");
        let Some(entry) = guard.entries.get_mut(&edit_id) else {
            return false;
        };
        entry.local_path = local_path;
        true
    }

    fn set_watcher(&self, edit_id: Uuid, watcher: RecommendedWatcher) -> bool {
        let mut guard = self.state.lock().expect("remote edit state lock");
        let Some(entry) = guard.entries.get_mut(&edit_id) else {
            return false;
        };
        entry.watcher = Some(watcher);
        true
    }

    fn set_status(&self, edit_id: Uuid, status: RemoteEditStatus) {
        let mut updated = false;
        {
            let mut guard = self.state.lock().expect("remote edit state lock");
            if let Some(entry) = guard.entries.get_mut(&edit_id)
                && entry.status != status
            {
                entry.status = status;
                updated = true;
            }
        }
        if updated {
            self.bump_generation();
        }
    }

    fn record_upload_success(&self, edit_id: Uuid) {
        let mut updated = false;
        {
            let mut guard = self.state.lock().expect("remote edit state lock");
            if let Some(entry) = guard.entries.get_mut(&edit_id) {
                entry.upload_count = entry.upload_count.saturating_add(1);
                entry.status = RemoteEditStatus::Synced;
                updated = true;
            }
        }
        if updated {
            self.bump_generation();
        }
    }
}

impl Drop for RemoteEditManager {
    fn drop(&mut self) {
        self.cleanup_all();
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_remote_edit_lifecycle(
    weak_mgr: Weak<RemoteEditManager>,
    edit_id: Uuid,
    session_id: SessionId,
    sftp: Arc<dyn SftpClient>,
    transfer_manager: Arc<TransferManager>,
    staging_root: PathBuf,
    path_hash: String,
    file_name: String,
    remote_path: String,
    opener: Arc<dyn LocalFileOpener>,
    debounce: Duration,
) {
    let dir_res = tokio::task::spawn_blocking(move || {
        prepare_private_staging_dirs(&staging_root, session_id, &path_hash)
    })
    .await;

    let canonical_dir = match dir_res {
        Ok(Ok(dir)) => dir,
        Ok(Err(err)) => {
            if let Some(mgr) = weak_mgr.upgrade() {
                mgr.set_status(edit_id, RemoteEditStatus::Error(err));
            }
            return;
        }
        Err(err) => {
            if let Some(mgr) = weak_mgr.upgrade() {
                mgr.set_status(
                    edit_id,
                    RemoteEditStatus::Error(format!("Staging task failed: {err}")),
                );
            }
            return;
        }
    };

    let local_path = canonical_dir.join(&file_name);
    {
        let Some(mgr) = weak_mgr.upgrade() else {
            let _ = fs::remove_dir_all(&canonical_dir);
            return;
        };
        if !mgr.set_local_path(edit_id, local_path.clone()) {
            let _ = fs::remove_dir_all(&canonical_dir);
            return;
        }
    }

    let dl_id = transfer_manager.enqueue_download(
        session_id,
        Arc::clone(&sftp),
        remote_path.clone(),
        local_path.clone(),
        TransferOverwritePolicy::Overwrite,
    );
    let dl_status = transfer_manager.wait_for_job(dl_id).await;
    match dl_status {
        Some(TransferJobStatus::Completed) => {}
        Some(TransferJobStatus::Failed(err)) => {
            if let Some(mgr) = weak_mgr.upgrade() {
                mgr.set_status(edit_id, RemoteEditStatus::Error(err));
            }
            return;
        }
        Some(other) => {
            if let Some(mgr) = weak_mgr.upgrade() {
                mgr.set_status(
                    edit_id,
                    RemoteEditStatus::Error(format!("Download ended unexpectedly: {other:?}")),
                );
            }
            return;
        }
        None => {
            if let Some(mgr) = weak_mgr.upgrade() {
                mgr.set_status(
                    edit_id,
                    RemoteEditStatus::Error("Download job disappeared".to_owned()),
                );
            }
            return;
        }
    }

    if !weak_mgr
        .upgrade()
        .is_some_and(|mgr| mgr.contains_entry(edit_id))
    {
        let _ = fs::remove_file(&local_path);
        let _ = fs::remove_dir_all(&canonical_dir);
        return;
    }

    let fp_path = local_path.clone();
    let mut last_synced =
        match tokio::task::spawn_blocking(move || fingerprint_file(&fp_path)).await {
            Ok(Ok(fp)) => fp,
            Ok(Err(err)) => {
                if let Some(mgr) = weak_mgr.upgrade() {
                    mgr.set_status(
                        edit_id,
                        RemoteEditStatus::Error(format!("Failed to fingerprint temp file: {err}")),
                    );
                }
                return;
            }
            Err(err) => {
                if let Some(mgr) = weak_mgr.upgrade() {
                    mgr.set_status(
                        edit_id,
                        RemoteEditStatus::Error(format!("Fingerprint task failed: {err}")),
                    );
                }
                return;
            }
        };

    let (tx, mut rx) = mpsc::unbounded_channel::<()>();
    let mut watcher =
        match notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(event) = res
                && !matches!(event.kind, EventKind::Access(_))
            {
                let _ = tx.send(());
            }
        }) {
            Ok(w) => w,
            Err(err) => {
                if let Some(mgr) = weak_mgr.upgrade() {
                    mgr.set_status(
                        edit_id,
                        RemoteEditStatus::Error(format!("Failed to create file watcher: {err}")),
                    );
                }
                return;
            }
        };

    if let Err(err) = watcher.watch(&canonical_dir, RecursiveMode::NonRecursive) {
        if let Some(mgr) = weak_mgr.upgrade() {
            mgr.set_status(
                edit_id,
                RemoteEditStatus::Error(format!(
                    "Failed to watch {}: {err}",
                    canonical_dir.display()
                )),
            );
        }
        return;
    }

    if !weak_mgr
        .upgrade()
        .is_some_and(|mgr| mgr.set_watcher(edit_id, watcher))
    {
        let _ = fs::remove_file(&local_path);
        let _ = fs::remove_dir_all(&canonical_dir);
        return;
    }

    let open_path = local_path.clone();
    let open_res = tokio::task::spawn_blocking(move || opener.open_file(&open_path)).await;
    match open_res {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            if let Some(mgr) = weak_mgr.upgrade() {
                mgr.set_status(edit_id, RemoteEditStatus::Error(err));
            }
            return;
        }
        Err(err) => {
            if let Some(mgr) = weak_mgr.upgrade() {
                mgr.set_status(
                    edit_id,
                    RemoteEditStatus::Error(format!("Editor launch task failed: {err}")),
                );
            }
            return;
        }
    }

    if let Some(mgr) = weak_mgr.upgrade() {
        if !mgr.contains_entry(edit_id) {
            return;
        }
        mgr.set_status(edit_id, RemoteEditStatus::Watching);
    } else {
        return;
    }

    // Watch parent dir for saves (including atomic write+rename) until edit is stopped or dropped.
    while rx.recv().await.is_some() {
        let burst_start = Instant::now();
        while burst_start.elapsed() < MAX_DEBOUNCE_BURST {
            match tokio::time::timeout(debounce, rx.recv()).await {
                Ok(Some(())) => continue,
                Ok(None) => return,
                Err(_) => break,
            }
        }

        loop {
            if !weak_mgr
                .upgrade()
                .is_some_and(|mgr| mgr.contains_entry(edit_id))
            {
                return;
            }

            let fp_path = local_path.clone();
            let current_fp = match tokio::task::spawn_blocking(move || fingerprint_file(&fp_path))
                .await
            {
                Ok(Ok(fp)) => fp,
                Ok(Err(err)) if err.kind() == io::ErrorKind::NotFound => {
                    // Ignore transient missing file mid-atomic-rename.
                    break;
                }
                Ok(Err(err)) => {
                    if let Some(mgr) = weak_mgr.upgrade() {
                        mgr.set_status(
                            edit_id,
                            RemoteEditStatus::Error(format!("Failed to read staged file: {err}")),
                        );
                    }
                    break;
                }
                Err(err) => {
                    if let Some(mgr) = weak_mgr.upgrade() {
                        mgr.set_status(
                            edit_id,
                            RemoteEditStatus::Error(format!("Fingerprint task failed: {err}")),
                        );
                    }
                    break;
                }
            };

            if current_fp == last_synced {
                break;
            }

            if let Some(mgr) = weak_mgr.upgrade() {
                mgr.set_status(edit_id, RemoteEditStatus::Uploading);
            } else {
                return;
            }

            let up_id = transfer_manager.enqueue_upload(
                session_id,
                Arc::clone(&sftp),
                local_path.clone(),
                remote_path.clone(),
                TransferOverwritePolicy::Overwrite,
            );
            let up_status = transfer_manager.wait_for_job(up_id).await;
            match up_status {
                Some(TransferJobStatus::Completed) => {
                    last_synced = current_fp;
                    if let Some(mgr) = weak_mgr.upgrade() {
                        mgr.record_upload_success(edit_id);
                    } else {
                        return;
                    }
                    // Drain stale events triggered before/during upload, then loop if file changed again.
                    while rx.try_recv().is_ok() {}
                }
                Some(TransferJobStatus::Failed(err)) => {
                    if let Some(mgr) = weak_mgr.upgrade() {
                        mgr.set_status(edit_id, RemoteEditStatus::Error(err));
                    }
                    break;
                }
                Some(other) => {
                    if let Some(mgr) = weak_mgr.upgrade() {
                        mgr.set_status(
                            edit_id,
                            RemoteEditStatus::Error(format!(
                                "Upload ended unexpectedly: {other:?}"
                            )),
                        );
                    }
                    break;
                }
                None => {
                    if let Some(mgr) = weak_mgr.upgrade() {
                        mgr.set_status(
                            edit_id,
                            RemoteEditStatus::Error("Upload job disappeared".to_owned()),
                        );
                    }
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap as StdHashMap;
    use std::io::Write as _;

    use core_types::{
        Bytes, FilePermissions, SftpEntry, SftpFileType, TransportError, TransportResult,
        async_trait,
    };
    use tempfile::TempDir;

    use super::*;

    struct MockOpener {
        opened: Mutex<Vec<PathBuf>>,
    }

    impl MockOpener {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                opened: Mutex::new(Vec::new()),
            })
        }

        fn calls(&self) -> Vec<PathBuf> {
            self.opened.lock().expect("mock opener lock").clone()
        }
    }

    impl LocalFileOpener for MockOpener {
        fn open_file(&self, path: &Path) -> Result<(), String> {
            self.opened
                .lock()
                .expect("mock opener lock")
                .push(path.to_path_buf());
            Ok(())
        }
    }

    struct InMemoryMockSftp {
        files: Mutex<StdHashMap<String, Vec<u8>>>,
    }

    impl InMemoryMockSftp {
        fn new(initial: Vec<(&str, &[u8])>) -> Arc<Self> {
            let mut map = StdHashMap::new();
            for (path, data) in initial {
                map.insert(normalize_remote_path(path), data.to_vec());
            }
            Arc::new(Self {
                files: Mutex::new(map),
            })
        }

        fn read_stored(&self, path: &str) -> Option<Vec<u8>> {
            self.files
                .lock()
                .expect("mock sftp lock")
                .get(&normalize_remote_path(path))
                .cloned()
        }
    }

    #[async_trait]
    impl SftpClient for InMemoryMockSftp {
        async fn list_dir(&self, _path: &str) -> TransportResult<Vec<SftpEntry>> {
            Ok(Vec::new())
        }

        async fn stat(&self, path: &str) -> TransportResult<SftpEntry> {
            let key = normalize_remote_path(path);
            let files = self.files.lock().expect("mock sftp lock");
            let data = files
                .get(&key)
                .ok_or_else(|| TransportError::Sftp(format!("Not found: {key}")))?;
            Ok(SftpEntry {
                name: sanitize_remote_filename(&key),
                path: key,
                file_type: SftpFileType::File,
                size: data.len() as u64,
                permissions: Some(FilePermissions::from_mode(0o644)),
                modified_unix: Some(1_700_000_000),
                uid: None,
                gid: None,
            })
        }

        async fn canonicalize(&self, path: &str) -> TransportResult<String> {
            Ok(normalize_remote_path(path))
        }

        async fn read_file(&self, path: &str) -> TransportResult<Bytes> {
            let key = normalize_remote_path(path);
            let files = self.files.lock().expect("mock sftp lock");
            files
                .get(&key)
                .cloned()
                .map(Bytes::from)
                .ok_or_else(|| TransportError::Sftp(format!("Not found: {key}")))
        }

        async fn write_file(&self, path: &str, data: Bytes) -> TransportResult<()> {
            let key = normalize_remote_path(path);
            self.files
                .lock()
                .expect("mock sftp lock")
                .insert(key, data.to_vec());
            Ok(())
        }

        async fn read_chunk(&self, path: &str, offset: u64, len: usize) -> TransportResult<Bytes> {
            let key = normalize_remote_path(path);
            let files = self.files.lock().expect("mock sftp lock");
            let data = files
                .get(&key)
                .ok_or_else(|| TransportError::Sftp(format!("Not found: {key}")))?;
            let start = (offset as usize).min(data.len());
            let end = start.saturating_add(len).min(data.len());
            Ok(Bytes::copy_from_slice(&data[start..end]))
        }

        async fn write_chunk(
            &self,
            path: &str,
            offset: u64,
            data: Bytes,
            create_if_missing: bool,
            truncate: bool,
        ) -> TransportResult<()> {
            let key = normalize_remote_path(path);
            let mut files = self.files.lock().expect("mock sftp lock");
            if !files.contains_key(&key) && !create_if_missing {
                return Err(TransportError::Sftp(format!("Not found: {key}")));
            }
            let buf = files.entry(key).or_default();
            if truncate {
                buf.clear();
            }
            let start = offset as usize;
            let end = start.saturating_add(data.len());
            if buf.len() < end {
                buf.resize(end, 0);
            }
            buf[start..end].copy_from_slice(&data);
            Ok(())
        }

        async fn mkdir(&self, _path: &str) -> TransportResult<()> {
            Ok(())
        }

        async fn remove(&self, path: &str) -> TransportResult<()> {
            self.files
                .lock()
                .expect("mock sftp lock")
                .remove(&normalize_remote_path(path));
            Ok(())
        }

        async fn remove_dir(&self, _path: &str) -> TransportResult<()> {
            Ok(())
        }

        async fn rename(&self, from: &str, to: &str) -> TransportResult<()> {
            let mut files = self.files.lock().expect("mock sftp lock");
            if let Some(v) = files.remove(&normalize_remote_path(from)) {
                files.insert(normalize_remote_path(to), v);
            }
            Ok(())
        }

        async fn chmod(&self, _path: &str, _permissions: FilePermissions) -> TransportResult<()> {
            Ok(())
        }
    }

    #[test]
    fn staging_path_is_deterministic_sanitized_preserves_extension_and_avoids_collisions() {
        let root = Path::new("/tmp/kazeterm-test");
        let sid = Uuid::nil();

        let p1 = staging_path_for(root, sid, "/etc/app/config.toml");
        let p1_again = staging_path_for(root, sid, "/etc/app//./config.toml");
        let p2 = staging_path_for(root, sid, "/opt/app/config.toml");

        assert_eq!(p1, p1_again);
        assert_ne!(p1, p2);
        assert_eq!(
            p1.extension().and_then(|s| s.to_str()),
            Some("toml"),
            "file extension must be preserved for editor highlighting"
        );
        assert_eq!(p1.file_name().and_then(|s| s.to_str()), Some("config.toml"));

        assert_eq!(sanitize_remote_filename(""), "remote-file");
        assert_eq!(sanitize_remote_filename("."), "remote-file");
        assert_eq!(sanitize_remote_filename(".."), "remote-file");
        assert_eq!(sanitize_remote_filename("dir/.."), "remote-file");
        assert_eq!(sanitize_remote_filename("../foo.txt"), "foo.txt");
        assert_eq!(
            sanitize_remote_filename("dir/a:b*c?\"d<e>f|g\\h.conf"),
            "a_b_c__d_e_f_g_h.conf"
        );
    }

    async fn wait_for_edit<F>(
        mgr: &RemoteEditManager,
        sid: SessionId,
        edit_id: Uuid,
        timeout: Duration,
        predicate: F,
    ) -> RemoteEditSnapshot
    where
        F: Fn(&RemoteEditSnapshot) -> bool,
    {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(snap) = mgr
                .snapshot_edits(Some(sid))
                .into_iter()
                .find(|s| s.id == edit_id)
            {
                if predicate(&snap) {
                    return snap;
                }
                if let RemoteEditStatus::Error(err) = &snap.status {
                    panic!("remote edit entered error state: {err}");
                }
            }
            if Instant::now() >= deadline {
                panic!(
                    "timed out waiting for edit {edit_id}; last snapshots: {:?}",
                    mgr.snapshot_edits(Some(sid))
                );
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn live_edit_in_place_atomic_save_reopen_dedup_and_session_cleanup() {
        let staging = TempDir::new().expect("tempdir");
        let root = staging.path().join("remote-staging");
        let handle = tokio::runtime::Handle::current();

        let opener = MockOpener::new();
        let transfer_mgr = TransferManager::new(handle.clone(), 2);
        let edit_mgr = RemoteEditManager::with_root_and_debounce(
            root.clone(),
            handle,
            Arc::clone(&opener) as Arc<dyn LocalFileOpener>,
            Duration::from_millis(120),
        );

        let sid = Uuid::new_v4();
        let remote_path = "/etc/nginx/nginx.conf".to_owned();
        let sftp = InMemoryMockSftp::new(vec![(&remote_path, b"worker_processes 1;\n")]);

        // 1. Open remote file -> downloads, enforces 0o700 on Unix, opens editor, reaches Watching.
        let edit_id = edit_mgr.open_remote_file(
            sid,
            Arc::clone(&sftp) as Arc<dyn SftpClient>,
            Arc::clone(&transfer_mgr),
            remote_path.clone(),
        );

        let snap = wait_for_edit(&edit_mgr, sid, edit_id, Duration::from_secs(5), |s| {
            matches!(s.status, RemoteEditStatus::Watching)
        })
        .await;

        assert_eq!(snap.upload_count, 0);
        assert_eq!(
            fs::read(&snap.local_path).expect("read staged file"),
            b"worker_processes 1;\n"
        );
        assert_eq!(opener.calls(), vec![snap.local_path.clone()]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let root_mode = fs::metadata(&root).expect("root meta").permissions().mode() & 0o777;
            let parent_mode = fs::metadata(snap.local_path.parent().expect("parent"))
                .expect("parent meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(root_mode, 0o700);
            assert_eq!(parent_mode, 0o700);
        }

        // 2. Re-open same (session_id, remote_path) -> deduplicates watcher & re-opens existing file.
        let reopen_id = edit_mgr.open_remote_file(
            sid,
            Arc::clone(&sftp) as Arc<dyn SftpClient>,
            Arc::clone(&transfer_mgr),
            "/etc/nginx/./nginx.conf".to_owned(),
        );
        assert_eq!(reopen_id, edit_id);
        assert_eq!(edit_mgr.snapshot_edits(Some(sid)).len(), 1);
        let reopen_deadline = Instant::now() + Duration::from_secs(2);
        while opener.calls().len() < 2 && Instant::now() < reopen_deadline {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(opener.calls().len(), 2);

        // Give OS filesystem watcher a brief moment to finish stream startup before first save.
        tokio::time::sleep(Duration::from_millis(150)).await;

        // 3. In-place save -> auto-uploads updated bytes back to SFTP.
        let v2 = b"worker_processes 4;\n";
        fs::write(&snap.local_path, v2).expect("in-place write");
        let snap_after_inplace =
            wait_for_edit(&edit_mgr, sid, edit_id, Duration::from_secs(6), |s| {
                s.upload_count >= 1 && s.status == RemoteEditStatus::Synced
            })
            .await;
        assert_eq!(snap_after_inplace.upload_count, 1);
        assert_eq!(sftp.read_stored(&remote_path).as_deref(), Some(&v2[..]));

        // 4. Atomic save (write sibling temp file + rename over staged file) -> detected & uploaded.
        let v3 = b"worker_processes auto;\n# atomic\n";
        let sibling_tmp = snap
            .local_path
            .parent()
            .expect("parent")
            .join(".nginx.conf.swp.tmp");
        {
            let mut f = File::create(&sibling_tmp).expect("create sibling tmp");
            f.write_all(v3).expect("write sibling tmp");
            f.sync_all().expect("sync sibling tmp");
        }
        fs::rename(&sibling_tmp, &snap.local_path).expect("atomic rename");

        let snap_after_atomic =
            wait_for_edit(&edit_mgr, sid, edit_id, Duration::from_secs(6), |s| {
                s.upload_count >= 2 && s.status == RemoteEditStatus::Synced
            })
            .await;
        assert_eq!(snap_after_atomic.upload_count, 2);
        assert_eq!(sftp.read_stored(&remote_path).as_deref(), Some(&v3[..]));

        // 5. Same-content write -> debounced fingerprint match prevents redundant upload loop.
        fs::write(&snap.local_path, v3).expect("same content rewrite");
        tokio::time::sleep(Duration::from_millis(400)).await;
        let unchanged = &edit_mgr.snapshot_edits(Some(sid))[0];
        assert_eq!(unchanged.upload_count, 2);

        // 6. Session close -> removes active watches and deletes temp file + session dir cleanly.
        let closed = edit_mgr.close_session(sid);
        assert_eq!(closed, 1);
        assert!(edit_mgr.snapshot_edits(Some(sid)).is_empty());
        assert!(!snap.local_path.exists());
        assert!(!root.join(sid.to_string()).exists());
    }

    #[test]
    fn macos_editor_fallback_uses_default_text_editor_then_textedit() {
        let path = Path::new("/tmp/kazeterm/nginx.conf");
        let cmds = macos_editor_fallback_commands(path);
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0].0, "/usr/bin/open");
        assert_eq!(
            cmds[0].1,
            vec![
                std::ffi::OsString::from("-t"),
                std::ffi::OsString::from("/tmp/kazeterm/nginx.conf")
            ]
        );
        assert_eq!(cmds[1].0, "/usr/bin/open");
        assert_eq!(
            cmds[1].1,
            vec![
                std::ffi::OsString::from("-e"),
                std::ffi::OsString::from("/tmp/kazeterm/nginx.conf")
            ]
        );
    }
}
