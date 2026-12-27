//! Global customizable keybindings, conflict detection, and `keybindings.json` persistence.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use gpui_kit::{Action, App, Global, KeyBinding, Keystroke, OperatingSystem};
use serde::{Deserialize, Serialize};

use crate::app::{NewWindow, Quit};
use crate::workspace::layout::default_config_dir;

/// Current serialized schema version for `keybindings.json`.
pub const KEYBINDINGS_SCHEMA_VERSION: usize = 1;

gpui_kit::actions!(
    kazeterm,
    [
        OpenCommandPalette,
        NewLocalTab,
        SplitRight,
        SplitDown,
        CloseActiveTab,
        ToggleLeftDock,
        ToggleRightDock,
        ToggleBottomDock,
        ResetLayout,
        CycleTabColor,
        CycleTheme,
        FocusSessionSearch,
        LockVault,
        OpenSettings,
        OpenKeybindings,
        ToggleShellHighlight,
    ]
);

/// Stable identifier for every built-in KazeTerm keyboard command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandId {
    OpenCommandPalette,
    NewLocalTab,
    SplitRight,
    SplitDown,
    CloseActiveTab,
    ToggleLeftDock,
    ToggleRightDock,
    ToggleBottomDock,
    ResetLayout,
    CycleTabColor,
    CycleTheme,
    FocusSessionSearch,
    LockVault,
    OpenSettings,
    OpenKeybindings,
    ToggleShellHighlight,
    NewWindow,
    Quit,
}

impl CommandId {
    /// Complete ordered list of workspace commands exposed in the Command Palette & Keybindings Editor.
    pub const ALL: [CommandId; 18] = [
        CommandId::OpenCommandPalette,
        CommandId::NewLocalTab,
        CommandId::SplitRight,
        CommandId::SplitDown,
        CommandId::CloseActiveTab,
        CommandId::ToggleLeftDock,
        CommandId::ToggleRightDock,
        CommandId::ToggleBottomDock,
        CommandId::ResetLayout,
        CommandId::CycleTabColor,
        CommandId::CycleTheme,
        CommandId::FocusSessionSearch,
        CommandId::LockVault,
        CommandId::OpenSettings,
        CommandId::OpenKeybindings,
        CommandId::ToggleShellHighlight,
        CommandId::NewWindow,
        CommandId::Quit,
    ];

