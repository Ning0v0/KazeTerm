//! M5 Definition-of-Done full-stack integration test suite:
//! 1. `redb` durability across reopen for `HistoryStore` and `SnippetStore` (with `{{var}}` templates).
//! 2. Context-aware autocomplete ranking (history vs. dictionary, pipelines, flags), query latency,
//!    accept-delta PTY encoding, inline ghost text, and `autocomplete_enabled` toggle persistence.
//! 3. Live `TerminalEngine` alt-screen (`\x1b[?1049h` / `\x1b[?1049l`) & sensitive-prompt security guards.
//! 4. Snippet `{{var:default}}` / `{{cwd}}` / `{{session}}` template rendering and `Insert` vs. `Run` dispatch.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use core_types::{Bytes, SessionTransport, SftpClient, TerminalSize, TransportResult};
use gpui_kit::{Keystroke, Modifiers};
use intelligence::{
    CommandDictionary, CompletionKind, HistoryRecordRequest, HistoryStore, SnippetDraft,
    SnippetStore,
};
use tempfile::tempdir;
use term_engine::{TerminalConfig, TerminalEngine};
use ui::{
    AppSettings, AppSettingsStore, AutocompletePopupState, PromptInputTracker,
    PromptTrackerOutcome, ThemeId, WorkspaceIntelligence, compute_accept_delta,
    is_sensitive_prompt_line,
};

fn key_char(ch: char) -> Keystroke {
    let key = if ch == ' ' {
        "space".to_owned()
    } else {
        ch.to_string()
    };
    Keystroke {
        modifiers: Modifiers::none(),
        key,
        key_char: Some(ch.to_string()),
    }
}

fn key_named(key: &str) -> Keystroke {
    Keystroke {
        modifiers: Modifiers::none(),
        key: key.to_owned(),
        key_char: None,
    }
}

fn drive_text(
    tracker: &mut PromptInputTracker,
    text: &str,
    is_alt_screen: bool,
    cursor_row: Option<&str>,
) -> Vec<PromptTrackerOutcome> {
    text.chars()
        .map(|ch| tracker.handle_keystroke(&key_char(ch), is_alt_screen, cursor_row))
        .collect()
}

