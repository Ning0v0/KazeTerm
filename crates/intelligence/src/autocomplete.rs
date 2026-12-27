//! Real-time cursor-context parser and zero-hot-path-allocation autocomplete ranker.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::Arc;

use crate::dictionary::{CommandDictionary, CommandSpec};
use crate::history::{
    CachedHistoryItem, HistoryEntry, HistoryStore, ascii_char_mask, current_epoch_secs,
};

/// Origin/category badge for a ranked [`CompletionCandidate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    History,
    Command,
    Subcommand,
    Flag,
}

/// Grammatical role at the cursor within the active pipeline/chain command segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompletionPosition {
    /// Cursor is completing the initial command name.
    Command,
    /// Cursor is completing a `-` / `--` flag for `command`.
    Flag { command: String },
    /// Cursor is completing a subcommand or positional argument after `command`.
    Argument { command: String },
}

/// Parsed cursor completion context after the last unquoted pipeline/chain separator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionContext {
    pub active_segment: String,
    pub active_token: String,
    pub token_start_in_segment: usize,
    pub position: CompletionPosition,
}

/// Ranked autocomplete suggestion ready for terminal overlay rendering in M5 Task 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionCandidate {
    pub text: String,
    pub insert_text: String,
    pub description: String,
    pub kind: CompletionKind,
    pub score: u32,
}

fn clamp_char_boundary(s: &str, mut byte_idx: usize) -> usize {
    byte_idx = byte_idx.min(s.len());
    while byte_idx > 0 && !s.is_char_boundary(byte_idx) {
        byte_idx -= 1;
    }
    byte_idx
}

fn last_unquoted_operator_end(prefix: &str) -> usize {
    let bytes = prefix.as_bytes();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut last_end = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if !in_single && b == b'\\' {
            escaped = true;
            i += 1;
            continue;
        }
        if !in_double && b == b'\'' {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if !in_single && b == b'"' {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            if b == b';' {
                last_end = i + 1;
            } else if b == b'|' {
                if bytes.get(i + 1) == Some(&b'|') {
                    last_end = i + 2;
                    i += 2;
                    continue;
                }
                last_end = i + 1;
            } else if b == b'&' && bytes.get(i + 1) == Some(&b'&') {
                last_end = i + 2;
                i += 2;
                continue;
            }
        }
        i += 1;
    }

    last_end
}

fn find_active_token_start(segment: &str) -> usize {
    let bytes = segment.as_bytes();
    if bytes.is_empty() {
        return 0;
    }

    // Walk unquoted structure forward to identify each token boundary accurately.
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut last_sep_end = 0usize;
    let mut in_space = false;

    for (i, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            in_space = false;
            continue;
        }
        if !in_single && b == b'\\' {
            escaped = true;
            in_space = false;
            continue;
        }
        if !in_double && b == b'\'' {
            in_single = !in_single;
            in_space = false;
            continue;
        }
        if !in_single && b == b'"' {
            in_double = !in_double;
            in_space = false;
            continue;
        }
        if !in_single && !in_double && b.is_ascii_whitespace() {
            last_sep_end = i + 1;
            in_space = true;
        } else {
            in_space = false;
        }
    }

    if in_space {
        segment.len()
    } else {
        last_sep_end
    }
}

fn resolve_command_prefix(preceding_tokens: &[&str]) -> String {
    let mut cmd_words: Vec<&str> = Vec::with_capacity(4);
    for (idx, tok) in preceding_tokens.iter().enumerate() {
        if idx == 0 && matches!(*tok, "sudo" | "env" | "nohup" | "time" | "command") {
            continue;
        }
        if tok.starts_with('-') {
            break;
        }
        cmd_words.push(*tok);
        if cmd_words.len() == 3 {
            break;
        }
    }

    if cmd_words.is_empty() {
        return preceding_tokens
            .first()
            .copied()
            .unwrap_or_default()
            .to_owned();
    }

    for len in (1..=cmd_words.len()).rev() {
        let candidate = cmd_words[..len].join(" ");
        if CommandDictionary::find_exact(&candidate).is_some() {
            return candidate;
        }
    }

    cmd_words[0].to_owned()
}

