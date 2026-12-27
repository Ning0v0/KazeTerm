//! Synchronized multi-theme engine (UI chrome + `TerminalPalette`) and `settings.json` persistence.

use std::path::{Path, PathBuf};

use gpui_kit::{
    App, Global, Hsla,
    component::{Theme, ThemeColor, ThemeMode},
    rgb,
};
use serde::{Deserialize, Serialize};

use crate::terminal_palette::TerminalPalette;
use crate::workspace::layout::default_config_dir;

/// Direction A surface hierarchy and semantic tokens (OneDark / default dark theme).
pub const DIRECTION_A_TERMINAL: u32 = 0x0D1017;
pub const DIRECTION_A_PANEL: u32 = 0x131720;
pub const DIRECTION_A_BAR: u32 = 0x10141C;
pub const DIRECTION_A_ELEVATED: u32 = 0x191F2C;
pub const DIRECTION_A_BORDER: u32 = 0x232A39;
pub const DIRECTION_A_ACCENT: u32 = 0x4F8BFF;
pub const DIRECTION_A_PROD: u32 = 0xF85149;
pub const DIRECTION_A_STAGING: u32 = 0xE5C07B;
pub const DIRECTION_A_DEV: u32 = 0x3FB950;
pub const DIRECTION_A_TEXT: u32 = 0xD7DBE0;
pub const DIRECTION_A_MUTED: u32 = 0x8B93A3;

/// Standard Direction A radii in CSS pixels.
pub const RADIUS_INPUT: f32 = 6.0;
pub const RADIUS_POPUP: f32 = 8.0;
pub const RADIUS_MODAL: f32 = 10.0;

/// Direction A 4px spacing unit (4 / 8 / 12 / 16px grid).
pub const SPACING_UNIT: f32 = 4.0;

/// Built-in IDE and terminal themes inspired by WindTerm.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeId {
    Dark,
    Light,
    Dracula,
    #[default]
    OneDark,
}

impl ThemeId {
    /// Ordered list of all 4 built-in themes.
    pub const ALL: [ThemeId; 4] = [
        ThemeId::Dark,
        ThemeId::Light,
        ThemeId::Dracula,
        ThemeId::OneDark,
    ];

