//! Live Left-dock SFTP Explorer panel and per-session [`ActiveSftpContext`] cache.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use core_types::{
    FilePermissions, SessionId, SessionTransport, SftpClient, SftpEntry, SftpFileType,
};
use gpui_kit::assets::IconName;
use gpui_kit::{
    App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, ExternalPaths, FocusHandle,
    Focusable, Global, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    PathPromptOptions, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::{BasePanel, Panel, PanelEvent},
        input::{Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    },
    div, px, rgb,
};
use term_engine::TerminalEngine;

use crate::terminal_view::tokio_handle;
use crate::theme::{
    AppSettingsStore, DIRECTION_A_ACCENT, DIRECTION_A_DEV, DIRECTION_A_MUTED, DIRECTION_A_PROD,
    DIRECTION_A_STAGING, DIRECTION_A_TEXT,
};
use crate::workspace::layout::PANEL_SFTP;
use crate::workspace::remote_edit::{
    RemoteEditManager, RemoteEditSnapshot, RemoteEditStatus, WorkspaceRemoteEditHandle,
};
use crate::workspace::transfer_manager::{TransferManager, WorkspaceTransferHandle};

/// Map an [`SftpEntry`] to its Lucide [`IconName`] and Direction A semantic accent color.
pub fn sftp_entry_icon(entry: &SftpEntry) -> (IconName, Hsla) {
    match entry.file_type {
        SftpFileType::Directory => (IconName::Folder, rgb(DIRECTION_A_STAGING).into()),
        SftpFileType::Symlink => (IconName::FileSymlink, rgb(DIRECTION_A_ACCENT).into()),
        SftpFileType::File => {
            let ext = Path::new(&entry.name)
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase);
            match ext.as_deref() {
                Some(
                    "rs" | "py" | "js" | "jsx" | "ts" | "tsx" | "go" | "c" | "h" | "cpp" | "cc"
                    | "hpp" | "sh" | "bash" | "zsh" | "lua" | "rb" | "java" | "kt" | "swift"
                    | "php" | "sql" | "css" | "scss" | "html" | "vue" | "svelte",
                ) => (IconName::FileCode, rgb(DIRECTION_A_ACCENT).into()),
                Some("json" | "toml" | "yaml" | "yml" | "ini" | "conf" | "cfg" | "xml" | "env") => {
                    (IconName::FileCog, rgb(DIRECTION_A_STAGING).into())
                }
                Some("zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "7z" | "rar" | "zst") => {
                    (IconName::FileArchive, rgb(DIRECTION_A_PROD).into())
                }
                Some("png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" | "bmp" | "ico") => {
                    (IconName::FileImage, rgb(DIRECTION_A_DEV).into())
                }
                Some("md" | "markdown" | "txt" | "log" | "pdf" | "csv" | "rst") => {
                    (IconName::FileText, rgb(DIRECTION_A_TEXT).into())
                }
                _ => (IconName::File, rgb(DIRECTION_A_MUTED).into()),
            }
        }
        SftpFileType::Other => (IconName::File, rgb(DIRECTION_A_MUTED).into()),
    }
}

const SFTP_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Normalize a POSIX remote path (collapsing `//`, `.`, and `..` segments).
pub fn normalize_remote_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ".".to_owned();
    }
    let is_abs = trimmed.starts_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for seg in trimmed.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if !stack.is_empty() && stack.last() != Some(&"..") {
                    stack.pop();
                } else if !is_abs {
                    stack.push("..");
                }
            }
            other => stack.push(other),
        }
    }
    if is_abs {
        if stack.is_empty() {
            "/".to_owned()
        } else {
            format!("/{}", stack.join("/"))
        }
    } else if stack.is_empty() {
        ".".to_owned()
    } else {
        stack.join("/")
    }
}

/// Join a POSIX base remote directory and child entry name cleanly.
pub fn join_remote_path(dir: &str, name: &str) -> String {
    let child = name.trim().trim_start_matches('/');
    if child.is_empty() {
        return normalize_remote_path(dir);
    }
    let base = normalize_remote_path(dir);
    if base == "/" {
        format!("/{child}")
    } else if base == "." {
        child.to_owned()
    } else {
        format!("{}/{child}", base.trim_end_matches('/'))
    }
}

/// Compute the parent POSIX directory path for `path`.
pub fn parent_remote_path(path: &str) -> String {
    let norm = normalize_remote_path(path);
    if norm == "/" || norm == "." {
        return norm;
    }
    match norm.rsplit_once('/') {
        Some(("", _)) => "/".to_owned(),
        Some((parent, _)) => parent.to_owned(),
        None => ".".to_owned(),
    }
}

/// Format a byte size in human-readable binary units (`B`, `KiB`, `MiB`, `GiB`).
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MIB {
        format!("{:.1} KiB", b / KIB)
    } else if b < GIB {
        format!("{:.1} MiB", b / MIB)
    } else {
        format!("{:.2} GiB", b / GIB)
    }
}

/// Format transfer throughput in human-readable binary units/sec.
pub fn format_speed(bytes_per_sec: u64) -> String {
    if bytes_per_sec == 0 {
        "--".to_owned()
    } else {
        format!("{}/s", format_bytes(bytes_per_sec))
    }
}

/// Format a UNIX epoch timestamp (seconds) as UTC `YYYY-MM-DD HH:MM`.
pub fn format_unix_timestamp(epoch_secs: u64) -> String {
    let days = (epoch_secs / 86_400) as i64;
    let rem_secs = epoch_secs % 86_400;
    let hours = rem_secs / 3_600;
    let minutes = (rem_secs % 3_600) / 60;

    // Howard Hinnant civil-from-days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);

    format!("{year:04}-{month:02}-{day:02} {hours:02}:{minutes:02}")
}

/// Toggle a single POSIX permission bit (e.g. `0o400`, `0o020`, `0o001`) on `perms`.
pub const fn toggle_permission_bit(perms: FilePermissions, bit: u32) -> FilePermissions {
    FilePermissions::from_mode(perms.mode() ^ (bit & 0o7777))
}

/// Format POSIX permissions as a 4-digit octal string (`0755`).
pub fn format_octal_mode(perms: FilePermissions) -> String {
    format!("{:04o}", perms.mode())
}

#[derive(Clone)]
enum CachedSftpState {
    Opening,
    Ready(Arc<dyn SftpClient>),
    Unsupported,
    Error(String),
}

struct ActiveSftpInner {
    active_session: Option<(SessionId, String)>,
    connecting_sessions: HashMap<SessionId, String>,
    cache: HashMap<SessionId, CachedSftpState>,
    engines: HashMap<SessionId, Arc<TerminalEngine>>,
}

/// Deduplicating tracker governing when terminal `OSC 7` changes trigger automatic SFTP navigation.
#[derive(Debug, Default)]
pub struct CwdFollowTracker {
    last_seen_cwd: HashMap<SessionId, String>,
}

impl CwdFollowTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Evaluate whether an observed terminal working directory should trigger auto-navigation.
    ///
    /// When `follow_enabled` is `false`, returns `None` without advancing `last_seen_cwd` so
    /// re-enabling Follow immediately synchronizes to the latest terminal directory.
    pub fn evaluate(
        &mut self,
        session_id: SessionId,
        observed_cwd: &str,
        follow_enabled: bool,
    ) -> Option<String> {
        if !follow_enabled {
            return None;
        }
        let norm = normalize_remote_path(observed_cwd);
        if norm.is_empty() || norm == "." {
            return None;
        }
        if self.last_seen_cwd.get(&session_id).map(String::as_str) == Some(norm.as_str()) {
            return None;
        }
        self.last_seen_cwd.insert(session_id, norm.clone());
        Some(norm)
    }

    /// Drop tracked CWD state for `session_id` (on tab close or Follow re-enable).
    pub fn remove_session(&mut self, session_id: SessionId) {
        self.last_seen_cwd.remove(&session_id);
    }
}