/// Parse `input_line` up to `cursor_col` into a structured [`CompletionContext`].
///
/// Splits at the last unquoted pipeline or chain operator (`|`, `||`, `&&`, `;`) so chained
/// commands (e.g. `cat app.log | gr`) complete independently from earlier pipeline stages.
pub fn parse_completion_context(input_line: &str, cursor_col: usize) -> CompletionContext {
    let end = clamp_char_boundary(input_line, cursor_col);
    let before_cursor = &input_line[..end];
    let op_end = last_unquoted_operator_end(before_cursor);
    let active_segment = before_cursor[op_end..].trim_start().to_owned();

    let token_start_in_segment = find_active_token_start(&active_segment);
    let preceding = &active_segment[..token_start_in_segment];
    let active_token = active_segment[token_start_in_segment..].to_owned();
    let preceding_tokens: Vec<&str> = preceding.split_whitespace().collect();

    let position = if preceding_tokens.is_empty() {
        CompletionPosition::Command
    } else {
        let command = resolve_command_prefix(&preceding_tokens);
        if active_token.starts_with('-') {
            CompletionPosition::Flag { command }
        } else {
            CompletionPosition::Argument { command }
        }
    };

    CompletionContext {
        active_segment,
        active_token,
        token_start_in_segment,
        position,
    }
}

/// High-speed context-aware autocomplete engine combining persisted [`HistoryStore`] telemetry
/// and the built-in 240+ [`CommandDictionary`].
pub struct AutocompleteEngine {
    history: Option<Arc<HistoryStore>>,
}

impl AutocompleteEngine {
    /// Construct an [`AutocompleteEngine`] backed by a persistent [`HistoryStore`].
    pub fn new(history: Arc<HistoryStore>) -> Self {
        Self {
            history: Some(history),
        }
    }

    /// Construct a stateless [`AutocompleteEngine`] drawing solely from [`CommandDictionary`].
    pub fn dictionary_only() -> Self {
        Self { history: None }
    }

    /// Rank up to `limit` completion candidates for `(input_line, cursor_col)` at current wall time.
    pub fn complete(
        &self,
        input_line: &str,
        cursor_col: usize,
        limit: usize,
    ) -> Vec<CompletionCandidate> {
        self.complete_at(input_line, cursor_col, limit, current_epoch_secs())
    }

