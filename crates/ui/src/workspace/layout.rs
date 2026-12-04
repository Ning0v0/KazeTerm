//! Serializable 5-region IDE dock layout descriptors and cross-platform persistence store.

use std::path::{Path, PathBuf};

use gpui_kit::{
    Axis,
    component::dock::{DockAreaState, DockPlacement, DockState, PanelInfo, PanelState},
    px,
};

/// Schema version stamped onto serialized `layout.json` files.
pub const WORKSPACE_LAYOUT_VERSION: usize = 1;

/// Identifier of the root [`gpui_kit::component::dock::DockArea`].
pub const DOCK_AREA_ID: &str = "kazeterm-workspace";

/// Default logical width of the collapsible Left Dock (`Sessions` / `SFTP`).
pub const DEFAULT_LEFT_DOCK_WIDTH: f32 = 260.0;

/// Default logical width of the collapsible Right Dock (`Outline` / `Quick Bar`).
pub const DEFAULT_RIGHT_DOCK_WIDTH: f32 = 260.0;

/// Default logical height of the collapsible Bottom Dock (`Sender` / `Transfers`).
pub const DEFAULT_BOTTOM_DOCK_HEIGHT: f32 = 200.0;

pub const PANEL_TERMINAL: &str = "kazeterm.terminal";
pub const PANEL_SESSIONS: &str = "kazeterm.sessions";
pub const PANEL_SFTP: &str = "kazeterm.sftp";
pub const PANEL_OUTLINE: &str = "kazeterm.outline";
pub const PANEL_QUICK_BAR: &str = "kazeterm.quick_bar";
pub const PANEL_SENDER: &str = "kazeterm.sender";
pub const PANEL_TRANSFERS: &str = "kazeterm.transfers";

const STACK_PANEL_NAME: &str = "StackPanel";
const TAB_PANEL_NAME: &str = "TabPanel";

/// Metadata describing one registered dockable panel type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelDescriptor {
    pub panel_name: &'static str,
    pub display_title: &'static str,
    pub default_placement: DockPlacement,
    pub closable_by_default: bool,
}

/// Complete registry metadata for all 7 workspace panels across all 5 IDE dock regions.
pub const ALL_PANEL_DESCRIPTORS: &[PanelDescriptor] = &[
    PanelDescriptor {
        panel_name: PANEL_TERMINAL,
        display_title: "Terminal",
        default_placement: DockPlacement::Center,
        closable_by_default: true,
    },
    PanelDescriptor {
        panel_name: PANEL_SESSIONS,
        display_title: "Sessions",
        default_placement: DockPlacement::Left,
        closable_by_default: false,
    },
    PanelDescriptor {
        panel_name: PANEL_SFTP,
        display_title: "SFTP",
        default_placement: DockPlacement::Left,
        closable_by_default: false,
    },
    PanelDescriptor {
        panel_name: PANEL_OUTLINE,
        display_title: "Outline",
        default_placement: DockPlacement::Right,
        closable_by_default: false,
    },
    PanelDescriptor {
        panel_name: PANEL_QUICK_BAR,
        display_title: "Quick Bar",
        default_placement: DockPlacement::Right,
        closable_by_default: false,
    },
    PanelDescriptor {
        panel_name: PANEL_SENDER,
        display_title: "Sender",
        default_placement: DockPlacement::Bottom,
        closable_by_default: false,
    },
    PanelDescriptor {
        panel_name: PANEL_TRANSFERS,
        display_title: "Transfers",
        default_placement: DockPlacement::Bottom,
        closable_by_default: false,
    },
];

/// Returns `true` if `name` identifies a known KazeTerm workspace panel or container node.
pub fn is_known_panel_name(name: &str) -> bool {
    name == STACK_PANEL_NAME
        || name == TAB_PANEL_NAME
        || ALL_PANEL_DESCRIPTORS
            .iter()
            .any(|desc| desc.panel_name == name)
}