    /// Human-readable action label shown in UI menus and Command Palette.
    pub const fn title(self) -> &'static str {
        match self {
            Self::OpenCommandPalette => "Command Palette",
            Self::NewLocalTab => "New Local Terminal Tab",
            Self::SplitRight => "Split Terminal Right",
            Self::SplitDown => "Split Terminal Down",
            Self::CloseActiveTab => "Close Active Terminal Tab",
            Self::ToggleLeftDock => "Toggle Left Dock (Sessions / SFTP)",
            Self::ToggleRightDock => "Toggle Right Dock (Outline / Quick Bar)",
            Self::ToggleBottomDock => "Toggle Bottom Dock (Sender / Transfers)",
            Self::ResetLayout => "Reset Dock Layout to Default",
            Self::CycleTabColor => "Cycle Active Tab Group Color",
            Self::CycleTheme => "Cycle Application Theme",
            Self::FocusSessionSearch => "Focus Session Manager Search",
            Self::LockVault => "Lock Encrypted Vault",
            Self::OpenSettings => "Preferences: Settings",
            Self::OpenKeybindings => "Preferences: Customize Keybindings",
            Self::ToggleShellHighlight => "Shell Highlight: Toggle Keyword Bar",
            Self::NewWindow => "New Window",
            Self::Quit => "Quit KazeTerm",
        }
    }

    /// Category badge shown beside the command inside the Command Palette.
    pub const fn category(self) -> &'static str {
        match self {
            Self::OpenCommandPalette
            | Self::OpenSettings
            | Self::OpenKeybindings
            | Self::NewWindow
            | Self::Quit => "Workspace",
            Self::NewLocalTab | Self::SplitRight | Self::SplitDown | Self::CloseActiveTab => "Tab",
            Self::ToggleLeftDock
            | Self::ToggleRightDock
            | Self::ToggleBottomDock
            | Self::ResetLayout
            | Self::FocusSessionSearch
            | Self::ToggleShellHighlight => "View",
            Self::CycleTabColor | Self::CycleTheme => "Theme",
            Self::LockVault => "Vault",
        }
    }

    /// Built-in default keystroke sequence(s) for macOS (`is_macos == true`) or Windows/Linux.
    pub const fn default_keystrokes_for_os(self, is_macos: bool) -> &'static [&'static str] {
        if is_macos {
            match self {
                Self::OpenCommandPalette => &["cmd-shift-p", "cmd-k"],
                Self::NewLocalTab => &["cmd-t"],
                Self::SplitRight => &["cmd-d"],
                Self::SplitDown => &["cmd-shift-d"],
                Self::CloseActiveTab => &["cmd-w"],
                Self::ToggleLeftDock => &["cmd-b"],
                Self::ToggleRightDock => &["cmd-alt-b"],
                Self::ToggleBottomDock => &["cmd-j"],
                Self::ResetLayout => &["cmd-shift-r"],
                Self::CycleTabColor => &["cmd-shift-g"],
                Self::CycleTheme => &["cmd-shift-l"],
                Self::FocusSessionSearch => &["cmd-shift-f"],
                Self::LockVault => &["cmd-alt-l"],
                Self::OpenSettings => &["cmd-,"],
                Self::OpenKeybindings => &["cmd-alt-k"],
                Self::ToggleShellHighlight => &["cmd-shift-h"],
                Self::NewWindow => &["cmd-n"],
                Self::Quit => &["cmd-q"],
            }
        } else {
            match self {
                Self::OpenCommandPalette => &["ctrl-shift-p", "ctrl-k"],
                Self::NewLocalTab => &["ctrl-shift-t"],
                Self::SplitRight => &["ctrl-shift-d"],
                Self::SplitDown => &["ctrl-shift-e"],
                Self::CloseActiveTab => &["ctrl-shift-w"],
                Self::ToggleLeftDock => &["ctrl-b"],
                Self::ToggleRightDock => &["ctrl-alt-b"],
                Self::ToggleBottomDock => &["ctrl-j"],
                Self::ResetLayout => &["ctrl-alt-r"],
                Self::CycleTabColor => &["ctrl-shift-g"],
                Self::CycleTheme => &["ctrl-shift-l"],
                Self::FocusSessionSearch => &["ctrl-shift-f"],
                Self::LockVault => &["ctrl-alt-l"],
                Self::OpenSettings => &["ctrl-,"],
                Self::OpenKeybindings => &["ctrl-alt-k"],
                Self::ToggleShellHighlight => &["ctrl-shift-h"],
                Self::NewWindow => &["ctrl-shift-n"],
                Self::Quit => &["ctrl-q"],
            }
        }
    }

    /// Construct the boxed GPUI [`Action`] corresponding to `self`.
    pub fn to_boxed_action(self) -> Box<dyn Action> {
        match self {
            Self::OpenCommandPalette => Box::new(OpenCommandPalette),
            Self::NewLocalTab => Box::new(NewLocalTab),
            Self::SplitRight => Box::new(SplitRight),
            Self::SplitDown => Box::new(SplitDown),
            Self::CloseActiveTab => Box::new(CloseActiveTab),
            Self::ToggleLeftDock => Box::new(ToggleLeftDock),
            Self::ToggleRightDock => Box::new(ToggleRightDock),
            Self::ToggleBottomDock => Box::new(ToggleBottomDock),
            Self::ResetLayout => Box::new(ResetLayout),
            Self::CycleTabColor => Box::new(CycleTabColor),
            Self::CycleTheme => Box::new(CycleTheme),
            Self::FocusSessionSearch => Box::new(FocusSessionSearch),
            Self::LockVault => Box::new(LockVault),
            Self::OpenSettings => Box::new(OpenSettings),
            Self::OpenKeybindings => Box::new(OpenKeybindings),
            Self::ToggleShellHighlight => Box::new(ToggleShellHighlight),
            Self::NewWindow => Box::new(NewWindow),
            Self::Quit => Box::new(Quit),
        }
    }
}

/// Errors produced when validating, parsing, or loading customizable keybindings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeybindingError {
    EmptyKeystroke,
    InvalidKeystroke { keystroke: String, detail: String },
    UnsupportedVersion(usize),
    InvalidJson(String),
    Io(String),
}

