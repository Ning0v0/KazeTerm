//! Persistent ACID command history store backed by pure-Rust `redb` + write-through index cache.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use redb::backends::InMemoryBackend;
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

/// Default maximum distinct command entries retained before oldest eviction runs.
pub const DEFAULT_MAX_HISTORY_ENTRIES: usize = 10_000;

/// Schema version stamped onto JSON history exports.
pub const HISTORY_EXPORT_VERSION: u32 = 1;

const HISTORY_ENTRIES_TABLE: TableDefinition<&[u8; 16], &[u8]> =
    TableDefinition::new("history_entries_v1");
const HISTORY_BY_CMD_TABLE: TableDefinition<&str, &[u8; 16]> =
    TableDefinition::new("history_by_cmd_v1");

/// Errors raised by [`HistoryStore`] persistence or JSON export/import operations.
#[derive(Debug, Error)]
pub enum HistoryError {
    #[error("history storage error: {0}")]
    Storage(String),
    #[error("history serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("history I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type HistoryResult<T> = Result<T, HistoryError>;

/// Single deduplicated CLI command history entry persisted in `redb`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: Uuid,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    pub executed_at_epoch_secs: u64,
    pub execution_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
}

/// Builder payload supplied when recording an executed command into [`HistoryStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRecordRequest {
    pub command: String,
    pub session_label: Option<String>,
    pub host_tag: Option<String>,
    pub working_dir: Option<String>,
    pub executed_at_epoch_secs: Option<u64>,
    pub exit_code: Option<i32>,
}

impl HistoryRecordRequest {
    /// Construct a request for recording `command` with current UTC timestamp.
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            session_label: None,
            host_tag: None,
            working_dir: None,
            executed_at_epoch_secs: None,
            exit_code: None,
        }
    }

    pub fn with_session_label(mut self, label: impl Into<String>) -> Self {
        self.session_label = Some(label.into());
        self
    }

    pub fn with_host_tag(mut self, host_tag: impl Into<String>) -> Self {
        self.host_tag = Some(host_tag.into());
        self
    }

    pub fn with_working_dir(mut self, dir: impl Into<String>) -> Self {
        self.working_dir = Some(dir.into());
        self
    }

    pub fn with_executed_at(mut self, epoch_secs: u64) -> Self {
        self.executed_at_epoch_secs = Some(epoch_secs);
        self
    }

    pub fn with_exit_code(mut self, exit_code: i32) -> Self {
        self.exit_code = Some(exit_code);
        self
    }
}

/// Behavior knobs governing capacity limits and bash-style `ignorespace` handling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryConfig {
    pub max_entries: usize,
    pub ignore_leading_space: bool,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_HISTORY_ENTRIES,
            ignore_leading_space: true,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CachedHistoryItem {
    pub entry: HistoryEntry,
    pub command_lower: String,
    pub ascii_mask: u64,
}

#[inline]
pub(crate) fn ascii_char_mask(bytes: &[u8]) -> u64 {
    let mut mask = 0u64;
    for &b in bytes {
        let lower = b.to_ascii_lowercase();
        let bit = match lower {
            b'a'..=b'z' => Some((lower - b'a') as u32),
            b'0'..=b'9' => Some(26 + (lower - b'0') as u32),
            b' ' => Some(36),
            b'-' => Some(37),
            b'_' => Some(38),
            b'/' => Some(39),
            b'.' => Some(40),
            _ => None,
        };
        if let Some(shift) = bit {
            mask |= 1u64 << shift;
        }
    }
    mask
}

#[derive(Default)]
struct HistoryCache {
    items: Vec<CachedHistoryItem>,
    by_cmd: HashMap<String, usize>,
    by_id: HashMap<Uuid, usize>,
}

impl HistoryCache {
    fn from_entries(entries: Vec<HistoryEntry>) -> Self {
        let mut cache = Self {
            items: Vec::with_capacity(entries.len()),
            by_cmd: HashMap::with_capacity(entries.len()),
            by_id: HashMap::with_capacity(entries.len()),
        };
        for entry in entries {
            cache.insert_fresh(entry);
        }
        cache
    }