/// Snapshot representing what the active terminal tab supports over SFTP.
#[derive(Clone)]
pub enum ActiveSftpSnapshot {
    NoSession,
    ConnectingTerminal {
        title: String,
    },
    LocalShell {
        title: String,
    },
    OpeningSftp {
        session_id: SessionId,
        title: String,
    },
    Ready {
        session_id: SessionId,
        title: String,
        client: Arc<dyn SftpClient>,
    },
    Error {
        session_id: SessionId,
        title: String,
        message: String,
    },
}

/// Shared cache mapping active terminal [`SessionId`]s to lazily opened multiplexed [`SftpClient`]s.
pub struct ActiveSftpContext {
    inner: Mutex<ActiveSftpInner>,
    generation: AtomicU64,
    follow_cwd: AtomicBool,
    settings_store: Mutex<Option<AppSettingsStore>>,
}

/// GPUI Global hosting [`ActiveSftpContext`] across `WorkspaceView`, `TerminalPanel`, and `SftpExplorerPanel`.
pub(crate) struct WorkspaceSftpHandle {
    pub ctx: Arc<ActiveSftpContext>,
}

impl Global for WorkspaceSftpHandle {}

impl ActiveSftpContext {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(ActiveSftpInner {
                active_session: None,
                connecting_sessions: HashMap::new(),
                cache: HashMap::new(),
                engines: HashMap::new(),
            }),
            generation: AtomicU64::new(0),
            follow_cwd: AtomicBool::new(true),
            settings_store: Mutex::new(None),
        })
    }

    /// Configure initial `sftp_follow_cwd` preference and backing [`AppSettingsStore`].
    pub fn configure_settings(&self, follow_cwd: bool, store: AppSettingsStore) {
        self.follow_cwd.store(follow_cwd, Ordering::Release);
        *self.settings_store.lock().expect("sftp settings lock") = Some(store);
        self.bump_generation();
    }

    /// Return whether SFTP Explorer auto-follows terminal `OSC 7` working-directory changes.
    pub fn follow_cwd(&self) -> bool {
        self.follow_cwd.load(Ordering::Acquire)
    }

    /// Update the persisted `sftp_follow_cwd` toggle and notify observers.
    pub fn set_follow_cwd(&self, enabled: bool) {
        self.follow_cwd.store(enabled, Ordering::Release);
        if let Some(store) = self
            .settings_store
            .lock()
            .expect("sftp settings lock")
            .clone()
        {
            let mut settings = store.load_or_default();
            settings.sftp_follow_cwd = enabled;
            let _ = store.save(&settings);
        }
        self.bump_generation();
    }

    /// Associate a session's [`TerminalEngine`] so Explorer polls can observe `OSC 7` updates.
    pub fn set_session_engine(&self, session_id: SessionId, engine: Arc<TerminalEngine>) {
        self.inner
            .lock()
            .expect("active sftp lock")
            .engines
            .insert(session_id, engine);
        self.bump_generation();
    }

    /// Read `(session_id, working_dir, cwd_generation)` for the active session, if available.
    pub fn active_working_dir(&self) -> Option<(SessionId, String, u64)> {
        let (session_id, engine) = {
            let guard = self.inner.lock().expect("active sftp lock");
            let (session_id, _) = guard.active_session.as_ref()?;
            let engine = guard.engines.get(session_id)?;
            (*session_id, Arc::clone(engine))
        };
        let cwd_gen = engine.cwd_generation();
        let cwd = engine.working_dir()?;
        Some((session_id, cwd, cwd_gen))
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn bump_generation(&self) {
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Record an active tab that is still establishing its SSH connection.
    pub fn set_connecting_session(&self, session_id: SessionId, title: String) {
        {
            let mut guard = self.inner.lock().expect("active sftp lock");
            guard.active_session = Some((session_id, title.clone()));
            guard.connecting_sessions.insert(session_id, title);
        }
        self.bump_generation();
    }

    /// Activate `session_id` backed by `transport`, opening at most one multiplexed SFTP channel.
    pub fn set_active_session(
        self: &Arc<Self>,
        session_id: SessionId,
        title: String,
        transport: Arc<dyn SessionTransport>,
    ) {
        let should_open = {
            let mut guard = self.inner.lock().expect("active sftp lock");
            guard.active_session = Some((session_id, title));
            guard.connecting_sessions.remove(&session_id);
            if let std::collections::hash_map::Entry::Vacant(e) = guard.cache.entry(session_id) {
                e.insert(CachedSftpState::Opening);
                true
            } else {
                false
            }
        };
        self.bump_generation();

        if should_open {
            self.spawn_open_sftp(session_id, transport);
        }
    }

    /// Retry opening SFTP for `session_id` after an earlier channel/subsystem error.
    pub fn retry_open(
        self: &Arc<Self>,
        session_id: SessionId,
        transport: Arc<dyn SessionTransport>,
    ) {
        {
            let mut guard = self.inner.lock().expect("active sftp lock");
            guard.cache.insert(session_id, CachedSftpState::Opening);
        }
        self.bump_generation();
        self.spawn_open_sftp(session_id, transport);
    }

    /// Evict cached SFTP handles when a terminal tab closes.
    pub fn evict_session(&self, session_id: SessionId) {
        {
            let mut guard = self.inner.lock().expect("active sftp lock");
            guard.cache.remove(&session_id);
            guard.connecting_sessions.remove(&session_id);
            guard.engines.remove(&session_id);
            if guard
                .active_session
                .as_ref()
                .is_some_and(|(id, _)| *id == session_id)
            {
                guard.active_session = None;
            }
        }
        self.bump_generation();
    }

    /// Drop any stale cached SFTP client for `session_id` while SSH is reconnecting.
    pub fn handle_session_reconnecting(&self, session_id: SessionId) {
        {
            let mut guard = self.inner.lock().expect("active sftp lock");
            guard.cache.remove(&session_id);
            if let Some((_, title)) = guard
                .active_session
                .as_ref()
                .filter(|(id, _)| *id == session_id)
                .cloned()
            {
                guard.connecting_sessions.insert(session_id, title);
            }
        }
        self.bump_generation();
    }

    /// Evict stale cached SFTP state after SSH reconnects and re-open SFTP if `session_id` is active.
    pub fn handle_session_reconnected(
        self: &Arc<Self>,
        session_id: SessionId,
        transport: Arc<dyn SessionTransport>,
    ) {
        let should_open = {
            let mut guard = self.inner.lock().expect("active sftp lock");
            guard.cache.remove(&session_id);
            guard.connecting_sessions.remove(&session_id);
            let is_active = guard
                .active_session
                .as_ref()
                .is_some_and(|(id, _)| *id == session_id);
            if is_active {
                guard.cache.insert(session_id, CachedSftpState::Opening);
                true
            } else {
                false
            }
        };
        self.bump_generation();

        if should_open {
            self.spawn_open_sftp(session_id, transport);
        }
    }

    pub fn active_snapshot(&self) -> ActiveSftpSnapshot {
        let guard = self.inner.lock().expect("active sftp lock");
        let Some((session_id, title)) = guard.active_session.clone() else {
            return ActiveSftpSnapshot::NoSession;
        };
        match guard.cache.get(&session_id) {
            Some(CachedSftpState::Opening) => ActiveSftpSnapshot::OpeningSftp { session_id, title },
            Some(CachedSftpState::Ready(client)) => ActiveSftpSnapshot::Ready {
                session_id,
                title,
                client: Arc::clone(client),
            },
            Some(CachedSftpState::Unsupported) => ActiveSftpSnapshot::LocalShell { title },
            Some(CachedSftpState::Error(msg)) => ActiveSftpSnapshot::Error {
                session_id,
                title,
                message: msg.clone(),
            },
            None => {
                if guard.connecting_sessions.contains_key(&session_id) {
                    ActiveSftpSnapshot::ConnectingTerminal { title }
                } else {
                    ActiveSftpSnapshot::NoSession
                }
            }
        }
    }

    fn spawn_open_sftp(
        self: &Arc<Self>,
        session_id: SessionId,
        transport: Arc<dyn SessionTransport>,
    ) {
        let ctx = Arc::clone(self);
        tokio_handle().spawn(async move {
            let outcome = transport.open_sftp().await;
            let new_state = match outcome {
                Ok(Some(client)) => CachedSftpState::Ready(Arc::from(client)),
                Ok(None) => CachedSftpState::Unsupported,
                Err(err) => CachedSftpState::Error(err.to_string()),
            };

            let mut updated = false;
            {
                let mut guard = ctx.inner.lock().expect("active sftp lock");
                if let std::collections::hash_map::Entry::Occupied(mut e) =
                    guard.cache.entry(session_id)
                {
                    e.insert(new_state);
                    updated = true;
                }
            }
            if updated {
                ctx.bump_generation();
            }
        });
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NoticeKind {
    Info,
    Error,
}

#[derive(Debug, Clone)]
enum InlineDrawer {
    Mkdir {
        input: Entity<InputState>,
    },
    Rename {
        entry: SftpEntry,
        input: Entity<InputState>,
    },
    ConfirmDelete {
        entry: SftpEntry,
    },
    Chmod {
        entry: SftpEntry,
        perms: FilePermissions,
    },
}

/// Live Left-dock SFTP file browser bound to the active SSH terminal session.
pub struct SftpExplorerPanel {
    focus_handle: FocusHandle,
    sftp_ctx: Option<Arc<ActiveSftpContext>>,
    transfer_mgr: Option<Arc<TransferManager>>,
    remote_edit_mgr: Option<Arc<RemoteEditManager>>,
    last_seen_ctx_gen: u64,
    last_seen_edit_gen: u64,
    loaded_session: Option<SessionId>,
    session_paths: HashMap<SessionId, String>,
    current_path: String,
    path_input: Entity<InputState>,
    entries: Vec<SftpEntry>,
    active_edits: Vec<RemoteEditSnapshot>,
    cwd_tracker: CwdFollowTracker,
    last_seen_cwd_gen: Option<(SessionId, u64)>,
    selected_path: Option<String>,
    loading: bool,
    notice: Option<(NoticeKind, String)>,
    drawer: Option<InlineDrawer>,
    request_seq: u64,
    _subscriptions: Vec<Subscription>,
    _poll_task: Task<()>,
}

impl SftpExplorerPanel {
    /// Construct the live SFTP Explorer sharing workspace SFTP & transfer globals.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sftp_ctx = cx
            .try_global::<WorkspaceSftpHandle>()
            .map(|h| Arc::clone(&h.ctx));
        let transfer_mgr = cx
            .try_global::<WorkspaceTransferHandle>()
            .map(|h| Arc::clone(&h.manager));
        let remote_edit_mgr = cx
            .try_global::<WorkspaceRemoteEditHandle>()
            .map(|h| Arc::clone(&h.manager));

        let path_input = cx.new(|cx| InputState::new(window, cx).placeholder("/remote/path"));
        let path_sub = cx.subscribe_in(&path_input, window, |this, _, event, _window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                let target = this.path_input.read(cx).value().trim().to_owned();
                if !target.is_empty() {
                    this.navigate_to(normalize_remote_path(&target), false, cx);
                }
            }
        });

        let poll_task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(SFTP_POLL_INTERVAL).await;
                let keep_going = cx.update(|window, cx| {
                    let Some(panel) = this.upgrade() else {
                        return false;
                    };
                    panel.update(cx, |panel, cx| {
                        panel.sync_active_context(Some(window), cx);
                        panel.sync_cwd_follow(cx);
                        panel.sync_remote_edits(cx);
                    });
                    true
                });
                match keep_going {
                    Ok(true) => {}
                    Ok(false) | Err(_) => break,
                }
            }
        });

        let mut panel = Self {
            focus_handle: cx.focus_handle(),
            sftp_ctx,
            transfer_mgr,
            remote_edit_mgr,
            last_seen_ctx_gen: u64::MAX,
            last_seen_edit_gen: u64::MAX,
            loaded_session: None,
            session_paths: HashMap::new(),
            current_path: ".".to_owned(),
            path_input,
            entries: Vec::new(),
            active_edits: Vec::new(),
            cwd_tracker: CwdFollowTracker::new(),
            last_seen_cwd_gen: None,
            selected_path: None,
            loading: false,
            notice: None,
            drawer: None,
            request_seq: 0,
            _subscriptions: vec![path_sub],
            _poll_task: poll_task,
        };
        panel.sync_active_context(Some(window), cx);
        panel.sync_cwd_follow(cx);
        panel.sync_remote_edits(cx);
        panel
    }

    fn sync_active_context(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(ctx) = &self.sftp_ctx else {
            return;
        };
        let current_gen = ctx.generation();
        if current_gen == self.last_seen_ctx_gen {
            return;
        }
        self.last_seen_ctx_gen = current_gen;

        match ctx.active_snapshot() {
            ActiveSftpSnapshot::Ready {
                session_id, client, ..
            } => {
                if self.loaded_session != Some(session_id) {
                    self.loaded_session = Some(session_id);
                    self.last_seen_cwd_gen = None;
                    self.selected_path = None;
                    self.drawer = None;
                    self.notice = None;
                    self.active_edits = self
                        .remote_edit_mgr
                        .as_ref()
                        .map(|m| m.snapshot_edits(Some(session_id)))
                        .unwrap_or_default();
                    if let Some(saved_path) = self.session_paths.get(&session_id).cloned() {
                        self.current_path = saved_path.clone();
                        if let Some(win) = window {
                            self.path_input
                                .update(cx, |s, cx| s.set_value(saved_path, win, cx));
                        }
                        self.fetch_directory(session_id, client, false, cx);
                    } else {
                        self.fetch_directory(session_id, client, true, cx);
                    }
                }
            }
            ActiveSftpSnapshot::NoSession
            | ActiveSftpSnapshot::ConnectingTerminal { .. }
            | ActiveSftpSnapshot::LocalShell { .. }
            | ActiveSftpSnapshot::OpeningSftp { .. }
            | ActiveSftpSnapshot::Error { .. } => {
                if let Some(prev) = self.loaded_session.take() {
                    self.cwd_tracker.remove_session(prev);
                }
                self.last_seen_cwd_gen = None;
                self.entries.clear();
                self.active_edits.clear();
                self.selected_path = None;
                self.drawer = None;
                self.loading = false;
            }
        }
        cx.notify();
    }

    fn sync_cwd_follow(&mut self, cx: &mut Context<Self>) {
        let Some(ctx) = &self.sftp_ctx else {
            return;
        };
        if !ctx.follow_cwd() {
            return;
        }
        let Some((session_id, client)) = self.active_ready_client() else {
            return;
        };
        if self.loaded_session != Some(session_id) {
            return;
        }
        let Some((cwd_sid, cwd, cwd_gen)) = ctx.active_working_dir() else {
            return;
        };
        if cwd_sid != session_id || self.last_seen_cwd_gen == Some((cwd_sid, cwd_gen)) {
            return;
        }
        self.last_seen_cwd_gen = Some((cwd_sid, cwd_gen));

        let Some(target) = self.cwd_tracker.evaluate(session_id, &cwd, true) else {
            return;
        };
        if normalize_remote_path(&self.current_path) == target {
            return;
        }
        self.fetch_directory_target(session_id, client, Some(target), false, true, cx);
    }

    fn toggle_follow_cwd(&mut self, cx: &mut Context<Self>) {
        let Some(ctx) = self.sftp_ctx.as_ref().cloned() else {
            return;
        };
        let next = !ctx.follow_cwd();
        ctx.set_follow_cwd(next);
        if next {
            if let Some(sid) = self.loaded_session {
                self.cwd_tracker.remove_session(sid);
            }
            self.last_seen_cwd_gen = None;
            self.sync_cwd_follow(cx);
        } else {
            self.notice = Some((
                NoticeKind::Info,
                "Auto-follow CWD disabled (manual SFTP browsing).".to_owned(),
            ));
        }
        cx.notify();
    }

    fn sync_remote_edits(&mut self, cx: &mut Context<Self>) {
        let Some(mgr) = &self.remote_edit_mgr else {
            return;
        };
        let current_gen = mgr.generation();
        let session_filter = self.loaded_session;
        let current_matches_session = self
            .active_edits
            .iter()
            .all(|edit| Some(edit.session_id) == session_filter);
        if current_gen == self.last_seen_edit_gen && current_matches_session {
            return;
        }
        self.last_seen_edit_gen = current_gen;
        self.active_edits = match session_filter {
            Some(sid) => mgr.snapshot_edits(Some(sid)),
            None => Vec::new(),
        };
        cx.notify();
    }

    fn edit_remote_file(&mut self, remote_path: String, cx: &mut Context<Self>) {
        let Some((session_id, client)) = self.active_ready_client() else {
            return;
        };
        let (Some(edit_mgr), Some(transfer_mgr)) = (&self.remote_edit_mgr, &self.transfer_mgr)
        else {
            self.notice = Some((NoticeKind::Error, "Live edit manager unavailable.".into()));
            cx.notify();
            return;
        };
        edit_mgr.open_remote_file(
            session_id,
            client,
            Arc::clone(transfer_mgr),
            remote_path.clone(),
        );
        self.last_seen_edit_gen = u64::MAX;
        self.sync_remote_edits(cx);
        self.notice = Some((
            NoticeKind::Info,
            format!("Opened '{remote_path}' for live editing (saves auto-upload)."),
        ));
        cx.notify();
    }

    fn active_ready_client(&self) -> Option<(SessionId, Arc<dyn SftpClient>)> {
        let ctx = self.sftp_ctx.as_ref()?;
        match ctx.active_snapshot() {
            ActiveSftpSnapshot::Ready {
                session_id, client, ..
            } => Some((session_id, client)),
            _ => None,
        }
    }

    fn navigate_to(&mut self, path: String, resolve_home: bool, cx: &mut Context<Self>) {
        let Some((session_id, client)) = self.active_ready_client() else {
            return;
        };
        self.selected_path = None;
        self.drawer = None;
        let explicit = if resolve_home { None } else { Some(path) };
        self.fetch_directory_target(session_id, client, explicit, resolve_home, false, cx);
    }

    fn fetch_directory(
        &mut self,
        session_id: SessionId,
        client: Arc<dyn SftpClient>,
        resolve_home: bool,
        cx: &mut Context<Self>,
    ) {
        self.fetch_directory_target(session_id, client, None, resolve_home, false, cx);
    }

    fn fetch_directory_target(
        &mut self,
        session_id: SessionId,
        client: Arc<dyn SftpClient>,
        explicit_target: Option<String>,
        resolve_home: bool,
        is_auto_follow: bool,
        cx: &mut Context<Self>,
    ) {
        self.request_seq = self.request_seq.wrapping_add(1);
        let seq = self.request_seq;
        let requested_path = if resolve_home {
            ".".to_owned()
        } else {
            explicit_target.unwrap_or_else(|| self.current_path.clone())
        };
        self.loading = true;
        if !is_auto_follow {
            self.notice = None;
        }
        cx.notify();

        let join_handle = tokio_handle().spawn(async move {
            let effective_path = if resolve_home {
                client
                    .canonicalize(".")
                    .await
                    .unwrap_or_else(|_| "/".to_owned())
            } else {
                requested_path
            };
            match client.list_dir(&effective_path).await {
                Ok(list) => Ok((effective_path, list)),
                Err(err) => Err((effective_path, err)),
            }
        });

        cx.spawn(async move |this, cx| {
            let result = join_handle.await;
            let _ = this.update(cx, |panel, cx| {
                if panel.request_seq != seq || panel.loaded_session != Some(session_id) {
                    return;
                }
                panel.loading = false;
                match result {
                    Ok(Ok((resolved_path, entries))) => {
                        panel.current_path = resolved_path.clone();
                        panel.session_paths.insert(session_id, resolved_path);
                        panel.entries = entries;
                        panel.selected_path = None;
                        panel.notice = None;
                    }
                    Ok(Err((attempted_path, err))) => {
                        if is_auto_follow {
                            panel.notice = Some((
                                NoticeKind::Info,
                                format!("Auto-follow skipped '{attempted_path}': {err}"),
                            ));
                        } else {
                            panel.notice = Some((NoticeKind::Error, format!("SFTP error: {err}")));
                        }
                    }
                    Err(join_err) => {
                        panel.notice =
                            Some((NoticeKind::Error, format!("SFTP task error: {join_err}")));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn enqueue_upload_paths(&mut self, local_paths: &[PathBuf], cx: &mut Context<Self>) {
        let Some((session_id, client)) = self.active_ready_client() else {
            self.notice = Some((
                NoticeKind::Error,
                "Switch to a connected SSH session before uploading.".to_owned(),
            ));
            cx.notify();
            return;
        };
        let Some(mgr) = self.transfer_mgr.as_ref() else {
            return;
        };
        let policy = mgr.default_policy();
        let mut count = 0usize;
        for local_path in local_paths {
            if local_path.is_dir() {
                continue;
            }
            let Some(name) = local_path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let remote_target = join_remote_path(&self.current_path, name);
            mgr.enqueue_upload(
                session_id,
                Arc::clone(&client),
                local_path.clone(),
                remote_target,
                policy,
            );
            count += 1;
        }
        if count > 0 {
            self.notice = Some((
                NoticeKind::Info,
                format!("Queued {count} upload(s) in Transfers tab."),
            ));
        } else {
            self.notice = Some((
                NoticeKind::Error,
                "No regular local files selected for upload.".to_owned(),
            ));
        }
        cx.notify();
    }

    fn prompt_upload(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Select local file(s) to upload via SFTP".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let _ = this.update(cx, |panel, cx| {
                panel.enqueue_upload_paths(&paths, cx);
            });
        })
        .detach();
    }

    fn prompt_download_entry(&mut self, entry: SftpEntry, cx: &mut Context<Self>) {
        self.selected_path = Some(entry.path.clone());
        if entry.file_type == SftpFileType::Directory {
            self.notice = Some((
                NoticeKind::Error,
                "Directory download is not supported yet; select a file.".to_owned(),
            ));
            cx.notify();
            return;
        }
        let Some((session_id, client)) = self.active_ready_client() else {
            return;
        };
        let default_dir = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let receiver = cx.prompt_for_new_path(&default_dir, Some(&entry.name));
        let remote_path = entry.path;

        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(local_path))) = receiver.await else {
                return;
            };
            let _ = this.update(cx, |panel, cx| {
                if let Some(mgr) = panel.transfer_mgr.as_ref() {
                    let policy = mgr.default_policy();
                    mgr.enqueue_download(session_id, client, remote_path, local_path, policy);
                    panel.notice = Some((
                        NoticeKind::Info,
                        "Download queued in Transfers tab.".to_owned(),
                    ));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn open_mkdir_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("New directory name"));
        let fh = input.read(cx).focus_handle(cx);
        self.drawer = Some(InlineDrawer::Mkdir { input });
        window.focus(&fh, cx);
        cx.notify();
    }

    fn open_rename_drawer_for(
        &mut self,
        entry: SftpEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_path = Some(entry.path.clone());
        let current_name = entry.name.clone();
        let input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("New name");
            st.set_value(current_name, window, cx);
            st
        });
        let fh = input.read(cx).focus_handle(cx);
        self.drawer = Some(InlineDrawer::Rename { entry, input });
        window.focus(&fh, cx);
        cx.notify();
    }

    fn open_chmod_drawer_for(&mut self, entry: SftpEntry, cx: &mut Context<Self>) {
        self.selected_path = Some(entry.path.clone());
        let perms = entry
            .permissions
            .unwrap_or_else(|| FilePermissions::from_mode(0o644));
        self.drawer = Some(InlineDrawer::Chmod { entry, perms });
        cx.notify();
    }

    fn open_delete_drawer_for(&mut self, entry: SftpEntry, cx: &mut Context<Self>) {
        self.selected_path = Some(entry.path.clone());
        self.drawer = Some(InlineDrawer::ConfirmDelete { entry });
        cx.notify();
    }

    fn submit_drawer(&mut self, cx: &mut Context<Self>) {
        let Some(drawer) = self.drawer.take() else {
            return;
        };
        let Some((session_id, client)) = self.active_ready_client() else {
            return;
        };

        let task_future = match drawer {
            InlineDrawer::Mkdir { input } => {
                let raw = input.read(cx).value().trim().to_owned();
                if raw.is_empty() {
                    self.notice = Some((NoticeKind::Error, "Folder name cannot be empty.".into()));
                    cx.notify();
                    return;
                }
                let target = if raw.starts_with('/') {
                    normalize_remote_path(&raw)
                } else {
                    join_remote_path(&self.current_path, &raw)
                };
                tokio_handle().spawn(async move {
                    client.mkdir(&target).await?;
                    Ok::<_, core_types::TransportError>(format!("Created '{target}'."))
                })
            }
            InlineDrawer::Rename { entry, input } => {
                let raw = input.read(cx).value().trim().to_owned();
                if raw.is_empty() {
                    self.notice = Some((NoticeKind::Error, "New name cannot be empty.".into()));
                    cx.notify();
                    return;
                }
                let target = if raw.starts_with('/') {
                    normalize_remote_path(&raw)
                } else {
                    join_remote_path(&parent_remote_path(&entry.path), &raw)
                };
                let from = entry.path;
                tokio_handle().spawn(async move {
                    client.rename(&from, &target).await?;
                    Ok::<_, core_types::TransportError>(format!("Renamed to '{target}'."))
                })
            }
            InlineDrawer::ConfirmDelete { entry } => {
                let path = entry.path;
                let is_dir = entry.file_type == SftpFileType::Directory;
                tokio_handle().spawn(async move {
                    if is_dir {
                        client.remove_dir(&path).await?;
                    } else {
                        client.remove(&path).await?;
                    }
                    Ok::<_, core_types::TransportError>(format!("Removed '{path}'."))
                })
            }
            InlineDrawer::Chmod { entry, perms } => {
                let path = entry.path;
                tokio_handle().spawn(async move {
                    client.chmod(&path, perms).await?;
                    Ok::<_, core_types::TransportError>(format!(
                        "Updated permissions on '{path}' to {} ({}).",
                        format_octal_mode(perms),
                        perms.to_symbolic()
                    ))
                })
            }
        };

        cx.spawn(async move |this, cx| {
            let outcome = task_future.await;
            let _ = this.update(cx, |panel, cx| {
                match outcome {
                    Ok(Ok(msg)) => {
                        panel.notice = Some((NoticeKind::Info, msg));
                        if let Some((active_id, client)) = panel.active_ready_client()
                            && active_id == session_id
                        {
                            panel.fetch_directory(active_id, client, false, cx);
                        }
                    }
                    Ok(Err(err)) => {
                        panel.notice =
                            Some((NoticeKind::Error, format!("SFTP operation failed: {err}")));
                    }
                    Err(join_err) => {
                        panel.notice =
                            Some((NoticeKind::Error, format!("Task failed: {join_err}")));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_drawer(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let drawer = self.drawer.as_ref()?;
        let theme = cx.theme();
        let border = theme.border;
        let secondary = theme.secondary;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;

        match drawer {
            InlineDrawer::Mkdir { input } => Some(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .p(px(6.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(border)
                    .bg(secondary)
                    .child(div().text_xs().text_color(fg).child("Create Directory"))
                    .child(Input::new(input).xsmall())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(4.0))
                            .child(
                                Button::new("sftp-mkdir-ok")
                                    .xsmall()
                                    .primary()
                                    .label("Create")
                                    .on_click(cx.listener(|this, _ev, _w, cx| {
                                        this.submit_drawer(cx);
                                    })),
                            )
                            .child(
                                Button::new("sftp-drawer-cancel")
                                    .xsmall()
                                    .ghost()
                                    .label("Cancel")
                                    .on_click(cx.listener(|this, _ev, _w, cx| {
                                        this.drawer = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
            ),
            InlineDrawer::Rename { entry, input } => Some(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .p(px(6.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(border)
                    .bg(secondary)
                    .child(
                        div()
                            .text_xs()
                            .text_color(fg)
                            .child(format!("Rename '{}'", entry.name)),
                    )
                    .child(Input::new(input).xsmall())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(4.0))
                            .child(
                                Button::new("sftp-rename-ok")
                                    .xsmall()
                                    .primary()
                                    .label("Rename")
                                    .on_click(cx.listener(|this, _ev, _w, cx| {
                                        this.submit_drawer(cx);
                                    })),
                            )
                            .child(
                                Button::new("sftp-drawer-cancel")
                                    .xsmall()
                                    .ghost()
                                    .label("Cancel")
                                    .on_click(cx.listener(|this, _ev, _w, cx| {
                                        this.drawer = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
            ),
            InlineDrawer::ConfirmDelete { entry } => Some(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .p(px(6.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(border)
                    .bg(secondary)
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.danger)
                            .child(format!("Delete '{}'?", entry.path)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(4.0))
                            .child(
                                Button::new("sftp-delete-ok")
                                    .xsmall()
                                    .danger()
                                    .label("Delete")
                                    .on_click(cx.listener(|this, _ev, _w, cx| {
                                        this.submit_drawer(cx);
                                    })),
                            )
                            .child(
                                Button::new("sftp-drawer-cancel")
                                    .xsmall()
                                    .ghost()
                                    .label("Cancel")
                                    .on_click(cx.listener(|this, _ev, _w, cx| {
                                        this.drawer = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
            ),
            InlineDrawer::Chmod { entry, perms } => {
                let perms_val = *perms;
                let mode_readout = format!(
                    "{} ({})",
                    perms_val.to_symbolic(),
                    format_octal_mode(perms_val)
                );

                let mut matrix = div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .p(px(6.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(border)
                    .bg(secondary)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(fg)
                                    .child(format!("chmod: {}", entry.name)),
                            )
                            .child(div().text_xs().text_color(muted).child(mode_readout)),
                    );

                for (row_idx, (role, bits)) in [
                    ("Owner", [0o400u32, 0o200, 0o100]),
                    ("Group", [0o040u32, 0o020, 0o010]),
                    ("Other", [0o004u32, 0o002, 0o001]),
                ]
                .into_iter()
                .enumerate()
                {
                    let mut row = div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(4.0))
                        .child(div().w(px(44.0)).text_xs().text_color(muted).child(role));

                    for (col_idx, (label, bit)) in [("R", bits[0]), ("W", bits[1]), ("X", bits[2])]
                        .into_iter()
                        .enumerate()
                    {
                        let active = (perms_val.mode() & bit) != 0;
                        let btn = Button::new(("chmod-bit", row_idx * 3 + col_idx))
                            .xsmall()
                            .label(label);
                        let btn = if active { btn.primary() } else { btn.ghost() };
                        row = row.child(btn.on_click(cx.listener(move |this, _ev, _w, cx| {
                            if let Some(InlineDrawer::Chmod { perms, .. }) = this.drawer.as_mut() {
                                *perms = toggle_permission_bit(*perms, bit);
                            }
                            cx.notify();
                        })));
                    }
                    matrix = matrix.child(row);
                }

                Some(
                    matrix.child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(4.0))
                            .pt(px(2.0))
                            .child(
                                Button::new("sftp-chmod-apply")
                                    .xsmall()
                                    .primary()
                                    .label("Apply")
                                    .on_click(cx.listener(|this, _ev, _w, cx| {
                                        this.submit_drawer(cx);
                                    })),
                            )
                            .child(
                                Button::new("sftp-drawer-cancel")
                                    .xsmall()
                                    .ghost()
                                    .label("Cancel")
                                    .on_click(cx.listener(|this, _ev, _w, cx| {
                                        this.drawer = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
                )
            }
        }
    }
}

impl EventEmitter<PanelEvent> for SftpExplorerPanel {}

impl Focusable for SftpExplorerPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for SftpExplorerPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_SFTP
    }

    fn closable(&self, _cx: &App) -> bool {
        false
    }

    fn zoomable(&self, _cx: &App) -> bool {
        false
    }
}

impl Panel for SftpExplorerPanel {
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("SFTP"))
    }

    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        "SFTP"
    }

    fn inner_padding(&self, _cx: &App) -> bool {
        true
    }
}

impl Render for SftpExplorerPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let border = theme.border;
        let accent = theme.accent;
        let accent_fg = theme.accent_foreground;
        let primary = theme.primary;
        let danger = theme.danger;
        let secondary = theme.secondary;
        let success_fg = theme.success_foreground;
        let transparent = theme.transparent;
        let sidebar = theme.sidebar;

        let snapshot = self
            .sftp_ctx
            .as_ref()
            .map(|c| c.active_snapshot())
            .unwrap_or(ActiveSftpSnapshot::NoSession);

        match snapshot {
            ActiveSftpSnapshot::NoSession => div()
                .size_full()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(div().text_xs().text_color(fg).child("SFTP Explorer"))
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("No active terminal session selected."),
                )
                .into_any_element(),
            ActiveSftpSnapshot::ConnectingTerminal { title } => div()
                .size_full()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(div().text_xs().text_color(fg).child(title))
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("Connecting SSH session... SFTP will open once ready."),
                )
                .into_any_element(),
            ActiveSftpSnapshot::LocalShell { title } => div()
                .size_full()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(div().text_xs().text_color(fg).child(title))
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("Local shell active — switch to an SSH session to browse SFTP."),
                )
                .into_any_element(),
            ActiveSftpSnapshot::OpeningSftp { title, .. } => div()
                .size_full()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(div().text_xs().text_color(fg).child(title))
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("Opening multiplexed SFTP channel over SSH..."),
                )
                .into_any_element(),
            ActiveSftpSnapshot::Error { title, message, .. } => div()
                .size_full()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(div().text_xs().text_color(fg).child(title))
                .child(div().text_xs().text_color(danger).child(message))
                .into_any_element(),
            ActiveSftpSnapshot::Ready {
                session_id,
                title,
                client,
            } => {
                // Keep path bar synced smoothly when navigating by click or home resolution
                if self.path_input.read(cx).value().as_ref() != self.current_path.as_str()
                    && !self.path_input.read(cx).focus_handle(cx).is_focused(window)
                {
                    let p = self.current_path.clone();
                    self.path_input
                        .update(cx, |s, cx| s.set_value(p, window, cx));
                }

                let follow_enabled = self.sftp_ctx.as_ref().is_none_or(|c| c.follow_cwd());
                let follow_btn = {
                    let btn = Button::new("sftp-nav-follow")
                        .xsmall()
                        .icon(IconName::Link)
                        .label("Follow CWD");
                    if follow_enabled {
                        btn.secondary()
                    } else {
                        btn.ghost()
                    }
                    .tooltip("Follow terminal working directory")
                    .on_click(cx.listener(|this, _ev, _w, cx| {
                        this.toggle_follow_cwd(cx);
                    }))
                };
                let mut root = div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .overflow_hidden()
                    .bg(sidebar)
                    .px(px(8.0))
                    .py(px(6.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(accent_fg).child(title))
                            .child(div().text_xs().text_color(muted).child(if self.loading {
                                "Loading..."
                            } else {
                                "Ready"
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                Button::new("sftp-nav-up")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::ArrowUp)
                                    .tooltip("Parent directory")
                                    .on_click(cx.listener(|this, _ev, _w, cx| {
                                        let parent = parent_remote_path(&this.current_path);
                                        this.navigate_to(parent, false, cx);
                                    })),
                            )
                            .child(
                                Button::new("sftp-nav-home")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::House)
                                    .tooltip("Home directory")
                                    .on_click(cx.listener(|this, _ev, _w, cx| {
                                        this.navigate_to(".".to_owned(), true, cx);
                                    })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.path_input).xsmall().w_full()),
                            )
                            .child(follow_btn),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_nowrap()
                            .items_center()
                            .gap(px(4.0))
                            .child({
                                let client_ref = Arc::clone(&client);
                                Button::new("sftp-nav-refresh")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::RefreshCw)
                                    .tooltip("Refresh directory")
                                    .on_click(cx.listener(move |this, _ev, _w, cx| {
                                        this.fetch_directory(
                                            session_id,
                                            Arc::clone(&client_ref),
                                            false,
                                            cx,
                                        );
                                    }))
                            })
                            .child(
                                Button::new("sftp-act-upload")
                                    .xsmall()
                                    .primary()
                                    .icon(IconName::Upload)
                                    .label("Upload")
                                    .on_click(cx.listener(|this, _ev, _w, cx| {
                                        this.prompt_upload(cx);
                                    })),
                            )
                            .child(
                                Button::new("sftp-act-mkdir")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::FolderPlus)
                                    .label("+ Dir")
                                    .on_click(cx.listener(|this, _ev, win, cx| {
                                        this.open_mkdir_drawer(win, cx);
                                    })),
                            ),
                    );

                if let Some((kind, text)) = &self.notice {
                    let color = match kind {
                        NoticeKind::Info => fg,
                        NoticeKind::Error => danger,
                    };
                    root = root.child(
                        div()
                            .px(px(6.0))
                            .py(px(4.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(border)
                            .text_xs()
                            .text_color(color)
                            .child(text.clone()),
                    );
                }

                if let Some(drawer_el) = self.render_drawer(cx) {
                    root = root.child(drawer_el);
                }

                if !self.active_edits.is_empty() {
                    let mut edits_strip = div()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .p(px(6.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(border)
                        .bg(secondary)
                        .child(
                            div()
                                .text_xs()
                                .text_color(accent_fg)
                                .child(format!("Editing ({})", self.active_edits.len())),
                        );

                    for (edit_idx, edit) in self.active_edits.iter().enumerate() {
                        let edit_id = edit.id;
                        let status_color = match &edit.status {
                            RemoteEditStatus::Error(_) => danger,
                            RemoteEditStatus::Synced => success_fg,
                            RemoteEditStatus::Uploading | RemoteEditStatus::Downloading => {
                                accent_fg
                            }
                            RemoteEditStatus::Watching => muted,
                        };
                        let status_text = match &edit.status {
                            RemoteEditStatus::Error(msg) => format!("Error: {msg}"),
                            RemoteEditStatus::Synced if edit.upload_count > 0 => {
                                format!("{} ({}↑)", edit.status.label(), edit.upload_count)
                            }
                            other => other.label().to_owned(),
                        };

                        edits_strip = edits_strip.child(
                            div()
                                .id(("sftp-edit-row", edit_idx))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(fg)
                                                .child(edit.file_name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(status_color)
                                                .child(status_text),
                                        ),
                                )
                                .child(
                                    Button::new(("sftp-edit-stop", edit_idx))
                                        .xsmall()
                                        .ghost()
                                        .label("×")
                                        .on_click(cx.listener(move |this, _ev, _w, cx| {
                                            if let Some(mgr) = &this.remote_edit_mgr {
                                                mgr.stop_edit(edit_id);
                                                this.last_seen_edit_gen = u64::MAX;
                                                this.sync_remote_edits(cx);
                                            }
                                        })),
                                ),
                        );
                    }
                    root = root.child(edits_strip);
                }

                let mut list = div()
                    .id("sftp-file-list-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(border)
                    .p(px(4.0))
                    .drag_over::<ExternalPaths>(move |style, _, _, _| {
                        style.border_2().border_color(primary)
                    })
                    .on_drop::<ExternalPaths>(cx.listener(
                        |this, dropped: &ExternalPaths, _w, cx| {
                            this.enqueue_upload_paths(dropped.paths(), cx);
                        },
                    ));

                if self.entries.is_empty() && !self.loading {
                    list = list.child(
                        div()
                            .p(px(8.0))
                            .text_xs()
                            .text_color(muted)
                            .child("Empty directory — drop local files here to upload."),
                    );
                } else {
                    for (idx, entry) in self.entries.iter().enumerate() {
                        let selected = self.selected_path.as_deref() == Some(entry.path.as_str());
                        let (entry_icon, icon_color) = sftp_entry_icon(entry);
                        let meta_line = format!(
                            "{}  |  {}  |  {}",
                            if entry.file_type == SftpFileType::Directory {
                                "--".to_owned()
                            } else {
                                format_bytes(entry.size)
                            },
                            entry
                                .permissions
                                .map(|p| format!("{} ({})", p.to_symbolic(), format_octal_mode(p)))
                                .unwrap_or_else(|| "---------".to_owned()),
                            entry
                                .modified_unix
                                .map(format_unix_timestamp)
                                .unwrap_or_else(|| "--".to_owned()),
                        );
                        let row_path = entry.path.clone();
                        let ctx_entry = entry.clone();
                        let ctx_panel = cx.entity().clone();
                        let is_dir = entry.file_type == SftpFileType::Directory;

                        list = list.child(
                            div()
                                .id(("sftp-entry-row", idx))
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .px(px(6.0))
                                .py(px(4.0))
                                .rounded(px(4.0))
                                .bg(if selected { accent } else { transparent })
                                .on_click(cx.listener(move |this, ev: &ClickEvent, _w, cx| {
                                    this.selected_path = Some(row_path.clone());
                                    if ev.click_count() >= 2 {
                                        if is_dir {
                                            this.navigate_to(row_path.clone(), false, cx);
                                        } else {
                                            this.edit_remote_file(row_path.clone(), cx);
                                        }
                                    } else {
                                        cx.notify();
                                    }
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .min_w_0()
                                        .child(
                                            Icon::new(entry_icon)
                                                .size(px(14.0))
                                                .text_color(icon_color),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .overflow_hidden()
                                                .truncate()
                                                .text_xs()
                                                .text_color(fg)
                                                .child(entry.name.clone()),
                                        ),
                                )
                                .child(div().text_xs().text_color(muted).child(meta_line))
                                .context_menu(move |menu, _window, _cx| {
                                    build_sftp_entry_context_menu(
                                        menu,
                                        ctx_panel.clone(),
                                        ctx_entry.clone(),
                                    )
                                }),
                        );
                    }
                }

                root.child(list).into_any_element()
            }
        }
    }
}

fn build_sftp_entry_context_menu(
    menu: PopupMenu,
    panel: Entity<SftpExplorerPanel>,
    entry: SftpEntry,
) -> PopupMenu {
    let is_dir = entry.file_type == SftpFileType::Directory;
    let mut menu = menu;

    if is_dir {
        let open_panel = panel.clone();
        let open_path = entry.path.clone();
        menu = menu.item(
            PopupMenuItem::new("Open")
                .icon(IconName::FolderOpen)
                .on_click(move |_ev, _window, cx| {
                    let target = open_path.clone();
                    open_panel.update(cx, |p, cx| {
                        p.navigate_to(target, false, cx);
                    });
                }),
        );
    } else {
        let edit_panel = panel.clone();
        let edit_path = entry.path.clone();
        let dl_panel = panel.clone();
        let dl_entry = entry.clone();
        menu = menu
            .item(PopupMenuItem::new("Edit").icon(IconName::Pencil).on_click(
                move |_ev, _window, cx| {
                    let target = edit_path.clone();
                    edit_panel.update(cx, |p, cx| {
                        p.selected_path = Some(target.clone());
                        p.edit_remote_file(target, cx);
                    });
                },
            ))
            .item(
                PopupMenuItem::new("Download")
                    .icon(IconName::Download)
                    .on_click(move |_ev, _window, cx| {
                        let target = dl_entry.clone();
                        dl_panel.update(cx, |p, cx| {
                            p.prompt_download_entry(target, cx);
                        });
                    }),
            );
    }

    let rename_panel = panel.clone();
    let rename_entry = entry.clone();
    let chmod_panel = panel.clone();
    let chmod_entry = entry.clone();
    let del_panel = panel;
    let del_entry = entry;

    menu.item(
        PopupMenuItem::new("Rename")
            .icon(IconName::FilePen)
            .on_click(move |_ev, window, cx| {
                let target = rename_entry.clone();
                rename_panel.update(cx, |p, cx| {
                    p.open_rename_drawer_for(target, window, cx);
                });
            }),
    )
    .item(
        PopupMenuItem::new("Chmod")
            .icon(IconName::SlidersHorizontal)
            .on_click(move |_ev, _window, cx| {
                let target = chmod_entry.clone();
                chmod_panel.update(cx, |p, cx| {
                    p.open_chmod_drawer_for(target, cx);
                });
            }),
    )
    .separator()
    .item(
        PopupMenuItem::new("Delete")
            .icon(IconName::Trash)
            .danger()
            .on_click(move |_ev, _window, cx| {
                let target = del_entry.clone();
                del_panel.update(cx, |p, cx| {
                    p.open_delete_drawer_for(target, cx);
                });
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_path_helpers_normalize_join_and_resolve_parent() {
        assert_eq!(normalize_remote_path(""), ".");
        assert_eq!(normalize_remote_path("/var//log/../www/"), "/var/www");
        assert_eq!(normalize_remote_path("///"), "/");
        assert_eq!(join_remote_path("/", "etc"), "/etc");
        assert_eq!(join_remote_path("/home/alice/", ".ssh"), "/home/alice/.ssh");
        assert_eq!(parent_remote_path("/home/alice"), "/home");
        assert_eq!(parent_remote_path("/home"), "/");
        assert_eq!(parent_remote_path("/"), "/");
    }

    #[test]
    fn formatting_and_chmod_bit_toggling_helpers_work_accurately() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(format_speed(0), "--");
        assert_eq!(format_speed(1024 * 1024), "1.0 MiB/s");
        assert_eq!(format_unix_timestamp(0), "1970-01-01 00:00");
        assert_eq!(format_unix_timestamp(1_700_000_000), "2023-11-14 22:13");

        let base = FilePermissions::from_mode(0o644);
        assert_eq!(base.to_symbolic(), "rw-r--r--");
        assert_eq!(format_octal_mode(base), "0644");

        let with_exec = toggle_permission_bit(base, 0o111);
        assert_eq!(with_exec.to_symbolic(), "rwxr-xr-x");
        assert_eq!(format_octal_mode(with_exec), "0755");
    }

    #[test]
    fn cwd_follow_tracker_dedups_preserves_manual_nav_and_persists_toggle() {
        let sid = uuid::Uuid::new_v4();
        let mut tracker = CwdFollowTracker::new();

        // Disabled follow never advances tracking so turning it ON syncs immediately.
        assert_eq!(tracker.evaluate(sid, "/var/log", false), None);
        assert_eq!(
            tracker.evaluate(sid, "/var/log/", true),
            Some("/var/log".to_owned())
        );

        // Repeated prompts at the same directory deduplicate cleanly (preserving manual SFTP nav).
        assert_eq!(tracker.evaluate(sid, "/var/log", true), None);
        assert_eq!(tracker.evaluate(sid, "/var//log/.", true), None);

        // New OSC 7 directory resumes following.
        assert_eq!(
            tracker.evaluate(sid, "/etc/nginx", true),
            Some("/etc/nginx".to_owned())
        );
        assert_eq!(tracker.evaluate(sid, "/etc/nginx", true), None);

        // Removing session resets CWD history for that session ID.
        tracker.remove_session(sid);
        assert_eq!(
            tracker.evaluate(sid, "/etc/nginx", true),
            Some("/etc/nginx".to_owned())
        );

        // ActiveSftpContext persists `sftp_follow_cwd` into settings.json while keeping theme.
        let dir = tempfile::tempdir().expect("tempdir");
        let store = AppSettingsStore::at_path(dir.path().join("settings.json"));
        store
            .save(&crate::theme::AppSettings {
                theme: crate::theme::ThemeId::Dracula,
                sftp_follow_cwd: true,
                ..crate::theme::AppSettings::default()
            })
            .expect("seed settings");

        let ctx = ActiveSftpContext::new();
        ctx.configure_settings(true, store.clone());
        assert!(ctx.follow_cwd());

        ctx.set_follow_cwd(false);
        assert!(!ctx.follow_cwd());
        let loaded = store.load().expect("reload settings");
        assert_eq!(loaded.theme, crate::theme::ThemeId::Dracula);
        assert!(!loaded.sftp_follow_cwd);
    }

    #[tokio::test]
    async fn active_sftp_context_evicts_and_reopens_handle_on_reconnect() {
        use core_types::{Bytes, SftpClient, TerminalSize, TransportResult, async_trait};
        use std::sync::atomic::AtomicUsize;

        struct CountingSftpTransport {
            opens: AtomicUsize,
        }

        #[async_trait]
        impl SessionTransport for CountingSftpTransport {
            async fn send_input(&self, _data: Bytes) -> TransportResult<()> {
                Ok(())
            }
            async fn resize(&self, _size: TerminalSize) -> TransportResult<()> {
                Ok(())
            }
            async fn exec_oneshot(&self, _command: &str) -> TransportResult<String> {
                Ok(String::new())
            }
            async fn open_sftp(&self) -> TransportResult<Option<Box<dyn SftpClient>>> {
                self.opens.fetch_add(1, Ordering::AcqRel);
                Ok(None)
            }
            async fn close(&self) -> TransportResult<()> {
                Ok(())
            }
        }

        let sid = uuid::Uuid::new_v4();
        let transport_impl = Arc::new(CountingSftpTransport {
            opens: AtomicUsize::new(0),
        });
        let transport: Arc<dyn SessionTransport> = transport_impl.clone();
        let ctx = ActiveSftpContext::new();

        ctx.set_active_session(sid, "prod".to_owned(), Arc::clone(&transport));
        tokio::time::timeout(Duration::from_secs(2), async {
            while transport_impl.opens.load(Ordering::Acquire) < 1
                || matches!(
                    ctx.active_snapshot(),
                    ActiveSftpSnapshot::OpeningSftp { .. }
                )
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("initial open_sftp completed");

        let gen_before = ctx.generation();
        ctx.handle_session_reconnecting(sid);
        assert!(ctx.generation() > gen_before);
        assert!(matches!(
            ctx.active_snapshot(),
            ActiveSftpSnapshot::ConnectingTerminal { .. }
        ));

        ctx.handle_session_reconnected(sid, transport);
        tokio::time::timeout(Duration::from_secs(2), async {
            while transport_impl.opens.load(Ordering::Acquire) < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("reconnected open_sftp triggered");
        assert_eq!(transport_impl.opens.load(Ordering::Acquire), 2);
    }

    #[test]
    fn sftp_entry_icon_maps_directories_symlinks_and_file_extensions() {
        let make = |name: &str, file_type: SftpFileType| SftpEntry {
            name: name.to_owned(),
            path: format!("/{name}"),
            file_type,
            size: 0,
            permissions: None,
            modified_unix: None,
            uid: None,
            gid: None,
        };

        assert_eq!(
            sftp_entry_icon(&make("etc", SftpFileType::Directory)),
            (IconName::Folder, rgb(DIRECTION_A_STAGING).into())
        );
        assert_eq!(
            sftp_entry_icon(&make("current", SftpFileType::Symlink)),
            (IconName::FileSymlink, rgb(DIRECTION_A_ACCENT).into())
        );
        assert_eq!(
            sftp_entry_icon(&make("main.rs", SftpFileType::File)).0,
            IconName::FileCode
        );
        assert_eq!(
            sftp_entry_icon(&make("deploy.sh", SftpFileType::File)).0,
            IconName::FileCode
        );
        assert_eq!(
            sftp_entry_icon(&make("Cargo.toml", SftpFileType::File)).0,
            IconName::FileCog
        );
        assert_eq!(
            sftp_entry_icon(&make("config.YAML", SftpFileType::File)).0,
            IconName::FileCog
        );
        assert_eq!(
            sftp_entry_icon(&make("backup.tar.gz", SftpFileType::File)).0,
            IconName::FileArchive
        );
        assert_eq!(
            sftp_entry_icon(&make("logo.svg", SftpFileType::File)).0,
            IconName::FileImage
        );
        assert_eq!(
            sftp_entry_icon(&make("README.md", SftpFileType::File)).0,
            IconName::FileText
        );
        assert_eq!(
            sftp_entry_icon(&make("syslog.log", SftpFileType::File)).0,
            IconName::FileText
        );
        assert_eq!(
            sftp_entry_icon(&make("Makefile", SftpFileType::File)),
            (IconName::File, rgb(DIRECTION_A_MUTED).into())
        );
        assert_eq!(
            sftp_entry_icon(&make("socket", SftpFileType::Other)),
            (IconName::File, rgb(DIRECTION_A_MUTED).into())
        );
    }
}
