//! Persistent parameterized CLI snippets store backed by `redb` + `{{variable}}` template engine.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use redb::backends::InMemoryBackend;
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::history::{current_epoch_secs, default_config_dir};

/// Schema version stamped onto JSON snippet exports.
pub const SNIPPETS_EXPORT_VERSION: u32 = 1;

const SNIPPETS_TABLE: TableDefinition<&[u8; 16], &[u8]> = TableDefinition::new("snippets_v1");

/// Errors raised by [`SnippetStore`] storage, serialization, or draft validation.
#[derive(Debug, Error)]
pub enum SnippetError {
    #[error("snippet storage error: {0}")]
    Storage(String),
    #[error("snippet serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("snippet I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid snippet input: {0}")]
    InvalidInput(String),
}

pub type SnippetResult<T> = Result<T, SnippetError>;

/// Saved reusable CLI snippet or parameterized DevOps command template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    pub id: Uuid,
    pub name: String,
    pub command: String,
    #[serde(default = "default_folder")]
    pub folder: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub auto_execute: bool,
    #[serde(default)]
    pub usage_count: u64,
    pub created_at_epoch_secs: u64,
    pub updated_at_epoch_secs: u64,
}

fn default_folder() -> String {
    "General".to_owned()
}

/// Input payload for creating or updating a [`Snippet`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetDraft {
    pub name: String,
    pub command: String,
    pub folder: String,
    pub tags: Vec<String>,
    pub description: String,
    pub auto_execute: bool,
}

impl SnippetDraft {
    /// Construct a new snippet draft in the `"General"` folder (`auto_execute = false`).
    pub fn new(name: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            command: command.into(),
            folder: default_folder(),
            tags: Vec::new(),
            description: String::new(),
            auto_execute: false,
        }
    }

    pub fn with_folder(mut self, folder: impl Into<String>) -> Self {
        self.folder = folder.into();
        self
    }

    pub fn with_tags(mut self, tags: Vec<String>) -> Self {
        self.tags = tags;
        self
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    pub fn with_auto_execute(mut self, auto_execute: bool) -> Self {
        self.auto_execute = auto_execute;
        self
    }
}

/// Parsed `{{name}}` or `{{name:default_value}}` placeholder metadata from a snippet template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateVar {
    pub name: String,
    pub default_value: Option<String>,
}

fn is_valid_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

fn parse_placeholder(inner: &str) -> Option<TemplateVar> {
    let (raw_name, raw_default) = match inner.split_once(':') {
        Some((n, d)) => (n, Some(d.to_owned())),
        None => (inner, None),
    };
    if !is_valid_var_name(raw_name) {
        return None;
    }
    Some(TemplateVar {
        name: raw_name.to_owned(),
        default_value: raw_default,
    })
}

/// Extract deduplicated `{{name}}` and `{{name:default_value}}` placeholders in order of appearance.
///
/// Unclosed `{{` sequences or invalid placeholder syntax (such as Go templates `{{.Names}}`)
/// are ignored cleanly and treated as literal text by [`render_snippet_command`].
pub fn extract_template_vars(command: &str) -> Vec<TemplateVar> {
    let mut vars: Vec<TemplateVar> = Vec::new();
    let mut idx_by_name: HashMap<String, usize> = HashMap::new();
    let mut cursor = 0usize;

    while let Some(rel_open) = command[cursor..].find("{{") {
        let open_idx = cursor + rel_open;
        let after_open = open_idx + 2;
        let Some(rel_close) = command[after_open..].find("}}") else {
            break;
        };
        let close_idx = after_open + rel_close;
        let inner = &command[after_open..close_idx];

        if let Some(parsed) = parse_placeholder(inner) {
            if let Some(&existing_idx) = idx_by_name.get(&parsed.name) {
                if vars[existing_idx].default_value.is_none() && parsed.default_value.is_some() {
                    vars[existing_idx].default_value = parsed.default_value;
                }
            } else {
                idx_by_name.insert(parsed.name.clone(), vars.len());
                vars.push(parsed);
            }
            cursor = close_idx + 2;
        } else {
            cursor = after_open;
        }
    }

    vars
}