    /// Deterministic testable variant of [`Self::complete`] using an explicit `now_epoch_secs`.
    pub fn complete_at(
        &self,
        input_line: &str,
        cursor_col: usize,
        limit: usize,
        now_epoch_secs: u64,
    ) -> Vec<CompletionCandidate> {
        if limit == 0 {
            return Vec::new();
        }

        let ctx = parse_completion_context(input_line, cursor_col);
        let segment_lower = ctx.active_segment.to_ascii_lowercase();
        let token_lower = ctx.active_token.to_ascii_lowercase();
        let preceding_prefix = &ctx.active_segment[..ctx.token_start_in_segment];
        let preceding_prefix_lower = preceding_prefix.to_ascii_lowercase();

        let mut merged: Vec<CompletionCandidate> = Vec::with_capacity(limit.saturating_mul(2));

        match &ctx.position {
            CompletionPosition::Command => {
                self.collect_history_candidates(
                    segment_lower.as_bytes(),
                    preceding_prefix_lower.as_bytes(),
                    now_epoch_secs,
                    limit.saturating_mul(2),
                    &mut merged,
                );
                collect_dictionary_command_candidates(
                    segment_lower.as_bytes(),
                    preceding_prefix.len(),
                    &mut merged,
                );
            }
            CompletionPosition::Argument { .. } => {
                self.collect_history_candidates(
                    segment_lower.as_bytes(),
                    preceding_prefix_lower.as_bytes(),
                    now_epoch_secs,
                    limit.saturating_mul(2),
                    &mut merged,
                );
                collect_dictionary_command_candidates(
                    segment_lower.as_bytes(),
                    preceding_prefix.len(),
                    &mut merged,
                );
            }
            CompletionPosition::Flag { command } => {
                collect_flag_candidates(command, token_lower.as_bytes(), &mut merged);
                self.collect_history_candidates(
                    segment_lower.as_bytes(),
                    preceding_prefix_lower.as_bytes(),
                    now_epoch_secs,
                    limit,
                    &mut merged,
                );
            }
        }

        merged.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| Reverse(b.text.len()).cmp(&Reverse(a.text.len())))
                .then_with(|| a.text.cmp(&b.text))
        });
        merged.truncate(limit);
        merged
    }

    fn collect_history_candidates(
        &self,
        query_lower: &[u8],
        preceding_prefix_lower: &[u8],
        now_epoch_secs: u64,
        top_k: usize,
        merged: &mut Vec<CompletionCandidate>,
    ) {
        let Some(history) = &self.history else {
            return;
        };

        let query_mask = ascii_char_mask(query_lower);
        let top_entries: Vec<(u32, HistoryEntry)> = history.with_cached_entries(|items| {
            let mut heap: BinaryHeap<Reverse<(u32, usize)>> =
                BinaryHeap::with_capacity(top_k.saturating_add(1));

            for (idx, item) in items.iter().enumerate() {
                if (item.ascii_mask & query_mask) != query_mask {
                    continue;
                }
                let Some(text_score) = score_history_match(query_lower, item) else {
                    continue;
                };
                let bonus = history_bonus(&item.entry, now_epoch_secs);
                let total = text_score.saturating_add(bonus);

                if heap.len() < top_k {
                    heap.push(Reverse((total, idx)));
                } else if let Some(&Reverse((min_score, _))) = heap.peek()
                    && total > min_score
                {
                    heap.pop();
                    heap.push(Reverse((total, idx)));
                }
            }

            let mut best_matches: Vec<(u32, usize)> =
                heap.into_iter().map(|Reverse(pair)| pair).collect();
            best_matches.sort_by_key(|a| Reverse(a.0));
            best_matches
                .into_iter()
                .map(|(score, idx)| (score, items[idx].entry.clone()))
                .collect()
        });

        for (score, entry) in top_entries {
            let insert_text =
                slice_insert_suffix(&entry.command, preceding_prefix_lower).to_owned();
            let description = format_history_description(&entry);
            upsert_candidate(
                merged,
                CompletionCandidate {
                    text: entry.command,
                    insert_text,
                    description,
                    kind: CompletionKind::History,
                    score,
                },
            );
        }
    }
}

fn score_history_match(query_lower: &[u8], item: &CachedHistoryItem) -> Option<u32> {
    if query_lower.is_empty() {
        return Some(350);
    }
    score_lower_bytes(query_lower, item.command_lower.as_bytes())
}

fn history_bonus(entry: &HistoryEntry, now_epoch_secs: u64) -> u32 {
    let freq = (entry.execution_count.min(1024).ilog2()).saturating_mul(32);
    let age_secs = now_epoch_secs.saturating_sub(entry.executed_at_epoch_secs);
    let recency = if age_secs <= 300 {
        260
    } else if age_secs <= 3_600 {
        210
    } else if age_secs <= 86_400 {
        160
    } else if age_secs <= 7 * 86_400 {
        110
    } else if age_secs <= 30 * 86_400 {
        60
    } else {
        20
    };
    freq.saturating_add(recency)
}

fn format_history_description(entry: &HistoryEntry) -> String {
    match (&entry.host_tag, entry.execution_count) {
        (Some(host), count) if count > 1 => format!("History ({host}) · ran {count}x"),
        (Some(host), _) => format!("History ({host})"),
        (None, count) if count > 1 => format!("History · ran {count}x"),
        (None, _) => "History".to_owned(),
    }
}