    fn insert_fresh(&mut self, entry: HistoryEntry) -> usize {
        let idx = self.items.len();
        let command_lower = entry.command.to_ascii_lowercase();
        let ascii_mask = ascii_char_mask(command_lower.as_bytes());
        self.by_cmd.insert(entry.command.clone(), idx);
        self.by_id.insert(entry.id, idx);
        self.items.push(CachedHistoryItem {
            entry,
            command_lower,
            ascii_mask,
        });
        idx
    }

    fn remove_at(&mut self, idx: usize) -> HistoryEntry {
        let removed = self.items.swap_remove(idx).entry;
        self.by_cmd.remove(&removed.command);
        self.by_id.remove(&removed.id);
        if let Some(swapped) = self.items.get(idx) {
            self.by_cmd.insert(swapped.entry.command.clone(), idx);
            self.by_id.insert(swapped.entry.id, idx);
        }
        removed
    }

    fn clear(&mut self) {
        self.items.clear();
        self.by_cmd.clear();
        self.by_id.clear();
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct HistoryExportEnvelope {
    version: u32,
    entries: Vec<HistoryEntry>,
}

/// Resolve the OS-appropriate default directory for KazeTerm's local `redb` databases.
pub(crate) fn default_config_dir() -> PathBuf {
    let home = std::env::var("HOME").ok();
    let xdg = std::env::var("XDG_CONFIG_HOME").ok();
    let appdata = std::env::var("APPDATA").ok();
    let userprofile = std::env::var("USERPROFILE").ok();
    resolve_config_dir(
        std::env::consts::OS,
        home.as_deref(),
        xdg.as_deref(),
        appdata.as_deref(),
        userprofile.as_deref(),
    )
}

/// Resolve the OS-appropriate default directory path for KazeTerm's persistent `history.redb`.
pub fn default_history_path() -> PathBuf {
    default_config_dir().join("history.redb")
}

fn non_empty_str(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|v| !v.is_empty())
}

fn resolve_config_dir(
    os: &str,
    home: Option<&str>,
    xdg_config_home: Option<&str>,
    appdata: Option<&str>,
    userprofile: Option<&str>,
) -> PathBuf {
    match os {
        "macos" => {
            if let Some(home_dir) = non_empty_str(home) {
                PathBuf::from(home_dir)
                    .join("Library")
                    .join("Application Support")
                    .join("KazeTerm")
            } else {
                PathBuf::from(".kazeterm")
            }
        }
        "windows" => {
            if let Some(app_data) = non_empty_str(appdata) {
                PathBuf::from(app_data).join("KazeTerm")
            } else if let Some(profile) = non_empty_str(userprofile) {
                PathBuf::from(profile)
                    .join("AppData")
                    .join("Roaming")
                    .join("KazeTerm")
            } else {
                PathBuf::from(".kazeterm")
            }
        }
        _ => {
            if let Some(xdg) = non_empty_str(xdg_config_home) {
                PathBuf::from(xdg).join("kazeterm")
            } else if let Some(home_dir) = non_empty_str(home) {
                PathBuf::from(home_dir).join(".config").join("kazeterm")
            } else {
                PathBuf::from(".kazeterm")
            }
        }
    }
}

pub(crate) fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn map_redb_err<E: std::fmt::Display>(err: E) -> HistoryError {
    HistoryError::Storage(err.to_string())
}

/// Thread-safe deduplicated CLI command history database backed by pure-Rust `redb`.
pub struct HistoryStore {
    db: Database,
    config: HistoryConfig,
    cache: RwLock<HistoryCache>,
}

impl std::fmt::Debug for HistoryStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryStore")
            .field("config", &self.config)
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

impl HistoryStore {
    /// Open or create a persistent `redb` history store at `path` with default settings.
    pub fn open(path: impl AsRef<Path>) -> HistoryResult<Self> {
        Self::open_with_config(path, HistoryConfig::default())
    }

