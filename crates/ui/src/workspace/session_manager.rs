//! Live Left-dock Session Manager backed by [`vault::VaultStore`].

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use core_types::{
    AuthMethod, ProtocolKind, SecretString, SessionId, SessionProfile, TabColor, VaultResult,
    new_session_id,
};
use gpui_kit::{
    App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    Global, InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::{BasePanel, Panel, PanelEvent},
        input::{Input, InputEvent, InputState},
    },
    div, px,
};
use vault::{
    FolderNode, ImportReport, SessionTree, VaultStatus, VaultStore, format_folder_path,
    parse_folder_path,
};

use crate::workspace::WorkspaceView;
use crate::workspace::layout::PANEL_SESSIONS;
use crate::workspace::panels::{next_tab_color, tab_color_label, tab_color_to_hsla};
use crate::workspace::session_launcher::default_openssh_config_path;

/// Workspace-level singleton handle sharing one opened [`VaultStore`] across panels.
pub(crate) struct WorkspaceVaultHandle {
    pub store: Result<Arc<VaultStore>, String>,
    pub workspace: WeakEntity<WorkspaceView>,
}

impl Global for WorkspaceVaultHandle {}

/// Flattened display row for headless and UI rendering of the session tree.
#[derive(Debug, Clone, PartialEq, Eq)]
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
enum AuthKind {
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

    fn next(self) -> Self {
        match self {
            Self::Agent => Self::Password,
            Self::Password => Self::PublicKey,
            Self::PublicKey => Self::Agent,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Agent => "SSH Agent",
            Self::Password => "Password",
            Self::PublicKey => "Public Key",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VaultDrawerMode {
    Initialize,
    Unlock,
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
    password: Entity<InputState>,
    confirm_password: Entity<InputState>,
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
}

struct FolderEditorState {
    mode: FolderEditorMode,
    input: Entity<InputState>,
}

/// Live encrypted session tree, vault lock/unlock drawer, CRUD forms, and OpenSSH importer.
pub struct SessionManagerPanel {
    focus_handle: FocusHandle,
    vault: Result<Arc<VaultStore>, String>,
    workspace: Option<WeakEntity<WorkspaceView>>,
    vault_status: VaultStatus,
    search_input: Entity<InputState>,
    selected_tag: Option<String>,
    collapsed_folders: HashSet<String>,
    rows: Vec<SessionTreeRow>,
    all_sessions: Vec<SessionProfile>,
    available_tags: Vec<String>,
    vault_drawer: Option<VaultDrawerState>,
    session_editor: Option<SessionEditorState>,
    folder_editor: Option<FolderEditorState>,
    notice: Option<NoticeBanner>,
    _subscriptions: Vec<Subscription>,
}

impl SessionManagerPanel {
    /// Construct the live Session Manager wired to the workspace's shared [`VaultStore`].
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (vault, workspace) = match cx.try_global::<WorkspaceVaultHandle>() {
            Some(handle) => (handle.store.clone(), Some(handle.workspace.clone())),
            None => (
                Err("Session vault handle unavailable in workspace".to_owned()),
                None,
            ),
        };

        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search name, host, tag..."));
        let search_sub = cx.subscribe(&search_input, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.refresh_data(cx);
                cx.notify();
            }
        });

        let mut panel = Self {
            focus_handle: cx.focus_handle(),
            vault,
            workspace,
            vault_status: VaultStatus::Uninitialized,
            search_input,
            selected_tag: None,
            collapsed_folders: HashSet::new(),
            rows: Vec::new(),
            all_sessions: Vec::new(),
            available_tags: Vec::new(),
            vault_drawer: None,
            session_editor: None,
            folder_editor: None,
            notice: None,
            _subscriptions: vec![search_sub],
        };
        panel.refresh_data(cx);
        panel
    }

    fn vault_store(&self) -> Result<&Arc<VaultStore>, String> {
        self.vault.as_ref().map_err(Clone::clone)
    }