fn tabs_state(children: Vec<PanelState>, active_index: usize) -> PanelState {
    PanelState {
        panel_name: TAB_PANEL_NAME.to_owned(),
        children,
        info: PanelInfo::tabs(active_index),
    }
}

fn leaf_panel_state(panel_name: &str, title: Option<&str>) -> PanelState {
    let info = match title {
        Some(title) => PanelInfo::panel(serde_json::json!({ "title": title })),
        None => PanelInfo::panel(serde_json::Value::Null),
    };
    PanelState {
        panel_name: panel_name.to_owned(),
        children: Vec::new(),
        info,
    }
}

/// Construct the default WindTerm-style 5-region IDE dock layout.
///
/// - Center: single live local terminal tab (`"Local Shell 1"`)
/// - Left: open (`260px`), tabbed `Sessions` + `SFTP`
/// - Right: collapsed (`260px`), tabbed `Outline` + `Quick Bar`
/// - Bottom: collapsed (`200px`), tabbed `Sender` + `Transfers`
pub fn default_dock_area_state() -> DockAreaState {
    let center = PanelState {
        panel_name: STACK_PANEL_NAME.to_owned(),
        children: vec![tabs_state(
            vec![leaf_panel_state(PANEL_TERMINAL, Some("Local Shell 1"))],
            0,
        )],
        info: PanelInfo::stack(vec![px(0.0)], Axis::Horizontal),
    };

    let left_dock = Some(DockState::new(
        tabs_state(
            vec![
                leaf_panel_state(PANEL_SESSIONS, None),
                leaf_panel_state(PANEL_SFTP, None),
            ],
            0,
        ),
        DockPlacement::Left,
        px(DEFAULT_LEFT_DOCK_WIDTH),
        true,
    ));

    let right_dock = Some(DockState::new(
        tabs_state(
            vec![
                leaf_panel_state(PANEL_OUTLINE, None),
                leaf_panel_state(PANEL_QUICK_BAR, None),
            ],
            0,
        ),
        DockPlacement::Right,
        px(DEFAULT_RIGHT_DOCK_WIDTH),
        false,
    ));

    let bottom_dock = Some(DockState::new(
        tabs_state(
            vec![
                leaf_panel_state(PANEL_SENDER, None),
                leaf_panel_state(PANEL_TRANSFERS, None),
            ],
            0,
        ),
        DockPlacement::Bottom,
        px(DEFAULT_BOTTOM_DOCK_HEIGHT),
        false,
    ));

    DockAreaState {
        version: Some(WORKSPACE_LAYOUT_VERSION),
        center,
        left_dock,
        right_dock,
        bottom_dock,
    }
}

/// Resolve the OS-specific KazeTerm configuration directory from explicit environment values.
pub fn resolve_config_dir_for(
    os: &str,
    home: Option<&str>,
    xdg_config_home: Option<&str>,
    appdata: Option<&str>,
    userprofile: Option<&str>,
) -> PathBuf {
    fn non_empty(opt: Option<&str>) -> Option<&str> {
        opt.map(str::trim).filter(|s| !s.is_empty())
    }

    match os {
        "macos" => {
            if let Some(home_dir) = non_empty(home) {
                PathBuf::from(home_dir)
                    .join("Library")
                    .join("Application Support")
                    .join("KazeTerm")
            } else {
                PathBuf::from(".kazeterm")
            }
        }
        "windows" => {
            if let Some(app_data) = non_empty(appdata) {
                PathBuf::from(app_data).join("KazeTerm")
            } else if let Some(profile) = non_empty(userprofile) {
                PathBuf::from(profile)
                    .join("AppData")
                    .join("Roaming")
                    .join("KazeTerm")
            } else {
                PathBuf::from(".kazeterm")
            }
        }
        _ => {
            if let Some(xdg) = non_empty(xdg_config_home) {
                PathBuf::from(xdg).join("kazeterm")
            } else if let Some(home_dir) = non_empty(home) {
                PathBuf::from(home_dir).join(".config").join("kazeterm")
            } else {
                PathBuf::from(".kazeterm")
            }
        }
    }
}