    /// Human-readable display label shown in theme selectors.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::Dracula => "Dracula",
            Self::OneDark => "OneDark",
        }
    }

    /// Cycle to the next built-in theme (`Dark -> Light -> Dracula -> OneDark -> Dark`).
    pub const fn next(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dracula,
            Self::Dracula => Self::OneDark,
            Self::OneDark => Self::Dark,
        }
    }

    /// Resolve the synchronized UI chrome + terminal palette specification for `self`.
    pub fn spec(self) -> AppThemeSpec {
        match self {
            Self::Dark => AppThemeSpec {
                id: Self::Dark,
                mode: ThemeMode::Dark,
                background: rgb(0x16181D).into(),
                foreground: rgb(0xE6EDF3).into(),
                secondary: rgb(0x1F232B).into(),
                secondary_foreground: rgb(0xD0D7DE).into(),
                muted: rgb(0x232730).into(),
                muted_foreground: rgb(0x8B949E).into(),
                border: rgb(0x30363D).into(),
                accent: rgb(0x263244).into(),
                accent_foreground: rgb(0x79C0FF).into(),
                primary: rgb(0x2F81F7).into(),
                primary_foreground: rgb(0xFFFFFF).into(),
                tab: rgb(0x1A1D24).into(),
                tab_active: rgb(0x16181D).into(),
                tab_active_foreground: rgb(0xF0F6FC).into(),
                tab_bar: rgb(0x1C1F26).into(),
                tab_foreground: rgb(0x8B949E).into(),
                title_bar: rgb(0x1C1F26).into(),
                title_bar_border: rgb(0x30363D).into(),
                status_bar: rgb(0x1C1F26).into(),
                status_bar_border: rgb(0x30363D).into(),
                sidebar: rgb(0x191C22).into(),
                sidebar_border: rgb(0x30363D).into(),
                sidebar_foreground: rgb(0xD0D7DE).into(),
                terminal_palette: TerminalPalette::dark(),
            },
            Self::Light => AppThemeSpec {
                id: Self::Light,
                mode: ThemeMode::Light,
                background: rgb(0xFAFAFA).into(),
                foreground: rgb(0x24292F).into(),
                secondary: rgb(0xF0F2F5).into(),
                secondary_foreground: rgb(0x24292F).into(),
                muted: rgb(0xE6E9EE).into(),
                muted_foreground: rgb(0x57606A).into(),
                border: rgb(0xD0D7DE).into(),
                accent: rgb(0xDDF4FF).into(),
                accent_foreground: rgb(0x0969DA).into(),
                primary: rgb(0x0969DA).into(),
                primary_foreground: rgb(0xFFFFFF).into(),
                tab: rgb(0xECEEF2).into(),
                tab_active: rgb(0xFAFAFA).into(),
                tab_active_foreground: rgb(0x1F2328).into(),
                tab_bar: rgb(0xF0F2F5).into(),
                tab_foreground: rgb(0x57606A).into(),
                title_bar: rgb(0xF0F2F5).into(),
                title_bar_border: rgb(0xD0D7DE).into(),
                status_bar: rgb(0xF0F2F5).into(),
                status_bar_border: rgb(0xD0D7DE).into(),
                sidebar: rgb(0xF3F5F8).into(),
                sidebar_border: rgb(0xD0D7DE).into(),
                sidebar_foreground: rgb(0x24292F).into(),
                terminal_palette: TerminalPalette::light(),
            },
            Self::Dracula => AppThemeSpec {
                id: Self::Dracula,
                mode: ThemeMode::Dark,
                background: rgb(0x282A36).into(),
                foreground: rgb(0xF8F8F2).into(),
                secondary: rgb(0x21222C).into(),
                secondary_foreground: rgb(0xF8F8F2).into(),
                muted: rgb(0x343746).into(),
                muted_foreground: rgb(0x95A2D3).into(),
                border: rgb(0x44475A).into(),
                accent: rgb(0x44475A).into(),
                accent_foreground: rgb(0xBD93F9).into(),
                primary: rgb(0xBD93F9).into(),
                primary_foreground: rgb(0x1E1F29).into(),
                tab: rgb(0x21222C).into(),
                tab_active: rgb(0x282A36).into(),
                tab_active_foreground: rgb(0xF8F8F2).into(),
                tab_bar: rgb(0x21222C).into(),
                tab_foreground: rgb(0x95A2D3).into(),
                title_bar: rgb(0x21222C).into(),
                title_bar_border: rgb(0x44475A).into(),
                status_bar: rgb(0x21222C).into(),
                status_bar_border: rgb(0x44475A).into(),
                sidebar: rgb(0x242632).into(),
                sidebar_border: rgb(0x44475A).into(),
                sidebar_foreground: rgb(0xF8F8F2).into(),
                terminal_palette: TerminalPalette::dracula(),
            },
            Self::OneDark => AppThemeSpec {
                id: Self::OneDark,
                mode: ThemeMode::Dark,
                background: rgb(DIRECTION_A_TERMINAL).into(),
                foreground: rgb(DIRECTION_A_TEXT).into(),
                secondary: rgb(DIRECTION_A_PANEL).into(),
                secondary_foreground: rgb(DIRECTION_A_TEXT).into(),
                muted: rgb(DIRECTION_A_ELEVATED).into(),
                muted_foreground: rgb(DIRECTION_A_MUTED).into(),
                border: rgb(DIRECTION_A_BORDER).into(),
                accent: rgb(0x1B2436).into(),
                accent_foreground: rgb(DIRECTION_A_ACCENT).into(),
                primary: rgb(DIRECTION_A_ACCENT).into(),
                primary_foreground: rgb(0xFFFFFF).into(),
                tab: rgb(DIRECTION_A_PANEL).into(),
                tab_active: rgb(DIRECTION_A_TERMINAL).into(),
                tab_active_foreground: rgb(DIRECTION_A_TEXT).into(),
                tab_bar: rgb(DIRECTION_A_BAR).into(),
                tab_foreground: rgb(DIRECTION_A_MUTED).into(),
                title_bar: rgb(DIRECTION_A_BAR).into(),
                title_bar_border: rgb(DIRECTION_A_BORDER).into(),
                status_bar: rgb(DIRECTION_A_BAR).into(),
                status_bar_border: rgb(DIRECTION_A_BORDER).into(),
                sidebar: rgb(DIRECTION_A_PANEL).into(),
                sidebar_border: rgb(DIRECTION_A_BORDER).into(),
                sidebar_foreground: rgb(DIRECTION_A_TEXT).into(),
                terminal_palette: TerminalPalette::one_dark(),
            },
        }
    }
}

