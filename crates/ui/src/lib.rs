//! [Layer 3] Depends on all crates: GPUI canvas, 5-zone Dock layout, panels, themes, and keybinding dispatch.

pub mod app;
pub mod keybindings;
pub mod prompt_tracker;
pub mod terminal_input;
pub mod terminal_palette;
pub mod terminal_view;
pub mod theme;
pub mod workspace;

pub use app::{
    DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, KazeTermRootView, NewWindow, QUIT_KEYSTROKE, Quit,
    WINDOW_TITLE, open_main_window, run_desktop_app,
};
pub use keybindings::{
    ActiveKeybindings, CloseActiveTab, CommandId, CycleTabColor, CycleTheme, FocusSessionSearch,
    KEYBINDINGS_SCHEMA_VERSION, KeybindingConfig, KeybindingConflict, KeybindingError,
    KeybindingStore, LockVault, NewLocalTab, OpenCommandPalette, OpenKeybindings, OpenSettings,
    ResetLayout, SplitDown, SplitRight, ToggleBottomDock, ToggleLeftDock, ToggleRightDock,
    ToggleShellHighlight, active_keybindings, bind_workspace_keys, display_shortcut,
};
pub use prompt_tracker::{
    AcceptDelta, AutocompletePopupState, PromptInputTracker, PromptTrackerOutcome,
    compute_accept_delta, is_sensitive_prompt_line,
};
pub use terminal_palette::{
    BackgroundRun, LayeredCellHighlight, TerminalPalette, coalesce_row_backgrounds,
    coalesce_row_backgrounds_for_line, coalesce_row_backgrounds_with_highlights,
    coalesce_row_backgrounds_with_layered_highlights, rgba_bytes,
};
pub use terminal_view::{
    AutocompletePopupPlacement, TerminalFontConfig, TerminalView,
    compute_autocomplete_popup_placement, compute_line_number_gutter_width,
    encode_injected_command, format_viewport_line_number, spawn_session_pump,
};
pub use theme::{
    ActiveAppTheme, AppSettings, AppSettingsStore, AppThemeSpec, TerminalDisplaySettings, ThemeId,
    active_theme_id, apply_theme,
};
pub use workspace::{
    CommandPaletteOverlay, ImportSource, PaletteEntry, PaletteEntryKind, PaletteMode,
    WorkspaceView, fuzzy_match_score,
    intelligence_state::WorkspaceIntelligence,
    layout::{
        ALL_PANEL_DESCRIPTORS, PanelDescriptor, WORKSPACE_LAYOUT_VERSION, WorkspaceLayoutStore,
        default_dock_area_state,
    },
    outline_panel::{HistoryOutlinePanel, OutlineSnapshot},
    rank_palette_entries,
    remote_edit::{
        DEFAULT_DEBOUNCE, LocalFileOpener, RemoteEditManager, RemoteEditSnapshot, RemoteEditStatus,
        SystemFileOpener, default_remote_edit_root, remote_path_short_hash,
        sanitize_remote_filename, staging_path_for,
    },
    sender_panel::{
        BroadcastTargetInfo, SendTarget, SenderPanel, broadcast_bytes_to_transports,
        format_sender_payload, resolve_broadcast_targets,
    },
    session_launcher::{LaunchError, SshLaunchPlan, default_vault_path, resolve_ssh_launch_plan},
    session_manager::{SessionManagerPanel, SessionTreeRow},
    sftp_explorer::{
        ActiveSftpContext, ActiveSftpSnapshot, CwdFollowTracker, SftpExplorerPanel, format_bytes,
        format_octal_mode, format_speed, format_unix_timestamp, join_remote_path,
        normalize_remote_path, parent_remote_path, toggle_permission_bit,
    },
    snippets_panel::SnippetsPanel,
    status_bar::{
        MetricSeverity, RemoteMetricsSummary, StatusBarSnapshot, cpu_severity, format_mem_compact,
        format_rate_bps, normalize_sparkline_bars, render_sparkline_unicode,
    },
    transfer_manager::{TransferJobSnapshot, TransferJobStatus, TransferManager},
    transfer_queue::TransferQueuePanel,
};

/// Architectural layer in the workspace DAG (see AGENTS.md §3).
pub const LAYER: u8 = 3;

const _: () = {
    assert!(LAYER > core_types::LAYER);
    assert!(LAYER > vault::LAYER);
    assert!(LAYER > protocol::LAYER);
    assert!(LAYER > term_engine::LAYER);
    assert!(LAYER > intelligence::LAYER);
};

#[cfg(test)]
mod tests {
    use std::hint::black_box;

    #[test]
    fn layer_sits_above_dependencies() {
        assert!(black_box(super::LAYER) > black_box(core_types::LAYER));
        assert!(black_box(super::LAYER) > black_box(vault::LAYER));
        assert!(black_box(super::LAYER) > black_box(protocol::LAYER));
        assert!(black_box(super::LAYER) > black_box(term_engine::LAYER));
        assert!(black_box(super::LAYER) > black_box(intelligence::LAYER));
    }
}