/// Resolve the host OS user configuration directory for KazeTerm.
pub fn default_config_dir() -> PathBuf {
    let home = std::env::var("HOME").ok();
    let xdg = std::env::var("XDG_CONFIG_HOME").ok();
    let appdata = std::env::var("APPDATA").ok();
    let userprofile = std::env::var("USERPROFILE").ok();
    resolve_config_dir_for(
        std::env::consts::OS,
        home.as_deref(),
        xdg.as_deref(),
        appdata.as_deref(),
        userprofile.as_deref(),
    )
}

/// Persistent JSON store for `layout.json` dock geometry and panel placement.
#[derive(Debug, Clone)]
pub struct WorkspaceLayoutStore {
    path: PathBuf,
}

impl WorkspaceLayoutStore {
    /// Store `layout.json` inside [`default_config_dir`].
    pub fn default_location() -> Self {
        Self::at_path(default_config_dir().join("layout.json"))
    }

    /// Store serialized layout at an explicit filesystem path (useful for deterministic tests).
    pub fn at_path(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Atomically serialize and write `state` to disk via a sibling temp file + rename.
    pub fn save(&self, state: &DockAreaState) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let bytes = serde_json::to_vec_pretty(state).map_err(std::io::Error::other)?;
        let file_name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("layout.json");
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

    /// Load and validate a persisted [`DockAreaState`], returning `None` if missing,
    /// unreadable, malformed, or schema-incompatible.
    pub fn load(&self) -> Option<DockAreaState> {
        let bytes = std::fs::read(&self.path).ok()?;
        let state: DockAreaState = serde_json::from_slice(&bytes).ok()?;
        if !validate_dock_area_state(&state) {
            return None;
        }
        Some(state)
    }

    /// Load the persisted layout or fall back cleanly to [`default_dock_area_state`].
    pub fn load_or_default(&self) -> DockAreaState {
        self.load().unwrap_or_else(default_dock_area_state)
    }

    /// Remove the persisted layout file if present.
    pub fn clear(&self) -> std::io::Result<()> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }
}

fn validate_dock_area_state(state: &DockAreaState) -> bool {
    if state.version != Some(WORKSPACE_LAYOUT_VERSION) {
        return false;
    }
    if state.center.panel_name.is_empty() || !validate_panel_state(&state.center) {
        return false;
    }
    for dock in [&state.left_dock, &state.right_dock, &state.bottom_dock]
        .into_iter()
        .flatten()
    {
        if dock.panel().panel_name.is_empty() || !validate_panel_state(dock.panel()) {
            return false;
        }
    }
    true
}