fn collect_dictionary_command_candidates(
    query_lower: &[u8],
    preceding_prefix_len: usize,
    merged: &mut Vec<CompletionCandidate>,
) {
    for spec in CommandDictionary::builtin() {
        let is_subcommand = spec.command.contains(' ');
        if query_lower.is_empty() {
            if is_subcommand {
                continue;
            }
            upsert_candidate(
                merged,
                CompletionCandidate {
                    text: spec.command.to_owned(),
                    insert_text: spec.command.to_owned(),
                    description: format!("{} — {}", spec.category.label(), spec.summary),
                    kind: CompletionKind::Command,
                    score: 300,
                },
            );
            continue;
        }

        let Some(base_score) = score_command_spec(query_lower, spec) else {
            continue;
        };

        let insert_text = if preceding_prefix_len > 0 && spec.command.len() > preceding_prefix_len {
            spec.command[preceding_prefix_len..].trim_start().to_owned()
        } else {
            spec.command.to_owned()
        };

        let kind = if is_subcommand {
            CompletionKind::Subcommand
        } else {
            CompletionKind::Command
        };

        upsert_candidate(
            merged,
            CompletionCandidate {
                text: spec.command.to_owned(),
                insert_text,
                description: format!("{} — {}", spec.category.label(), spec.summary),
                kind,
                score: base_score,
            },
        );
    }
}

fn collect_flag_candidates(
    command: &str,
    flag_query_lower: &[u8],
    merged: &mut Vec<CompletionCandidate>,
) {
    for flag in CommandDictionary::flags_for_command(command) {
        let flag_bytes = flag.flag.as_bytes();
        let Some(score) = score_ascii_text(flag_query_lower, flag_bytes) else {
            continue;
        };
        let description = if flag.takes_value {
            format!("{} (takes value)", flag.description)
        } else {
            flag.description.to_owned()
        };
        upsert_candidate(
            merged,
            CompletionCandidate {
                text: flag.flag.to_owned(),
                insert_text: flag.flag.to_owned(),
                description,
                kind: CompletionKind::Flag,
                score: score.saturating_add(120),
            },
        );
    }
}

fn slice_insert_suffix<'a>(full_text: &'a str, preceding_prefix_lower: &[u8]) -> &'a str {
    if preceding_prefix_lower.is_empty() || full_text.len() <= preceding_prefix_lower.len() {
        return full_text;
    }
    let candidate_prefix = &full_text.as_bytes()[..preceding_prefix_lower.len()];
    if candidate_prefix.eq_ignore_ascii_case(preceding_prefix_lower)
        && full_text.is_char_boundary(preceding_prefix_lower.len())
    {
        full_text[preceding_prefix_lower.len()..].trim_start()
    } else {
        full_text
    }
}

fn upsert_candidate(merged: &mut Vec<CompletionCandidate>, cand: CompletionCandidate) {
    if let Some(existing) = merged
        .iter_mut()
        .find(|e| e.text.eq_ignore_ascii_case(&cand.text))
    {
        if cand.score > existing.score {
            let fallback_desc = if cand.kind == CompletionKind::History
                && existing.kind != CompletionKind::History
            {
                format!("{} ({})", cand.description, existing.description)
            } else {
                cand.description
            };
            *existing = CompletionCandidate {
                description: fallback_desc,
                ..cand
            };
        }
        return;
    }
    merged.push(cand);
}

fn score_command_spec(query_lower: &[u8], spec: &CommandSpec) -> Option<u32> {
    score_ascii_text(query_lower, spec.command.as_bytes())
}

fn score_lower_bytes(query_lower: &[u8], target_lower: &[u8]) -> Option<u32> {
    score_ascii_bytes::<true>(query_lower, target_lower)
}

/// Fast zero-allocation scorer over lowercase ASCII byte sequences.
///
/// Ranking tiers:
/// - Exact match: `1000`
/// - Exact prefix: `800` (minus modest length delta)
/// - Word-boundary / subcommand prefix (e.g., matching a word after space/hyphen): `650`
/// - Word-initials / acronym match (e.g., `"dc"` -> `"docker compose up"`, `"kgp"` -> `"kubectl get pods"`): `540..=620`
/// - Contiguous substring match: `450`
/// - Ordered fuzzy subsequence match: `220..=420`
fn score_ascii_text(query_lower: &[u8], target_maybe_mixed: &[u8]) -> Option<u32> {
    score_ascii_bytes::<false>(query_lower, target_maybe_mixed)
}