impl fmt::Display for KeybindingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyKeystroke => f.write_str("Keystroke binding cannot be empty"),
            Self::InvalidKeystroke { keystroke, detail } => {
                write!(f, "Invalid keystroke '{keystroke}': {detail}")
            }
            Self::UnsupportedVersion(ver) => {
                write!(f, "Unsupported keybindings schema version {ver}")
            }
            Self::InvalidJson(msg) => write!(f, "Invalid keybindings JSON: {msg}"),
            Self::Io(msg) => write!(f, "Keybindings I/O error: {msg}"),
        }
    }
}

impl std::error::Error for KeybindingError {}

/// Conflict entry describing two or more commands bound to the same effective key chord.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeybindingConflict {
    pub keystroke: String,
    pub commands: Vec<CommandId>,
}

/// Host operating system tag passed into `Keystroke::parse_with_os`.
pub const fn host_operating_system() -> OperatingSystem {
    #[cfg(target_os = "macos")]
    {
        OperatingSystem::Mac
    }
    #[cfg(target_os = "windows")]
    {
        OperatingSystem::Windows
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        OperatingSystem::Linux
    }
}

const fn is_host_macos() -> bool {
    cfg!(target_os = "macos")
}

/// Validate and normalize a single GPUI keystroke / multi-stroke chord string (e.g. `"cmd-shift-p"`).
pub fn validate_keystroke(input: &str) -> Result<String, KeybindingError> {
    validate_keystroke_for_os(input, host_operating_system())
}

fn validate_keystroke_for_os(input: &str, os: OperatingSystem) -> Result<String, KeybindingError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(KeybindingError::EmptyKeystroke);
    }

    let mut normalized_parts = Vec::new();
    for part in trimmed.split_whitespace() {
        let parsed = Keystroke::parse_with_os(part, os).map_err(|err| {
            KeybindingError::InvalidKeystroke {
                keystroke: part.to_owned(),
                detail: err.to_string(),
            }
        })?;
        if parsed.key.is_empty() {
            return Err(KeybindingError::InvalidKeystroke {
                keystroke: part.to_owned(),
                detail: "missing base key".to_owned(),
            });
        }
        normalized_parts.push(part.to_ascii_lowercase());
    }

    Ok(normalized_parts.join(" "))
}