    /// Open or create a persistent `redb` history store at `path` with explicit [`HistoryConfig`].
    pub fn open_with_config(path: impl AsRef<Path>, config: HistoryConfig) -> HistoryResult<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let db = Database::create(path).map_err(map_redb_err)?;
        Self::init_from_db(db, config)
    }

    /// Open or create the default user-level `history.redb` store.
    pub fn open_default() -> HistoryResult<Self> {
        Self::open(default_history_path())
    }

    /// Construct a purely in-memory `redb`-backed history store (useful for headless tests).
    pub fn open_in_memory() -> HistoryResult<Self> {
        Self::open_in_memory_with_config(HistoryConfig::default())
    }

    /// Construct an in-memory `redb`-backed history store with custom [`HistoryConfig`].
    pub fn open_in_memory_with_config(config: HistoryConfig) -> HistoryResult<Self> {
        let db = Database::builder()
            .create_with_backend(InMemoryBackend::new())
            .map_err(map_redb_err)?;
        Self::init_from_db(db, config)
    }

    fn init_from_db(db: Database, config: HistoryConfig) -> HistoryResult<Self> {
        {
            let write_txn = db.begin_write().map_err(map_redb_err)?;
            {
                let _ = write_txn
                    .open_table(HISTORY_ENTRIES_TABLE)
                    .map_err(map_redb_err)?;
                let _ = write_txn
                    .open_table(HISTORY_BY_CMD_TABLE)
                    .map_err(map_redb_err)?;
            }
            write_txn.commit().map_err(map_redb_err)?;
        }

        let entries = {
            let read_txn = db.begin_read().map_err(map_redb_err)?;
            let table = read_txn
                .open_table(HISTORY_ENTRIES_TABLE)
                .map_err(map_redb_err)?;
            let mut loaded = Vec::new();
            for row in table.iter().map_err(map_redb_err)? {
                let (_, val) = row.map_err(map_redb_err)?;
                let entry: HistoryEntry = serde_json::from_slice(val.value())?;
                loaded.push(entry);
            }
            loaded
        };

        Ok(Self {
            db,
            config,
            cache: RwLock::new(HistoryCache::from_entries(entries)),
        })
    }

    pub fn config(&self) -> HistoryConfig {
        self.config
    }