/// Render `command` by substituting `{{name}}` / `{{name:default}}` placeholders from `values`.
///
/// Substitution precedence for a valid placeholder:
/// 1. Non-empty value present in `values`
/// 2. `default_value` when specified (`{{name:default}}`)
/// 3. Explicit empty value if key is present in `values`
/// 4. Original `{{...}}` literal preserved intact
pub fn render_snippet_command(command: &str, values: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(command.len());
    let mut cursor = 0usize;

    while let Some(rel_open) = command[cursor..].find("{{") {
        let open_idx = cursor + rel_open;
        let after_open = open_idx + 2;
        let Some(rel_close) = command[after_open..].find("}}") else {
            out.push_str(&command[cursor..]);
            return out;
        };
        let close_idx = after_open + rel_close;
        let inner = &command[after_open..close_idx];

        if let Some(parsed) = parse_placeholder(inner) {
            out.push_str(&command[cursor..open_idx]);
            match values.get(&parsed.name) {
                Some(v) if !v.is_empty() => out.push_str(v),
                _ => {
                    if let Some(default) = parsed.default_value {
                        out.push_str(&default);
                    } else if values.contains_key(&parsed.name) {
                        // Explicit empty string with no default substitutes "".
                    } else {
                        out.push_str(&command[open_idx..close_idx + 2]);
                    }
                }
            }
            cursor = close_idx + 2;
        } else {
            out.push_str(&command[cursor..after_open]);
            cursor = after_open;
        }
    }

    out.push_str(&command[cursor..]);
    out
}

/// Build built-in context substitutions (`{{cwd}}`, `{{session}}`) from the active terminal.
pub fn build_context_values(cwd: Option<&str>, session: Option<&str>) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some(dir) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("cwd".to_owned(), dir.to_owned());
    }
    if let Some(label) = session.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("session".to_owned(), label.to_owned());
    }
    map
}

#[derive(Debug, Serialize, Deserialize)]
struct SnippetsExportEnvelope {
    version: u32,
    snippets: Vec<Snippet>,
}

/// Resolve the OS-appropriate default path for KazeTerm's persistent `snippets.redb`.
pub fn default_snippets_path() -> PathBuf {
    default_config_dir().join("snippets.redb")
}

fn map_redb_err<E: std::fmt::Display>(err: E) -> SnippetError {
    SnippetError::Storage(err.to_string())
}

fn normalize_draft(
    draft: SnippetDraft,
) -> SnippetResult<(String, String, String, Vec<String>, String, bool)> {
    let name = draft.name.trim().to_owned();
    if name.is_empty() {
        return Err(SnippetError::InvalidInput(
            "Snippet name cannot be empty.".to_owned(),
        ));
    }
    let command = draft.command.trim().to_owned();
    if command.is_empty() {
        return Err(SnippetError::InvalidInput(
            "Snippet command cannot be empty.".to_owned(),
        ));
    }
    let folder = {
        let trimmed = draft.folder.trim();
        if trimmed.is_empty() {
            default_folder()
        } else {
            trimmed.to_owned()
        }
    };
    let tags: Vec<String> = draft
        .tags
        .into_iter()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .collect();
    let description = draft.description.trim().to_owned();
    Ok((name, command, folder, tags, description, draft.auto_execute))
}

/// Thread-safe persistent store for reusable CLI snippets backed by pure-Rust `redb`.
pub struct SnippetStore {
    db: Database,
    items: RwLock<Vec<Snippet>>,
}

impl std::fmt::Debug for SnippetStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SnippetStore")
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

