//! [Layer 2] Depends on core-types, term-engine: completion engine, History Outline, Sender broadcast routing.

pub mod autocomplete;
pub mod dictionary;
pub mod expect;
pub mod history;
pub mod snippets;

pub use autocomplete::{
    AutocompleteEngine, CompletionCandidate, CompletionContext, CompletionKind, CompletionPosition,
    parse_completion_context,
};
pub use dictionary::{BUILTIN_COMMANDS, CommandCategory, CommandDictionary, CommandSpec, FlagSpec};
pub use expect::{ExpectAction, ExpectEngine, ExpectError, MAX_EXPECT_BUFFER_BYTES};
pub use history::{
    DEFAULT_MAX_HISTORY_ENTRIES, HISTORY_EXPORT_VERSION, HistoryConfig, HistoryEntry, HistoryError,
    HistoryRecordRequest, HistoryResult, HistoryStore, default_history_path,
};
pub use snippets::{
    SNIPPETS_EXPORT_VERSION, Snippet, SnippetDraft, SnippetError, SnippetResult, SnippetStore,
    TemplateVar, build_context_values, default_snippets_path, extract_template_vars,
    render_snippet_command,
};

/// Architectural layer in the workspace DAG (see AGENTS.md §3).
pub const LAYER: u8 = 2;

const _: () = {
    assert!(LAYER > core_types::LAYER);
    assert!(LAYER > term_engine::LAYER);
};

#[cfg(test)]
mod tests {
    use std::hint::black_box;

    #[test]
    fn layer_sits_above_dependencies() {
        assert!(black_box(super::LAYER) > black_box(core_types::LAYER));
        assert!(black_box(super::LAYER) > black_box(term_engine::LAYER));
    }
}
