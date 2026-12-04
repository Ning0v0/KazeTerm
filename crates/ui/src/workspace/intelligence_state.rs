//! Workspace-shared Layer 2 intelligence handle (`HistoryStore`, `SnippetStore` + `AutocompleteEngine`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use core_types::{Bytes, SessionTransport, TransportResult};
use gpui_kit::{Global, WeakEntity};
use intelligence::{
    AutocompleteEngine, CompletionCandidate, HistoryRecordRequest, HistoryStore, Snippet,
    SnippetDraft, SnippetResult, SnippetStore, build_context_values, render_snippet_command,
};
use uuid::Uuid;

use crate::theme::AppSettingsStore;
use crate::workspace::WorkspaceView;

/// Thread-safe shared wrapper around KazeTerm's persistent [`HistoryStore`],
/// [`SnippetStore`], and [`AutocompleteEngine`].
///
/// Opens `history.redb` and `snippets.redb` lazily on first UI access so workspace
/// construction and headless `--smoke-check` remain zero-disk-I/O.
pub struct WorkspaceIntelligence {
    history: OnceLock<Arc<HistoryStore>>,
    snippets: OnceLock<Arc<SnippetStore>>,
    enabled: AtomicBool,
    generation: AtomicU64,
    settings_store: Mutex<Option<AppSettingsStore>>,
}

/// GPUI global providing shared access to [`WorkspaceIntelligence`] from live terminals & panels.
pub(crate) struct WorkspaceIntelligenceHandle {
    pub state: Arc<WorkspaceIntelligence>,
    pub workspace: WeakEntity<WorkspaceView>,
}

impl Global for WorkspaceIntelligenceHandle {}

impl WorkspaceIntelligence {
    /// Construct a lazily initialized [`WorkspaceIntelligence`] handle.
    pub fn new(autocomplete_enabled: bool) -> Arc<Self> {
        Arc::new(Self {
            history: OnceLock::new(),
            snippets: OnceLock::new(),
            enabled: AtomicBool::new(autocomplete_enabled),
            generation: AtomicU64::new(0),
            settings_store: Mutex::new(None),
        })
    }

    /// Construct a handle backed by an explicit [`HistoryStore`] (useful for deterministic tests).
    pub fn with_store(store: Arc<HistoryStore>, autocomplete_enabled: bool) -> Arc<Self> {
        let lock = OnceLock::new();
        let _ = lock.set(store);
        Arc::new(Self {
            history: lock,
            snippets: OnceLock::new(),
            enabled: AtomicBool::new(autocomplete_enabled),
            generation: AtomicU64::new(0),
            settings_store: Mutex::new(None),
        })
    }

    /// Construct a handle backed by explicit [`HistoryStore`] and [`SnippetStore`] instances.
    pub fn with_stores(
        history: Arc<HistoryStore>,
        snippets: Arc<SnippetStore>,
        autocomplete_enabled: bool,
    ) -> Arc<Self> {
        let history_lock = OnceLock::new();
        let _ = history_lock.set(history);
        let snippets_lock = OnceLock::new();
        let _ = snippets_lock.set(snippets);
        Arc::new(Self {
            history: history_lock,
            snippets: snippets_lock,
            enabled: AtomicBool::new(autocomplete_enabled),
            generation: AtomicU64::new(0),
            settings_store: Mutex::new(None),
        })
    }

    /// Monotonically increasing counter bumped whenever history or snippet stores change.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn bump_generation(&self) {
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Configure initial `autocomplete_enabled` state and persisting [`AppSettingsStore`].
    pub fn configure_settings(&self, autocomplete_enabled: bool, store: AppSettingsStore) {
        self.enabled.store(autocomplete_enabled, Ordering::Release);
        *self.settings_store.lock().expect("intel settings lock") = Some(store);
    }