#[inline]
fn fold_byte<const ALREADY_LOWER: bool>(b: u8) -> u8 {
    if ALREADY_LOWER {
        b
    } else {
        b.to_ascii_lowercase()
    }
}

#[inline]
fn slice_eq<const ALREADY_LOWER: bool>(target: &[u8], query_lower: &[u8]) -> bool {
    if ALREADY_LOWER {
        target == query_lower
    } else {
        target.len() == query_lower.len()
            && target
                .iter()
                .zip(query_lower)
                .all(|(t, q)| t.eq_ignore_ascii_case(q))
    }
}

#[inline]
fn slice_starts_with<const ALREADY_LOWER: bool>(haystack: &[u8], prefix_lower: &[u8]) -> bool {
    if ALREADY_LOWER {
        haystack.starts_with(prefix_lower)
    } else {
        haystack.len() >= prefix_lower.len()
            && haystack[..prefix_lower.len()]
                .iter()
                .zip(prefix_lower)
                .all(|(h, p)| h.to_ascii_lowercase() == *p)
    }
}

fn score_ascii_bytes<const ALREADY_LOWER: bool>(query_lower: &[u8], target: &[u8]) -> Option<u32> {
    if query_lower.is_empty() {
        return Some(500);
    }
    if target.len() < query_lower.len() {
        return None;
    }
    if slice_eq::<ALREADY_LOWER>(target, query_lower) {
        return Some(1000);
    }
    if slice_starts_with::<ALREADY_LOWER>(target, query_lower) {
        let penalty = (target.len() - query_lower.len()).min(120) as u32;
        return Some(820u32.saturating_sub(penalty));
    }

    let first = query_lower[0];
    let limit = target.len() - query_lower.len();
    for idx in 1..=limit {
        if is_word_sep(target[idx - 1])
            && fold_byte::<ALREADY_LOWER>(target[idx]) == first
            && slice_starts_with::<ALREADY_LOWER>(&target[idx..], query_lower)
        {
            let penalty = (target.len() - query_lower.len()).min(100) as u32;
            return Some(670u32.saturating_sub(penalty));
        }
    }

    if query_lower.len() >= 2
        && !query_lower.contains(&b' ')
        && let Some(acronym_score) = score_word_initials::<ALREADY_LOWER>(query_lower, target)
    {
        return Some(acronym_score);
    }

    for start in 0..=limit {
        if fold_byte::<ALREADY_LOWER>(target[start]) == first
            && slice_starts_with::<ALREADY_LOWER>(&target[start..], query_lower)
        {
            let penalty = (target.len() - query_lower.len()).min(90) as u32;
            return Some(460u32.saturating_sub(penalty));
        }
    }

    if !query_lower.contains(&b' ') && target.len() <= query_lower.len().saturating_mul(4).max(24) {
        score_ordered_subsequence::<ALREADY_LOWER>(query_lower, target)
    } else {
        None
    }
}

#[inline]
fn is_word_sep(b: u8) -> bool {
    matches!(b, b' ' | b'-' | b'_' | b'/' | b':')
}

fn score_word_initials<const ALREADY_LOWER: bool>(
    query_lower: &[u8],
    target: &[u8],
) -> Option<u32> {
    let mut q_idx = 0usize;
    let mut total_words = 0u32;

    for (i, &b) in target.iter().enumerate() {
        let is_start = i == 0 || is_word_sep(target[i - 1]);
        if is_start && !is_word_sep(b) {
            total_words += 1;
            if q_idx < query_lower.len() && fold_byte::<ALREADY_LOWER>(b) == query_lower[q_idx] {
                q_idx += 1;
            }
        }
    }

    if q_idx == query_lower.len() {
        let extra_words = total_words.saturating_sub(query_lower.len() as u32);
        Some(610u32.saturating_sub(extra_words.saturating_mul(25)))
    } else {
        None
    }
}