/// Complete paired specification for UI chrome and [`TerminalPalette`].
#[derive(Debug, Clone)]
pub struct AppThemeSpec {
    pub id: ThemeId,
    pub mode: ThemeMode,
    pub background: Hsla,
    pub foreground: Hsla,
    pub secondary: Hsla,
    pub secondary_foreground: Hsla,
    pub muted: Hsla,
    pub muted_foreground: Hsla,
    pub border: Hsla,
    pub accent: Hsla,
    pub accent_foreground: Hsla,
    pub primary: Hsla,
    pub primary_foreground: Hsla,
    pub tab: Hsla,
    pub tab_active: Hsla,
    pub tab_active_foreground: Hsla,
    pub tab_bar: Hsla,
    pub tab_foreground: Hsla,
    pub title_bar: Hsla,
    pub title_bar_border: Hsla,
    pub status_bar: Hsla,
    pub status_bar_border: Hsla,
    pub sidebar: Hsla,
    pub sidebar_border: Hsla,
    pub sidebar_foreground: Hsla,
    pub terminal_palette: TerminalPalette,
}

impl AppThemeSpec {
    /// Overlay KazeTerm's chrome colors onto `gpui-component`'s [`ThemeColor`].
    pub fn apply_to_theme_color(&self, colors: &mut ThemeColor) {
        colors.background = self.background;
        colors.foreground = self.foreground;
        colors.secondary = self.secondary;
        colors.secondary_foreground = self.secondary_foreground;
        colors.muted = self.muted;
        colors.muted_foreground = self.muted_foreground;
        colors.border = self.border;
        colors.accent = self.accent;
        colors.accent_foreground = self.accent_foreground;
        colors.primary = self.primary;
        colors.primary_foreground = self.primary_foreground;
        colors.button_primary = self.primary;
        colors.button_primary_foreground = self.primary_foreground;
        colors.button_secondary = self.secondary;
        colors.button_secondary_foreground = self.secondary_foreground;
        colors.tab = self.tab;
        colors.tab_active = self.tab_active;
        colors.tab_active_foreground = self.tab_active_foreground;
        colors.tab_bar = self.tab_bar;
        colors.tab_foreground = self.tab_foreground;
        colors.title_bar = self.title_bar;
        colors.title_bar_border = self.title_bar_border;
        colors.status_bar = self.status_bar;
        colors.status_bar_border = self.status_bar_border;
        colors.sidebar = self.sidebar;
        colors.sidebar_border = self.sidebar_border;
        colors.sidebar_foreground = self.sidebar_foreground;

        if self.id == ThemeId::OneDark {
            let prod: Hsla = rgb(DIRECTION_A_PROD).into();
            let staging: Hsla = rgb(DIRECTION_A_STAGING).into();
            let dev: Hsla = rgb(DIRECTION_A_DEV).into();
            colors.caret = self.primary;
            colors.input = self.border;
            colors.link = self.primary;
            colors.link_hover = self.accent_foreground;
            colors.danger = prod;
            colors.danger_foreground = prod;
            colors.danger_hover = Hsla { a: 0.18, ..prod };
            colors.danger_active = Hsla { a: 0.24, ..prod };
            colors.success = dev;
            colors.success_foreground = dev;
            colors.success_hover = Hsla { a: 0.18, ..dev };
            colors.success_active = Hsla { a: 0.24, ..dev };
            colors.warning = staging;
            colors.warning_foreground = staging;
            colors.warning_hover = Hsla { a: 0.18, ..staging };
            colors.warning_active = Hsla { a: 0.24, ..staging };
            colors.button = self.secondary;
            colors.button_hover = self.muted;
            colors.button_active = self.muted;
            colors.button_foreground = self.foreground;
            colors.list = self.secondary;
            colors.list_hover = self.muted;
            colors.list_active = self.accent;
            colors.list_active_border = self.border;
        }
    }
}

