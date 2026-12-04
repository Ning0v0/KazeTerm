//! Workspace-shared Layer 2 intelligence handle (`HistoryStore` + `AutocompleteEngine`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::Global;
use intelligence::{AutocompleteEngine, CompletionCandidate, HistoryRecordRequest, HistoryStore};

use crate::theme::AppSettingsStore;

/// Thread-safe shared wrapper around KazeTerm's persistent [`HistoryStore`] and [`AutocompleteEngine`].
///
/// Opens `history.redb` lazily on first completion or command submission so workspace
/// construction and headless `--smoke-check` remain zero-disk-I/O.
pub struct WorkspaceIntelligence {
    history: OnceLock<Arc<HistoryStore>>,
    enabled: AtomicBool,
    settings_store: Mutex<Option<AppSettingsStore>>,
}

/// GPUI global providing shared access to [`WorkspaceIntelligence`] from live terminals.
pub(crate) struct WorkspaceIntelligenceHandle {
    pub state: Arc<WorkspaceIntelligence>,
}

impl Global for WorkspaceIntelligenceHandle {}

impl WorkspaceIntelligence {
    /// Construct a lazily initialized [`WorkspaceIntelligence`] handle.
    pub fn new(autocomplete_enabled: bool) -> Arc<Self> {
        Arc::new(Self {
            history: OnceLock::new(),
            enabled: AtomicBool::new(autocomplete_enabled),
            settings_store: Mutex::new(None),
        })
    }

    /// Construct a handle backed by an explicit [`HistoryStore`] (useful for deterministic tests).
    pub fn with_store(store: Arc<HistoryStore>, autocomplete_enabled: bool) -> Arc<Self> {
        let lock = OnceLock::new();
        let _ = lock.set(store);
        Arc::new(Self {
            history: lock,
            enabled: AtomicBool::new(autocomplete_enabled),
            settings_store: Mutex::new(None),
        })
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
        let _ = self.history_store().record(req);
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
            })
            .expect("seed settings");

        let history = Arc::new(HistoryStore::open_in_memory().expect("in-memory history"));
        let intel = WorkspaceIntelligence::with_store(Arc::clone(&history), true);
        intel.configure_settings(true, settings_store.clone());

        intel.record_command(
            "kubectl get pods -n production".to_owned(),
            Some("prod-k8s".to_owned()),
            Some("/srv/k8s".to_owned()),
        );
        assert_eq!(history.len(), 1);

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
}