impl SnippetStore {
    /// Open or create a persistent `redb` snippet store at `path`.
    pub fn open(path: impl AsRef<Path>) -> SnippetResult<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let db = Database::create(path).map_err(map_redb_err)?;
        Self::init_from_db(db)
    }

    /// Open or create the default user-level `snippets.redb` store.
    pub fn open_default() -> SnippetResult<Self> {
        Self::open(default_snippets_path())
    }

    /// Construct a purely in-memory `redb`-backed snippet store (ideal for headless tests).
    pub fn open_in_memory() -> SnippetResult<Self> {
        let db = Database::builder()
            .create_with_backend(InMemoryBackend::new())
            .map_err(map_redb_err)?;
        Self::init_from_db(db)
    }

    fn init_from_db(db: Database) -> SnippetResult<Self> {
        {
            let write_txn = db.begin_write().map_err(map_redb_err)?;
            {
                let _ = write_txn.open_table(SNIPPETS_TABLE).map_err(map_redb_err)?;
            }
            write_txn.commit().map_err(map_redb_err)?;
        }

        let loaded = {
            let read_txn = db.begin_read().map_err(map_redb_err)?;
            let table = read_txn.open_table(SNIPPETS_TABLE).map_err(map_redb_err)?;
            let mut list = Vec::new();
            for row in table.iter().map_err(map_redb_err)? {
                let (_, val) = row.map_err(map_redb_err)?;
                let snippet: Snippet = serde_json::from_slice(val.value())?;
                list.push(snippet);
            }
            list
        };

        Ok(Self {
            db,
            items: RwLock::new(loaded),
        })
    }

    pub fn len(&self) -> usize {
        self.items.read().expect("snippets read lock").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Create and persist a new [`Snippet`] from `draft`.
    pub fn create(&self, draft: SnippetDraft) -> SnippetResult<Snippet> {
        let (name, command, folder, tags, description, auto_execute) = normalize_draft(draft)?;
        let now = current_epoch_secs();
        let snippet = Snippet {
            id: Uuid::new_v4(),
            name,
            command,
            folder,
            tags,
            description,
            auto_execute,
            usage_count: 0,
            created_at_epoch_secs: now,
            updated_at_epoch_secs: now,
        };

        self.persist_changes(std::slice::from_ref(&snippet), &[])?;
        self.items
            .write()
            .expect("snippets write lock")
            .push(snippet.clone());
        Ok(snippet)
    }

    /// Update an existing snippet matching `id`, returning `None` if no snippet was found.
    pub fn update(&self, id: Uuid, draft: SnippetDraft) -> SnippetResult<Option<Snippet>> {
        let (name, command, folder, tags, description, auto_execute) = normalize_draft(draft)?;
        let now = current_epoch_secs();

        let updated = {
            let mut guard = self.items.write().expect("snippets write lock");
            let Some(existing) = guard.iter_mut().find(|s| s.id == id) else {
                return Ok(None);
            };
            existing.name = name;
            existing.command = command;
            existing.folder = folder;
            existing.tags = tags;
            existing.description = description;
            existing.auto_execute = auto_execute;
            existing.updated_at_epoch_secs = now;
            existing.clone()
        };

        self.persist_changes(std::slice::from_ref(&updated), &[])?;
        Ok(Some(updated))
    }

    /// Delete the snippet matching `id`, returning `true` if one existed.
    pub fn delete(&self, id: Uuid) -> SnippetResult<bool> {
        let removed = {
            let mut guard = self.items.write().expect("snippets write lock");
            let Some(pos) = guard.iter().position(|s| s.id == id) else {
                return Ok(false);
            };
            guard.swap_remove(pos)
        };
        self.persist_changes(&[], std::slice::from_ref(&removed))?;
        Ok(true)
    }

    /// Retrieve one snippet by `id`.
    pub fn get(&self, id: Uuid) -> Option<Snippet> {
        self.items
            .read()
            .expect("snippets read lock")
            .iter()
            .find(|s| s.id == id)
            .cloned()
    }

    /// List all snippets sorted alphabetically by `(folder, name, id)`.
    pub fn list(&self) -> Vec<Snippet> {
        let mut out = self.items.read().expect("snippets read lock").clone();
        sort_snippets_default(&mut out);
        out
    }

    /// Return sorted distinct snippet folder names.
    pub fn folders(&self) -> Vec<String> {
        let guard = self.items.read().expect("snippets read lock");
        let mut set: HashSet<String> = HashSet::new();
        for s in guard.iter() {
            set.insert(s.folder.clone());
        }
        let mut list: Vec<String> = set.into_iter().collect();
        list.sort_by_key(|a| a.to_ascii_lowercase());
        list
    }

    /// Filter snippets by optional folder and case-insensitive substring match, ranked by relevance.
    pub fn search(&self, query: &str, folder_filter: Option<&str>) -> Vec<Snippet> {
        let needle = query.trim().to_ascii_lowercase();
        let folder_norm = folder_filter
            .map(str::trim)
            .filter(|f| !f.is_empty() && !f.eq_ignore_ascii_case("All"));

        let guard = self.items.read().expect("snippets read lock");
        let mut scored: Vec<(bool, u64, String, Snippet)> = guard
            .iter()
            .filter(|s| folder_norm.is_none_or(|folder| s.folder.eq_ignore_ascii_case(folder)))
            .filter_map(|s| {
                if needle.is_empty() {
                    return Some((true, s.usage_count, s.name.to_ascii_lowercase(), s.clone()));
                }
                let name_lower = s.name.to_ascii_lowercase();
                let cmd_lower = s.command.to_ascii_lowercase();
                let desc_lower = s.description.to_ascii_lowercase();
                let folder_lower = s.folder.to_ascii_lowercase();
                let tag_hit = s
                    .tags
                    .iter()
                    .any(|tag| tag.to_ascii_lowercase().contains(&needle));

                if name_lower.starts_with(&needle) || cmd_lower.starts_with(&needle) {
                    Some((true, s.usage_count, name_lower, s.clone()))
                } else if name_lower.contains(&needle)
                    || cmd_lower.contains(&needle)
                    || desc_lower.contains(&needle)
                    || folder_lower.contains(&needle)
                    || tag_hit
                {
                    Some((false, s.usage_count, name_lower, s.clone()))
                } else {
                    None
                }
            })
            .collect();

        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| a.3.id.cmp(&b.3.id))
        });

        scored.into_iter().map(|(_, _, _, s)| s).collect()
    }

    /// Increment `usage_count` when a snippet is run/inserted.
    pub fn record_usage(&self, id: Uuid) -> SnippetResult<Option<Snippet>> {
        let now = current_epoch_secs();
        let updated = {
            let mut guard = self.items.write().expect("snippets write lock");
            let Some(existing) = guard.iter_mut().find(|s| s.id == id) else {
                return Ok(None);
            };
            existing.usage_count = existing.usage_count.saturating_add(1);
            existing.updated_at_epoch_secs = now;
            existing.clone()
        };
        self.persist_changes(std::slice::from_ref(&updated), &[])?;
        Ok(Some(updated))
    }

    /// Export all stored snippets as versioned JSON.
    pub fn export_json(&self) -> SnippetResult<String> {
        let envelope = SnippetsExportEnvelope {
            version: SNIPPETS_EXPORT_VERSION,
            snippets: self.list(),
        };
        Ok(serde_json::to_string_pretty(&envelope)?)
    }

    /// Import snippets from JSON (accepting versioned envelope or raw `Vec<Snippet>`).
    pub fn import_json(&self, json: &str) -> SnippetResult<usize> {
        let incoming: Vec<Snippet> =
            if let Ok(env) = serde_json::from_str::<SnippetsExportEnvelope>(json) {
                env.snippets
            } else {
                serde_json::from_str::<Vec<Snippet>>(json)?
            };

        if incoming.is_empty() {
            return Ok(0);
        }

        let now = current_epoch_secs();
        let mut to_persist: Vec<Snippet> = Vec::with_capacity(incoming.len());

        {
            let mut guard = self.items.write().expect("snippets write lock");
            for mut item in incoming {
                item.name = item.name.trim().to_owned();
                item.command = item.command.trim().to_owned();
                if item.name.is_empty() || item.command.is_empty() {
                    continue;
                }
                if item.folder.trim().is_empty() {
                    item.folder = default_folder();
                }
                if item.created_at_epoch_secs == 0 {
                    item.created_at_epoch_secs = now;
                }
                if item.updated_at_epoch_secs == 0 {
                    item.updated_at_epoch_secs = now;
                }

                if let Some(existing) = guard.iter_mut().find(|s| s.id == item.id) {
                    *existing = item.clone();
                } else {
                    guard.push(item.clone());
                }
                to_persist.push(item);
            }
        }

        self.persist_changes(&to_persist, &[])?;
        Ok(to_persist.len())
    }

    /// Seed 9 curated DevOps starter snippets once when the store is empty (idempotent).
    pub fn seed_defaults_if_empty(&self) -> SnippetResult<usize> {
        if !self.is_empty() {
            return Ok(0);
        }

        let defaults = [
            SnippetDraft::new("List Listening Ports", "ss -tulpn")
                .with_folder("Networking")
                .with_tags(vec!["ports".into(), "tcp".into()])
                .with_description("Inspect listening TCP/UDP sockets & owning PIDs")
                .with_auto_execute(true),
            SnippetDraft::new(
                "Disk Usage Summary",
                "du -sh {{path:.}}/* | sort -hr | head -n 20",
            )
            .with_folder("System")
            .with_tags(vec!["disk".into(), "storage".into()])
            .with_description("Top 20 largest directories under target path")
            .with_auto_execute(true),
            SnippetDraft::new(
                "Systemd Service Status",
                "systemctl status {{service:nginx}} --no-pager",
            )
            .with_folder("System")
            .with_tags(vec!["systemd".into(), "service".into()])
            .with_description("Inspect status and recent unit logs without pager"),
            SnippetDraft::new(
                "Follow Systemd Logs",
                "journalctl -u {{service:nginx}} -f -n {{lines:100}}",
            )
            .with_folder("System")
            .with_tags(vec!["logs".into(), "journalctl".into()])
            .with_description("Stream live journalctl logs for a unit"),
            SnippetDraft::new(
                "Docker Running Containers",
                "docker ps --format 'table {{.Names}}\\t{{.Status}}\\t{{.Ports}}'",
            )
            .with_folder("Docker")
            .with_tags(vec!["docker".into(), "ps".into()])
            .with_description("Formatted table of active containers, statuses, and ports")
            .with_auto_execute(true),
            SnippetDraft::new("Docker Compose Rebuild", "docker compose up -d --build")
                .with_folder("Docker")
                .with_tags(vec!["compose".into(), "deploy".into()])
                .with_description("Rebuild and restart Compose stack in detached mode"),
            SnippetDraft::new(
                "K8s Pods Overview",
                "kubectl get pods -n {{namespace:default}} -o wide",
            )
            .with_folder("Kubernetes")
            .with_tags(vec!["k8s".into(), "pods".into()])
            .with_description("List pods, node placement, and IPs in namespace"),
            SnippetDraft::new(
                "K8s Pod Logs",
                "kubectl logs -n {{namespace:default}} -f {{pod}} --tail={{lines:200}}",
            )
            .with_folder("Kubernetes")
            .with_tags(vec!["k8s".into(), "logs".into()])
            .with_description("Follow live logs from a Kubernetes pod"),
            SnippetDraft::new(
                "Git Recent Graph",
                "git -C {{cwd}} log --oneline --graph -n {{count:15}}",
            )
            .with_folder("General")
            .with_tags(vec!["git".into(), "history".into()])
            .with_description("Compact ASCII commit graph inside active directory")
            .with_auto_execute(true),
        ];

        let now = current_epoch_secs();
        let mut created: Vec<Snippet> = Vec::with_capacity(defaults.len());
        {
            let mut guard = self.items.write().expect("snippets write lock");
            if !guard.is_empty() {
                return Ok(0);
            }
            for draft in defaults {
                let (name, command, folder, tags, description, auto_execute) =
                    normalize_draft(draft)?;
                let snippet = Snippet {
                    id: Uuid::new_v4(),
                    name,
                    command,
                    folder,
                    tags,
                    description,
                    auto_execute,
                    usage_count: 0,
                    created_at_epoch_secs: now,
                    updated_at_epoch_secs: now,
                };
                guard.push(snippet.clone());
                created.push(snippet);
            }
        }

        self.persist_changes(&created, &[])?;
        Ok(created.len())
    }

    fn persist_changes(&self, upserts: &[Snippet], removals: &[Snippet]) -> SnippetResult<()> {
        if upserts.is_empty() && removals.is_empty() {
            return Ok(());
        }
        let write_txn = self.db.begin_write().map_err(map_redb_err)?;
        {
            let mut tbl = write_txn.open_table(SNIPPETS_TABLE).map_err(map_redb_err)?;
            for rem in removals {
                let _ = tbl.remove(&rem.id.into_bytes()).map_err(map_redb_err)?;
            }
            for item in upserts {
                let bytes = serde_json::to_vec(item)?;
                tbl.insert(&item.id.into_bytes(), bytes.as_slice())
                    .map_err(map_redb_err)?;
            }
        }
        write_txn.commit().map_err(map_redb_err)?;
        Ok(())
    }
}