fn canonical_chord_signature(chord: &str, os: OperatingSystem) -> Option<String> {
    let mut parts = Vec::new();
    for token in chord.split_whitespace() {
        let ks = Keystroke::parse_with_os(token, os).ok()?;
        let m = ks.modifiers;
        parts.push(format!(
            "{}{}{}{}{}:{}",
            u8::from(m.control),
            u8::from(m.alt),
            u8::from(m.shift),
            u8::from(m.platform),
            u8::from(m.function),
            ks.key.to_ascii_lowercase()
        ));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Format a GPUI keystroke string (`"cmd-shift-p"`) for human-friendly UI hints.
pub fn format_shortcut_display(keystroke: &str) -> String {
    format_shortcut_display_for_os(keystroke, host_operating_system())
}

fn format_shortcut_display_for_os(keystroke: &str, os: OperatingSystem) -> String {
    let is_mac = os == OperatingSystem::Mac;
    let mut out = Vec::new();
    for token in keystroke.split_whitespace() {
        let Ok(ks) = Keystroke::parse_with_os(token, os) else {
            out.push(token.to_owned());
            continue;
        };
        let key_upper = match ks.key.as_str() {
            "escape" => "Esc".to_owned(),
            "enter" => "Enter".to_owned(),
            "backspace" => "Backspace".to_owned(),
            "space" => "Space".to_owned(),
            "up" => "Up".to_owned(),
            "down" => "Down".to_owned(),
            "left" => "Left".to_owned(),
            "right" => "Right".to_owned(),
            other if other.len() == 1 => other.to_ascii_uppercase(),
            other => other.to_owned(),
        };

        if is_mac {
            let mut s = String::new();
            if ks.modifiers.control {
                s.push('⌃');
            }
            if ks.modifiers.alt {
                s.push('⌥');
            }
            if ks.modifiers.shift {
                s.push('⇧');
            }
            if ks.modifiers.platform {
                s.push('⌘');
            }
            if ks.modifiers.function {
                s.push_str("Fn+");
            }
            s.push_str(&key_upper);
            out.push(s);
        } else {
            let mut parts = Vec::new();
            if ks.modifiers.control {
                parts.push("Ctrl".to_owned());
            }
            if ks.modifiers.alt {
                parts.push("Alt".to_owned());
            }
            if ks.modifiers.shift {
                parts.push("Shift".to_owned());
            }
            if ks.modifiers.platform {
                parts.push("Super".to_owned());
            }
            if ks.modifiers.function {
                parts.push("Fn".to_owned());
            }
            parts.push(key_upper);
            out.push(parts.join("+"));
        }
    }
    if out.is_empty() {
        keystroke.trim().to_owned()
    } else {
        out.join(" ")
    }
}

/// Complete serializable set of customizable workspace keybindings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeybindingConfig {
    pub version: usize,
    pub bindings: BTreeMap<CommandId, Vec<String>>,
}

impl Default for KeybindingConfig {
    fn default() -> Self {
        Self::default_for_host()
    }
}

impl KeybindingConfig {
    /// Construct OS-specific default bindings (`is_macos == true` uses `cmd-*`, others `ctrl-*`).
    pub fn defaults_for_os(is_macos: bool) -> Self {
        let mut bindings = BTreeMap::new();
        for cmd in CommandId::ALL {
            bindings.insert(
                cmd,
                cmd.default_keystrokes_for_os(is_macos)
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect(),
            );
        }
        Self {
            version: KEYBINDINGS_SCHEMA_VERSION,
            bindings,
        }
    }

    /// Construct default bindings matching the current host OS.
    pub fn default_for_host() -> Self {
        Self::defaults_for_os(is_host_macos())
    }

    /// Return all configured keystroke chords for `cmd`.
    pub fn bindings_for(&self, cmd: CommandId) -> &[String] {
        self.bindings.get(&cmd).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Return the primary raw keystroke string for `cmd`, if any.
    pub fn primary_binding(&self, cmd: CommandId) -> Option<&str> {
        self.bindings_for(cmd).first().map(String::as_str)
    }

    /// Format a display shortcut hint (`⌘⇧P` / `Ctrl+Shift+P`) for `cmd`.
    pub fn display_shortcut(&self, cmd: CommandId) -> String {
        self.primary_binding(cmd)
            .map(format_shortcut_display)
            .unwrap_or_default()
    }

    /// Replace the keystroke(s) assigned to `cmd`. Multiple shortcuts may be comma-separated.
    pub fn set_binding(
        &mut self,
        cmd: CommandId,
        keystrokes_input: &str,
    ) -> Result<(), KeybindingError> {
        let mut validated = Vec::new();
        for raw_chord in keystrokes_input.split(',') {
            let trimmed = raw_chord.trim();
            if trimmed.is_empty() {
                continue;
            }
            validated.push(validate_keystroke(trimmed)?);
        }
        if validated.is_empty() {
            return Err(KeybindingError::EmptyKeystroke);
        }
        self.bindings.insert(cmd, validated);
        Ok(())
    }

    /// Restore all commands to the current host OS defaults.
    pub fn reset_defaults(&mut self) {
        *self = Self::default_for_host();
    }

    /// Identify any key chords mapped to two or more distinct [`CommandId`]s.
    pub fn detect_conflicts(&self) -> Vec<KeybindingConflict> {
        self.detect_conflicts_for_os(host_operating_system())
    }

    fn detect_conflicts_for_os(&self, os: OperatingSystem) -> Vec<KeybindingConflict> {
        let mut by_signature: BTreeMap<String, (String, Vec<CommandId>)> = BTreeMap::new();
        for (&cmd, chords) in &self.bindings {
            for chord in chords {
                let Some(sig) = canonical_chord_signature(chord, os) else {
                    continue;
                };
                let entry = by_signature
                    .entry(sig)
                    .or_insert_with(|| (chord.clone(), Vec::new()));
                if !entry.1.contains(&cmd) {
                    entry.1.push(cmd);
                }
            }
        }

        by_signature
            .into_values()
            .filter(|(_, cmds)| cmds.len() > 1)
            .map(|(keystroke, mut commands)| {
                commands.sort();
                KeybindingConflict {
                    keystroke,
                    commands,
                }
            })
            .collect()
    }

    /// Serialize to pretty JSON suitable for clipboard export or backup.
    pub fn export_json(&self) -> Result<String, KeybindingError> {
        serde_json::to_string_pretty(self)
            .map_err(|err| KeybindingError::InvalidJson(err.to_string()))
    }

    /// Parse and validate imported keybindings JSON, backfilling any newly added commands.
    pub fn import_json(raw: &str) -> Result<Self, KeybindingError> {
        let parsed: KeybindingConfig = serde_json::from_str(raw)
            .map_err(|err| KeybindingError::InvalidJson(err.to_string()))?;
        if parsed.version != KEYBINDINGS_SCHEMA_VERSION {
            return Err(KeybindingError::UnsupportedVersion(parsed.version));
        }

        let os = host_operating_system();
        let mut normalized = BTreeMap::new();
        for (cmd, chords) in &parsed.bindings {
            if chords.is_empty() {
                return Err(KeybindingError::EmptyKeystroke);
            }
            let mut valid_chords = Vec::with_capacity(chords.len());
            for chord in chords {
                valid_chords.push(validate_keystroke_for_os(chord, os)?);
            }
            normalized.insert(*cmd, valid_chords);
        }

        // Backfill any command missing from an older or partial export.
        let defaults = Self::default_for_host();
        for cmd in CommandId::ALL {
            normalized
                .entry(cmd)
                .or_insert_with(|| defaults.bindings_for(cmd).to_vec());
        }

        Ok(Self {
            version: KEYBINDINGS_SCHEMA_VERSION,
            bindings: normalized,
        })
    }
}

/// Persistent atomic JSON store for `keybindings.json`.
#[derive(Debug, Clone)]
pub struct KeybindingStore {
    path: PathBuf,
}

impl KeybindingStore {
    /// Store `keybindings.json` inside [`default_config_dir`].
    pub fn default_location() -> Self {
        Self::at_path(default_config_dir().join("keybindings.json"))
    }

    /// Store `keybindings.json` at an explicit path (ideal for deterministic unit tests).
    pub fn at_path(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Atomically serialize `config` to disk via temporary file + rename.
    pub fn save(&self, config: &KeybindingConfig) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec_pretty(config).map_err(std::io::Error::other)?;
        let tmp_path = self.path.with_extension("json.tmp");
        std::fs::write(&tmp_path, json)?;
        std::fs::rename(&tmp_path, &self.path)?;
        Ok(())
    }

    /// Load and validate `keybindings.json`, returning a typed [`KeybindingError`] on failure.
    pub fn load(&self) -> Result<KeybindingConfig, KeybindingError> {
        let raw = std::fs::read_to_string(&self.path)
            .map_err(|err| KeybindingError::Io(err.to_string()))?;
        KeybindingConfig::import_json(&raw)
    }

    /// Load `keybindings.json`, gracefully falling back to host defaults if missing or invalid.
    pub fn load_or_default(&self) -> KeybindingConfig {
        self.load().unwrap_or_default()
    }

    /// Reset `keybindings.json` on disk back to host OS defaults.
    pub fn reset_defaults(&self) -> std::io::Result<KeybindingConfig> {
        let defaults = KeybindingConfig::default_for_host();
        self.save(&defaults)?;
        Ok(defaults)
    }
}

/// GPUI global exposing active workspace keybindings to TitleBar and overlays.
#[derive(Clone)]
pub struct ActiveKeybindings {
    pub config: KeybindingConfig,
}

impl Global for ActiveKeybindings {}

/// Read the active keybindings from GPUI globals, falling back to host defaults.
pub fn active_keybindings(cx: &App) -> KeybindingConfig {
    cx.try_global::<ActiveKeybindings>()
        .map(|g| g.config.clone())
        .unwrap_or_default()
}

/// Return the formatted display shortcut hint for `command` using [`ActiveKeybindings`].
pub fn display_shortcut(command: CommandId, cx: &App) -> String {
    active_keybindings(cx).display_shortcut(command)
}

/// Replace all `kazeterm::*` bindings on `cx` with `config` while preserving all
/// framework (`gpui-component` input/editor) bindings, and update [`ActiveKeybindings`].
pub fn bind_workspace_keys(config: &KeybindingConfig, cx: &mut App) {
    let preserved: Vec<KeyBinding> = {
        let keymap = cx.key_bindings();
        let borrowed = keymap.borrow();
        borrowed
            .bindings()
            .filter(|binding| !binding.action().name().starts_with("kazeterm::"))
            .cloned()
            .collect()
    };

    let mut kazeterm_bindings = Vec::new();
    for (&cmd, chords) in &config.bindings {
        for chord in chords {
            if let Ok(binding) =
                KeyBinding::load(chord, cmd.to_boxed_action(), None, false, None, cx)
            {
                kazeterm_bindings.push(binding);
            }
        }
    }

    cx.clear_key_bindings();
    cx.bind_keys(preserved.into_iter().chain(kazeterm_bindings));
    cx.set_global(ActiveKeybindings {
        config: config.clone(),
    });
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn os_defaults_are_valid_and_conflict_free() {
        for is_macos in [true, false] {
            let os = if is_macos {
                OperatingSystem::Mac
            } else {
                OperatingSystem::Linux
            };
            let cfg = KeybindingConfig::defaults_for_os(is_macos);
            assert_eq!(cfg.version, KEYBINDINGS_SCHEMA_VERSION);
            for cmd in CommandId::ALL {
                let chords = cfg.bindings_for(cmd);
                assert!(!chords.is_empty(), "command {cmd:?} missing default chord");
                for chord in chords {
                    validate_keystroke_for_os(chord, os)
                        .unwrap_or_else(|e| panic!("default chord {chord} failed: {e}"));
                }
            }
            assert!(
                cfg.detect_conflicts_for_os(os).is_empty(),
                "default keymap for macos={is_macos} has conflicts: {:?}",
                cfg.detect_conflicts_for_os(os)
            );
        }
    }

    #[test]
    fn store_save_load_round_trip_and_corrupted_fallback() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("keybindings.json");
        let store = KeybindingStore::at_path(&path);

        // Missing file falls back cleanly without writing disk
        let initial = store.load_or_default();
        assert_eq!(initial, KeybindingConfig::default_for_host());
        assert!(!path.exists());

        let mut custom = initial.clone();
        let custom_chord = if is_host_macos() {
            "cmd-alt-n"
        } else {
            "ctrl-alt-n"
        };
        custom
            .set_binding(CommandId::NewLocalTab, custom_chord)
            .expect("valid custom binding");
        store.save(&custom).expect("save custom");

        let loaded = store.load().expect("load saved");
        assert_eq!(loaded, custom);
        assert_eq!(
            loaded.primary_binding(CommandId::NewLocalTab),
            Some(custom_chord)
        );

        // Corrupted JSON falls back cleanly
        std::fs::write(&path, "{not valid json!!!").expect("corrupt file");
        assert!(store.load().is_err());
        assert_eq!(
            store.load_or_default(),
            KeybindingConfig::default_for_host()
        );
    }

    #[test]
    fn export_import_json_round_trip_and_invalid_keystroke_rejection() {
        let mut cfg = KeybindingConfig::default_for_host();
        let custom = if is_host_macos() {
            "cmd-shift-p, cmd-p"
        } else {
            "ctrl-shift-p, ctrl-p"
        };
        cfg.set_binding(CommandId::OpenCommandPalette, custom)
            .expect("set multi chord");

        let json = cfg.export_json().expect("export json");
        let imported = KeybindingConfig::import_json(&json).expect("import json");
        assert_eq!(imported, cfg);

        // Empty binding rejected
        let err = cfg
            .set_binding(CommandId::Quit, "   ")
            .expect_err("empty must fail");
        assert_eq!(err, KeybindingError::EmptyKeystroke);

        // Invalid modifier rejected
        let err = cfg
            .set_binding(CommandId::Quit, "bogusmod-q")
            .expect_err("invalid modifier must fail");
        assert!(matches!(err, KeybindingError::InvalidKeystroke { .. }));

        // Unsupported version rejected in import_json
        let bad_ver = serde_json::json!({
            "version": 999,
            "bindings": {}
        })
        .to_string();
        assert_eq!(
            KeybindingConfig::import_json(&bad_ver),
            Err(KeybindingError::UnsupportedVersion(999))
        );
    }

    #[test]
    fn detect_conflicts_identifies_duplicate_and_reordered_modifier_bindings() {
        let mut cfg = KeybindingConfig::default_for_host();
        cfg.bindings.insert(
            CommandId::OpenCommandPalette,
            vec!["cmd-shift-p".to_owned()],
        );
        // Same modifiers in reversed order must still be caught as a conflict!
        cfg.bindings
            .insert(CommandId::NewLocalTab, vec!["shift-cmd-p".to_owned()]);

        let conflicts = cfg.detect_conflicts_for_os(OperatingSystem::Mac);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(
            conflicts[0].commands,
            vec![CommandId::OpenCommandPalette, CommandId::NewLocalTab]
        );
    }
}