    pub fn len(&self) -> usize {
        self.cache
            .read()
            .expect("history cache read lock")
            .items
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn with_cached_entries<R>(&self, f: impl FnOnce(&[CachedHistoryItem]) -> R) -> R {
        let guard = self.cache.read().expect("history cache read lock");
        f(&guard.items)
    }

    /// Convenience wrapper recording `command` with default metadata and current timestamp.
    pub fn record_command(
        &self,
        command: impl Into<String>,
    ) -> HistoryResult<Option<HistoryEntry>> {
        self.record(HistoryRecordRequest::new(command))
    }

    /// Record a command execution, deduplicating identical trimmed commands and enforcing `max_entries`.
    pub fn record(&self, req: HistoryRecordRequest) -> HistoryResult<Option<HistoryEntry>> {
        if self.config.ignore_leading_space && req.command.starts_with(char::is_whitespace) {
            return Ok(None);
        }
        let normalized = req.command.trim();
        if normalized.is_empty() {
            return Ok(None);
        }
        if self.config.max_entries == 0 {
            return Ok(None);
        }

        let ts = req
            .executed_at_epoch_secs
            .unwrap_or_else(current_epoch_secs);
        let mut cache = self.cache.write().expect("history cache write lock");

        let updated_entry = if let Some(&idx) = cache.by_cmd.get(normalized) {
            let item = &mut cache.items[idx];
            item.entry.execution_count = item.entry.execution_count.saturating_add(1);
            item.entry.executed_at_epoch_secs = ts;
            if req.session_label.is_some() {
                item.entry.session_label = req.session_label;
            }
            if req.host_tag.is_some() {
                item.entry.host_tag = req.host_tag;
            }
            if req.working_dir.is_some() {
                item.entry.working_dir = req.working_dir;
            }
            if req.exit_code.is_some() {
                item.entry.exit_code = req.exit_code;
            }
            item.entry.clone()
        } else {
            let entry = HistoryEntry {
                id: Uuid::new_v4(),
                command: normalized.to_owned(),
                session_label: req.session_label,
                host_tag: req.host_tag,
                working_dir: req.working_dir,
                executed_at_epoch_secs: ts,
                execution_count: 1,
                exit_code: req.exit_code,
            };
            cache.insert_fresh(entry.clone());
            entry
        };

        let evicted = collect_evictions(&mut cache, self.config.max_entries);
        self.persist_changes(std::slice::from_ref(&updated_entry), &evicted)?;
        Ok(Some(updated_entry))
    }

    /// Record a batch of requests atomically inside one `redb` transaction.
    pub fn record_batch(&self, requests: Vec<HistoryRecordRequest>) -> HistoryResult<usize> {
        if requests.is_empty() || self.config.max_entries == 0 {
            return Ok(0);
        }

        let default_now = current_epoch_secs();
        let mut cache = self.cache.write().expect("history cache write lock");
        let mut touched_ids: HashMap<Uuid, usize> = HashMap::new();
        let mut accepted = 0usize;

        for req in requests {
            if self.config.ignore_leading_space && req.command.starts_with(char::is_whitespace) {
                continue;
            }
            let normalized = req.command.trim();
            if normalized.is_empty() {
                continue;
            }
            accepted += 1;
            let ts = req.executed_at_epoch_secs.unwrap_or(default_now);

            if let Some(&idx) = cache.by_cmd.get(normalized) {
                let item = &mut cache.items[idx];
                item.entry.execution_count = item.entry.execution_count.saturating_add(1);
                item.entry.executed_at_epoch_secs = ts;
                if req.session_label.is_some() {
                    item.entry.session_label = req.session_label;
                }
                if req.host_tag.is_some() {
                    item.entry.host_tag = req.host_tag;
                }
                if req.working_dir.is_some() {
                    item.entry.working_dir = req.working_dir;
                }
                if req.exit_code.is_some() {
                    item.entry.exit_code = req.exit_code;
                }
                touched_ids.insert(item.entry.id, idx);
            } else {
                let entry = HistoryEntry {
                    id: Uuid::new_v4(),
                    command: normalized.to_owned(),
                    session_label: req.session_label,
                    host_tag: req.host_tag,
                    working_dir: req.working_dir,
                    executed_at_epoch_secs: ts,
                    execution_count: 1,
                    exit_code: req.exit_code,
                };
                let id = entry.id;
                let idx = cache.insert_fresh(entry);
                touched_ids.insert(id, idx);
            }
        }

        let evicted = collect_evictions(&mut cache, self.config.max_entries);
        let evicted_ids: HashMap<Uuid, ()> = evicted.iter().map(|e| (e.id, ())).collect();
        let upserts: Vec<HistoryEntry> = cache
            .items
            .iter()
            .filter(|item| {
                touched_ids.contains_key(&item.entry.id)
                    && !evicted_ids.contains_key(&item.entry.id)
            })
            .map(|item| item.entry.clone())
            .collect();

        self.persist_changes(&upserts, &evicted)?;
        Ok(accepted)
    }

    /// Return up to `limit` most recently executed commands (newest first).
    pub fn recent(&self, limit: usize) -> Vec<HistoryEntry> {
        if limit == 0 {
            return Vec::new();
        }
        let cache = self.cache.read().expect("history cache read lock");
        let mut refs: Vec<&HistoryEntry> = cache.items.iter().map(|item| &item.entry).collect();
        refs.sort_by(|a, b| {
            b.executed_at_epoch_secs
                .cmp(&a.executed_at_epoch_secs)
                .then_with(|| b.execution_count.cmp(&a.execution_count))
                .then_with(|| a.command.cmp(&b.command))
        });
        refs.into_iter().take(limit).cloned().collect()
    }

    /// Search recorded history commands case-insensitively, ranking prefix matches, recency, and count.
    pub fn search(&self, query: &str, limit: usize) -> Vec<HistoryEntry> {
        if limit == 0 {
            return Vec::new();
        }
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.recent(limit);
        }
        let needle = trimmed.to_ascii_lowercase();
        let cache = self.cache.read().expect("history cache read lock");
        let mut scored: Vec<(bool, u64, u64, &HistoryEntry)> = cache
            .items
            .iter()
            .filter_map(|item| {
                if item.command_lower.starts_with(&needle) {
                    Some((
                        true,
                        item.entry.executed_at_epoch_secs,
                        item.entry.execution_count,
                        &item.entry,
                    ))
                } else if item.command_lower.contains(&needle) {
                    Some((
                        false,
                        item.entry.executed_at_epoch_secs,
                        item.entry.execution_count,
                        &item.entry,
                    ))
                } else {
                    None
                }
            })
            .collect();

        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| a.3.command.cmp(&b.3.command))
        });

        scored
            .into_iter()
            .take(limit)
            .map(|(_, _, _, entry)| entry.clone())
            .collect()
    }

    /// Delete one history entry by `id`, returning `true` if it existed.
    pub fn delete(&self, id: Uuid) -> HistoryResult<bool> {
        let mut cache = self.cache.write().expect("history cache write lock");
        let Some(&idx) = cache.by_id.get(&id) else {
            return Ok(false);
        };
        let removed = cache.remove_at(idx);
        self.persist_changes(&[], std::slice::from_ref(&removed))?;
        Ok(true)
    }

    /// Remove all entries from both `redb` and the in-memory index, returning cleared entry count.
    pub fn clear(&self) -> HistoryResult<usize> {
        let mut cache = self.cache.write().expect("history cache write lock");
        let count = cache.items.len();
        if count == 0 {
            return Ok(0);
        }

        let write_txn = self.db.begin_write().map_err(map_redb_err)?;
        {
            write_txn
                .delete_table(HISTORY_ENTRIES_TABLE)
                .map_err(map_redb_err)?;
            write_txn
                .delete_table(HISTORY_BY_CMD_TABLE)
                .map_err(map_redb_err)?;
            let _ = write_txn
                .open_table(HISTORY_ENTRIES_TABLE)
                .map_err(map_redb_err)?;
            let _ = write_txn
                .open_table(HISTORY_BY_CMD_TABLE)
                .map_err(map_redb_err)?;
        }
        write_txn.commit().map_err(map_redb_err)?;
        cache.clear();
        Ok(count)
    }

    /// Export all stored history entries as versioned JSON sorted newest-first.
    pub fn export_json(&self) -> HistoryResult<String> {
        let entries = self.recent(usize::MAX);
        let envelope = HistoryExportEnvelope {
            version: HISTORY_EXPORT_VERSION,
            entries,
        };
        Ok(serde_json::to_string_pretty(&envelope)?)
    }

    /// Import entries from JSON (accepting versioned envelope or raw `Vec<HistoryEntry>`),
    /// deduplicating and respecting `ignore_leading_space` and `max_entries`.
    pub fn import_json(&self, json: &str) -> HistoryResult<usize> {
        if self.config.max_entries == 0 {
            return Ok(0);
        }
        let imported_entries: Vec<HistoryEntry> =
            if let Ok(env) = serde_json::from_str::<HistoryExportEnvelope>(json) {
                env.entries
            } else {
                serde_json::from_str::<Vec<HistoryEntry>>(json)?
            };

        if imported_entries.is_empty() {
            return Ok(0);
        }

        let mut cache = self.cache.write().expect("history cache write lock");
        let mut touched_commands: Vec<String> = Vec::new();
        let mut processed = 0usize;

        for mut raw_entry in imported_entries {
            if self.config.ignore_leading_space
                && raw_entry.command.starts_with(char::is_whitespace)
            {
                continue;
            }
            let normalized = raw_entry.command.trim().to_owned();
            if normalized.is_empty() {
                continue;
            }
            processed += 1;
            let count_add = raw_entry.execution_count.max(1);

            if let Some(&idx) = cache.by_cmd.get(&normalized) {
                let item = &mut cache.items[idx];
                item.entry.execution_count = item.entry.execution_count.saturating_add(count_add);
                item.entry.executed_at_epoch_secs = item
                    .entry
                    .executed_at_epoch_secs
                    .max(raw_entry.executed_at_epoch_secs);
                if item.entry.session_label.is_none() {
                    item.entry.session_label = raw_entry.session_label;
                }
                if item.entry.host_tag.is_none() {
                    item.entry.host_tag = raw_entry.host_tag;
                }
                if item.entry.working_dir.is_none() {
                    item.entry.working_dir = raw_entry.working_dir;
                }
                if item.entry.exit_code.is_none() {
                    item.entry.exit_code = raw_entry.exit_code;
                }
                touched_commands.push(normalized);
            } else {
                let id = if cache.by_id.contains_key(&raw_entry.id) {
                    Uuid::new_v4()
                } else {
                    raw_entry.id
                };
                raw_entry.id = id;
                raw_entry.command = normalized.clone();
                raw_entry.execution_count = count_add;
                cache.insert_fresh(raw_entry);
                touched_commands.push(normalized);
            }
        }

        let evicted = collect_evictions(&mut cache, self.config.max_entries);
        let upserts: Vec<HistoryEntry> = touched_commands
            .iter()
            .filter_map(|cmd| {
                cache
                    .by_cmd
                    .get(cmd)
                    .map(|&idx| cache.items[idx].entry.clone())
            })
            .collect();
        self.persist_changes(&upserts, &evicted)?;
        Ok(processed)
    }

    fn persist_changes(
        &self,
        upserts: &[HistoryEntry],
        removals: &[HistoryEntry],
    ) -> HistoryResult<()> {
        if upserts.is_empty() && removals.is_empty() {
            return Ok(());
        }
        let write_txn = self.db.begin_write().map_err(map_redb_err)?;
        {
            let mut entries_tbl = write_txn
                .open_table(HISTORY_ENTRIES_TABLE)
                .map_err(map_redb_err)?;
            let mut by_cmd_tbl = write_txn
                .open_table(HISTORY_BY_CMD_TABLE)
                .map_err(map_redb_err)?;

            for rem in removals {
                let id_bytes = rem.id.into_bytes();
                let _ = entries_tbl.remove(&id_bytes).map_err(map_redb_err)?;
                let _ = by_cmd_tbl
                    .remove(rem.command.as_str())
                    .map_err(map_redb_err)?;
            }

            for entry in upserts {
                let id_bytes = entry.id.into_bytes();
                let payload = serde_json::to_vec(entry)?;
                entries_tbl
                    .insert(&id_bytes, payload.as_slice())
                    .map_err(map_redb_err)?;
                by_cmd_tbl
                    .insert(entry.command.as_str(), &id_bytes)
                    .map_err(map_redb_err)?;
            }
        }
        write_txn.commit().map_err(map_redb_err)?;
        Ok(())
    }
}