    fn refresh_data(&mut self, cx: &App) {
        let query = self.search_input.read(cx).value().to_string();
        let Ok(store) = self.vault_store().map(Arc::clone) else {
            return;
        };

        match store.status() {
            Ok(status) => self.vault_status = status,
            Err(err) => {
                self.set_error_notice(format!("Failed to inspect vault status: {err}"));
                return;
            }
        }

        match store.list_sessions() {
            Ok(sessions) => {
                self.available_tags = collect_all_tags(&sessions);
                if let Some(selected) = &self.selected_tag
                    && !self
                        .available_tags
                        .iter()
                        .any(|tag| tag.eq_ignore_ascii_case(selected))
                {
                    self.selected_tag = None;
                }
                self.all_sessions = sessions;
            }
            Err(err) => {
                self.set_error_notice(format!("Failed to load sessions: {err}"));
                return;
            }
        }

        match build_session_rows(
            &store,
            &query,
            self.selected_tag.as_deref(),
            &self.collapsed_folders,
        ) {
            Ok(rows) => self.rows = rows,
            Err(err) => {
                self.set_error_notice(format!("Failed to build session tree: {err}"));
            }
        }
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
            VaultStatus::Locked | VaultStatus::Unlocked => VaultDrawerMode::Unlock,
        };
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Master password")
                .masked(true)
        });
        let confirm_password = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Confirm master password")
                .masked(true)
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

        let focus_target = password.read(cx).focus_handle(cx);
        self.vault_drawer = Some(VaultDrawerState {
            mode,
            password,
            confirm_password,
            error: None,
            _subscriptions: vec![pw_sub, confirm_sub],
        });
        window.focus(&focus_target, cx);
        cx.notify();
    }

    fn close_vault_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(drawer) = self.vault_drawer.take() {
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
        let mode = drawer.mode;
        let pw_raw = drawer.password.read(cx).value().to_string();
        let confirm_raw = drawer.confirm_password.read(cx).value().to_string();

        if pw_raw.is_empty() {
            if let Some(drawer) = self.vault_drawer.as_mut() {
                drawer.error = Some("Master password cannot be empty".to_owned());
            }
            cx.notify();
            return;
        }

        if mode == VaultDrawerMode::Initialize && pw_raw != confirm_raw {
            if let Some(drawer) = self.vault_drawer.as_mut() {
                drawer.error = Some("Master passwords do not match".to_owned());
            }
            cx.notify();
            return;
        }

        let secret = SecretString::new(pw_raw);
        let result = {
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
            match mode {
                VaultDrawerMode::Initialize => store.initialize(&secret),
                VaultDrawerMode::Unlock => store.unlock(&secret),
            }
        };
        drop(secret);

        match result {
            Ok(()) => {
                self.close_vault_drawer(window, cx);
                self.refresh_data(cx);
                let action_msg = match mode {
                    VaultDrawerMode::Initialize => "Vault initialized and unlocked.",
                    VaultDrawerMode::Unlock => "Vault unlocked.",
                };
                self.set_info_notice(action_msg);
                cx.notify();
            }
            Err(err) => {
                if let Some(drawer) = self.vault_drawer.as_mut() {
                    drawer
                        .password
                        .update(cx, |s, cx| s.set_value("", window, cx));
                    drawer
                        .confirm_password
                        .update(cx, |s, cx| s.set_value("", window, cx));
                    drawer.error = Some(err.to_string());
                }
                cx.notify();
            }
        }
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
        if let Some(editor) = self.session_editor.as_ref() {
            editor
                .secret
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.close_vault_drawer(window, cx);
        self.refresh_data(cx);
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
        let port_str = existing
            .map(|p| {
                if p.port == 0 {
                    String::new()
                } else {
                    p.port.to_string()
                }
            })
            .unwrap_or_else(|| "22".to_owned());
        let keepalive_str = existing
            .and_then(|p| p.keepalive_interval_secs)
            .map(|s| s.to_string())
            .unwrap_or_else(|| "15".to_owned());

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
            let mut st = InputState::new(window, cx).placeholder("Host / Shell command");
            if let Some(p) = existing {
                st.set_value(p.host.clone(), window, cx);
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
        });
        window.focus(&focus_target, cx);
        cx.notify();
    }

    fn close_session_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.session_editor.take() {
            editor
                .secret
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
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

        if name_val.is_empty() {
            self.set_error_notice("Session name cannot be empty.");
            cx.notify();
            return;
        }
        if editor.protocol == ProtocolKind::Ssh && host_val.is_empty() {
            self.set_error_notice("SSH host cannot be empty.");
            cx.notify();
            return;
        }

        let port = match editor.protocol {
            ProtocolKind::LocalPty => 0,
            ProtocolKind::Ssh => {
                if port_raw.is_empty() {
                    22
                } else {
                    match port_raw.parse::<u16>() {
                        Ok(p) if p > 0 => p,
                        _ => {
                            self.set_error_notice("SSH port must be a number between 1 and 65535.");
                            cx.notify();
                            return;
                        }
                    }
                }
            }
            _ => 0,
        };

        let auth = match editor.protocol {
            ProtocolKind::Ssh => match editor.auth_kind {
                AuthKind::Agent => AuthMethod::Agent,
                AuthKind::Password => AuthMethod::Password,
                AuthKind::PublicKey => {
                    if key_path_val.is_empty() {
                        self.set_error_notice("Public Key auth requires an identity file path.");
                        cx.notify();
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
            username: if user_val.is_empty() {
                None
            } else {
                Some(user_val)
            },
            auth,
            jump_hosts,
            port_forwards: editor.existing_forwards.clone(),
            forward_agent: editor.forward_agent,
            keepalive_interval_secs,
        };

        let Ok(store) = self.vault_store().map(Arc::clone) else {
            self.set_error_notice("Session vault is unavailable.");
            cx.notify();
            return;
        };

        if let Err(err) = store.upsert_session(&profile) {
            self.set_error_notice(format!("Failed to save session: {err}"));
            cx.notify();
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

        self.close_session_editor(window, cx);
        self.refresh_data(cx);
        if let Some(warning) = secret_warning {
            self.set_error_notice(warning);
        } else {
            self.set_info_notice(format!("Saved session '{}'.", profile.name));
        }
        cx.notify();
    }

    fn cycle_jump_host(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.session_editor.as_mut() else {
            return;
        };
        let editing_id = editor.editing_id;
        let candidates: Vec<SessionId> = self
            .all_sessions
            .iter()
            .filter(|s| s.protocol == ProtocolKind::Ssh && Some(s.id) != editing_id)
            .map(|s| s.id)
            .collect();

        editor.jump_host = if candidates.is_empty() {
            None
        } else {
            match editor.jump_host {
                None => Some(candidates[0]),
                Some(curr) => match candidates.iter().position(|id| *id == curr) {
                    Some(idx) if idx + 1 < candidates.len() => Some(candidates[idx + 1]),
                    _ => None,
                },
            }
        };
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
                self.refresh_data(cx);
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
                self.refresh_data(cx);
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
                self.refresh_data(cx);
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
        }
        self.refresh_data(cx);
        self.set_info_notice(format!("Deleted session '{}'.", profile.name));
        cx.notify();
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
        let Ok(store) = self.vault_store().map(Arc::clone) else {
            return;
        };

        let mut total_imported = 0usize;
        let mut total_skipped = 0usize;
        let mut warnings = Vec::new();
        let mut errors = Vec::new();

        for path in paths {
            let res = if !allow_directories {
                store.import_putty_reg_file(path, Some("PuTTY"))
            } else if path.is_dir() {
                store.import_xshell_dir(path, Some("Xshell"))
            } else {
                store.import_xshell_file(path, Some("Xshell"))
            };

            match res {
                Ok(report) => {
                    total_imported += report.imported_sessions.len();
                    total_skipped += report.skipped_patterns.len();
                    warnings.extend(report.warnings);
                }
                Err(err) => errors.push(format!("{}: {err}", path.display())),
            }
        }

        self.refresh_data(cx);

        if total_imported == 0 && !errors.is_empty() {
            self.set_error_notice(format!("{source_label} import failed: {}", errors[0]));
        } else {
            let mut summary = format!("Imported {total_imported} {source_label} session(s)");
            if total_skipped > 0 {
                summary.push_str(&format!(", skipped {total_skipped} template(s)"));
            }
            if let Some(first_warn) = warnings.first() {
                summary.push_str(&format!(" ({first_warn})"));
            } else if let Some(first_err) = errors.first() {
                summary.push_str(&format!(" (error: {first_err})"));
            }
            self.set_info_notice(summary);
        }
        cx.notify();
    }

    fn import_openssh_config(&mut self, cx: &mut Context<Self>) {
        let Some(config_path) = default_openssh_config_path() else {
            self.set_error_notice("Could not locate HOME directory for ~/.ssh/config.");
            cx.notify();
            return;
        };
        let Ok(store) = self.vault_store().map(Arc::clone) else {
            return;
        };
        match store.import_openssh_config_file(&config_path, Some("OpenSSH")) {
            Ok(report) => {
                self.refresh_data(cx);
                self.set_info_notice(format_import_report_banner(
                    "OpenSSH",
                    &report,
                    &config_path,
                ));
            }
            Err(err) => {
                self.set_error_notice(format!(
                    "OpenSSH import failed ({}): {err}",
                    config_path.display()
                ));
            }
        }
        cx.notify();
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
        self.refresh_data(cx);
        cx.notify();
    }

    fn toggle_tag_filter(&mut self, tag: Option<String>, cx: &mut Context<Self>) {
        self.selected_tag = match (self.selected_tag.as_ref(), tag) {
            (Some(curr), Some(next)) if curr.eq_ignore_ascii_case(&next) => None,
            (_, next) => next,
        };
        self.refresh_data(cx);
        cx.notify();
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (status_label, status_color, vault_btn_label) = match self.vault_status {
            VaultStatus::Uninitialized => ("Vault: Uninit", theme.warning_foreground, "Init Vault"),
            VaultStatus::Locked => ("Vault: Locked", theme.danger, "Unlock"),
            VaultStatus::Unlocked => ("Vault: Unlocked", theme.success_foreground, "Lock"),
        };

        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .pb(px(6.0))
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(4.0))
                    .child(div().text_xs().text_color(status_color).child(status_label))
                    .child(
                        Button::new("sessions-vault-toggle")
                            .xsmall()
                            .secondary()
                            .label(vault_btn_label)
                            .on_click(cx.listener(|this, _ev, window, cx| {
                                if this.vault_status == VaultStatus::Unlocked {
                                    this.lock_vault(window, cx);
                                } else {
                                    this.open_vault_drawer(window, cx);
                                }
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap(px(4.0))
                    .child(
                        Button::new("sessions-new-session")
                            .xsmall()
                            .primary()
                            .label("+ Session")
                            .on_click(cx.listener(|this, _ev, window, cx| {
                                this.open_session_editor(None, window, cx);
                            })),
                    )
                    .child(
                        Button::new("sessions-new-folder")
                            .xsmall()
                            .ghost()
                            .label("+ Folder")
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
                        Button::new("sessions-import-openssh")
                            .xsmall()
                            .ghost()
                            .label("Import SSH")
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                this.import_openssh_config(cx);
                            })),
                    )
                    .child(
                        Button::new("sessions-import-putty")
                            .xsmall()
                            .ghost()
                            .label("PuTTY")
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                this.prompt_import_putty(cx);
                            })),
                    )
                    .child(
                        Button::new("sessions-import-xshell")
                            .xsmall()
                            .ghost()
                            .label("Xshell")
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                this.prompt_import_xshell(cx);
                            })),
                    ),
            )
            .child(Input::new(&self.search_input).xsmall().cleanable(true))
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
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .px(px(6.0))
                .py(px(4.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(theme.border)
                .bg(theme.secondary)
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(text_color)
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
            .child(div().text_xs().text_color(theme.foreground).child(title))
            .child(Input::new(&drawer.password).xsmall().mask_toggle());

        if drawer.mode == VaultDrawerMode::Initialize {
            box_div = box_div.child(Input::new(&drawer.confirm_password).xsmall().mask_toggle());
        }

        if let Some(err) = &drawer.error {
            box_div = box_div.child(div().text_xs().text_color(theme.danger).child(err.clone()));
        }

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
                        .label(action_label)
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

    fn render_session_editor(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let editor = self.session_editor.as_ref()?;
        let theme = cx.theme();
        let heading = if editor.editing_id.is_some() {
            "Edit Session"
        } else {
            "New Session"
        };
        let proto_label = match editor.protocol {
            ProtocolKind::Ssh => "Proto: SSH",
            ProtocolKind::LocalPty => "Proto: Local PTY",
            other => {
                if other == ProtocolKind::Serial {
                    "Proto: Serial"
                } else {
                    "Proto: Telnet"
                }
            }
        };
        let color_label = format!("Color: {}", tab_color_label(editor.tab_color));
        let jump_label = match editor.jump_host {
            None => "Jump: None".to_owned(),
            Some(hop_id) => {
                let hop_name = self
                    .all_sessions
                    .iter()
                    .find(|s| s.id == hop_id)
                    .map(|s| s.name.as_str())
                    .unwrap_or("Unknown");
                format!("Jump: {hop_name}")
            }
        };

        let mut form = div()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .p(px(8.0))
            .rounded(px(4.0))
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .child(div().text_xs().text_color(theme.foreground).child(heading))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(4.0))
                    .child(
                        Button::new("editor-toggle-proto")
                            .xsmall()
                            .secondary()
                            .label(proto_label)
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                if let Some(ed) = this.session_editor.as_mut() {
                                    ed.protocol = if ed.protocol == ProtocolKind::Ssh {
                                        ProtocolKind::LocalPty
                                    } else {
                                        ProtocolKind::Ssh
                                    };
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("editor-toggle-color")
                            .xsmall()
                            .ghost()
                            .label(color_label)
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                if let Some(ed) = this.session_editor.as_mut() {
                                    ed.tab_color = next_tab_color(ed.tab_color);
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(Input::new(&editor.name).xsmall())
            .child(Input::new(&editor.folder).xsmall());

        if editor.protocol == ProtocolKind::Ssh {
            form = form
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(4.0))
                        .child(div().flex_1().child(Input::new(&editor.host).xsmall()))
                        .child(div().w(px(64.0)).child(Input::new(&editor.port).xsmall())),
                )
                .child(Input::new(&editor.username).xsmall())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(4.0))
                        .child(
                            Button::new("editor-toggle-auth")
                                .xsmall()
                                .secondary()
                                .label(format!("Auth: {}", editor.auth_kind.label()))
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    if let Some(ed) = this.session_editor.as_mut() {
                                        ed.auth_kind = ed.auth_kind.next();
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("editor-toggle-jump")
                                .xsmall()
                                .ghost()
                                .label(jump_label)
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    this.cycle_jump_host(cx);
                                })),
                        )
                        .child(
                            Button::new("editor-toggle-agent-fwd")
                                .xsmall()
                                .ghost()
                                .label(if editor.forward_agent {
                                    "FwdAgent: On"
                                } else {
                                    "FwdAgent: Off"
                                })
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    if let Some(ed) = this.session_editor.as_mut() {
                                        ed.forward_agent = !ed.forward_agent;
                                    }
                                    cx.notify();
                                })),
                        ),
                );

            if editor.auth_kind == AuthKind::PublicKey {
                form = form.child(Input::new(&editor.identity_file).xsmall());
            }
            if editor.auth_kind != AuthKind::Agent {
                form = form.child(Input::new(&editor.secret).xsmall().mask_toggle());
            }
            form = form.child(Input::new(&editor.keepalive).xsmall());
        } else {
            form = form.child(Input::new(&editor.host).xsmall());
        }

        form = form.child(Input::new(&editor.tags).xsmall()).child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(
                    Button::new("session-editor-save")
                        .xsmall()
                        .primary()
                        .label("Save")
                        .on_click(cx.listener(|this, _ev, window, cx| {
                            this.save_session_editor(window, cx);
                        })),
                )
                .child(
                    Button::new("session-editor-cancel")
                        .xsmall()
                        .ghost()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _ev, window, cx| {
                            this.close_session_editor(window, cx);
                        })),
                ),
        );

        Some(form)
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
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                this.toggle_folder(&path_toggle, cx);
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.0))
                                    .flex_1()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(arrow),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.foreground)
                                            .child(name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(format!("({session_count})")),
                                    ),
                            )
                            .child(
                                div()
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
                    let proto_badge = match profile.protocol {
                        ProtocolKind::Ssh => "SSH",
                        ProtocolKind::LocalPty => "LOCAL",
                        ProtocolKind::Serial => "SERIAL",
                        ProtocolKind::Telnet => "TELNET",
                    };
                    let subtitle = match profile.protocol {
                        ProtocolKind::LocalPty => "Local PTY".to_owned(),
                        _ => {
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
                    };
                    let dot_color = profile
                        .tab_color
                        .map(tab_color_to_hsla)
                        .unwrap_or(theme.muted_foreground);

                    let launch_id = profile.id;
                    let go_id = profile.id;
                    let edit_profile = profile.clone();
                    let clone_id = profile.id;
                    let move_id = profile.id;
                    let move_name = profile.name.clone();
                    let move_current_folder = format_folder_path(&profile.folder);
                    let del_profile = profile.clone();

                    list = list.child(
                        div()
                            .id(("session-item-row", idx))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .pl(indent + px(6.0))
                            .pr(px(4.0))
                            .py(px(4.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(theme.border)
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
                                    .justify_between()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(5.0))
                                            .flex_1()
                                            .overflow_hidden()
                                            .child(div().size(px(7.0)).rounded_full().bg(dot_color))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.accent_foreground)
                                                    .child(proto_badge),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.foreground)
                                                    .child(profile.name.clone()),
                                            ),
                                    )
                                    .child(
                                        Button::new(("session-go", idx))
                                            .xsmall()
                                            .secondary()
                                            .label("Go")
                                            .on_click(cx.listener(move |this, _ev, window, cx| {
                                                this.launch_session(go_id, window, cx);
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(subtitle),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(2.0))
                                            .child(
                                                Button::new(("session-edit", idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .label("Edit")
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
                                                Button::new(("session-dup", idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .label("Dup")
                                                    .on_click(cx.listener(
                                                        move |this, _ev, _window, cx| {
                                                            this.clone_session(clone_id, cx);
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new(("session-move", idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .label("Move")
                                                    .on_click(cx.listener(
                                                        move |this, _ev, window, cx| {
                                                            this.open_folder_editor(
                                                                FolderEditorMode::MoveSession {
                                                                    session_id: move_id,
                                                                    session_name: move_name.clone(),
                                                                },
                                                                &move_current_folder,
                                                                "Target folder path",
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
                                                    .label("Del")
                                                    .on_click(cx.listener(
                                                        move |this, _ev, _window, cx| {
                                                            this.delete_session(&del_profile, cx);
                                                        },
                                                    )),
                                            ),
                                    ),
                            ),
                    );
                }
            }
        }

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
            .gap(px(6.0))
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
        if let Some(session_editor) = self.render_session_editor(cx) {
            root = root.child(session_editor);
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
}