/// GPUI global read dynamically by live [`crate::TerminalView`] panes on every repaint.
#[derive(Debug, Clone)]
pub struct ActiveAppTheme {
    pub theme_id: ThemeId,
    pub palette: TerminalPalette,
}

impl Global for ActiveAppTheme {}

/// Apply `theme_id` atomically across `gpui-component`'s global [`Theme`] and all live terminals.
pub fn apply_theme(theme_id: ThemeId, cx: &mut App) {
    let spec = theme_id.spec();
    // Switch Light/Dark mode baseline first (which loads mode defaults and notifies),
    // then apply KazeTerm's custom palette via `Theme::update` so tokens + windows stay synced.
    Theme::change(spec.mode, None, cx);
    Theme::update(cx, |theme| {
        spec.apply_to_theme_color(&mut theme.colors);
    });
    cx.set_global(ActiveAppTheme {
        theme_id,
        palette: spec.terminal_palette,
    });
}

/// Return the currently active [`ThemeId`], defaulting to [`ThemeId::OneDark`].
pub fn active_theme_id(cx: &App) -> ThemeId {
    cx.try_global::<ActiveAppTheme>()
        .map(|active| active.theme_id)
        .unwrap_or_default()
}

fn default_true() -> bool {
    true
}

/// Default vault auto-lock timeout (`15` minutes = `900` seconds). `0` disables auto-lock.
pub const DEFAULT_VAULT_AUTO_LOCK_SECS: u64 = 900;

const fn default_vault_auto_lock_secs() -> u64 {
    DEFAULT_VAULT_AUTO_LOCK_SECS
}

/// GPUI global controlling live terminal display options read dynamically on repaint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TerminalDisplaySettings {
    pub show_line_numbers: bool,
}

impl Global for TerminalDisplaySettings {}

/// Persistent user preferences stored in `settings.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub theme: ThemeId,
    #[serde(default = "default_true")]
    pub sftp_follow_cwd: bool,
    #[serde(default = "default_true")]
    pub autocomplete_enabled: bool,
    #[serde(default = "default_true")]
    pub keyword_highlighting_enabled: bool,
    #[serde(default)]
    pub show_line_numbers: bool,
    #[serde(default = "default_vault_auto_lock_secs")]
    pub vault_auto_lock_secs: u64,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemeId::default(),
            sftp_follow_cwd: true,
            autocomplete_enabled: true,
            keyword_highlighting_enabled: true,
            show_line_numbers: false,
            vault_auto_lock_secs: DEFAULT_VAULT_AUTO_LOCK_SECS,
        }
    }
}

/// Cross-platform atomic store for `settings.json`.
#[derive(Debug, Clone)]
pub struct AppSettingsStore {
    path: PathBuf,
}

impl AppSettingsStore {
    /// Store `settings.json` inside [`crate::workspace::layout::default_config_dir`].
    pub fn default_location() -> Self {
        Self::at_path(default_config_dir().join("settings.json"))
    }

    /// Store settings at an explicit path (useful for deterministic unit tests).
    pub fn at_path(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Atomically serialize and write `settings` via a sibling temp file + rename.
    pub fn save(&self, settings: &AppSettings) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let bytes = serde_json::to_vec_pretty(settings).map_err(std::io::Error::other)?;
        let file_name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("settings.json");
        let tmp_path = self
            .path
            .with_file_name(format!("{file_name}.tmp.{}", std::process::id()));
        std::fs::write(&tmp_path, bytes)?;

        if let Err(err) = std::fs::rename(&tmp_path, &self.path) {
            if err.kind() == std::io::ErrorKind::AlreadyExists {
                let _ = std::fs::remove_file(&self.path);
                if let Err(retry_err) = std::fs::rename(&tmp_path, &self.path) {
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err(retry_err);
                }
                return Ok(());
            }
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err);
        }