struct RecordingTransport {
    sent: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl RecordingTransport {
    fn new() -> Self {
        Self {
            sent: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn payloads(&self) -> Vec<Vec<u8>> {
        self.sent.lock().expect("sent lock").clone()
    }
}

#[async_trait]
impl SessionTransport for RecordingTransport {
    async fn send_input(&self, data: Bytes) -> TransportResult<()> {
        self.sent.lock().expect("sent lock").push(data.to_vec());
        Ok(())
    }

    async fn resize(&self, _size: TerminalSize) -> TransportResult<()> {
        Ok(())
    }

    async fn open_sftp(&self) -> TransportResult<Option<Box<dyn SftpClient>>> {
        Ok(None)
    }

    async fn exec_oneshot(&self, _cmd: &str) -> TransportResult<String> {
        Ok(String::new())
    }

    async fn close(&self) -> TransportResult<()> {
        Ok(())
    }
}

#[test]
fn m5_dod_redb_durability_history_and_snippets_across_reopen() {
    let dir = tempdir().expect("tempdir");
    let history_path = dir.path().join("history.redb");
    let snippets_path = dir.path().join("snippets.redb");

    let created_id = {
        let history = HistoryStore::open(&history_path).expect("open history store");
        history
            .record(
                HistoryRecordRequest::new("git status")
                    .with_session_label("prod-app")
                    .with_working_dir("/srv/app")
                    .with_executed_at(100),
            )
            .expect("record git status #1");
        history
            .record(
                HistoryRecordRequest::new("git status")
                    .with_session_label("prod-app-2")
                    .with_working_dir("/srv/app/current")
                    .with_executed_at(200),
            )
            .expect("record git status #2");
        history
            .record(
                HistoryRecordRequest::new("kubectl get pods -A")
                    .with_session_label("k8s-prod")
                    .with_executed_at(300),
            )
            .expect("record kubectl");
        history
            .record(
                HistoryRecordRequest::new("docker compose up -d")
                    .with_session_label("staging")
                    .with_executed_at(400),
            )
            .expect("record docker compose");

        assert_eq!(history.len(), 3);

        let snippets = SnippetStore::open(&snippets_path).expect("open snippet store");
        let created = snippets
            .create(
                SnippetDraft::new(
                    "Deploy Unit",
                    "cd {{cwd}} && systemctl restart {{service:nginx}}",
                )
                .with_folder("Deploy")
                .with_description("Initial deploy snippet"),
            )
            .expect("create snippet");

        let updated = snippets
            .update(
                created.id,
                SnippetDraft::new(
                    "Restart Service v2",
                    "cd {{cwd}} && echo '[{{session}}]' && systemctl restart {{service:nginx}}",
                )
                .with_folder("Ops")
                .with_description("Updated template snippet"),
            )
            .expect("update snippet")
            .expect("snippet exists");

        assert_eq!(updated.name, "Restart Service v2");
        created.id
    };

    let reopened_history = HistoryStore::open(&history_path).expect("reopen history store");
    assert_eq!(reopened_history.len(), 3);
    let recent = reopened_history.recent(10);
    let git_status = recent
        .iter()
        .find(|entry| entry.command == "git status")
        .expect("git status persisted");
    assert_eq!(git_status.execution_count, 2);
    assert_eq!(git_status.session_label.as_deref(), Some("prod-app-2"));
    assert_eq!(git_status.working_dir.as_deref(), Some("/srv/app/current"));
    assert_eq!(git_status.executed_at_epoch_secs, 200);
    assert!(recent.iter().any(|e| e.command == "kubectl get pods -A"));
    assert!(recent.iter().any(|e| e.command == "docker compose up -d"));

    let reopened_snippets = SnippetStore::open(&snippets_path).expect("reopen snippet store");
    assert_eq!(reopened_snippets.len(), 1);
    let snippet = reopened_snippets
        .get(created_id)
        .expect("updated snippet persisted");
    assert_eq!(snippet.name, "Restart Service v2");
    assert_eq!(snippet.folder, "Ops");
    assert_eq!(
        snippet.command,
        "cd {{cwd}} && echo '[{{session}}]' && systemctl restart {{service:nginx}}"
    );
}

#[test]
fn m5_dod_autocomplete_ranking_latency_and_accept_delta_pipeline() {
    let dir = tempdir().expect("tempdir");
    let history_path = dir.path().join("history.redb");
    let settings_store = AppSettingsStore::at_path(dir.path().join("settings.json"));
    settings_store
        .save(&AppSettings {
            theme: ThemeId::OneDark,
            sftp_follow_cwd: true,
            autocomplete_enabled: true,
            ..AppSettings::default()
        })
        .expect("save initial settings");

    {
        let history = HistoryStore::open(&history_path).expect("open history");
        for ts in 1_000..1_004 {
            history
                .record(
                    HistoryRecordRequest::new("git checkout -b release/2026").with_executed_at(ts),
                )
                .expect("record git checkout");
        }
        for ts in 2_000..2_002 {
            history
                .record(
                    HistoryRecordRequest::new("docker compose logs -f api").with_executed_at(ts),
                )
                .expect("record docker logs");
        }
    }

    assert!(CommandDictionary::builtin().len() >= 200);

    let history = Arc::new(HistoryStore::open(&history_path).expect("reopen history"));
    let intel = WorkspaceIntelligence::with_store(history, true);
    intel.configure_settings(true, settings_store.clone());

    // 1. History frequency/recency outranks cold dictionary entries.
    let t0 = Instant::now();
    let git_hits = intel.complete("git ch", 6, 8);
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_millis(50),
        "single query took {elapsed:?}"
    );
    assert!(!git_hits.is_empty());
    assert_eq!(git_hits[0].text, "git checkout -b release/2026");
    assert_eq!(git_hits[0].kind, CompletionKind::History);

    // Average latency check across representative cursor contexts.
    let bench_start = Instant::now();
    for query in [
        "git ch",
        "tail -f /var/log/app.log | gr",
        "git commit --",
        "kubectl ge",
        "docker co",
        "sys",
        "cargo t",
        "ssh -i",
        "tar -",
        "find . ",
    ] {
        let _ = intel.complete(query, query.len(), 8);
    }
    let avg = bench_start.elapsed() / 10;
    assert!(
        avg < Duration::from_millis(20),
        "average query took {avg:?}"
    );

    // 2. Chained pipeline input completes the segment after `|`.
    let pipe_input = "tail -f /var/log/app.log | gr";
    let pipe_hits = intel.complete(pipe_input, pipe_input.len(), 8);
    assert!(
        pipe_hits.iter().any(|c| c.text == "grep"),
        "expected grep completion in {pipe_hits:?}"
    );

    // 3. Flag completion completes `--` options for the active command.
    let flag_input = "git commit --";
    let flag_hits = intel.complete(flag_input, flag_input.len(), 12);
    assert!(!flag_hits.is_empty());
    assert!(flag_hits.iter().all(|c| c.kind == CompletionKind::Flag));
    assert!(flag_hits.iter().any(|c| c.text == "--amend"));

    // 4. Popup state, inline ghost text, and accept-delta PTY byte computation.
    let mut popup = AutocompletePopupState::new();
    popup.update("git ch", git_hits.clone());
    assert!(popup.is_visible());
    assert_eq!(
        popup.ghost_text("git ch", 6).as_deref(),
        Some("eckout -b release/2026")
    );
    assert_eq!(popup.ghost_text("git ch", 3), None);

    let top_candidate = popup.selected().expect("selected candidate").clone();
    let delta = compute_accept_delta("git ch", 6, &top_candidate).expect("prefix delta");
    assert_eq!(delta.backspaces, 0);
    assert_eq!(delta.to_pty_bytes(), b"eckout -b release/2026");

    let mut tracker = PromptInputTracker::new();
    tracker.insert_str("git ch");
    tracker.apply_accept_delta(&delta);
    assert_eq!(tracker.buffer(), "git checkout -b release/2026");

    let amend_candidate = flag_hits
        .iter()
        .find(|c| c.text == "--amend")
        .expect("--amend flag candidate");
    let flag_delta =
        compute_accept_delta("git commit --am", 15, amend_candidate).expect("flag delta");
    assert_eq!(flag_delta.backspaces, 0);
    assert_eq!(flag_delta.to_pty_bytes(), b"end");

    // 5. Persisted `autocomplete_enabled` toggle suppresses completions cleanly and round-trips.
    intel.set_autocomplete_enabled(false);
    assert!(!intel.autocomplete_enabled());
    assert!(intel.complete("git ch", 6, 8).is_empty());
    assert!(
        !settings_store
            .load()
            .expect("reload settings")
            .autocomplete_enabled
    );

    intel.set_autocomplete_enabled(true);
    assert!(intel.autocomplete_enabled());
    assert!(!intel.complete("git ch", 6, 8).is_empty());
    assert!(
        settings_store
            .load()
            .expect("reload settings")
            .autocomplete_enabled
    );
}

#[test]
fn m5_dod_alt_screen_and_sensitive_prompt_security_guards() {
    let dir = tempdir().expect("tempdir");
    let history =
        Arc::new(HistoryStore::open(dir.path().join("history.redb")).expect("open history"));
    let intel = WorkspaceIntelligence::with_store(Arc::clone(&history), true);
    let engine = TerminalEngine::new(TerminalConfig::default());
    let mut tracker = PromptInputTracker::new();
    let mut popup = AutocompletePopupState::new();

    // Enter alternate screen (`\x1b[?1049h`) -> autocomplete & history capture suppressed.
    engine.feed_bytes(b"\x1b[?1049h");
    let alt_snap = engine.snapshot();
    assert!(alt_snap.is_alt_screen());

    let alt_outcomes = drive_text(&mut tracker, "git status", alt_snap.is_alt_screen(), None);
    assert!(
        alt_outcomes
            .iter()
            .all(|o| *o == PromptTrackerOutcome::Ignored)
    );
    assert!(tracker.is_empty());
    assert_eq!(
        tracker.handle_keystroke(&key_named("enter"), alt_snap.is_alt_screen(), None),
        PromptTrackerOutcome::Ignored
    );
    popup.update(
        tracker.buffer(),
        intel.complete(tracker.buffer(), tracker.cursor_byte(), 8),
    );
    assert!(!popup.is_visible());
    assert_eq!(history.len(), 0);

    // Exit alternate screen (`\x1b[?1049l`) -> normal tracking resumes cleanly.
    engine.feed_bytes(b"\x1b[?1049ladmin@host:~$ ");
    let normal_snap = engine.snapshot();
    assert!(!normal_snap.is_alt_screen());
    let normal_row = normal_snap.line_text(normal_snap.cursor.row);

    let typed = drive_text(
        &mut tracker,
        "git status",
        normal_snap.is_alt_screen(),
        normal_row.as_deref(),
    );
    assert!(typed.iter().all(|o| *o == PromptTrackerOutcome::Updated));
    assert_eq!(tracker.buffer(), "git status");
    assert!(
        !intel
            .complete(tracker.buffer(), tracker.cursor_byte(), 8)
            .is_empty()
    );

    assert_eq!(
        tracker.handle_keystroke(
            &key_named("enter"),
            normal_snap.is_alt_screen(),
            normal_row.as_deref(),
        ),
        PromptTrackerOutcome::Submitted(Some("git status".to_owned()))
    );
    intel.record_command("git status".to_owned(), Some("prod".to_owned()), None);
    assert_eq!(history.len(), 1);

    // Sensitive sudo password prompt -> zero secret bytes captured or persisted.
    engine.feed_bytes(b"\r\n[sudo] password for admin: ");
    let sudo_snap = engine.snapshot();
    let sudo_row = sudo_snap.line_text(sudo_snap.cursor.row);
    assert!(sudo_row.as_deref().is_some_and(is_sensitive_prompt_line));

    let secret_outcomes = drive_text(
        &mut tracker,
        "SuperSecret!123",
        sudo_snap.is_alt_screen(),
        sudo_row.as_deref(),
    );
    assert!(
        secret_outcomes
            .iter()
            .all(|o| *o == PromptTrackerOutcome::Ignored)
    );
    assert!(tracker.is_suppressed());
    assert!(tracker.is_empty());
    popup.update(
        tracker.buffer(),
        intel.complete(tracker.buffer(), tracker.cursor_byte(), 8),
    );
    assert!(!popup.is_visible());

    assert_eq!(
        tracker.handle_keystroke(
            &key_named("enter"),
            sudo_snap.is_alt_screen(),
            sudo_row.as_deref(),
        ),
        PromptTrackerOutcome::Submitted(None)
    );
    assert!(!tracker.is_suppressed());

    // Leading whitespace command (`ignorespace`) must also stay out of `HistoryStore`.
    let leading_space = drive_text(
        &mut tracker,
        " export TOKEN=xyz",
        false,
        Some("admin@host:~$ "),
    );
    assert!(
        leading_space
            .iter()
            .all(|o| *o == PromptTrackerOutcome::Updated)
    );
    assert_eq!(
        tracker.handle_keystroke(&key_named("enter"), false, Some("admin@host:~$ ")),
        PromptTrackerOutcome::Submitted(None)
    );

    let recorded = history.recent(100);
    assert_eq!(recorded.len(), 1);
    assert!(recorded.iter().all(|e| !e.command.contains("SuperSecret")
        && !e.command.contains("123")
        && !e.command.contains("TOKEN")));
}

#[tokio::test]
async fn m5_dod_snippet_template_expansion_and_terminal_dispatch() {
    let dir = tempdir().expect("tempdir");
    let history_path = dir.path().join("history.redb");
    let snippets_path = dir.path().join("snippets.redb");

    let history = Arc::new(HistoryStore::open(&history_path).expect("open history"));
    let snippets = Arc::new(SnippetStore::open(&snippets_path).expect("open snippets"));
    let intel =
        WorkspaceIntelligence::with_stores(Arc::clone(&history), Arc::clone(&snippets), true);

    let snippet = intel
        .create_snippet(
            SnippetDraft::new(
                "Restart Service",
                "cd {{cwd}} && echo '[{{session}}]' && systemctl restart {{service:nginx}}",
            )
            .with_folder("Ops"),
        )
        .expect("create snippet");

    let rendered_default = intel.render_snippet_for_context(
        &snippet.command,
        &HashMap::new(),
        Some("/srv/web"),
        Some("prod-web-01"),
    );
    assert_eq!(
        rendered_default,
        "cd /srv/web && echo '[prod-web-01]' && systemctl restart nginx"
    );

    let mut custom_overrides = HashMap::new();
    custom_overrides.insert("service".to_owned(), "caddy".to_owned());
    let rendered_custom = intel.render_snippet_for_context(
        &snippet.command,
        &custom_overrides,
        Some("/srv/web"),
        Some("prod-web-01"),
    );
    assert_eq!(
        rendered_custom,
        "cd /srv/web && echo '[prod-web-01]' && systemctl restart caddy"
    );

    let transport = RecordingTransport::new();

    // Insert (`execute = false`): sends command without `\r`, does not increment usage or record history.
    let inserted_bytes = tokio::time::timeout(
        Duration::from_secs(5),
        intel.dispatch_command_to_transport(
            &transport,
            &rendered_default,
            false,
            Some(snippet.id),
            Some("prod-web-01".to_owned()),
            Some("/srv/web".to_owned()),
        ),
    )
    .await
    .expect("insert dispatch timeout")
    .expect("insert dispatch");
    assert_eq!(inserted_bytes, rendered_default.as_bytes());
    assert!(!inserted_bytes.ends_with(b"\r"));
    assert_eq!(history.len(), 0);
    assert_eq!(
        snippets
            .get(snippet.id)
            .expect("snippet exists")
            .usage_count,
        0
    );

    // Run (`execute = true`): appends `\r`, increments `usage_count`, and records command in `HistoryStore`.
    let run_bytes = tokio::time::timeout(
        Duration::from_secs(5),
        intel.dispatch_command_to_transport(
            &transport,
            &rendered_custom,
            true,
            Some(snippet.id),
            Some("prod-web-01".to_owned()),
            Some("/srv/web".to_owned()),
        ),
    )
    .await
    .expect("run dispatch timeout")
    .expect("run dispatch");
    assert_eq!(run_bytes, format!("{rendered_custom}\r").into_bytes());
    assert_eq!(transport.payloads(), vec![inserted_bytes, run_bytes]);
    assert_eq!(
        snippets
            .get(snippet.id)
            .expect("snippet exists")
            .usage_count,
        1
    );
    assert_eq!(history.len(), 1);
    let recorded = &history.recent(1)[0];
    assert_eq!(recorded.command, rendered_custom);
    assert_eq!(recorded.session_label.as_deref(), Some("prod-web-01"));
    assert_eq!(recorded.working_dir.as_deref(), Some("/srv/web"));

    drop(intel);
    drop(history);
    drop(snippets);

    // Verify usage count & recorded command survive store reopen.
    let reopened_snippets = SnippetStore::open(&snippets_path).expect("reopen snippets");
    assert_eq!(
        reopened_snippets
            .get(snippet.id)
            .expect("reopened snippet")
            .usage_count,
        1
    );
    let reopened_history = HistoryStore::open(&history_path).expect("reopen history");
    assert_eq!(reopened_history.len(), 1);
    assert_eq!(reopened_history.recent(1)[0].command, rendered_custom);
}