fn collect_evictions(cache: &mut HistoryCache, max_entries: usize) -> Vec<HistoryEntry> {
    if cache.items.len() <= max_entries {
        return Vec::new();
    }
    let excess = cache.items.len() - max_entries;
    let mut order: Vec<(u64, Uuid, usize)> = cache
        .items
        .iter()
        .enumerate()
        .map(|(idx, item)| (item.entry.executed_at_epoch_secs, item.entry.id, idx))
        .collect();
    order.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut remove_indices: Vec<usize> = order
        .into_iter()
        .take(excess)
        .map(|(_, _, idx)| idx)
        .collect();
    // Remove highest indices first so `swap_remove` never invalidates smaller pending indices.
    remove_indices.sort_by_key(|idx| Reverse(*idx));
    remove_indices
        .into_iter()
        .map(|idx| cache.remove_at(idx))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redb_persistence_deduplication_ignorespace_and_metadata_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("nested/history.redb");

        {
            let store = HistoryStore::open(&db_path).expect("open history db");
            assert!(store.is_empty());

            // Whitespace-only or leading-space commands are ignored when `ignore_leading_space` is true.
            assert_eq!(store.record_command("   ").expect("blank"), None);
            assert_eq!(
                store
                    .record_command(" export SECRET=123")
                    .expect("leading space"),
                None
            );

            let first = store
                .record(
                    HistoryRecordRequest::new("git status")
                        .with_session_label("prod-web")
                        .with_host_tag("web-01")
                        .with_working_dir("/srv/app")
                        .with_executed_at(1_700_000_010)
                        .with_exit_code(0),
                )
                .expect("record 1")
                .expect("stored");
            assert_eq!(first.execution_count, 1);

            let second = store
                .record(HistoryRecordRequest::new("  git status  ").with_executed_at(1_700_000_050))
                .expect("record 2");
            // Leading space triggers ignorespace before trim!
            assert_eq!(second, None);

            // Trimmed trailing space deduplicates cleanly and bumps execution_count.
            let dup = store
                .record(
                    HistoryRecordRequest::new("git status  ")
                        .with_executed_at(1_700_000_060)
                        .with_exit_code(0),
                )
                .expect("record dup")
                .expect("updated");
            assert_eq!(dup.id, first.id);
            assert_eq!(dup.execution_count, 2);
            assert_eq!(dup.executed_at_epoch_secs, 1_700_000_060);
            assert_eq!(dup.session_label.as_deref(), Some("prod-web"));
            assert_eq!(store.len(), 1);

            store
                .record(
                    HistoryRecordRequest::new("kubectl get pods -n prod")
                        .with_executed_at(1_700_000_080),
                )
                .expect("record k8s");
        }

        // Reopen from disk and confirm redb durability + search + recent.
        let reopened = HistoryStore::open(&db_path).expect("reopen history db");
        assert_eq!(reopened.len(), 2);
        let recent = reopened.recent(10);
        assert_eq!(recent[0].command, "kubectl get pods -n prod");
        assert_eq!(recent[1].command, "git status");
        assert_eq!(recent[1].execution_count, 2);

        let hits = reopened.search("GIT", 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].command, "git status");

        assert!(reopened.delete(hits[0].id).expect("delete entry"));
        assert_eq!(reopened.len(), 1);
    }

    #[test]
    fn eviction_export_import_and_clear_lifecycle() {
        let store = HistoryStore::open_in_memory_with_config(HistoryConfig {
            max_entries: 3,
            ignore_leading_space: false,
        })
        .expect("in-memory history");

        for i in 1..=5u64 {
            store
                .record(HistoryRecordRequest::new(format!("cmd-{i}")).with_executed_at(100 + i))
                .expect("record cmd");
        }

        assert_eq!(store.len(), 3);
        let cmds: Vec<String> = store.recent(10).into_iter().map(|e| e.command).collect();
        assert_eq!(cmds, vec!["cmd-5", "cmd-4", "cmd-3"]);

        let exported = store.export_json().expect("export json");
        let target = HistoryStore::open_in_memory_with_config(HistoryConfig {
            max_entries: 10,
            ignore_leading_space: true,
        })
        .expect("target in-memory");
        target
            .record(HistoryRecordRequest::new("cmd-4").with_executed_at(200))
            .expect("seed existing");

        let imported = target.import_json(&exported).expect("import json");
        assert_eq!(imported, 3);
        assert_eq!(target.len(), 3);
        let merged_4 = target.search("cmd-4", 1).pop().expect("cmd-4");
        assert_eq!(merged_4.execution_count, 2);
        assert_eq!(merged_4.executed_at_epoch_secs, 200);

        let cleared = target.clear().expect("clear");
        assert_eq!(cleared, 3);
        assert!(target.is_empty());
        assert!(target.recent(5).is_empty());
    }
}