        Ok(())
    }

    /// Load and validate `settings.json`, returning `None` if missing, unreadable, or malformed.
    pub fn load(&self) -> Option<AppSettings> {
        let bytes = std::fs::read(&self.path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Load saved settings or fall back cleanly to [`AppSettings::default`].
    pub fn load_or_default(&self) -> AppSettings {
        self.load().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direction_a_one_dark_tokens_match_specified_palette() {
        let spec = ThemeId::OneDark.spec();
        assert_eq!(spec.background, Hsla::from(rgb(DIRECTION_A_TERMINAL)));
        assert_eq!(spec.secondary, Hsla::from(rgb(DIRECTION_A_PANEL)));
        assert_eq!(spec.title_bar, Hsla::from(rgb(DIRECTION_A_BAR)));
        assert_eq!(spec.muted, Hsla::from(rgb(DIRECTION_A_ELEVATED)));
        assert_eq!(spec.border, Hsla::from(rgb(DIRECTION_A_BORDER)));
        assert_eq!(spec.primary, Hsla::from(rgb(DIRECTION_A_ACCENT)));
        assert_eq!(spec.foreground, Hsla::from(rgb(DIRECTION_A_TEXT)));
        assert_eq!(spec.muted_foreground, Hsla::from(rgb(DIRECTION_A_MUTED)));
        assert_eq!(
            spec.terminal_palette.background,
            Hsla::from(rgb(DIRECTION_A_TERMINAL))
        );
        assert_eq!(
            spec.terminal_palette.foreground,
            Hsla::from(rgb(DIRECTION_A_TEXT))
        );
        assert_eq!(RADIUS_INPUT, 6.0);
        assert_eq!(RADIUS_POPUP, 8.0);
        assert_eq!(RADIUS_MODAL, 10.0);
    }

    #[test]
    fn all_four_builtin_themes_have_distinct_palettes_and_modes() {
        let specs: Vec<AppThemeSpec> = ThemeId::ALL.iter().map(|id| id.spec()).collect();
        assert_eq!(specs.len(), 4);

        for (i, a) in specs.iter().enumerate() {
            for (j, b) in specs.iter().enumerate() {
                if i != j {
                    assert_ne!(
                        a.terminal_palette, b.terminal_palette,
                        "themes {:?} and {:?} must have distinct palettes",
                        a.id, b.id
                    );
                }
            }
        }

        let light = ThemeId::Light.spec();
        assert_eq!(light.mode, ThemeMode::Light);
        assert!(light.terminal_palette.background.l > 0.85);
        assert!(light.terminal_palette.foreground.l < 0.35);
        assert!(light.background.l > 0.85);
        assert!(light.foreground.l < 0.35);

        for dark_id in [ThemeId::Dark, ThemeId::Dracula, ThemeId::OneDark] {
            let dark = dark_id.spec();
            assert_eq!(dark.mode, ThemeMode::Dark);
            assert!(dark.terminal_palette.background.l < 0.30);
            assert!(dark.terminal_palette.foreground.l > 0.65);
        }

        assert_eq!(ThemeId::Dark.next(), ThemeId::Light);
        assert_eq!(ThemeId::Light.next(), ThemeId::Dracula);
        assert_eq!(ThemeId::Dracula.next(), ThemeId::OneDark);
        assert_eq!(ThemeId::OneDark.next(), ThemeId::Dark);
    }

    #[test]
    fn app_settings_store_round_trip_and_corrupted_fallback() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("nested/settings.json");
        let store = AppSettingsStore::at_path(&path);

        assert!(store.load().is_none());
        assert_eq!(store.load_or_default(), AppSettings::default());

        for theme in ThemeId::ALL {
            let settings = AppSettings {
                theme,
                sftp_follow_cwd: theme != ThemeId::Dark,
                autocomplete_enabled: theme != ThemeId::Light,
                keyword_highlighting_enabled: theme != ThemeId::Dracula,
                show_line_numbers: theme == ThemeId::OneDark,
                vault_auto_lock_secs: 600,
            };
            store.save(&settings).expect("save settings");
            assert_eq!(store.load(), Some(settings));
        }

        // Existing settings.json omitting new fields must deserialize with defaults.
        std::fs::write(&path, br#"{"theme":"dracula"}"#).expect("write legacy settings");
        assert_eq!(
            store.load(),
            Some(AppSettings {
                theme: ThemeId::Dracula,
                sftp_follow_cwd: true,
                autocomplete_enabled: true,
                keyword_highlighting_enabled: true,
                show_line_numbers: false,
                vault_auto_lock_secs: DEFAULT_VAULT_AUTO_LOCK_SECS,
            })
        );

        std::fs::write(&path, b"{ invalid json").expect("corrupt settings");
        assert!(store.load().is_none());
        assert_eq!(store.load_or_default(), AppSettings::default());
    }
}
