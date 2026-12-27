//! Live Left-dock Session Manager backed by [`vault::VaultStore`].

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use core_types::{
    AuthMethod, DEFAULT_SERIAL_BAUD_RATE, DEFAULT_TELNET_PORT, DEFAULT_TELNET_TERM_TYPE,
    ExpectResponse, ExpectRule, ProtocolKind, SecretString, SerialConfig, SerialDataBits,
    SerialFlowControl, SerialParity, SerialStopBits, SessionId, SessionProfile, TabColor,
    TelnetConfig, VaultResult, new_session_id,
};
use gpui_kit::assets::IconName;
use gpui_kit::{
    App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    Global, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    WeakEntity, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonCustomVariant, ButtonVariants as _},
        dock::{BasePanel, Panel, PanelEvent},
        input::{Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    },
    div,
    prelude::FluentBuilder as _,
    px, rgb,
};
use intelligence::ExpectEngine;
use protocol::{SerialPortDescriptor, list_serial_ports};
use vault::{
    FolderNode, ImportReport, SessionTree, VaultStatus, VaultStore, format_folder_path,
    parse_folder_path,
};

use crate::terminal_view::tokio_handle;
use crate::theme::RADIUS_INPUT;
use crate::workspace::WorkspaceView;
use crate::workspace::layout::PANEL_SESSIONS;
use crate::workspace::panels::tab_color_to_hsla;
use crate::workspace::session_launcher::default_openssh_config_path;

fn epoch_secs_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Lock-free activity timer enforcing automatic master-key locking after `timeout_secs` of idle time.
#[derive(Debug)]
pub struct VaultIdleLockMonitor {
    last_activity_secs: AtomicU64,
    timeout_secs: AtomicU64,
    lock_generation: AtomicU64,
}

impl VaultIdleLockMonitor {
    pub fn new(timeout_secs: u64) -> Self {
        Self::with_clock(timeout_secs, epoch_secs_now())
    }

    pub fn with_clock(timeout_secs: u64, now_secs: u64) -> Self {
        Self {
            last_activity_secs: AtomicU64::new(now_secs),
            timeout_secs: AtomicU64::new(timeout_secs),
            lock_generation: AtomicU64::new(0),
        }
    }

    pub fn timeout_secs(&self) -> u64 {
        self.timeout_secs.load(Ordering::Acquire)
    }

    pub fn set_timeout_secs(&self, timeout_secs: u64) {
        self.timeout_secs.store(timeout_secs, Ordering::Release);
    }

    pub fn lock_generation(&self) -> u64 {
        self.lock_generation.load(Ordering::Acquire)
    }

    pub fn record_activity(&self) {
        self.record_activity_at(epoch_secs_now());
    }

    pub fn record_activity_at(&self, now_secs: u64) {
        self.last_activity_secs.store(now_secs, Ordering::Release);
    }

    /// Lock `store` if the vault is currently unlocked and idle time meets `timeout_secs`.
    pub fn check_and_lock(&self, store: &VaultStore) -> bool {
        self.check_and_lock_at(store, epoch_secs_now())
    }

    pub fn check_and_lock_at(&self, store: &VaultStore, now_secs: u64) -> bool {
        let timeout = self.timeout_secs.load(Ordering::Acquire);
        if timeout == 0 {
            return false;
        }
        let last = self.last_activity_secs.load(Ordering::Acquire);
        if now_secs.saturating_sub(last) < timeout {
            return false;
        }
        if store.status().ok() != Some(VaultStatus::Unlocked) {
            return false;
        }
        store.lock();
        self.last_activity_secs.store(now_secs, Ordering::Release);
        self.lock_generation.fetch_add(1, Ordering::AcqRel);
        true
    }
}

/// Workspace-level singleton handle sharing one opened [`VaultStore`] across panels.
pub(crate) struct WorkspaceVaultHandle {
    pub store: Result<Arc<VaultStore>, String>,
    pub workspace: WeakEntity<WorkspaceView>,
    pub idle_lock: Arc<VaultIdleLockMonitor>,
}

impl Global for WorkspaceVaultHandle {}

/// Flattened display row for headless and UI rendering of the session tree.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum SessionTreeRow {
    Folder {
        path: String,
        name: String,
        depth: usize,
        expanded: bool,
        session_count: usize,
    },
    Session {
        profile: SessionProfile,
        depth: usize,
    },
}

/// Flatten a hierarchical [`SessionTree`] honoring folder expand/collapse state.
pub fn flatten_session_tree(
    tree: &SessionTree,
    collapsed_folders: &HashSet<String>,
) -> Vec<SessionTreeRow> {
    let mut rows = Vec::new();
    for folder in &tree.folders {
        push_folder_rows(folder, 0, collapsed_folders, &mut rows);
    }
    for session in &tree.root_sessions {
        rows.push(SessionTreeRow::Session {
            profile: session.clone(),
            depth: 0,
        });
    }
    rows
}

fn push_folder_rows(
    node: &FolderNode,
    depth: usize,
    collapsed_folders: &HashSet<String>,
    out: &mut Vec<SessionTreeRow>,
) {
    let expanded = !collapsed_folders.contains(&node.path);
    out.push(SessionTreeRow::Folder {
        path: node.path.clone(),
        name: node.name.clone(),
        depth,
        expanded,
        session_count: count_subtree_sessions(node),
    });

    if expanded {
        for child_folder in &node.folders {
            push_folder_rows(child_folder, depth + 1, collapsed_folders, out);
        }
        for session in &node.sessions {
            out.push(SessionTreeRow::Session {
                profile: session.clone(),
                depth: depth + 1,
            });
        }
    }
}

fn count_subtree_sessions(node: &FolderNode) -> usize {
    node.sessions.len()
        + node
            .folders
            .iter()
            .map(count_subtree_sessions)
            .sum::<usize>()
}

/// Collect unique session tags sorted case-insensitively.
pub fn collect_all_tags(sessions: &[SessionProfile]) -> Vec<String> {
    let mut seen_lower = HashSet::new();
    let mut tags = Vec::new();
    for session in sessions {
        for tag in &session.tags {
            let trimmed = tag.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            if seen_lower.insert(lower) {
                tags.push(trimmed.to_owned());
            }
        }
    }
    tags.sort_by(|a, b| {
        a.to_ascii_lowercase()
            .cmp(&b.to_ascii_lowercase())
            .then_with(|| a.cmp(b))
    });
    tags
}

/// Precomputed tree snapshot loaded off the GPUI UI thread for [`SessionManagerPanel`].
#[derive(Debug, Clone)]
pub struct SessionManagerSnapshot {
    pub vault_status: VaultStatus,
    pub all_sessions: Vec<SessionProfile>,
    pub available_tags: Vec<String>,
    pub next_selected_tag: Option<String>,
    pub rows: Vec<SessionTreeRow>,
}

/// Load vault status, session profiles, tag chips, and visible tree rows (blocking-safe helper).
pub fn load_session_manager_snapshot(
    vault: &VaultStore,
    query: &str,
    selected_tag: Option<&str>,
    collapsed_folders: &HashSet<String>,
) -> Result<SessionManagerSnapshot, String> {
    let vault_status = vault
        .status()
        .map_err(|err| format!("Failed to inspect vault status: {err}"))?;
    let all_sessions = vault
        .list_sessions()
        .map_err(|err| format!("Failed to load sessions: {err}"))?;
    let available_tags = collect_all_tags(&all_sessions);
    let next_selected_tag = selected_tag.and_then(|sel| {
        available_tags
            .iter()
            .any(|tag| tag.eq_ignore_ascii_case(sel))
            .then(|| sel.to_owned())
    });
    let rows = build_session_rows(
        vault,
        query,
        next_selected_tag.as_deref(),
        collapsed_folders,
    )
    .map_err(|err| format!("Failed to build session tree: {err}"))?;

    Ok(SessionManagerSnapshot {
        vault_status,
        all_sessions,
        available_tags,
        next_selected_tag,
        rows,
    })
}

/// Vault Argon2id key-derivation / unlock operation executed off the GPUI main thread.
pub enum VaultKdfOp {
    Initialize(SecretString),
    Unlock(SecretString),
    ChangeMasterPassword {
        current: SecretString,
        new_password: SecretString,
    },
}

/// Execute Argon2id KDF and encrypted vault state transitions on Tokio's blocking pool.
pub async fn run_vault_kdf_blocking(store: Arc<VaultStore>, op: VaultKdfOp) -> VaultResult<()> {
    tokio_handle()
        .spawn_blocking(move || {
            let res = match &op {
                VaultKdfOp::Initialize(secret) => store.initialize(secret),
                VaultKdfOp::Unlock(secret) => store.unlock(secret),
                VaultKdfOp::ChangeMasterPassword {
                    current,
                    new_password,
                } => store.change_master_password(current, new_password),
            };
            drop(op);
            res
        })
        .await
        .map_err(|err| core_types::VaultError::Storage(format!("vault worker panicked: {err}")))?
}

/// Summary returned by [`run_batch_import_blocking`].
#[derive(Debug, Clone, Default)]
pub struct BatchImportSummary {
    pub imported: usize,
    pub skipped: usize,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

/// Import PuTTY `.reg` or Xshell `.xsh`/directory exports off the GPUI main thread.
pub async fn run_batch_import_blocking(
    store: Arc<VaultStore>,
    paths: Vec<PathBuf>,
    allow_directories: bool,
) -> BatchImportSummary {
    tokio_handle()
        .spawn_blocking(move || {
            let mut summary = BatchImportSummary::default();
            for path in &paths {
                let res = if !allow_directories {
                    store.import_putty_reg_file(path, Some("PuTTY"))
                } else if path.is_dir() {
                    store.import_xshell_dir(path, Some("Xshell"))
                } else {
                    store.import_xshell_file(path, Some("Xshell"))
                };

                match res {
                    Ok(report) => {
                        summary.imported += report.imported_sessions.len();
                        summary.skipped += report.skipped_patterns.len();
                        summary.warnings.extend(report.warnings);
                    }
                    Err(err) => summary.errors.push(format!("{}: {err}", path.display())),
                }
            }
            summary
        })
        .await
        .unwrap_or_else(|err| BatchImportSummary {
            errors: vec![format!("import worker panicked: {err}")],
            ..Default::default()
        })
}

/// Import OpenSSH config file entries off the GPUI main thread.
pub async fn run_openssh_import_blocking(
    store: Arc<VaultStore>,
    config_path: PathBuf,
) -> VaultResult<ImportReport> {
    tokio_handle()
        .spawn_blocking(move || store.import_openssh_config_file(&config_path, Some("OpenSSH")))
        .await
        .map_err(|err| core_types::VaultError::Storage(format!("import worker panicked: {err}")))?
}

/// Build tree rows for either unfiltered hierarchical browsing or filtered search results.
pub fn build_session_rows(
    vault: &VaultStore,
    query: &str,
    selected_tag: Option<&str>,
    collapsed_folders: &HashSet<String>,
) -> VaultResult<Vec<SessionTreeRow>> {
    if query.trim().is_empty() && selected_tag.is_none() {
        let tree = vault.build_session_tree()?;
        Ok(flatten_session_tree(&tree, collapsed_folders))
    } else {
        let matches = vault.search_sessions(query, selected_tag)?;
        Ok(matches
            .into_iter()
            .map(|profile| SessionTreeRow::Session { profile, depth: 0 })
            .collect())
    }
}

fn format_import_report_banner(source: &str, report: &ImportReport, path: &Path) -> String {
    let mut msg = format!(
        "Imported {} {source} session(s) from {}",
        report.imported_sessions.len(),
        path.display()
    );
    if !report.skipped_patterns.is_empty() {
        msg.push_str(&format!(
            ", skipped {} pattern(s)",
            report.skipped_patterns.len()
        ));
    }
    if let Some(first_warn) = report.warnings.first() {
        msg.push_str(&format!(" ({first_warn})"));
    }
    msg
}

/// Short protocol badge displayed on session rows (`SSH`, `LOCAL`, `SER`, `TEL`).
pub fn protocol_badge(protocol: ProtocolKind) -> &'static str {
    match protocol {
        ProtocolKind::Ssh => "SSH",
        ProtocolKind::LocalPty => "LOCAL",
        ProtocolKind::Serial => "SER",
        ProtocolKind::Telnet => "TEL",
    }
}

