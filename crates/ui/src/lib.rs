//! [Layer 3] Depends on all crates: GPUI canvas, 5-zone Dock layout, panels, themes, and keybinding dispatch.

pub mod app;
pub mod terminal_input;
pub mod terminal_palette;
pub mod terminal_view;
pub mod theme;
pub mod workspace;

pub use app::{
    DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, KazeTermRootView, QUIT_KEYSTROKE, Quit,
    WINDOW_TITLE, run_desktop_app,
};
pub use terminal_palette::{BackgroundRun, TerminalPalette, coalesce_row_backgrounds};
pub use terminal_view::{TerminalFontConfig, TerminalView, spawn_session_pump};
pub use theme::{
    ActiveAppTheme, AppSettings, AppSettingsStore, AppThemeSpec, ThemeId, active_theme_id,
    apply_theme,
};
pub use workspace::{
    CycleTabColor, CycleTheme, NewLocalTab, SplitDown, SplitRight, WorkspaceView,
    layout::{
        ALL_PANEL_DESCRIPTORS, PanelDescriptor, WORKSPACE_LAYOUT_VERSION, WorkspaceLayoutStore,
        default_dock_area_state,
    },
    session_launcher::{LaunchError, SshLaunchPlan, default_vault_path, resolve_ssh_launch_plan},
    session_manager::{SessionManagerPanel, SessionTreeRow},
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