fn score_ordered_subsequence<const ALREADY_LOWER: bool>(
    query_lower: &[u8],
    target: &[u8],
) -> Option<u32> {
    let mut q_idx = 0usize;
    let mut prev_match: Option<usize> = None;
    let mut bonus: i32 = 0;

    for (t_idx, &tb) in target.iter().enumerate() {
        if q_idx >= query_lower.len() {
            break;
        }
        if fold_byte::<ALREADY_LOWER>(tb) == query_lower[q_idx] {
            if t_idx == 0 || is_word_sep(target[t_idx - 1]) {
                bonus += 24;
            }
            if let Some(prev) = prev_match {
                let gap = (t_idx - prev).saturating_sub(1);
                if gap == 0 {
                    bonus += 18;
                } else {
                    bonus -= (gap as i32).min(12) * 2;
                }
            }
            prev_match = Some(t_idx);
            q_idx += 1;
        }
    }

    if q_idx == query_lower.len() {
        let len_penalty = (target.len() - query_lower.len()).min(80) as i32;
        Some((280 + bonus - len_penalty).clamp(150, 430) as u32)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use crate::history::{HistoryConfig, HistoryRecordRequest};

    use super::*;

    #[test]
    fn context_parser_handles_pipelines_quotes_flags_and_subcommands() {
        let ctx1 = parse_completion_context("tail -f /var/log/syslog | gr", 100);
        assert_eq!(ctx1.active_segment, "gr");
        assert_eq!(ctx1.active_token, "gr");
        assert_eq!(ctx1.position, CompletionPosition::Command);

        let ctx2 = parse_completion_context("git commit --", 13);
        assert_eq!(ctx2.active_token, "--");
        assert_eq!(
            ctx2.position,
            CompletionPosition::Flag {
                command: "git commit".to_owned()
            }
        );

        // Quoted pipe must NOT split command segment.
        let ctx3 = parse_completion_context(r#"grep -rn "foo | bar" --"#, 23);
        assert_eq!(
            ctx3.position,
            CompletionPosition::Flag {
                command: "grep".to_owned()
            }
        );

        let ctx4 = parse_completion_context("kubectl ge", 10);
        assert_eq!(
            ctx4.position,
            CompletionPosition::Argument {
                command: "kubectl".to_owned()
            }
        );
        assert_eq!(ctx4.active_token, "ge");
    }

    #[test]
    fn prefix_fuzzy_pipeline_subcommand_and_flag_completions_work() {
        let engine = AutocompleteEngine::dictionary_only();

        let sys = engine.complete("sys", 3, 5);
        assert!(sys.iter().any(|c| c.text == "systemctl"));
        assert!(sys.iter().any(|c| c.text == "sysctl"));

        // Acronym / fuzzy match for "dc" -> "docker compose ...".
        let dc = engine.complete("dc", 2, 10);
        assert!(
            dc.iter().any(|c| c.text.starts_with("docker compose")),
            "expected docker compose candidates in {dc:?}"
        );

        // Pipeline awareness: active command after `|` is `gr` -> `grep`.
        let piped = engine.complete("tail -f /var/log/syslog | gr", 28, 5);
        assert_eq!(piped[0].text, "grep");
        assert_eq!(piped[0].kind, CompletionKind::Command);

        // Multi-word subcommand completion preserves prefix in `text` and suffix in `insert_text`.
        let git_sub = engine.complete("git co", 6, 5);
        let commit = git_sub
            .iter()
            .find(|c| c.text == "git commit")
            .expect("git commit match");
        assert_eq!(commit.insert_text, "commit");
        assert_eq!(commit.kind, CompletionKind::Subcommand);

        let k8s = engine.complete("kubectl ge", 10, 10);
        assert!(k8s.iter().any(|c| c.text == "kubectl get pods"));

        // Flag completion returns relevant flags with descriptions.
        let tar_flags = engine.complete("tar -", 5, 10);
        assert!(tar_flags.iter().all(|c| c.kind == CompletionKind::Flag));
        assert!(
            tar_flags
                .iter()
                .any(|c| c.text == "-xzvf" && !c.description.is_empty())
        );

        let git_flags = engine.complete("git commit --", 13, 10);
        assert!(git_flags.iter().any(|c| c.text == "--amend"));
    }

    #[test]
    fn history_recency_frequency_outranks_dictionary_and_deduplicates() {
        let store = Arc::new(HistoryStore::open_in_memory().expect("in-memory history"));
        let now = 1_700_000_500u64;

        for ts in [now - 120, now - 60, now - 10] {
            store
                .record(HistoryRecordRequest::new("git status").with_executed_at(ts))
                .expect("record git status");
        }
        store
            .record(
                HistoryRecordRequest::new("git switch feature/ui")
                    .with_host_tag("prod-01")
                    .with_executed_at(now - 5),
            )
            .expect("record git switch");

        let engine = AutocompleteEngine::new(Arc::clone(&store));
        let results = engine.complete_at("git st", 6, 8, now);

        // Single deduplicated `git status` candidate with History kind & highest rank.
        let status_matches: Vec<&CompletionCandidate> =
            results.iter().filter(|c| c.text == "git status").collect();
        assert_eq!(status_matches.len(), 1);
        assert_eq!(results[0].text, "git status");
        assert_eq!(results[0].kind, CompletionKind::History);
        assert!(results[0].description.contains("ran 3x"));
    }

    #[test]
    fn latency_under_5ms_across_10000_history_entries_and_builtin_dictionary() {
        let store = Arc::new(
            HistoryStore::open_in_memory_with_config(HistoryConfig {
                max_entries: 12_000,
                ignore_leading_space: true,
            })
            .expect("in-memory history"),
        );

        let now = 1_700_100_000u64;
        let batch: Vec<HistoryRecordRequest> = (0..10_000u64)
            .map(|i| {
                let cmd = match i % 5 {
                    0 => format!("kubectl logs deploy/svc-{i} -n prod --tail=200"),
                    1 => format!("docker compose -f compose-{i}.yml up -d"),
                    2 => format!("ssh deploy@node-{i}.internal 'systemctl status app'"),
                    3 => format!("cargo test -p svc_{i} --workspace"),
                    _ => format!("rg -n pattern_{i} /var/log/app"),
                };
                HistoryRecordRequest::new(cmd).with_executed_at(now.saturating_sub(i))
            })
            .collect();
        let recorded = store.record_batch(batch).expect("seed 10k history");
        assert_eq!(recorded, 10_000);
        assert_eq!(store.len(), 10_000);

        let engine = AutocompleteEngine::new(store);
        // Warm up CPU caches briefly, then measure real query latency against strict <5ms budget.
        let _ = engine.complete_at("kubectl logs", 12, 10, now);

        let start = Instant::now();
        let hits = engine.complete_at("kubectl logs", 12, 10, now);
        let elapsed = start.elapsed();

        assert_eq!(hits.len(), 10);
        assert!(
            elapsed < std::time::Duration::from_millis(5),
            "autocomplete over 10,000 history + dictionary took {:?} (>= 5ms)",
            elapsed
        );
    }

    #[test]
    fn multi_word_query_rejects_unrelated_long_history_subsequence() {
        let store = Arc::new(HistoryStore::open_in_memory().expect("in-memory history"));
        let now = 1_700_200_000u64;
        store
            .record(
                HistoryRecordRequest::new(
                    "TOKEN=$(sed -n 's/^dns_cloudflare_api_token *= *//p' /etc/letsencrypt/cf.ini)",
                )
                .with_executed_at(now),
            )
            .expect("record token cmd");

        let engine = AutocompleteEngine::new(store);
        let hits = engine.complete_at("apt install", 11, 8, now);
        assert!(
            hits.iter().all(|c| !c.text.starts_with("TOKEN=")),
            "unrelated TOKEN= command should not match 'apt install': {hits:?}"
        );
        assert!(
            hits.iter().any(|c| c.text == "apt install"),
            "dictionary should still match 'apt install': {hits:?}"
        );
    }
}