/// Concise protocol-aware target subtitle displayed beneath a session row name.
pub fn format_session_subtitle(profile: &SessionProfile) -> String {
    match profile.protocol {
        ProtocolKind::LocalPty => "Local PTY".to_owned(),
        ProtocolKind::Serial => {
            let cfg = profile.effective_serial_config();
            if cfg.port_name.trim().is_empty() {
                cfg.summary()
            } else {
                format!("{} · {}", cfg.port_name, cfg.summary())
            }
        }
        ProtocolKind::Telnet => {
            let cfg = profile.effective_telnet_config();
            if cfg.port != DEFAULT_TELNET_PORT {
                format!("{}:{}", cfg.host, cfg.port)
            } else {
                cfg.host
            }
        }
        ProtocolKind::Ssh => {
            let user_prefix = profile
                .username
                .as_deref()
                .filter(|u| !u.is_empty())
                .map(|u| format!("{u}@"))
                .unwrap_or_default();
            if profile.port > 0 && profile.port != 22 {
                format!("{user_prefix}{}:{}", profile.host, profile.port)
            } else {
                format!("{user_prefix}{}", profile.host)
            }
        }
    }
}

/// Split a comma-separated tag input into trimmed, deduplicated tags.
pub fn parse_tags_csv(input: &str) -> Vec<String> {
    let mut seen_lower = HashSet::new();
    let mut tags = Vec::new();
    for part in input.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen_lower.insert(trimmed.to_ascii_lowercase()) {
            tags.push(trimmed.to_owned());
        }
    }
    tags
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuthKind {
    Agent,
    Password,
    PublicKey,
}

impl AuthKind {
    fn from_method(method: &AuthMethod) -> Self {
        match method {
            AuthMethod::Agent => Self::Agent,
            AuthMethod::Password | AuthMethod::KeyboardInteractive => Self::Password,
            AuthMethod::PublicKey { .. } => Self::PublicKey,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VaultDrawerMode {
    Initialize,
    Unlock,
    ChangePassword,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NoticeKind {
    Info,
    Error,
}

#[derive(Debug, Clone)]
struct NoticeBanner {
    kind: NoticeKind,
    text: String,
}

#[derive(Debug, Clone)]
enum FolderEditorMode {
    Create,
    Rename {
        old_path: String,
    },
    MoveSession {
        session_id: SessionId,
        session_name: String,
    },
}

struct VaultDrawerState {
    mode: VaultDrawerMode,
    current_password: Entity<InputState>,
    password: Entity<InputState>,
    confirm_password: Entity<InputState>,
    busy: bool,
    generation: u64,
    error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

struct SessionEditorState {
    editing_id: Option<SessionId>,
    protocol: ProtocolKind,
    auth_kind: AuthKind,
    tab_color: Option<TabColor>,
    forward_agent: bool,
    jump_host: Option<SessionId>,
    existing_forwards: Vec<core_types::PortForwardRule>,
    name: Entity<InputState>,
    folder: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    username: Entity<InputState>,
    identity_file: Entity<InputState>,
    secret: Entity<InputState>,
    tags: Entity<InputState>,
    keepalive: Entity<InputState>,
    serial_baud_rate: Entity<InputState>,
    serial_data_bits: SerialDataBits,
    serial_stop_bits: SerialStopBits,
    serial_parity: SerialParity,
    serial_flow_control: SerialFlowControl,
    serial_ports: Vec<SerialPortDescriptor>,
    serial_ports_loading: bool,
    serial_ports_error: Option<String>,
    telnet_term_type: Entity<InputState>,
    expect_expanded: bool,
    expect_rules: Vec<ExpectRule>,
    expect_pattern: Entity<InputState>,
    expect_response: Entity<InputState>,
    expect_delay_ms: Entity<InputState>,
    expect_is_regex: bool,
    expect_send_newline: bool,
    expect_once: bool,
    error: Option<String>,
}

/// Immutable snapshot of the live session editor for the workspace-level modal overlay.
#[derive(Clone)]
pub(crate) struct SessionEditorView {
    pub editing: bool,
    pub protocol: ProtocolKind,
    pub auth_kind: AuthKind,
    pub tab_color: Option<TabColor>,
    pub forward_agent: bool,
    pub jump_hosts: Vec<(SessionId, String)>,
    pub jump_label: String,
    pub name: Entity<InputState>,
    pub folder: Entity<InputState>,
    pub host: Entity<InputState>,
    pub port: Entity<InputState>,
    pub username: Entity<InputState>,
    pub identity_file: Entity<InputState>,
    pub secret: Entity<InputState>,
    pub tags: Entity<InputState>,
    pub keepalive: Entity<InputState>,
    pub serial_baud_rate: Entity<InputState>,
    pub serial_data_bits: SerialDataBits,
    pub serial_stop_bits: SerialStopBits,
    pub serial_parity: SerialParity,
    pub serial_flow_control: SerialFlowControl,
    pub serial_ports: Vec<SerialPortDescriptor>,
    pub serial_ports_loading: bool,
    pub serial_ports_error: Option<String>,
    pub telnet_term_type: Entity<InputState>,
    pub expect_expanded: bool,
    pub expect_rules: Vec<ExpectRule>,
    pub expect_pattern: Entity<InputState>,
    pub expect_response: Entity<InputState>,
    pub expect_delay_ms: Entity<InputState>,
    pub expect_is_regex: bool,
    pub expect_send_newline: bool,
    pub expect_once: bool,
    pub error: Option<String>,
}

impl SessionEditorView {
    pub fn is_public_key(&self) -> bool {
        self.auth_kind == AuthKind::PublicKey
    }
}

struct FolderEditorState {
    mode: FolderEditorMode,
    input: Entity<InputState>,
}

#[derive(Clone)]
struct DraggedSession {
    id: SessionId,
    name: SharedString,
}

struct DraggedSessionPreview {
    name: SharedString,
}

impl Render for DraggedSessionPreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(10.0))
            .py(px(5.0))
            .rounded(px(RADIUS_INPUT))
            .border_1()
            .border_color(theme.primary)
            .bg(theme.muted)
            .text_xs()
            .text_color(theme.foreground)
            .child(
                Icon::new(IconName::Terminal)
                    .size(px(12.0))
                    .text_color(theme.primary),
            )
            .child(self.name.clone())
    }
}

fn build_session_action_menu(
    menu: PopupMenu,
    panel: Entity<SessionManagerPanel>,
    profile: SessionProfile,
) -> PopupMenu {
    let connect_panel = panel.clone();
    let connect_id = profile.id;
    let edit_panel = panel.clone();
    let edit_profile = profile.clone();
    let dup_panel = panel.clone();
    let dup_id = profile.id;
    let clone_panel = panel.clone();
    let clone_id = profile.id;
    let move_panel = panel.clone();
    let move_id = profile.id;
    let move_name = profile.name.clone();
    let move_current_folder = format_folder_path(&profile.folder);
    let del_panel = panel;
    let del_profile = profile;

    menu.item(PopupMenuItem::new("Connect").icon(IconName::Play).on_click(
        move |_ev, window, cx| {
            connect_panel.update(cx, |p, cx| {
                p.launch_session(connect_id, window, cx);
            });
        },
    ))
    .item(
        PopupMenuItem::new("Duplicate")
            .icon(IconName::Copy)
            .on_click(move |_ev, window, cx| {
                dup_panel.update(cx, |p, cx| {
                    p.launch_session(dup_id, window, cx);
                });
            }),
    )
    .item(
        PopupMenuItem::new("Edit Session")
            .icon(IconName::Pencil)
            .on_click(move |_ev, window, cx| {
                edit_panel.update(cx, |p, cx| {
                    p.open_session_editor(Some(&edit_profile), window, cx);
                });
            }),
    )
    .item(
        PopupMenuItem::new("Clone Profile")
            .icon(IconName::Files)
            .on_click(move |_ev, _window, cx| {
                clone_panel.update(cx, |p, cx| {
                    p.clone_session(clone_id, cx);
                });
            }),
    )
    .item(
        PopupMenuItem::new("Move to Folder...")
            .icon(IconName::FolderInput)
            .on_click(move |_ev, window, cx| {
                move_panel.update(cx, |p, cx| {
                    p.open_folder_editor(
                        FolderEditorMode::MoveSession {
                            session_id: move_id,
                            session_name: move_name.clone(),
                        },
                        &move_current_folder,
                        "Target folder path",
                        window,
                        cx,
                    );
                });
            }),
    )
    .separator()
    .item(
        PopupMenuItem::new("Delete Session")
            .icon(IconName::Trash)
            .danger()
            .on_click(move |_ev, _window, cx| {
                del_panel.update(cx, |p, cx| {
                    p.delete_session(&del_profile, cx);
                });
            }),
    )
}

/// Live encrypted session tree, vault lock/unlock drawer, CRUD forms, and OpenSSH importer.
pub struct SessionManagerPanel {
    focus_handle: FocusHandle,
    vault: Result<Arc<VaultStore>, String>,
    workspace: Option<WeakEntity<WorkspaceView>>,
    idle_lock: Option<Arc<VaultIdleLockMonitor>>,
    last_lock_gen: u64,
    vault_status: VaultStatus,
    search_input: Entity<InputState>,
    selected_tag: Option<String>,
    collapsed_folders: HashSet<String>,
    rows: Vec<SessionTreeRow>,
    all_sessions: Vec<SessionProfile>,
    available_tags: Vec<String>,
    vault_drawer: Option<VaultDrawerState>,
    vault_drawer_seq: u64,
    importing: bool,
    refresh_seq: u64,
    serial_ports_seq: u64,
    session_editor: Option<SessionEditorState>,
    folder_editor: Option<FolderEditorState>,
    notice: Option<NoticeBanner>,
    _subscriptions: Vec<Subscription>,
    _idle_poll_task: Task<()>,
}

impl SessionManagerPanel {
    /// Construct the live Session Manager wired to the workspace's shared [`VaultStore`].
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (vault, workspace, idle_lock) = match cx.try_global::<WorkspaceVaultHandle>() {
            Some(handle) => (
                handle.store.clone(),
                Some(handle.workspace.clone()),
                Some(Arc::clone(&handle.idle_lock)),
            ),
            None => (
                Err("Session vault handle unavailable in workspace".to_owned()),
                None,
                None,
            ),
        };
        let last_lock_gen = idle_lock.as_ref().map_or(0, |m| m.lock_generation());

        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search name, host, tag..."));
        let search_sub = cx.subscribe(&search_input, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.record_vault_activity();
                this.refresh_data_async(cx);
                cx.notify();
            }
        });