fn sort_snippets_default(list: &mut [Snippet]) {
    list.sort_by(|a, b| {
        a.folder
            .to_ascii_lowercase()
            .cmp(&b.folder.to_ascii_lowercase())
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.id.cmp(&b.id))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redb_snippet_crud_search_usage_seed_and_export_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested/snippets.redb");

        let created_id;
        {
            let store = SnippetStore::open(&path).expect("open snippet store");
            assert!(store.is_empty());

            let seeded = store.seed_defaults_if_empty().expect("seed defaults");
            assert_eq!(seeded, 9);
            // Subsequent calls are strictly idempotent.
            assert_eq!(store.seed_defaults_if_empty().expect("idempotent seed"), 0);

            assert!(store.create(SnippetDraft::new("   ", "ls")).is_err());

            let created = store
                .create(
                    SnippetDraft::new(
                        "Tail Nginx Error",
                        "tail -f /var/log/nginx/{{file:error.log}}",
                    )
                    .with_folder("Web")
                    .with_tags(vec!["nginx".into(), "logs".into()])
                    .with_description("Stream Nginx logs")
                    .with_auto_execute(true),
                )
                .expect("create snippet");
            created_id = created.id;
            assert_eq!(created.folder, "Web");
            assert_eq!(created.usage_count, 0);

            let updated = store
                .update(
                    created_id,
                    SnippetDraft::new("Tail App Error", "tail -n {{lines:50}} -f {{file:app.log}}")
                        .with_folder("Web")
                        .with_description("Updated log stream"),
                )
                .expect("update result")
                .expect("found");
            assert_eq!(updated.name, "Tail App Error");

            let used = store
                .record_usage(created_id)
                .expect("record usage")
                .expect("exists");
            assert_eq!(used.usage_count, 1);
        }

        // Reopen persisted DB and verify durability, search & JSON export/import.
        let reopened = SnippetStore::open(&path).expect("reopen snippet store");
        assert_eq!(reopened.len(), 10);
        let found = reopened.get(created_id).expect("persisted snippet");
        assert_eq!(found.usage_count, 1);

        let web_hits = reopened.search("tail", Some("Web"));
        assert_eq!(web_hits.len(), 1);
        assert_eq!(web_hits[0].id, created_id);

        let json = reopened.export_json().expect("export json");
        let fresh = SnippetStore::open_in_memory().expect("in-memory store");
        assert_eq!(fresh.import_json(&json).expect("import json"), 10);
        assert_eq!(fresh.len(), 10);

        assert!(reopened.delete(created_id).expect("delete"));
        assert!(reopened.get(created_id).is_none());
    }

    #[test]
    fn template_variable_extraction_substitution_and_literal_edge_cases() {
        let cmd = "kubectl logs -n {{namespace:default}} {{pod}} -c {{pod}} --tail={{lines:200}}";
        let vars = extract_template_vars(cmd);
        assert_eq!(
            vars,
            vec![
                TemplateVar {
                    name: "namespace".to_owned(),
                    default_value: Some("default".to_owned()),
                },
                TemplateVar {
                    name: "pod".to_owned(),
                    default_value: None,
                },
                TemplateVar {
                    name: "lines".to_owned(),
                    default_value: Some("200".to_owned()),
                },
            ]
        );

        let mut vals = build_context_values(Some("/srv/api"), Some("prod-01"));
        vals.insert("pod".to_owned(), "api-7f89".to_owned());
        let rendered = render_snippet_command(cmd, &vals);
        assert_eq!(
            rendered,
            "kubectl logs -n default api-7f89 -c api-7f89 --tail=200"
        );

        // Built-in context variables `{{cwd}}` / `{{session}}` substitute seamlessly.
        let ctx_cmd = "echo '{{session}}' && ls -la {{cwd}}";
        assert_eq!(
            render_snippet_command(ctx_cmd, &vals),
            "echo 'prod-01' && ls -la /srv/api"
        );

        // Unclosed `{{`, invalid `{{}}`, and Go templates (`{{.Names}}`) stay untouched verbatim.
        let tricky = "docker ps --format '{{.Names}}' {{}} && echo {{unclosed";
        assert!(extract_template_vars(tricky).is_empty());
        assert_eq!(render_snippet_command(tricky, &vals), tricky);
    }
}