fn validate_panel_state(node: &PanelState) -> bool {
    if node.panel_name.is_empty() || !is_known_panel_name(&node.panel_name) {
        return false;
    }
    node.children.iter().all(validate_panel_state)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn collect_leaf_names(node: &PanelState, out: &mut Vec<String>) {
        if node.children.is_empty() {
            if node.panel_name != STACK_PANEL_NAME && node.panel_name != TAB_PANEL_NAME {
                out.push(node.panel_name.clone());
            }
        } else {
            for child in &node.children {
                collect_leaf_names(child, out);
            }
        }
    }

    #[test]
    fn config_dir_resolution_covers_macos_linux_and_windows() {
        assert_eq!(
            resolve_config_dir_for("macos", Some("/Users/alice"), None, None, None),
            PathBuf::from("/Users/alice/Library/Application Support/KazeTerm")
        );
        assert_eq!(
            resolve_config_dir_for(
                "linux",
                Some("/home/alice"),
                Some("/xdg/config"),
                None,
                None,
            ),
            PathBuf::from("/xdg/config/kazeterm")
        );
        assert_eq!(
            resolve_config_dir_for("linux", Some("/home/alice"), None, None, None),
            PathBuf::from("/home/alice/.config/kazeterm")
        );
        assert_eq!(
            resolve_config_dir_for(
                "windows",
                None,
                None,
                Some("C:\\Users\\alice\\AppData\\Roaming"),
                None,
            ),
            PathBuf::from("C:\\Users\\alice\\AppData\\Roaming").join("KazeTerm")
        );
        assert_eq!(
            resolve_config_dir_for("windows", None, None, Some("   "), Some("C:\\Users\\alice"),),
            PathBuf::from("C:\\Users\\alice")
                .join("AppData")
                .join("Roaming")
                .join("KazeTerm")
        );
    }

    #[test]
    fn layout_store_round_trip_saves_and_loads_five_regions() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = WorkspaceLayoutStore::at_path(dir.path().join("nested/layout.json"));
        let default_state = default_dock_area_state();

        store.save(&default_state).expect("save layout");
        assert!(store.path().exists());

        let loaded = store.load().expect("load saved layout");
        assert_eq!(loaded, default_state);

        let left = loaded.left_dock.as_ref().expect("left dock");
        assert!(left.open());
        assert_eq!(left.size(), px(DEFAULT_LEFT_DOCK_WIDTH));

        let right = loaded.right_dock.as_ref().expect("right dock");
        assert!(!right.open());
        assert_eq!(right.size(), px(DEFAULT_RIGHT_DOCK_WIDTH));

        let bottom = loaded.bottom_dock.as_ref().expect("bottom dock");
        assert!(!bottom.open());
        assert_eq!(bottom.size(), px(DEFAULT_BOTTOM_DOCK_HEIGHT));

        store.clear().expect("clear layout");
        assert!(!store.path().exists());
    }

    #[test]
    fn corrupted_missing_or_wrong_version_layout_falls_back_gracefully() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("layout.json");
        let store = WorkspaceLayoutStore::at_path(&path);

        // Missing file
        assert!(store.load().is_none());
        assert_eq!(store.load_or_default(), default_dock_area_state());

        // Corrupted JSON
        std::fs::write(&path, b"{ not valid json !!!").expect("write garbage");
        assert!(store.load().is_none());
        assert_eq!(store.load_or_default(), default_dock_area_state());

        // Wrong schema version
        let mut wrong_ver = default_dock_area_state();
        wrong_ver.version = Some(999);
        let raw = serde_json::to_vec(&wrong_ver).expect("serialize wrong version");
        std::fs::write(&path, raw).expect("write wrong version");
        assert!(store.load().is_none());
        assert_eq!(store.load_or_default(), default_dock_area_state());

        // Unknown panel name inside tree
        let mut bad_panel = default_dock_area_state();
        bad_panel.center = leaf_panel_state("kazeterm.unknown_panel", None);
        let raw_bad = serde_json::to_vec(&bad_panel).expect("serialize unknown panel");
        std::fs::write(&path, raw_bad).expect("write unknown panel");
        assert!(store.load().is_none());
    }

    #[test]
    fn panel_descriptors_cover_all_five_regions_with_unique_names() {
        let mut names = HashSet::new();
        let mut placements = HashSet::new();
        for desc in ALL_PANEL_DESCRIPTORS {
            assert!(!desc.panel_name.is_empty());
            assert!(
                names.insert(desc.panel_name),
                "duplicate panel_name {}",
                desc.panel_name
            );
            placements.insert(desc.default_placement);
        }

        assert!(placements.contains(&DockPlacement::Center));
        assert!(placements.contains(&DockPlacement::Left));
        assert!(placements.contains(&DockPlacement::Right));
        assert!(placements.contains(&DockPlacement::Bottom));

        let state = default_dock_area_state();
        let mut layout_leaves = Vec::new();
        collect_leaf_names(&state.center, &mut layout_leaves);
        for dock in [&state.left_dock, &state.right_dock, &state.bottom_dock]
            .into_iter()
            .flatten()
        {
            collect_leaf_names(dock.panel(), &mut layout_leaves);
        }

        for desc in ALL_PANEL_DESCRIPTORS {
            assert!(
                layout_leaves.iter().any(|n| n == desc.panel_name),
                "panel {} missing from default_dock_area_state",
                desc.panel_name
            );
        }
    }
}