        let idle_poll_task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep_going = cx.update(|window, cx| {
                    let Some(panel) = this.upgrade() else {
                        return false;
                    };
                    panel.update(cx, |panel, cx| {
                        panel.sync_idle_auto_lock(window, cx);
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
            vault,
            workspace,
            idle_lock,
            last_lock_gen,
            vault_status: VaultStatus::Uninitialized,
            search_input,
            selected_tag: None,
            collapsed_folders: HashSet::new(),
            rows: Vec::new(),
            all_sessions: Vec::new(),
            available_tags: Vec::new(),
            vault_drawer: None,
            vault_drawer_seq: 0,
            importing: false,
            refresh_seq: 0,
            serial_ports_seq: 0,
            session_editor: None,
            folder_editor: None,
            notice: None,
            _subscriptions: vec![search_sub],
            _idle_poll_task: idle_poll_task,
        };
        panel.refresh_data_async(cx);
        panel
    }

    fn record_vault_activity(&self) {
        if let Some(monitor) = &self.idle_lock {
            monitor.record_activity();
        }
    }

    /// Repaint the workspace overlay layer when the centered session editor changes.
    fn notify_workspace(&self, cx: &mut Context<Self>) {
        if let Some(workspace) = &self.workspace {
            let _ = workspace.update(cx, |_, cx| cx.notify());
        }
    }

    fn sync_idle_auto_lock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(monitor) = &self.idle_lock else {
            return;
        };
        let next_gen = monitor.lock_generation();
        if next_gen == self.last_lock_gen {
            return;
        }
        self.last_lock_gen = next_gen;
        if let Some(editor) = self.session_editor.as_mut() {
            editor
                .secret
                .update(cx, |s, cx| s.set_value("", window, cx));
            editor
                .expect_response
                .update(cx, |s, cx| s.set_value("", window, cx));
            for rule in &mut editor.expect_rules {
                rule.response = ExpectResponse::default();
            }
        }
        self.close_vault_drawer(window, cx);
        self.refresh_data_async(cx);
        self.set_info_notice("Vault auto-locked after inactivity.");
        cx.notify();
    }

    fn vault_store(&self) -> Result<&Arc<VaultStore>, String> {
        self.vault.as_ref().map_err(Clone::clone)
    }

    fn apply_snapshot(&mut self, snapshot: SessionManagerSnapshot) {
        self.vault_status = snapshot.vault_status;
        self.all_sessions = snapshot.all_sessions;
        self.available_tags = snapshot.available_tags;
        self.selected_tag = snapshot.next_selected_tag;
        self.rows = snapshot.rows;
    }

    fn refresh_data_async(&mut self, cx: &mut Context<Self>) {
        let Ok(store) = self.vault_store().map(Arc::clone) else {
            return;
        };
        let query = self.search_input.read(cx).value().to_string();
        let selected_tag = self.selected_tag.clone();
        let collapsed = self.collapsed_folders.clone();
        self.refresh_seq = self.refresh_seq.wrapping_add(1);
        let seq = self.refresh_seq;

        cx.spawn(async move |this, cx| {
            let result = tokio_handle()
                .spawn_blocking(move || {
                    load_session_manager_snapshot(
                        &store,
                        &query,
                        selected_tag.as_deref(),
                        &collapsed,
                    )
                })
                .await
                .unwrap_or_else(|err| Err(format!("Vault snapshot worker panicked: {err}")));

            let _ = this.update(cx, |panel, cx| {
                if panel.refresh_seq != seq {
                    return;
                }
                match result {
                    Ok(snapshot) => panel.apply_snapshot(snapshot),
                    Err(err) => panel.set_error_notice(err),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_info_notice(&mut self, text: impl Into<String>) {
        self.notice = Some(NoticeBanner {
            kind: NoticeKind::Info,
            text: text.into(),
        });
    }

    fn set_error_notice(&mut self, text: impl Into<String>) {
        self.notice = Some(NoticeBanner {
            kind: NoticeKind::Error,
            text: text.into(),
        });
    }

    fn open_vault_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mode = match self.vault_status {
            VaultStatus::Uninitialized => VaultDrawerMode::Initialize,
            VaultStatus::Locked => VaultDrawerMode::Unlock,
            VaultStatus::Unlocked => VaultDrawerMode::ChangePassword,
        };
        self.open_vault_drawer_with_mode(mode, window, cx);
    }

    fn open_vault_drawer_with_mode(
        &mut self,
        mode: VaultDrawerMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_password = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Current master password")
                .masked(true)
        });
        let password = cx.new(|cx| {
            let ph = if mode == VaultDrawerMode::ChangePassword {
                "New master password"
            } else {
                "Master password"
            };
            InputState::new(window, cx).placeholder(ph).masked(true)
        });
        let confirm_password = cx.new(|cx| {
            let ph = if mode == VaultDrawerMode::ChangePassword {
                "Confirm new master password"
            } else {
                "Confirm master password"
            };
            InputState::new(window, cx).placeholder(ph).masked(true)
        });

        let cur_sub = cx.subscribe_in(&current_password, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_vault_drawer(window, cx);
            }
        });
        let pw_sub = cx.subscribe_in(&password, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_vault_drawer(window, cx);
            }
        });
        let confirm_sub =
            cx.subscribe_in(&confirm_password, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_vault_drawer(window, cx);
                }
            });

        let focus_target = if mode == VaultDrawerMode::ChangePassword {
            current_password.read(cx).focus_handle(cx)
        } else {
            password.read(cx).focus_handle(cx)
        };
        self.vault_drawer_seq = self.vault_drawer_seq.wrapping_add(1);
        self.vault_drawer = Some(VaultDrawerState {
            mode,
            current_password,
            password,
            confirm_password,
            busy: false,
            generation: self.vault_drawer_seq,
            error: None,
            _subscriptions: vec![cur_sub, pw_sub, confirm_sub],
        });
        window.focus(&focus_target, cx);
        cx.notify();
    }

    fn close_vault_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(drawer) = self.vault_drawer.take() {
            drawer
                .current_password
                .update(cx, |s, cx| s.set_value("", window, cx));
            drawer
                .password
                .update(cx, |s, cx| s.set_value("", window, cx));
            drawer
                .confirm_password
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        cx.notify();
    }

    fn submit_vault_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drawer) = self.vault_drawer.as_ref() else {
            return;
        };
        if drawer.busy {
            return;
        }
        let mode = drawer.mode;
        let drawer_gen = drawer.generation;
        let current_raw = drawer.current_password.read(cx).value().to_string();
        let pw_raw = drawer.password.read(cx).value().to_string();
        let confirm_raw = drawer.confirm_password.read(cx).value().to_string();

        if mode == VaultDrawerMode::ChangePassword && current_raw.is_empty() {
            if let Some(drawer) = self.vault_drawer.as_mut() {
                drawer.error = Some("Current master password cannot be empty".to_owned());
            }
            cx.notify();
            return;
        }

        if pw_raw.is_empty() {
            if let Some(drawer) = self.vault_drawer.as_mut() {
                drawer.error = Some("Master password cannot be empty".to_owned());
            }
            cx.notify();
            return;
        }

        if matches!(
            mode,
            VaultDrawerMode::Initialize | VaultDrawerMode::ChangePassword
        ) && pw_raw != confirm_raw
        {
            if let Some(drawer) = self.vault_drawer.as_mut() {
                drawer.error = Some("Master passwords do not match".to_owned());
            }
            cx.notify();
            return;
        }

        let store = match self.vault_store() {
            Ok(store) => Arc::clone(store),
            Err(err) => {
                if let Some(drawer) = self.vault_drawer.as_mut() {
                    drawer.error = Some(err);
                }
                cx.notify();
                return;
            }
        };

        let op = match mode {
            VaultDrawerMode::Initialize => VaultKdfOp::Initialize(SecretString::new(pw_raw)),
            VaultDrawerMode::Unlock => VaultKdfOp::Unlock(SecretString::new(pw_raw)),
            VaultDrawerMode::ChangePassword => VaultKdfOp::ChangeMasterPassword {
                current: SecretString::new(current_raw),
                new_password: SecretString::new(pw_raw),
            },
        };

        // Clear all password input buffers immediately before awaiting background Argon2id.
        if let Some(drawer) = self.vault_drawer.as_mut() {
            drawer
                .current_password
                .update(cx, |s, cx| s.set_value("", window, cx));
            drawer
                .password
                .update(cx, |s, cx| s.set_value("", window, cx));
            drawer
                .confirm_password
                .update(cx, |s, cx| s.set_value("", window, cx));
            drawer.busy = true;
            drawer.error = None;
        }
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let result = run_vault_kdf_blocking(store, op).await;
            let _ = this.update_in(cx, |panel, window, cx| {
                let stale = panel
                    .vault_drawer
                    .as_ref()
                    .is_none_or(|d| d.generation != drawer_gen);
                if stale {
                    if result.is_ok() {
                        panel.refresh_data_async(cx);
                    }
                    return;
                }

                match result {
                    Ok(()) => {
                        panel.record_vault_activity();
                        panel.close_vault_drawer(window, cx);
                        panel.refresh_data_async(cx);
                        let action_msg = match mode {
                            VaultDrawerMode::Initialize => "Vault initialized and unlocked.",
                            VaultDrawerMode::Unlock => "Vault unlocked.",
                            VaultDrawerMode::ChangePassword => "Master password updated.",
                        };
                        panel.set_info_notice(action_msg);
                        if matches!(mode, VaultDrawerMode::Initialize | VaultDrawerMode::Unlock)
                            && let Some(ws) = panel.workspace.clone()
                        {
                            let _ = ws.update(cx, |ws, cx| {
                                ws.resume_pending_vault_connect(window, cx);
                            });
                        }
                        cx.notify();
                    }
                    Err(err) => {
                        if let Some(drawer) = panel.vault_drawer.as_mut() {
                            drawer.busy = false;
                            drawer.error = Some(err.to_string());
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Open the Vault unlock/init drawer from workspace components (e.g. restored tab Connect).
    pub(crate) fn open_vault_drawer_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_vault_drawer(window, cx);
    }

    /// Open the Session Editor modal for an existing `session_id` (e.g. from a failed tab).
    pub(crate) fn open_session_editor_by_id(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let profile = self
            .all_sessions
            .iter()
            .find(|s| s.id == session_id)
            .cloned()
            .or_else(|| {
                self.vault_store()
                    .ok()
                    .and_then(|store| store.get_session(session_id).ok().flatten())
            });
        if let Some(profile) = profile {
            self.open_session_editor(Some(&profile), window, cx);
        } else {
            self.set_error_notice(format!("Session {session_id} no longer exists."));
            cx.notify();
        }
    }

    /// Open a native file picker to choose an SSH private key for `AuthKind::PublicKey`.
    pub(crate) fn prompt_pick_identity_file(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select SSH private key".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let path_str = path.to_string_lossy().into_owned();
            let _ = this.update_in(cx, |panel, window, cx| {
                if let Some(editor) = panel.session_editor.as_mut() {
                    editor
                        .identity_file
                        .update(cx, |input, cx| input.set_value(path_str, window, cx));
                    editor.error = None;
                    panel.notify_workspace(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Focus the live session tree search box from workspace shortcuts or Command Palette.
    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fh = self.search_input.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    /// Lock the vault and synchronize panel state when invoked via workspace shortcut.
    pub fn lock_vault_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.lock_vault(window, cx);
    }

    fn lock_vault(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(store) = self.vault_store() {
            store.lock();
        }
        if let Some(editor) = self.session_editor.as_mut() {
            editor
                .secret
                .update(cx, |s, cx| s.set_value("", window, cx));
            editor
                .expect_response
                .update(cx, |s, cx| s.set_value("", window, cx));
            for rule in &mut editor.expect_rules {
                rule.response = ExpectResponse::default();
            }
        }
        self.close_vault_drawer(window, cx);
        self.refresh_data_async(cx);
        self.set_info_notice("Vault locked and encryption key wiped.");
        cx.notify();
    }

    fn open_session_editor(
        &mut self,
        existing: Option<&SessionProfile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let protocol = existing.map(|p| p.protocol).unwrap_or(ProtocolKind::Ssh);
        let auth_kind = existing
            .map(|p| AuthKind::from_method(&p.auth))
            .unwrap_or(AuthKind::Agent);
        let identity_value = existing
            .and_then(|p| match &p.auth {
                AuthMethod::PublicKey { identity_file } => {
                    Some(identity_file.to_string_lossy().into_owned())
                }
                _ => None,
            })
            .unwrap_or_default();
        let folder_str = existing
            .map(|p| format_folder_path(&p.folder))
            .unwrap_or_default();
        let tags_str = existing.map(|p| p.tags.join(", ")).unwrap_or_default();
        let port_str = match existing {
            Some(p) if p.protocol == ProtocolKind::Telnet => {
                p.effective_telnet_config().port.to_string()
            }
            Some(p) if p.port > 0 => p.port.to_string(),
            Some(_) => String::new(),
            None => "22".to_owned(),
        };
        let keepalive_str = existing
            .and_then(|p| p.keepalive_interval_secs)
            .map(|s| s.to_string())
            .unwrap_or_else(|| "15".to_owned());
        let serial_cfg = existing
            .map(SessionProfile::effective_serial_config)
            .unwrap_or_default();
        let telnet_cfg = existing
            .map(SessionProfile::effective_telnet_config)
            .unwrap_or_default();
        let initial_host_val = match existing {
            Some(p) if p.protocol == ProtocolKind::Serial => serial_cfg.port_name.clone(),
            Some(p) if p.protocol == ProtocolKind::Telnet => telnet_cfg.host.clone(),
            Some(p) => p.host.clone(),
            None => String::new(),
        };
        let host_placeholder = match protocol {
            ProtocolKind::Ssh | ProtocolKind::Telnet => "Host / IP",
            ProtocolKind::Serial => "/dev/ttyUSB0 or COM3",
            ProtocolKind::LocalPty => "Shell command (optional)",
        };

        let name = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("Display name");
            if let Some(p) = existing {
                st.set_value(p.name.clone(), window, cx);
            }
            st
        });
        let folder = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("Folder (e.g. Prod/API)");
            if !folder_str.is_empty() {
                st.set_value(folder_str, window, cx);
            }
            st
        });
        let host = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(host_placeholder);
            if !initial_host_val.is_empty() {
                st.set_value(initial_host_val, window, cx);
            }
            st
        });
        let port = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("22");
            if !port_str.is_empty() {
                st.set_value(port_str, window, cx);
            }
            st
        });
        let username = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("Username");
            if let Some(user) = existing.and_then(|p| p.username.as_deref()) {
                st.set_value(user.to_owned(), window, cx);
            }
            st
        });
        let identity_file = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("~/.ssh/id_ed25519");
            if !identity_value.is_empty() {
                st.set_value(identity_value, window, cx);
            }
            st
        });
        let secret = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Password / Key passphrase (leave blank to keep)")
                .masked(true)
        });
        let tags = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("Tags (comma-separated)");
            if !tags_str.is_empty() {
                st.set_value(tags_str, window, cx);
            }
            st
        });
        let keepalive = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("KeepAlive secs (15)");
            st.set_value(keepalive_str, window, cx);
            st
        });
        let serial_baud_rate = cx.new(|cx| {
            let mut st =
                InputState::new(window, cx).placeholder(DEFAULT_SERIAL_BAUD_RATE.to_string());
            st.set_value(serial_cfg.baud_rate.to_string(), window, cx);
            st
        });
        let telnet_term_type = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(DEFAULT_TELNET_TERM_TYPE);
            if let Some(term) = telnet_cfg.term_type.as_deref()
                && !term.trim().is_empty()
            {
                st.set_value(term.to_owned(), window, cx);
            }
            st
        });
        let expect_rules = existing.map(|p| p.expect_rules.clone()).unwrap_or_default();
        let expect_pattern =
            cx.new(|cx| InputState::new(window, cx).placeholder("Prompt pattern (e.g. Password:)"));
        let expect_response = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Secret / response text")
                .masked(true)
        });
        let expect_delay_ms = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("0");
            st.set_value("0", window, cx);
            st
        });

        let focus_target = name.read(cx).focus_handle(cx);
        self.folder_editor = None;
        self.session_editor = Some(SessionEditorState {
            editing_id: existing.map(|p| p.id),
            protocol,
            auth_kind,
            tab_color: existing.and_then(|p| p.tab_color),
            forward_agent: existing.is_some_and(|p| p.forward_agent),
            jump_host: existing.and_then(|p| p.jump_hosts.first().copied()),
            existing_forwards: existing
                .map(|p| p.port_forwards.clone())
                .unwrap_or_default(),
            name,
            folder,
            host,
            port,
            username,
            identity_file,
            secret,
            tags,
            keepalive,
            serial_baud_rate,
            serial_data_bits: serial_cfg.data_bits,
            serial_stop_bits: serial_cfg.stop_bits,
            serial_parity: serial_cfg.parity,
            serial_flow_control: serial_cfg.flow_control,
            serial_ports: Vec::new(),
            serial_ports_loading: false,
            serial_ports_error: None,
            telnet_term_type,
            expect_expanded: false,
            expect_rules,
            expect_pattern,
            expect_response,
            expect_delay_ms,
            expect_is_regex: false,
            expect_send_newline: true,
            expect_once: true,
            error: None,
        });
        if protocol == ProtocolKind::Serial {
            self.refresh_serial_ports(cx);
        }
        window.focus(&focus_target, cx);
        self.notify_workspace(cx);
        cx.notify();
    }

    fn close_session_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.session_editor.take() {
            editor
                .secret
                .update(cx, |s, cx| s.set_value("", window, cx));
            editor
                .expect_response
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    /// Snapshot the live editor for the workspace-level centered modal.
    pub(crate) fn session_editor_view(&self) -> Option<SessionEditorView> {
        let editor = self.session_editor.as_ref()?;
        let jump_label = match editor.jump_host {
            None => "None".to_owned(),
            Some(hop_id) => self
                .all_sessions
                .iter()
                .find(|s| s.id == hop_id)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| "Unknown".to_owned()),
        };
        Some(SessionEditorView {
            editing: editor.editing_id.is_some(),
            protocol: editor.protocol,
            auth_kind: editor.auth_kind,
            tab_color: editor.tab_color,
            forward_agent: editor.forward_agent,
            jump_hosts: self
                .all_sessions
                .iter()
                .filter(|session| {
                    session.protocol == ProtocolKind::Ssh && Some(session.id) != editor.editing_id
                })
                .map(|session| (session.id, session.name.clone()))
                .collect(),
            jump_label,
            name: editor.name.clone(),
            folder: editor.folder.clone(),
            host: editor.host.clone(),
            port: editor.port.clone(),
            username: editor.username.clone(),
            identity_file: editor.identity_file.clone(),
            secret: editor.secret.clone(),
            tags: editor.tags.clone(),
            keepalive: editor.keepalive.clone(),
            serial_baud_rate: editor.serial_baud_rate.clone(),
            serial_data_bits: editor.serial_data_bits,
            serial_stop_bits: editor.serial_stop_bits,
            serial_parity: editor.serial_parity,
            serial_flow_control: editor.serial_flow_control,
            serial_ports: editor.serial_ports.clone(),
            serial_ports_loading: editor.serial_ports_loading,
            serial_ports_error: editor.serial_ports_error.clone(),
            telnet_term_type: editor.telnet_term_type.clone(),
            expect_expanded: editor.expect_expanded,
            expect_rules: editor.expect_rules.clone(),
            expect_pattern: editor.expect_pattern.clone(),
            expect_response: editor.expect_response.clone(),
            expect_delay_ms: editor.expect_delay_ms.clone(),
            expect_is_regex: editor.expect_is_regex,
            expect_send_newline: editor.expect_send_newline,
            expect_once: editor.expect_once,
            error: editor.error.clone(),
        })
    }

    pub(crate) fn toggle_session_editor_expect_expanded(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.session_editor.as_mut() {
            editor.expect_expanded = !editor.expect_expanded;
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    pub(crate) fn set_session_editor_expect_is_regex(
        &mut self,
        is_regex: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.session_editor.as_mut() {
            editor.expect_is_regex = is_regex;
            editor.error = None;
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    pub(crate) fn set_session_editor_expect_send_newline(
        &mut self,
        send_newline: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.session_editor.as_mut() {
            editor.expect_send_newline = send_newline;
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    pub(crate) fn set_session_editor_expect_once(&mut self, once: bool, cx: &mut Context<Self>) {
        if let Some(editor) = self.session_editor.as_mut() {
            editor.expect_once = once;
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    pub(crate) fn add_session_editor_expect_rule(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.session_editor.as_ref() else {
            return;
        };
        let pattern = editor.expect_pattern.read(cx).value().to_string();
        let response_raw = editor.expect_response.read(cx).value().to_string();
        let delay_raw = editor.expect_delay_ms.read(cx).value().trim().to_owned();
        let is_regex = editor.expect_is_regex;
        let send_newline = editor.expect_send_newline;
        let once = editor.expect_once;

        if pattern.trim().is_empty() {
            self.set_session_editor_error("Expect pattern cannot be empty.", cx);
            return;
        }
        let delay_ms = if delay_raw.is_empty() {
            0
        } else {
            match delay_raw.parse::<u64>() {
                Ok(ms) => ms,
                Err(_) => {
                    self.set_session_editor_error(
                        "Expect delay must be a non-negative number of milliseconds.",
                        cx,
                    );
                    return;
                }
            }
        };

        let rule = ExpectRule::new(pattern, response_raw)
            .with_regex(is_regex)
            .with_send_newline(send_newline)
            .with_once(once)
            .with_delay_ms(delay_ms);

        if is_regex && let Err(err) = ExpectEngine::new(vec![rule.clone()]) {
            self.set_session_editor_error(err.to_string(), cx);
            return;
        }

        if let Some(editor) = self.session_editor.as_mut() {
            editor.expect_rules.push(rule);
            editor.error = None;
            editor
                .expect_pattern
                .update(cx, |s, cx| s.set_value("", window, cx));
            editor
                .expect_response
                .update(cx, |s, cx| s.set_value("", window, cx));
            editor
                .expect_delay_ms
                .update(cx, |s, cx| s.set_value("0", window, cx));
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    pub(crate) fn toggle_session_editor_expect_rule_enabled(
        &mut self,
        rule_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.session_editor.as_mut()
            && let Some(rule) = editor.expect_rules.iter_mut().find(|r| r.id == rule_id)
        {
            rule.enabled = !rule.enabled;
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    pub(crate) fn remove_session_editor_expect_rule(
        &mut self,
        rule_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.session_editor.as_mut() {
            editor.expect_rules.retain(|r| r.id != rule_id);
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    pub(crate) fn refresh_serial_ports(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.session_editor.as_mut() else {
            return;
        };
        editor.serial_ports_loading = true;
        editor.serial_ports_error = None;
        self.serial_ports_seq = self.serial_ports_seq.wrapping_add(1);
        let seq = self.serial_ports_seq;
        self.notify_workspace(cx);
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = tokio_handle()
                .spawn_blocking(list_serial_ports)
                .await
                .unwrap_or_else(|err| {
                    Err(core_types::TransportError::Connection(format!(
                        "serial port discovery panicked: {err}"
                    )))
                });
            let _ = this.update(cx, |panel, cx| {
                if panel.serial_ports_seq != seq {
                    return;
                }
                if let Some(editor) = panel.session_editor.as_mut() {
                    editor.serial_ports_loading = false;
                    match result {
                        Ok(ports) => {
                            editor.serial_ports = ports;
                            editor.serial_ports_error = None;
                        }
                        Err(err) => {
                            editor.serial_ports_error = Some(err.to_string());
                        }
                    }
                    panel.notify_workspace(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn set_session_editor_protocol(
        &mut self,
        protocol: ProtocolKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut should_scan_serial = false;
        if let Some(editor) = self.session_editor.as_mut() {
            editor.protocol = protocol;
            editor.error = None;
            let current_port = editor.port.read(cx).value().trim().to_owned();
            match protocol {
                ProtocolKind::Ssh if current_port.is_empty() || current_port == "23" => {
                    editor
                        .port
                        .update(cx, |s, cx| s.set_value("22", window, cx));
                }
                ProtocolKind::Telnet if current_port.is_empty() || current_port == "22" => {
                    editor
                        .port
                        .update(cx, |s, cx| s.set_value("23", window, cx));
                }
                ProtocolKind::Serial => {
                    should_scan_serial =
                        editor.serial_ports.is_empty() && !editor.serial_ports_loading;
                }
                _ => {}
            }
        }
        if should_scan_serial {
            self.refresh_serial_ports(cx);
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    pub(crate) fn set_session_editor_serial_port(
        &mut self,
        port_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.session_editor.as_ref() {
            editor
                .host
                .update(cx, |s, cx| s.set_value(port_name, window, cx));
        }
        if let Some(editor) = self.session_editor.as_mut() {
            editor.error = None;
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    pub(crate) fn set_session_editor_serial_baud_rate(
        &mut self,
        baud_rate: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.session_editor.as_ref() {
            editor
                .serial_baud_rate
                .update(cx, |s, cx| s.set_value(baud_rate.to_string(), window, cx));
        }
        if let Some(editor) = self.session_editor.as_mut() {
            editor.error = None;
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    pub(crate) fn set_session_editor_serial_data_bits(
        &mut self,
        data_bits: SerialDataBits,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.session_editor.as_mut() {
            editor.serial_data_bits = data_bits;
            editor.error = None;
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    pub(crate) fn set_session_editor_serial_stop_bits(
        &mut self,
        stop_bits: SerialStopBits,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.session_editor.as_mut() {
            editor.serial_stop_bits = stop_bits;
            editor.error = None;
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    pub(crate) fn set_session_editor_serial_parity(
        &mut self,
        parity: SerialParity,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.session_editor.as_mut() {
            editor.serial_parity = parity;
            editor.error = None;
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    pub(crate) fn set_session_editor_serial_flow_control(
        &mut self,
        flow_control: SerialFlowControl,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.session_editor.as_mut() {
            editor.serial_flow_control = flow_control;
            editor.error = None;
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    pub(crate) fn set_session_editor_auth(&mut self, auth_kind: AuthKind, cx: &mut Context<Self>) {
        if let Some(editor) = self.session_editor.as_mut() {
            editor.auth_kind = auth_kind;
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    pub(crate) fn set_session_editor_tab_color(
        &mut self,
        tab_color: Option<TabColor>,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.session_editor.as_mut() {
            editor.tab_color = tab_color;
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    pub(crate) fn set_session_editor_forward_agent(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.session_editor.as_mut() {
            editor.forward_agent = enabled;
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    pub(crate) fn set_session_editor_jump(
        &mut self,
        jump_host: Option<SessionId>,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.session_editor.as_mut() {
            editor.jump_host = jump_host;
        }
        self.notify_workspace(cx);
        cx.notify();
    }

    pub(crate) fn save_session_editor_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_session_editor(window, cx);
    }

    pub(crate) fn close_session_editor_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_session_editor(window, cx);
    }

    fn set_session_editor_error(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        let msg = msg.into();
        if let Some(editor) = self.session_editor.as_mut() {
            editor.error = Some(msg.clone());
        }
        self.set_error_notice(msg);
        self.notify_workspace(cx);
        cx.notify();
    }

    fn save_session_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.session_editor.as_ref() else {
            return;
        };

        let name_val = editor.name.read(cx).value().trim().to_owned();
        let host_val = editor.host.read(cx).value().trim().to_owned();
        let folder_val = editor.folder.read(cx).value().to_string();
        let port_raw = editor.port.read(cx).value().trim().to_owned();
        let user_val = editor.username.read(cx).value().trim().to_owned();
        let key_path_val = editor.identity_file.read(cx).value().trim().to_owned();
        let secret_val = editor.secret.read(cx).value().to_string();
        let tags_val = editor.tags.read(cx).value().to_string();
        let keepalive_raw = editor.keepalive.read(cx).value().trim().to_owned();
        let baud_raw = editor.serial_baud_rate.read(cx).value().trim().to_owned();
        let telnet_term_raw = editor.telnet_term_type.read(cx).value().trim().to_owned();

        if name_val.is_empty() {
            self.set_session_editor_error("Session name cannot be empty.", cx);
            return;
        }
        match editor.protocol {
            ProtocolKind::Ssh if host_val.is_empty() => {
                self.set_session_editor_error("SSH host cannot be empty.", cx);
                return;
            }
            ProtocolKind::Serial if host_val.is_empty() => {
                self.set_session_editor_error("Serial port path/name cannot be empty.", cx);
                return;
            }
            ProtocolKind::Telnet if host_val.is_empty() => {
                self.set_session_editor_error("Telnet host cannot be empty.", cx);
                return;
            }
            _ => {}
        }

        let port = match editor.protocol {
            ProtocolKind::LocalPty | ProtocolKind::Serial => 0,
            ProtocolKind::Ssh => {
                if port_raw.is_empty() {
                    22
                } else {
                    match port_raw.parse::<u16>() {
                        Ok(p) if p > 0 => p,
                        _ => {
                            self.set_session_editor_error(
                                "SSH port must be a number between 1 and 65535.",
                                cx,
                            );
                            return;
                        }
                    }
                }
            }
            ProtocolKind::Telnet => {
                if port_raw.is_empty() {
                    DEFAULT_TELNET_PORT
                } else {
                    match port_raw.parse::<u16>() {
                        Ok(p) if p > 0 => p,
                        _ => {
                            self.set_session_editor_error(
                                "Telnet port must be a number between 1 and 65535.",
                                cx,
                            );
                            return;
                        }
                    }
                }
            }
        };

        let serial = if editor.protocol == ProtocolKind::Serial {
            let baud_rate = if baud_raw.is_empty() {
                DEFAULT_SERIAL_BAUD_RATE
            } else {
                match baud_raw.parse::<u32>() {
                    Ok(b) if b > 0 => b,
                    _ => {
                        self.set_session_editor_error(
                            "Serial baud rate must be a positive integer.",
                            cx,
                        );
                        return;
                    }
                }
            };
            Some(
                SerialConfig::new(host_val.clone())
                    .with_baud_rate(baud_rate)
                    .with_data_bits(editor.serial_data_bits)
                    .with_stop_bits(editor.serial_stop_bits)
                    .with_parity(editor.serial_parity)
                    .with_flow_control(editor.serial_flow_control),
            )
        } else {
            None
        };

        let telnet = if editor.protocol == ProtocolKind::Telnet {
            let mut cfg = TelnetConfig::new(host_val.clone()).with_port(port);
            if !telnet_term_raw.is_empty() {
                cfg = cfg.with_term_type(telnet_term_raw);
            }
            Some(cfg)
        } else {
            None
        };

        let auth = match editor.protocol {
            ProtocolKind::Ssh => match editor.auth_kind {
                AuthKind::Agent => AuthMethod::Agent,
                AuthKind::Password => AuthMethod::Password,
                AuthKind::PublicKey => {
                    if key_path_val.is_empty() {
                        self.set_session_editor_error(
                            "Public Key auth requires an identity file path.",
                            cx,
                        );
                        return;
                    }
                    AuthMethod::PublicKey {
                        identity_file: PathBuf::from(key_path_val),
                    }
                }
            },
            _ => AuthMethod::Agent,
        };

        let keepalive_interval_secs = if keepalive_raw.is_empty() {
            None
        } else {
            keepalive_raw.parse::<u32>().ok().filter(|&secs| secs > 0)
        };

        let session_id = editor.editing_id.unwrap_or_else(new_session_id);
        let jump_hosts = match (editor.protocol, editor.jump_host) {
            (ProtocolKind::Ssh, Some(hop_id)) if hop_id != session_id => vec![hop_id],
            _ => Vec::new(),
        };

        let mut draft_expect_rules = editor.expect_rules.clone();
        let mut stored_expect_secrets: Vec<(SessionId, SecretString)> = Vec::new();
        for rule in &mut draft_expect_rules {
            if !rule.response.is_empty() {
                let sec = SecretString::new(rule.response.expose_secret().to_owned());
                rule.has_stored_response = true;
                rule.response = ExpectResponse::default();
                stored_expect_secrets.push((rule.id, sec));
            }
        }

        let profile = SessionProfile {
            id: session_id,
            name: name_val,
            protocol: editor.protocol,
            folder: parse_folder_path(&folder_val),
            tags: parse_tags_csv(&tags_val),
            tab_color: editor.tab_color,
            host: if editor.protocol == ProtocolKind::LocalPty && host_val.is_empty() {
                "default-shell".to_owned()
            } else {
                host_val
            },
            port,
            username: if editor.protocol == ProtocolKind::Ssh && !user_val.is_empty() {
                Some(user_val)
            } else {
                None
            },
            auth,
            jump_hosts,
            port_forwards: editor.existing_forwards.clone(),
            forward_agent: editor.protocol == ProtocolKind::Ssh && editor.forward_agent,
            keepalive_interval_secs: (editor.protocol == ProtocolKind::Ssh)
                .then_some(keepalive_interval_secs)
                .flatten(),
            serial,
            telnet,
            expect_rules: draft_expect_rules,
        };

        let Ok(store) = self.vault_store().map(Arc::clone) else {
            self.set_session_editor_error("Session vault is unavailable.", cx);
            return;
        };

        let removed_expect_ids: Vec<SessionId> = editor
            .editing_id
            .and_then(|id| store.get_session(id).ok().flatten())
            .map(|prev| {
                prev.expect_rules
                    .into_iter()
                    .filter(|old| !profile.expect_rules.iter().any(|cur| cur.id == old.id))
                    .map(|old| old.id)
                    .collect()
            })
            .unwrap_or_default();

        if let Err(err) = store.upsert_session(&profile) {
            self.set_session_editor_error(format!("Failed to save session: {err}"), cx);
            return;
        }

        let mut secret_warning = None;
        if !secret_val.is_empty() {
            let secret = SecretString::new(secret_val);
            if self.vault_status == VaultStatus::Unlocked {
                if let Err(err) = store.put_secret(profile.id, &secret) {
                    secret_warning = Some(format!(
                        "Session saved, but failed to store encrypted credential: {err}"
                    ));
                }
            } else {
                secret_warning = Some(
                    "Session saved, but vault is locked/uninitialized so credential was not stored."
                        .to_owned(),
                );
            }
            drop(secret);
        }
        if !stored_expect_secrets.is_empty() {
            if self.vault_status == VaultStatus::Unlocked {
                for (rule_id, sec) in stored_expect_secrets {
                    if let Err(err) = store.put_secret(rule_id, &sec) {
                        secret_warning = Some(format!(
                            "Session saved, but failed to store encrypted Expect response: {err}"
                        ));
                    }
                }
            } else {
                secret_warning = Some(
                    "Session saved, but vault is locked/uninitialized so Expect response(s) were not stored."
                        .to_owned(),
                );
            }
        }
        if self.vault_status == VaultStatus::Unlocked {
            for old_rule_id in removed_expect_ids {
                let _ = store.delete_secret(old_rule_id);
            }
        }

        self.close_session_editor(window, cx);
        self.record_vault_activity();
        self.refresh_data_async(cx);
        if let Some(warning) = secret_warning {
            self.set_error_notice(warning);
        } else {
            self.set_info_notice(format!("Saved session '{}'.", profile.name));
        }
        cx.notify();
    }

    fn open_folder_editor(
        &mut self,
        mode: FolderEditorMode,
        initial_text: &str,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(placeholder);
            if !initial_text.is_empty() {
                st.set_value(initial_text.to_owned(), window, cx);
            }
            st
        });
        let focus_target = input.read(cx).focus_handle(cx);
        self.session_editor = None;
        self.folder_editor = Some(FolderEditorState { mode, input });
        window.focus(&focus_target, cx);
        cx.notify();
    }

    fn submit_folder_editor(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.folder_editor.as_ref() else {
            return;
        };
        let mode = editor.mode.clone();
        let value = editor.input.read(cx).value().trim().to_owned();
        let Ok(store) = self.vault_store().map(Arc::clone) else {
            return;
        };

        let res = match mode {
            FolderEditorMode::Create => {
                if value.is_empty() {
                    self.set_error_notice("Folder path cannot be empty.");
                    cx.notify();
                    return;
                }
                store
                    .create_folder(&value)
                    .map(|()| format!("Created folder '{value}'."))
            }
            FolderEditorMode::Rename { old_path } => {
                if value.is_empty() {
                    self.set_error_notice("New folder path cannot be empty.");
                    cx.notify();
                    return;
                }
                store.rename_folder(&old_path, &value).map(|updated| {
                    format!("Renamed '{old_path}' -> '{value}' ({updated} sessions).")
                })
            }
            FolderEditorMode::MoveSession {
                session_id,
                session_name,
            } => store.move_session(session_id, &value).map(|()| {
                if value.is_empty() {
                    format!("Moved '{session_name}' to Root.")
                } else {
                    format!("Moved '{session_name}' to '{value}'.")
                }
            }),
        };

        match res {
            Ok(msg) => {
                self.folder_editor = None;
                self.refresh_data_async(cx);
                self.set_info_notice(msg);
            }
            Err(err) => {
                self.set_error_notice(format!("Folder operation failed: {err}"));
            }
        }
        cx.notify();
    }

    fn delete_folder(&mut self, path: &str, cx: &mut Context<Self>) {
        let Ok(store) = self.vault_store().map(Arc::clone) else {
            return;
        };
        match store.delete_folder(path, true) {
            Ok(removed_count) => {
                self.collapsed_folders.remove(path);
                self.refresh_data_async(cx);
                self.set_info_notice(format!(
                    "Deleted folder '{path}' ({removed_count} sessions removed)."
                ));
            }
            Err(err) => {
                self.set_error_notice(format!("Failed to delete folder: {err}"));
            }
        }
        cx.notify();
    }

    fn clone_session(&mut self, id: SessionId, cx: &mut Context<Self>) {
        let Ok(store) = self.vault_store().map(Arc::clone) else {
            return;
        };
        match store.clone_session(id, None) {
            Ok(cloned) => {
                self.refresh_data_async(cx);
                self.set_info_notice(format!("Cloned session '{}'.", cloned.name));
            }
            Err(err) => self.set_error_notice(format!("Failed to clone session: {err}")),
        }
        cx.notify();
    }

    fn delete_session(&mut self, profile: &SessionProfile, cx: &mut Context<Self>) {
        let Ok(store) = self.vault_store().map(Arc::clone) else {
            return;
        };
        if let Err(err) = store.delete_session(profile.id) {
            self.set_error_notice(format!("Failed to delete session: {err}"));
            cx.notify();
            return;
        }
        if self.vault_status == VaultStatus::Unlocked {
            let _ = store.delete_secret(profile.id);
            for rule in &profile.expect_rules {
                let _ = store.delete_secret(rule.id);
            }
        }
        self.refresh_data_async(cx);
        self.set_info_notice(format!("Deleted session '{}'.", profile.name));
        cx.notify();
    }

    fn move_session_to_folder(
        &mut self,
        session_id: SessionId,
        session_name: SharedString,
        target_folder: String,
        cx: &mut Context<Self>,
    ) {
        let Ok(store) = self.vault_store().map(Arc::clone) else {
            return;
        };
        let target_for_db = target_folder.clone();
        cx.spawn(async move |this, cx| {
            let res = tokio_handle()
                .spawn_blocking(move || store.move_session(session_id, &target_for_db))
                .await
                .unwrap_or_else(|err| {
                    Err(core_types::VaultError::Storage(format!(
                        "move session worker panicked: {err}"
                    )))
                });
            let _ = this.update(cx, |panel, cx| {
                match res {
                    Ok(()) => {
                        let segments = parse_folder_path(&target_folder);
                        for idx in 1..=segments.len() {
                            panel.collapsed_folders.remove(&segments[..idx].join("/"));
                        }
                        panel.record_vault_activity();
                        panel.refresh_data_async(cx);
                        if segments.is_empty() {
                            panel.set_info_notice(format!("Moved '{session_name}' to Root."));
                        } else {
                            panel.set_info_notice(format!(
                                "Moved '{session_name}' to '{}'.",
                                format_folder_path(&segments)
                            ));
                        }
                    }
                    Err(err) => {
                        panel.set_error_notice(format!("Failed to move session: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Trigger default OpenSSH `~/.ssh/config` import directly.
    pub fn import_openssh_action(&mut self, cx: &mut Context<Self>) {
        self.import_openssh_config(cx);
    }

    /// Open a native file picker to import one or more PuTTY `.reg` session exports.
    pub fn prompt_import_putty(&mut self, cx: &mut Context<Self>) {
        if self.vault_store().is_err() {
            self.set_error_notice("Session vault is unavailable.");
            cx.notify();
            return;
        }
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Select PuTTY .reg export file(s)".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let _ = this.update(cx, |panel, cx| {
                panel.import_selected_paths("PuTTY", &paths, false, cx);
            });
        })
        .detach();
    }

    /// Open a native file/folder picker to import Xshell `.xsh` files or session directories.
    pub fn prompt_import_xshell(&mut self, cx: &mut Context<Self>) {
        if self.vault_store().is_err() {
            self.set_error_notice("Session vault is unavailable.");
            cx.notify();
            return;
        }
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            prompt: Some("Select Xshell .xsh file(s) or folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let _ = this.update(cx, |panel, cx| {
                panel.import_selected_paths("Xshell", &paths, true, cx);
            });
        })
        .detach();
    }

    fn import_selected_paths(
        &mut self,
        source_label: &str,
        paths: &[PathBuf],
        allow_directories: bool,
        cx: &mut Context<Self>,
    ) {
        if self.importing {
            self.set_info_notice("Import already in progress...");
            cx.notify();
            return;
        }
        let Ok(store) = self.vault_store().map(Arc::clone) else {
            return;
        };

        self.importing = true;
        self.set_info_notice(format!("Importing {source_label} sessions..."));
        cx.notify();

        let source_label = source_label.to_owned();
        let owned_paths = paths.to_vec();
        cx.spawn(async move |this, cx| {
            let summary = run_batch_import_blocking(store, owned_paths, allow_directories).await;
            let _ = this.update(cx, |panel, cx| {
                panel.importing = false;
                panel.refresh_data_async(cx);

                if summary.imported == 0 && !summary.errors.is_empty() {
                    panel.set_error_notice(format!(
                        "{source_label} import failed: {}",
                        summary.errors[0]
                    ));
                } else {
                    let mut text =
                        format!("Imported {} {source_label} session(s)", summary.imported);
                    if summary.skipped > 0 {
                        text.push_str(&format!(", skipped {} template(s)", summary.skipped));
                    }
                    if let Some(first_warn) = summary.warnings.first() {
                        text.push_str(&format!(" ({first_warn})"));
                    } else if let Some(first_err) = summary.errors.first() {
                        text.push_str(&format!(" (error: {first_err})"));
                    }
                    panel.set_info_notice(text);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn import_openssh_config(&mut self, cx: &mut Context<Self>) {
        if self.importing {
            self.set_info_notice("Import already in progress...");
            cx.notify();
            return;
        }
        let Some(config_path) = default_openssh_config_path() else {
            self.set_error_notice("Could not locate HOME directory for ~/.ssh/config.");
            cx.notify();
            return;
        };
        let Ok(store) = self.vault_store().map(Arc::clone) else {
            return;
        };

        self.importing = true;
        self.set_info_notice("Importing OpenSSH sessions...");
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = run_openssh_import_blocking(store, config_path.clone()).await;
            let _ = this.update(cx, |panel, cx| {
                panel.importing = false;
                match res {
                    Ok(report) => {
                        panel.refresh_data_async(cx);
                        panel.set_info_notice(format_import_report_banner(
                            "OpenSSH",
                            &report,
                            &config_path,
                        ));
                    }
                    Err(err) => {
                        panel.set_error_notice(format!(
                            "OpenSSH import failed ({}): {err}",
                            config_path.display()
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn launch_session(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ws_weak) = self.workspace.clone() else {
            self.set_error_notice("Workspace view is unavailable for launching sessions.");
            cx.notify();
            return;
        };

        let launch_result = ws_weak.update(cx, |workspace, cx| {
            workspace.launch_session(session_id, window, cx)
        });

        match launch_result {
            Ok(Ok(())) => {}
            Ok(Err(err_msg)) => {
                self.set_error_notice(err_msg.clone());
                if err_msg.contains("Vault is locked") || err_msg.contains("not initialized") {
                    self.open_vault_drawer(window, cx);
                }
            }
            Err(err) => {
                self.set_error_notice(format!("Failed to launch session: {err}"));
            }
        }
        cx.notify();
    }

    fn toggle_folder(&mut self, path: &str, cx: &mut Context<Self>) {
        if !self.collapsed_folders.remove(path) {
            self.collapsed_folders.insert(path.to_owned());
        }
        self.refresh_data_async(cx);
        cx.notify();
    }

    fn toggle_tag_filter(&mut self, tag: Option<String>, cx: &mut Context<Self>) {
        self.selected_tag = match (self.selected_tag.as_ref(), tag) {
            (Some(curr), Some(next)) if curr.eq_ignore_ascii_case(&next) => None,
            (_, next) => next,
        };
        self.refresh_data_async(cx);
        cx.notify();
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (status_label, status_color, vault_btn_label, vault_icon) = match self.vault_status {
            VaultStatus::Uninitialized => (
                "Vault: Uninit",
                theme.warning_foreground,
                "Init",
                IconName::Lock,
            ),
            VaultStatus::Locked => ("Vault: Locked", theme.danger, "Unlock", IconName::Lock),
            VaultStatus::Unlocked => (
                "Vault: Unlocked",
                theme.success_foreground,
                "Lock",
                IconName::LockOpen,
            ),
        };
        let panel = cx.entity();

        div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(RADIUS_INPUT))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                Icon::new(vault_icon)
                                    .size(px(13.0))
                                    .text_color(theme.muted_foreground),
                            )
                            .child(div().size(px(6.0)).rounded_full().bg(status_color))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.foreground)
                                    .child(status_label),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(2.0))
                            .when(self.vault_status == VaultStatus::Unlocked, |row| {
                                row.child(
                                    Button::new("sessions-vault-change-pw")
                                        .xsmall()
                                        .ghost()
                                        .icon(IconName::KeyRound)
                                        .tooltip("Change master password")
                                        .on_click(cx.listener(|this, _ev, window, cx| {
                                            this.open_vault_drawer_with_mode(
                                                VaultDrawerMode::ChangePassword,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            })
                            .child(
                                Button::new("sessions-vault-toggle")
                                    .xsmall()
                                    .ghost()
                                    .label(vault_btn_label)
                                    .on_click(cx.listener(|this, _ev, window, cx| {
                                        if this.vault_status == VaultStatus::Unlocked {
                                            this.lock_vault(window, cx);
                                        } else {
                                            this.open_vault_drawer(window, cx);
                                        }
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_nowrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        Button::new("sessions-new-session")
                            .xsmall()
                            .h(px(26.0))
                            .custom(
                                ButtonCustomVariant::new(cx)
                                    .color(theme.primary)
                                    .foreground(theme.primary)
                                    .hover(Hsla {
                                        a: 0.18,
                                        ..theme.primary
                                    }),
                            )
                            .icon(IconName::Plus)
                            .label("Session")
                            .on_click(cx.listener(|this, _ev, window, cx| {
                                this.open_session_editor(None, window, cx);
                            })),
                    )
                    .child(
                        Button::new("sessions-new-folder")
                            .xsmall()
                            .h(px(26.0))
                            .ghost()
                            .icon(IconName::FolderPlus)
                            .label("Folder")
                            .on_click(cx.listener(|this, _ev, window, cx| {
                                this.open_folder_editor(
                                    FolderEditorMode::Create,
                                    "",
                                    "Folder path (e.g. Prod/DB)",
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("sessions-import-menu")
                            .xsmall()
                            .h(px(26.0))
                            .ghost()
                            .icon(IconName::FolderOpen)
                            .label("Import")
                            .dropdown_menu(move |menu, _window, _cx| {
                                let openssh_panel = panel.clone();
                                let putty_panel = panel.clone();
                                let xshell_panel = panel.clone();
                                menu.item(
                                    PopupMenuItem::new("OpenSSH (~/.ssh/config)")
                                        .icon(IconName::Terminal)
                                        .on_click(move |_ev, _window, cx| {
                                            openssh_panel.update(cx, |panel, cx| {
                                                panel.import_openssh_config(cx);
                                            });
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new("PuTTY (.reg)")
                                        .icon(IconName::FileTerminal)
                                        .on_click(move |_ev, _window, cx| {
                                            putty_panel.update(cx, |panel, cx| {
                                                panel.prompt_import_putty(cx);
                                            });
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new("Xshell (.xsh / folder)")
                                        .icon(IconName::FolderOpen)
                                        .on_click(move |_ev, _window, cx| {
                                            xshell_panel.update(cx, |panel, cx| {
                                                panel.prompt_import_xshell(cx);
                                            });
                                        }),
                                )
                            }),
                    ),
            )
            .child(
                Input::new(&self.search_input)
                    .xsmall()
                    .h(px(28.0))
                    .w_full()
                    .rounded(px(RADIUS_INPUT))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .prefix(
                        Icon::new(IconName::Search)
                            .size(px(13.0))
                            .text_color(theme.muted_foreground),
                    )
                    .cleanable(true),
            )
    }

    fn render_tag_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if self.available_tags.is_empty() {
            return None;
        }
        let mut bar = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(4.0))
            .pt(px(4.0))
            .child({
                let btn = Button::new("session-tag-all").xsmall().label("All");
                let btn = if self.selected_tag.is_none() {
                    btn.secondary()
                } else {
                    btn.ghost()
                };
                btn.on_click(cx.listener(|this, _ev, _window, cx| {
                    this.toggle_tag_filter(None, cx);
                }))
            });

        for (idx, tag) in self.available_tags.iter().enumerate() {
            let active = self
                .selected_tag
                .as_deref()
                .is_some_and(|sel| sel.eq_ignore_ascii_case(tag));
            let tag_clone = tag.clone();
            let btn = Button::new(("session-tag-chip", idx))
                .xsmall()
                .label(format!("#{tag}"));
            let btn = if active { btn.secondary() } else { btn.ghost() };
            bar = bar.child(btn.on_click(cx.listener(move |this, _ev, _window, cx| {
                this.toggle_tag_filter(Some(tag_clone.clone()), cx);
            })));
        }
        Some(bar)
    }

    fn render_notice(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let notice = self.notice.as_ref()?;
        let theme = cx.theme();
        let text_color = match notice.kind {
            NoticeKind::Info => theme.foreground,
            NoticeKind::Error => theme.danger,
        };
        Some(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(RADIUS_INPUT))
                .border_1()
                .border_color(theme.border)
                .bg(theme.muted)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_xs()
                        .text_color(text_color)
                        .whitespace_normal()
                        .child(notice.text.clone()),
                )
                .child(
                    Button::new("sessions-dismiss-notice")
                        .xsmall()
                        .ghost()
                        .label("x")
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.notice = None;
                            cx.notify();
                        })),
                ),
        )
    }

    fn render_vault_drawer(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let drawer = self.vault_drawer.as_ref()?;
        let theme = cx.theme();
        let (title, action_label) = match drawer.mode {
            VaultDrawerMode::Initialize => ("Create Master Password", "Initialize Vault"),
            VaultDrawerMode::Unlock => ("Unlock Encrypted Vault", "Unlock"),
            VaultDrawerMode::ChangePassword => ("Change Master Password", "Update Key"),
        };

        let mut box_div = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .p(px(8.0))
            .rounded(px(4.0))
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .child(div().text_xs().text_color(theme.foreground).child(title));

        if drawer.mode == VaultDrawerMode::ChangePassword {
            box_div = box_div.child(Input::new(&drawer.current_password).xsmall().mask_toggle());
        }

        box_div = box_div.child(Input::new(&drawer.password).xsmall().mask_toggle());

        if matches!(
            drawer.mode,
            VaultDrawerMode::Initialize | VaultDrawerMode::ChangePassword
        ) {
            box_div = box_div.child(Input::new(&drawer.confirm_password).xsmall().mask_toggle());
        }

        if drawer.busy {
            box_div = box_div.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("Deriving master key (Argon2id)..."),
            );
        }

        if let Some(err) = &drawer.error {
            box_div = box_div.child(div().text_xs().text_color(theme.danger).child(err.clone()));
        }

        let busy = drawer.busy;
        let submit_label = if busy { "Working..." } else { action_label };
        box_div = box_div.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(
                    Button::new("vault-drawer-submit")
                        .xsmall()
                        .primary()
                        .disabled(busy)
                        .label(submit_label)
                        .on_click(cx.listener(|this, _ev, window, cx| {
                            this.submit_vault_drawer(window, cx);
                        })),
                )
                .child(
                    Button::new("vault-drawer-cancel")
                        .xsmall()
                        .ghost()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _ev, window, cx| {
                            this.close_vault_drawer(window, cx);
                        })),
                ),
        );
        Some(box_div)
    }

    fn render_folder_editor(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let editor = self.folder_editor.as_ref()?;
        let theme = cx.theme();
        let (title, submit_label) = match &editor.mode {
            FolderEditorMode::Create => ("New Folder", "Create"),
            FolderEditorMode::Rename { old_path } => {
                return Some(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .p(px(8.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.secondary)
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.foreground)
                                .child(format!("Rename Folder '{old_path}'")),
                        )
                        .child(Input::new(&editor.input).xsmall().cleanable(true))
                        .child(self.render_folder_editor_buttons("Rename", cx)),
                );
            }
            FolderEditorMode::MoveSession { session_name, .. } => {
                return Some(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .p(px(8.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.secondary)
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.foreground)
                                .child(format!("Move '{session_name}' to folder (blank = Root)")),
                        )
                        .child(Input::new(&editor.input).xsmall().cleanable(true))
                        .child(self.render_folder_editor_buttons("Move", cx)),
                );
            }
        };

        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .p(px(8.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(theme.border)
                .bg(theme.secondary)
                .child(div().text_xs().text_color(theme.foreground).child(title))
                .child(Input::new(&editor.input).xsmall().cleanable(true))
                .child(self.render_folder_editor_buttons(submit_label, cx)),
        )
    }

    fn render_folder_editor_buttons(
        &self,
        submit_label: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .child(
                Button::new("folder-editor-submit")
                    .xsmall()
                    .primary()
                    .label(submit_label)
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.submit_folder_editor(cx);
                    })),
            )
            .child(
                Button::new("folder-editor-cancel")
                    .xsmall()
                    .ghost()
                    .label("Cancel")
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.folder_editor = None;
                        cx.notify();
                    })),
            )
    }

    fn render_tree_rows(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        if self.rows.is_empty() {
            return div()
                .id("session-tree-scroll")
                .flex_1()
                .overflow_y_scroll()
                .py(px(12.0))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("No saved sessions yet. Click + Session or Import SSH."),
                )
                .into_any_element();
        }

        let primary = theme.primary;
        let has_folders = self
            .rows
            .iter()
            .any(|row| matches!(row, SessionTreeRow::Folder { .. }));
        let panel_entity = cx.entity();

        let mut list = div()
            .id("session-tree-scroll")
            .flex_1()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .pt(px(4.0));

        for (idx, row) in self.rows.iter().enumerate() {
            match row {
                SessionTreeRow::Folder {
                    path,
                    name,
                    depth,
                    expanded,
                    session_count,
                } => {
                    let indent = px((*depth as f32) * 12.0);
                    let arrow = if *expanded { "v" } else { ">" };
                    let path_toggle = path.clone();
                    let path_drop = path.clone();
                    let path_rename = path.clone();
                    let path_delete = path.clone();

                    list = list.child(
                        div()
                            .id(("session-folder-row", idx))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(4.0))
                            .pl(indent + px(4.0))
                            .pr(px(4.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(theme.transparent)
                            .drag_over::<DraggedSession>(move |style, _, _, _| {
                                style.border_color(primary).bg(Hsla { a: 0.14, ..primary })
                            })
                            .on_drop::<DraggedSession>(cx.listener(
                                move |this, dragged: &DraggedSession, _window, cx| {
                                    this.move_session_to_folder(
                                        dragged.id,
                                        dragged.name.clone(),
                                        path_drop.clone(),
                                        cx,
                                    );
                                },
                            ))
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                this.toggle_folder(&path_toggle, cx);
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.0))
                                    .min_w_0()
                                    .flex_1()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(arrow),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .overflow_hidden()
                                            .truncate()
                                            .text_xs()
                                            .text_color(theme.foreground)
                                            .child(name.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(format!("({session_count})")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(2.0))
                                    .child(
                                        Button::new(("folder-ren", idx))
                                            .xsmall()
                                            .ghost()
                                            .label("Ren")
                                            .on_click(cx.listener(move |this, _ev, window, cx| {
                                                let current = path_rename.clone();
                                                this.open_folder_editor(
                                                    FolderEditorMode::Rename {
                                                        old_path: current.clone(),
                                                    },
                                                    &current,
                                                    "New folder path",
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new(("folder-del", idx))
                                            .xsmall()
                                            .ghost()
                                            .label("Del")
                                            .on_click(cx.listener(
                                                move |this, _ev, _window, cx| {
                                                    this.delete_folder(&path_delete, cx);
                                                },
                                            )),
                                    ),
                            ),
                    );
                }
                SessionTreeRow::Session { profile, depth } => {
                    let indent = px((*depth as f32) * 12.0);
                    let proto_badge = protocol_badge(profile.protocol);
                    let subtitle = format_session_subtitle(profile);
                    let dot_color = profile
                        .tab_color
                        .map(tab_color_to_hsla)
                        .unwrap_or(theme.muted_foreground);

                    let launch_id = profile.id;
                    let edit_profile = profile.clone();
                    let del_profile = profile.clone();
                    let menu_panel = panel_entity.clone();
                    let menu_profile = profile.clone();
                    let ctx_panel = panel_entity.clone();
                    let ctx_profile = profile.clone();
                    let drag_payload = DraggedSession {
                        id: profile.id,
                        name: SharedString::from(profile.name.clone()),
                    };

                    list = list.child(
                        div()
                            .id(("session-item-row", idx))
                            .group("session-row")
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .px(px(10.0))
                            .pl(indent + px(10.0))
                            .py(px(8.0))
                            .rounded(px(RADIUS_INPUT))
                            .border_1()
                            .border_color(theme.transparent)
                            .hover(|style| style.bg(theme.muted).border_color(theme.border))
                            .on_drag(drag_payload, |dragged, _offset, _window, cx| {
                                let name = dragged.name.clone();
                                cx.new(|_| DraggedSessionPreview { name })
                            })
                            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                if ev.click_count() >= 2 {
                                    this.launch_session(launch_id, window, cx);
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
                                        div()
                                            .flex_shrink_0()
                                            .size(px(6.0))
                                            .rounded_full()
                                            .bg(dot_color),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px(px(5.0))
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .bg(Hsla::from(rgb(0x1F2736)))
                                            .text_size(px(10.0))
                                            .text_color(theme.muted_foreground)
                                            .child(proto_badge),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .overflow_hidden()
                                            .truncate()
                                            .text_size(px(12.0))
                                            .text_color(theme.foreground)
                                            .child(profile.name.clone()),
                                    )
                                    .child(
                                        Button::new(("session-more", idx))
                                            .xsmall()
                                            .w(px(22.0))
                                            .h(px(22.0))
                                            .flex_shrink_0()
                                            .ghost()
                                            .icon(IconName::Ellipsis)
                                            .tooltip("Session actions")
                                            .dropdown_menu(move |menu, _window, _cx| {
                                                build_session_action_menu(
                                                    menu,
                                                    menu_panel.clone(),
                                                    menu_profile.clone(),
                                                )
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(4.0))
                                    .pl(px(12.0))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .overflow_hidden()
                                            .truncate()
                                            .text_size(px(11.0))
                                            .text_color(theme.muted_foreground)
                                            .child(subtitle),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(2.0))
                                            .opacity(0.0)
                                            .group_hover("session-row", |style| style.opacity(1.0))
                                            .child(
                                                Button::new(("session-edit", idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .icon(IconName::Pencil)
                                                    .tooltip("Edit session")
                                                    .on_click(cx.listener(
                                                        move |this, _ev, window, cx| {
                                                            this.open_session_editor(
                                                                Some(&edit_profile),
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new(("session-del", idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .icon(IconName::Trash)
                                                    .tooltip("Delete session")
                                                    .on_click(cx.listener(
                                                        move |this, _ev, _window, cx| {
                                                            this.delete_session(&del_profile, cx);
                                                        },
                                                    )),
                                            ),
                                    ),
                            )
                            .context_menu(move |menu, _window, _cx| {
                                build_session_action_menu(
                                    menu,
                                    ctx_panel.clone(),
                                    ctx_profile.clone(),
                                )
                            }),
                    );
                }
            }
        }

        let mut root_drop = div()
            .id("session-root-drop-zone")
            .min_h(px(36.0))
            .flex_1()
            .mt(px(4.0))
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(RADIUS_INPUT))
            .border_1()
            .border_color(theme.transparent)
            .drag_over::<DraggedSession>(move |style, _, _, _| {
                style.border_color(primary).bg(Hsla { a: 0.14, ..primary })
            })
            .on_drop::<DraggedSession>(cx.listener(
                |this, dragged: &DraggedSession, _window, cx| {
                    this.move_session_to_folder(
                        dragged.id,
                        dragged.name.clone(),
                        String::new(),
                        cx,
                    );
                },
            ));
        if has_folders {
            root_drop = root_drop.child(
                div()
                    .text_size(px(10.0))
                    .text_color(theme.muted_foreground)
                    .child("Drop here to move to Root (ungrouped)"),
            );
        }
        list = list.child(root_drop);

        list.into_any_element()
    }
}

impl EventEmitter<PanelEvent> for SessionManagerPanel {}

impl Focusable for SessionManagerPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for SessionManagerPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_SESSIONS
    }

    fn closable(&self, _cx: &App) -> bool {
        false
    }

    fn zoomable(&self, _cx: &App) -> bool {
        false
    }
}

impl Panel for SessionManagerPanel {
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Sessions"))
    }

    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        "Sessions"
    }

    fn inner_padding(&self, _cx: &App) -> bool {
        true
    }
}

impl Render for SessionManagerPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .px(px(12.0))
            .py(px(10.0))
            .overflow_hidden()
            .child(self.render_header(cx));

        if let Some(tags) = self.render_tag_bar(cx) {
            root = root.child(tags);
        }
        if let Some(notice) = self.render_notice(cx) {
            root = root.child(notice);
        }
        if let Some(drawer) = self.render_vault_drawer(cx) {
            root = root.child(drawer);
        }
        if let Some(folder_editor) = self.render_folder_editor(cx) {
            root = root.child(folder_editor);
        }

        root.child(self.render_tree_rows(cx))
    }
}

#[cfg(test)]
mod tests {
    use core_types::{AuthMethod, ProtocolKind, SessionProfile, new_session_id};
    use tempfile::tempdir;
    use vault::{KdfParams, VaultStore};

    use super::*;

    fn profile(name: &str, host: &str, folder: &[&str], tags: &[&str]) -> SessionProfile {
        SessionProfile {
            id: new_session_id(),
            name: name.to_owned(),
            protocol: ProtocolKind::Ssh,
            folder: folder.iter().map(|s| (*s).to_owned()).collect(),
            tags: tags.iter().map(|s| (*s).to_owned()).collect(),
            tab_color: None,
            host: host.to_owned(),
            port: 22,
            username: Some("ops".to_owned()),
            auth: AuthMethod::Agent,
            jump_hosts: Vec::new(),
            port_forwards: Vec::new(),
            forward_agent: false,
            keepalive_interval_secs: Some(15),
            serial: None,
            telnet: None,
            expect_rules: Vec::new(),
        }
    }

    #[test]
    fn flatten_session_tree_handles_nested_folders_and_collapse_state() {
        let dir = tempdir().expect("tempdir");
        let store =
            VaultStore::open_with_kdf(dir.path().join("vault.redb"), KdfParams::for_testing())
                .expect("open");

        store
            .upsert_session(&profile("api-01", "10.0.1.1", &["Prod", "API"], &["prod"]))
            .expect("api");
        store
            .upsert_session(&profile("db-01", "10.0.2.1", &["Prod", "DB"], &["prod"]))
            .expect("db");
        store
            .upsert_session(&profile("root-bastion", "jump.example.com", &[], &["jump"]))
            .expect("root");

        let tree = store.build_session_tree().expect("tree");

        // All expanded
        let expanded = flatten_session_tree(&tree, &HashSet::new());
        assert_eq!(expanded.len(), 6);
        assert!(matches!(
            &expanded[0],
            SessionTreeRow::Folder { path, depth: 0, expanded: true, session_count: 2, .. }
            if path == "Prod"
        ));
        assert!(matches!(
            &expanded[1],
            SessionTreeRow::Folder { path, depth: 1, expanded: true, session_count: 1, .. }
            if path == "Prod/API"
        ));
        assert!(matches!(
            &expanded[2],
            SessionTreeRow::Session { profile, depth: 2 } if profile.name == "api-01"
        ));
        assert!(matches!(
            &expanded[5],
            SessionTreeRow::Session { profile, depth: 0 } if profile.name == "root-bastion"
        ));

        // Collapse "Prod" hides nested children while keeping session_count = 2
        let mut collapsed = HashSet::new();
        collapsed.insert("Prod".to_owned());
        let after_collapse = flatten_session_tree(&tree, &collapsed);
        assert_eq!(after_collapse.len(), 2);
        assert!(matches!(
            &after_collapse[0],
            SessionTreeRow::Folder { path, expanded: false, session_count: 2, .. }
            if path == "Prod"
        ));
        assert!(matches!(
            &after_collapse[1],
            SessionTreeRow::Session { profile, depth: 0 } if profile.name == "root-bastion"
        ));
    }

    #[test]
    fn build_session_rows_switches_to_live_search_and_tag_filtering() {
        let dir = tempdir().expect("tempdir");
        let store =
            VaultStore::open_with_kdf(dir.path().join("vault.redb"), KdfParams::for_testing())
                .expect("open");

        store
            .upsert_session(&profile(
                "web-eu",
                "eu.web.internal",
                &["Prod"],
                &["web", "eu"],
            ))
            .expect("web");
        store
            .upsert_session(&profile(
                "db-us",
                "us.db.internal",
                &["Prod"],
                &["db", "us"],
            ))
            .expect("db");

        // Unfiltered shows folder + 2 sessions
        let all_rows = build_session_rows(&store, "", None, &HashSet::new()).expect("all rows");
        assert_eq!(all_rows.len(), 3);

        // Query search returns flat matching session row
        let search_rows =
            build_session_rows(&store, "eu.web", None, &HashSet::new()).expect("search rows");
        assert_eq!(search_rows.len(), 1);
        assert!(matches!(
            &search_rows[0],
            SessionTreeRow::Session { profile, depth: 0 } if profile.name == "web-eu"
        ));

        // Tag filter returns matching session row
        let tag_rows =
            build_session_rows(&store, "", Some("db"), &HashSet::new()).expect("tag rows");
        assert_eq!(tag_rows.len(), 1);
        assert!(matches!(
            &tag_rows[0],
            SessionTreeRow::Session { profile, depth: 0 } if profile.name == "db-us"
        ));
    }

    #[test]
    fn collect_all_tags_and_parse_csv_deduplicate_case_insensitively() {
        let s1 = profile("a", "h1", &[], &["Prod", "web", "eu"]);
        let s2 = profile("b", "h2", &[], &["prod", "DB", "  "]);
        assert_eq!(collect_all_tags(&[s1, s2]), vec!["DB", "eu", "Prod", "web"]);
        assert_eq!(
            parse_tags_csv(" prod, web , PROD , , db "),
            vec!["prod", "web", "db"]
        );
    }

    #[tokio::test]
    async fn vault_kdf_snapshot_and_openssh_import_run_off_main_thread() {
        let dir = tempdir().expect("tempdir");
        let store = Arc::new(
            VaultStore::open_with_kdf(dir.path().join("vault.redb"), KdfParams::for_testing())
                .expect("open"),
        );

        run_vault_kdf_blocking(
            Arc::clone(&store),
            VaultKdfOp::Initialize(SecretString::new("alpha-pass")),
        )
        .await
        .expect("async initialize");
        assert_eq!(store.status().expect("status"), VaultStatus::Unlocked);

        store.lock();
        assert_eq!(store.status().expect("status"), VaultStatus::Locked);

        run_vault_kdf_blocking(
            Arc::clone(&store),
            VaultKdfOp::Unlock(SecretString::new("alpha-pass")),
        )
        .await
        .expect("async unlock");

        run_vault_kdf_blocking(
            Arc::clone(&store),
            VaultKdfOp::ChangeMasterPassword {
                current: SecretString::new("alpha-pass"),
                new_password: SecretString::new("beta-pass"),
            },
        )
        .await
        .expect("async change master password");
        store.lock();
        run_vault_kdf_blocking(
            Arc::clone(&store),
            VaultKdfOp::Unlock(SecretString::new("beta-pass")),
        )
        .await
        .expect("unlock with rotated password");

        let ssh_cfg = dir.path().join("ssh_config");
        std::fs::write(
            &ssh_cfg,
            "Host app-prod\n  HostName 10.20.30.40\n  User deploy\n",
        )
        .expect("write ssh config");
        let report = run_openssh_import_blocking(Arc::clone(&store), ssh_cfg)
            .await
            .expect("async openssh import");
        assert_eq!(report.imported_sessions.len(), 1);

        let snap = load_session_manager_snapshot(&store, "", None, &HashSet::new())
            .expect("load snapshot");
        assert_eq!(snap.vault_status, VaultStatus::Unlocked);
        assert_eq!(snap.all_sessions.len(), 1);
    }

    #[test]
    fn vault_idle_lock_monitor_enforces_timeout_activity_reset_and_disable() {
        let dir = tempdir().expect("tempdir");
        let store =
            VaultStore::open_with_kdf(dir.path().join("vault.redb"), KdfParams::for_testing())
                .expect("open");
        store
            .initialize(&SecretString::new("idle-pass"))
            .expect("init");
        assert_eq!(store.status().expect("status"), VaultStatus::Unlocked);

        // Zero timeout disables auto-lock.
        let disabled = VaultIdleLockMonitor::with_clock(0, 100);
        assert!(!disabled.check_and_lock_at(&store, 10_000));
        assert_eq!(store.status().expect("status"), VaultStatus::Unlocked);

        // Timeout 900s: no lock before elapsed, activity resets window, lock triggers once expired.
        let monitor = VaultIdleLockMonitor::with_clock(900, 1000);
        assert!(!monitor.check_and_lock_at(&store, 1899));
        assert_eq!(store.status().expect("status"), VaultStatus::Unlocked);

        monitor.record_activity_at(1500);
        assert!(!monitor.check_and_lock_at(&store, 2000));
        assert_eq!(store.status().expect("status"), VaultStatus::Unlocked);

        assert!(monitor.check_and_lock_at(&store, 2400));
        assert_eq!(store.status().expect("status"), VaultStatus::Locked);
        assert_eq!(monitor.lock_generation(), 1);
        // Subsequent checks remain no-ops while already locked.
        assert!(!monitor.check_and_lock_at(&store, 5000));
    }

    #[test]
    fn protocol_badge_and_subtitle_format_serial_and_telnet_cleanly() {
        assert_eq!(protocol_badge(ProtocolKind::Ssh), "SSH");
        assert_eq!(protocol_badge(ProtocolKind::LocalPty), "LOCAL");
        assert_eq!(protocol_badge(ProtocolKind::Serial), "SER");
        assert_eq!(protocol_badge(ProtocolKind::Telnet), "TEL");

        let mut serial = SessionProfile::new("uart", ProtocolKind::Serial, "/dev/ttyUSB0");
        serial.serial = Some(
            SerialConfig::new("/dev/ttyUSB0")
                .with_baud_rate(9_600)
                .with_data_bits(SerialDataBits::Seven)
                .with_parity(SerialParity::Odd)
                .with_stop_bits(SerialStopBits::Two),
        );
        assert_eq!(format_session_subtitle(&serial), "/dev/ttyUSB0 · 9600 7O2");

        let telnet_default = SessionProfile::new("sw", ProtocolKind::Telnet, "10.0.0.1");
        assert_eq!(format_session_subtitle(&telnet_default), "10.0.0.1");

        let mut telnet_custom = SessionProfile::new("bbs", ProtocolKind::Telnet, "bbs.org");
        telnet_custom.telnet = Some(TelnetConfig::new("bbs.org").with_port(2323));
        assert_eq!(format_session_subtitle(&telnet_custom), "bbs.org:2323");
    }

    #[test]
    fn move_session_into_folder_and_back_to_root_updates_tree_rows() {
        let dir = tempdir().expect("tempdir");
        let store =
            VaultStore::open_with_kdf(dir.path().join("vault.redb"), KdfParams::for_testing())
                .expect("open");

        let item = profile("edge-router", "10.10.0.1", &[], &["net"]);
        let item_id = item.id;
        store.upsert_session(&item).expect("upsert");
        store.create_folder("Prod/API").expect("create folder");

        // Initially at root
        let initial_rows =
            build_session_rows(&store, "", None, &HashSet::new()).expect("initial rows");
        assert!(initial_rows.iter().any(|row| matches!(
            row,
            SessionTreeRow::Session { profile, depth: 0 } if profile.id == item_id
        )));

        // Move into nested folder "Prod/API" (depth 2)
        store
            .move_session(item_id, "Prod/API")
            .expect("move to folder");
        let moved_rows = build_session_rows(&store, "", None, &HashSet::new()).expect("moved rows");
        assert!(moved_rows.iter().any(|row| matches!(
            row,
            SessionTreeRow::Session { profile, depth: 2 } if profile.id == item_id
        )));

        // Move back to root ("") -> depth 0
        store.move_session(item_id, "").expect("move to root");
        let root_rows = build_session_rows(&store, "", None, &HashSet::new()).expect("root rows");
        assert!(root_rows.iter().any(|row| matches!(
            row,
            SessionTreeRow::Session { profile, depth: 0 } if profile.id == item_id
        )));
    }
}