    /// Return whether terminal autocomplete popups & inline ghost text are enabled.
    pub fn autocomplete_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    /// Persist a new `autocomplete_enabled` preference while preserving existing settings fields.
    pub fn set_autocomplete_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
        if let Some(store) = self
            .settings_store
            .lock()
            .expect("intel settings lock")
            .clone()
        {
            let mut settings = store.load_or_default();
            settings.autocomplete_enabled = enabled;
            let _ = store.save(&settings);
        }
        self.bump_generation();
    }

    /// Obtain (or lazily open) the shared [`HistoryStore`], falling back to in-memory storage if disk fails.
    pub fn history_store(&self) -> Arc<HistoryStore> {
        Arc::clone(self.history.get_or_init(|| {
            let store = HistoryStore::open_default().unwrap_or_else(|_| {
                HistoryStore::open_in_memory().expect("in-memory history fallback")
            });
            Arc::new(store)
        }))
    }

    /// Obtain (or lazily open + seed) the shared [`SnippetStore`], falling back cleanly to in-memory storage.
    pub fn snippet_store(&self) -> Arc<SnippetStore> {
        Arc::clone(self.snippets.get_or_init(|| {
            let store = SnippetStore::open_default().unwrap_or_else(|_| {
                SnippetStore::open_in_memory().expect("in-memory snippets fallback")
            });
            let _ = store.seed_defaults_if_empty();
            Arc::new(store)
        }))
    }

    /// Query context-aware completions when enabled, or return empty when disabled.
    pub fn complete(
        &self,
        input_line: &str,
        cursor_col: usize,
        limit: usize,
    ) -> Vec<CompletionCandidate> {
        if !self.autocomplete_enabled() || limit == 0 {
            return Vec::new();
        }
        let engine = AutocompleteEngine::new(self.history_store());
        engine.complete(input_line, cursor_col, limit)
    }

    /// Record a finalized command into `history.redb` with session label and active `OSC 7` directory.
    pub fn record_command(
        &self,
        command: String,
        session_label: Option<String>,
        working_dir: Option<String>,
    ) {
        let mut req = HistoryRecordRequest::new(command);
        if let Some(label) = session_label {
            req = req.with_session_label(label);
        }
        if let Some(dir) = working_dir {
            req = req.with_working_dir(dir);
        }
        if let Ok(Some(_)) = self.history_store().record(req) {
            self.bump_generation();
        }
    }

    pub fn delete_history(&self, id: Uuid) -> bool {
        let deleted = self.history_store().delete(id).unwrap_or(false);
        if deleted {
            self.bump_generation();
        }
        deleted
    }

    pub fn clear_history(&self) -> usize {
        let cleared = self.history_store().clear().unwrap_or(0);
        if cleared > 0 {
            self.bump_generation();
        }
        cleared
    }

    pub fn create_snippet(&self, draft: SnippetDraft) -> SnippetResult<Snippet> {
        let created = self.snippet_store().create(draft)?;
        self.bump_generation();
        Ok(created)
    }

    pub fn update_snippet(&self, id: Uuid, draft: SnippetDraft) -> SnippetResult<Option<Snippet>> {
        let updated = self.snippet_store().update(id, draft)?;
        if updated.is_some() {
            self.bump_generation();
        }
        Ok(updated)
    }

    pub fn delete_snippet(&self, id: Uuid) -> SnippetResult<bool> {
        let deleted = self.snippet_store().delete(id)?;
        if deleted {
            self.bump_generation();
        }
        Ok(deleted)
    }

    pub fn record_snippet_usage(&self, id: Uuid) -> SnippetResult<Option<Snippet>> {
        let updated = self.snippet_store().record_usage(id)?;
        if updated.is_some() {
            self.bump_generation();
        }
        Ok(updated)
    }

    /// Render `command` using active terminal context (`{{cwd}}`, `{{session}}`) plus custom overrides.
    pub fn render_snippet_for_context(
        &self,
        command: &str,
        overrides: &HashMap<String, String>,
        cwd: Option<&str>,
        session: Option<&str>,
    ) -> String {
        let mut merged = build_context_values(cwd, session);
        for (k, v) in overrides {
            merged.insert(k.clone(), v.clone());
        }
        render_snippet_command(command, &merged)
    }

    /// Record snippet usage and command history when an injected command is executed (`Insert` skips both).
    pub fn record_dispatch(
        &self,
        command: &str,
        execute: bool,
        snippet_id: Option<Uuid>,
        session_label: Option<String>,
        working_dir: Option<String>,
    ) {
        if !execute {
            return;
        }
        if let Some(id) = snippet_id {
            let _ = self.record_snippet_usage(id);
        }
        self.record_command(command.to_owned(), session_label, working_dir);
    }

    /// Send `command` (optionally with trailing `\r`) to `transport` and record execution telemetry.
    pub async fn dispatch_command_to_transport(
        &self,
        transport: &dyn SessionTransport,
        command: &str,
        execute: bool,
        snippet_id: Option<Uuid>,
        session_label: Option<String>,
        working_dir: Option<String>,
    ) -> TransportResult<Vec<u8>> {
        let bytes = crate::terminal_view::encode_injected_command(command, execute);
        if !bytes.is_empty() {
            transport.send_input(Bytes::from(bytes.clone())).await?;
        }
        self.record_dispatch(command, execute, snippet_id, session_label, working_dir);
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{AppSettings, ThemeId};

    #[test]
    fn intelligence_handle_completes_records_and_persists_toggle() {
        let dir = tempfile::tempdir().expect("tempdir");
        let settings_store = AppSettingsStore::at_path(dir.path().join("settings.json"));
        settings_store
            .save(&AppSettings {
                theme: ThemeId::OneDark,
                sftp_follow_cwd: false,
                autocomplete_enabled: true,
                ..AppSettings::default()
            })
            .expect("seed settings");

        let history = Arc::new(HistoryStore::open_in_memory().expect("in-memory history"));
        let intel = WorkspaceIntelligence::with_store(Arc::clone(&history), true);
        intel.configure_settings(true, settings_store.clone());

        let gen0 = intel.generation();
        intel.record_command(
            "kubectl get pods -n production".to_owned(),
            Some("prod-k8s".to_owned()),
            Some("/srv/k8s".to_owned()),
        );
        assert_eq!(history.len(), 1);
        assert!(intel.generation() > gen0);

        let hits = intel.complete("kubectl ge", 10, 5);
        assert!(
            hits.iter()
                .any(|c| c.text == "kubectl get pods -n production")
        );

        intel.set_autocomplete_enabled(false);
        assert!(!intel.autocomplete_enabled());
        assert!(intel.complete("kubectl ge", 10, 5).is_empty());

        let reloaded = settings_store.load().expect("reload settings");
        assert!(!reloaded.autocomplete_enabled);
        assert!(!reloaded.sftp_follow_cwd);
        assert_eq!(reloaded.theme, ThemeId::OneDark);
    }

    #[test]
    fn workspace_intelligence_snippet_crud_generation_and_context_render() {
        let history = Arc::new(HistoryStore::open_in_memory().expect("in-memory history"));
        let snippets = Arc::new(SnippetStore::open_in_memory().expect("in-memory snippets"));
        let intel = WorkspaceIntelligence::with_stores(history, Arc::clone(&snippets), true);

        let gen0 = intel.generation();
        let created = intel
            .create_snippet(
                SnippetDraft::new(
                    "Restart Unit",
                    "echo '{{session}} {{cwd}}' && systemctl restart {{unit:nginx}}",
                )
                .with_folder("Ops"),
            )
            .expect("create snippet");
        let gen1 = intel.generation();
        assert!(gen1 > gen0);

        let updated = intel
            .update_snippet(
                created.id,
                SnippetDraft::new(
                    "Restart Unit v2",
                    "echo '{{session}} {{cwd}}' && systemctl restart {{unit:caddy}}",
                )
                .with_folder("Ops"),
            )
            .expect("update result")
            .expect("updated snippet");
        assert!(intel.generation() > gen1);
        assert_eq!(updated.name, "Restart Unit v2");

        let found = snippets.search("caddy", Some("Ops"));
        assert_eq!(found.len(), 1);

        let mut overrides = HashMap::new();
        overrides.insert("unit".to_owned(), "haproxy".to_owned());
        let rendered = intel.render_snippet_for_context(
            &updated.command,
            &overrides,
            Some("/etc/haproxy"),
            Some("edge-01"),
        );
        assert_eq!(
            rendered,
            "echo 'edge-01 /etc/haproxy' && systemctl restart haproxy"
        );

        let used = intel
            .record_snippet_usage(created.id)
            .expect("usage result")
            .expect("used snippet");
        assert_eq!(used.usage_count, 1);

        assert!(intel.delete_snippet(created.id).expect("delete snippet"));
        assert!(snippets.get(created.id).is_none());
    }
}
