//! Fuzzy-matched Command Palette and live Keybindings Editor modal overlay.

use std::collections::HashSet;

use core_types::{ProtocolKind, SessionId, SessionProfile};
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
        switch::Switch,
    },
    div, px,
};

use crate::keybindings::{
    CommandId, KeybindingConfig, KeybindingStore, active_keybindings, bind_workspace_keys,
    format_shortcut_display,
};
use crate::theme::{TerminalDisplaySettings, ThemeId, active_theme_id};
use crate::workspace::WorkspaceView;

/// Fast pure-Rust fuzzy matcher rewarding exact, prefix, word-boundary, and sequential runs.
///
/// Empty or whitespace-only queries match any text with score `0`. Multi-word queries require
/// every whitespace-delimited token to match inside `text`.
pub fn fuzzy_match_score(query: &str, text: &str) -> Option<i64> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Some(0);
    }

    let text_chars: Vec<char> = text.chars().map(|c| c.to_ascii_lowercase()).collect();
    if text_chars.is_empty() {
        return None;
    }
    let text_lower: String = text_chars.iter().collect();

    let mut total_score: i64 = 0;
    for token in trimmed.split_whitespace() {
        let token_chars: Vec<char> = token.chars().map(|c| c.to_ascii_lowercase()).collect();
        let token_lower: String = token_chars.iter().collect();
        let token_score = score_single_token(&token_chars, &token_lower, &text_chars, &text_lower)?;
        total_score += token_score;
    }

    Some(total_score)
}

fn is_word_boundary(prev: Option<char>) -> bool {
    match prev {
        None => true,
        Some(c) => matches!(c, ' ' | '-' | '_' | '/' | ':' | '.' | '@' | '>' | '('),
    }
}

fn score_single_token(
    token_chars: &[char],
    token_lower: &str,
    text_chars: &[char],
    text_lower: &str,
) -> Option<i64> {
    if token_chars.is_empty() {
        return Some(0);
    }

    let mut ti = 0usize;
    let mut consecutive_run = 0i64;
    let mut last_match_idx: Option<usize> = None;
    let mut score: i64 = 0;

    for (idx, &ch) in text_chars.iter().enumerate() {
        if ti < token_chars.len() && ch == token_chars[ti] {
            let prev_char = idx.checked_sub(1).map(|p| text_chars[p]);
            let consecutive = last_match_idx.is_some_and(|prev| prev + 1 == idx);
            if consecutive {
                consecutive_run += 1;
                score += 30 * consecutive_run;
            } else {
                consecutive_run = 1;
                score += 12;
                if let Some(prev) = last_match_idx {
                    let gap = (idx - prev - 1) as i64;
                    score -= gap.min(10) * 2;
                }
            }
            if is_word_boundary(prev_char) {
                score += 45;
            }
            if idx == 0 {
                score += 35;
            }
            last_match_idx = Some(idx);
            ti += 1;
        }
    }

    if ti != token_chars.len() {
        return None;
    }

    if text_lower == token_lower {
        score += 1000;
    } else if text_lower.starts_with(token_lower) {
        score += 400;
    } else if text_lower.contains(token_lower) {
        score += 180;
    }

    score -= text_chars.len() as i64;
    Some(score)
}

/// Supported external configuration importers surfaced in UI & Command Palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportSource {
    OpenSsh,
    Putty,
    Xshell,
}

impl ImportSource {
    pub const ALL: [ImportSource; 3] = [
        ImportSource::OpenSsh,
        ImportSource::Putty,
        ImportSource::Xshell,
    ];

    pub const fn title(self) -> &'static str {
        match self {
            Self::OpenSsh => "Import: OpenSSH Config",
            Self::Putty => "Import: PuTTY Sessions (.reg)",
            Self::Xshell => "Import: Xshell Sessions (.xsh / folder)",
        }
    }

    pub const fn subtitle(self) -> &'static str {
        match self {
            Self::OpenSsh => "Parse ~/.ssh/config into encrypted VaultStore",
            Self::Putty => "Import Windows Registry .reg PuTTY export",
            Self::Xshell => "Import Xshell .xsh files or session folders",
        }
    }
}

/// Session transcript recording actions surfaced in the Command Palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingAction {
    StartAsciinema,
    StartPlainText,
    Stop,
}

impl RecordingAction {
    pub const ALL: [Self; 3] = [Self::StartAsciinema, Self::StartPlainText, Self::Stop];

    pub const fn title(self) -> &'static str {
        match self {
            Self::StartAsciinema => "Start Recording (Asciinema .cast)",
            Self::StartPlainText => "Start Recording (Plain Text)",
            Self::Stop => "Stop Recording",
        }
    }

    pub const fn subtitle(self) -> &'static str {
        match self {
            Self::StartAsciinema => {
                "Record active session output and resizes in asciinema v2 format"
            }
            Self::StartPlainText => "Record ANSI-stripped plain text log for active session",
            Self::Stop => "Flush and finish active session recording",
        }
    }
}

/// Action discriminant for entries surfaced inside [`CommandPaletteOverlay`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteEntryKind {
    Command(CommandId),
    Theme(ThemeId),
    Import(ImportSource),
    Recording(RecordingAction),
    OpenTab {
        session_id: SessionId,
        title: String,
    },
    SavedSession {
        session_id: SessionId,
        protocol: ProtocolKind,
    },
}

/// Unified searchable item presented inside the Command Palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteEntry {
    pub kind: PaletteEntryKind,
    pub category: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub shortcut: Option<String>,
    pub search_haystack: String,
}

/// Build palette items for every [`CommandId`] and all 4 built-in [`ThemeId`] switchers.
pub fn build_command_and_theme_entries(config: &KeybindingConfig) -> Vec<PaletteEntry> {
    let mut entries = Vec::with_capacity(CommandId::ALL.len() + ThemeId::ALL.len());

    for cmd in CommandId::ALL {
        let shortcut = {
            let formatted = config.display_shortcut(cmd);
            (!formatted.is_empty()).then_some(formatted)
        };
        let raw_chord = config.primary_binding(cmd).unwrap_or_default();
        let category = cmd.category().to_owned();
        let title = cmd.title().to_owned();
        let search_haystack = format!("{category} {title} {raw_chord}");

        entries.push(PaletteEntry {
            kind: PaletteEntryKind::Command(cmd),
            category,
            title,
            subtitle: None,
            shortcut,
            search_haystack,
        });
    }

    for theme_id in ThemeId::ALL {
        let label = theme_id.label();
        let title = format!("Theme: {label}");
        entries.push(PaletteEntry {
            kind: PaletteEntryKind::Theme(theme_id),
            category: "Theme".to_owned(),
            title: title.clone(),
            subtitle: Some("Switch UI & Terminal Color Scheme".to_owned()),
            shortcut: None,
            search_haystack: format!("Theme Switch Color Scheme {label}"),
        });
    }

    for source in ImportSource::ALL {
        let title = source.title().to_owned();
        let subtitle = source.subtitle().to_owned();
        entries.push(PaletteEntry {
            kind: PaletteEntryKind::Import(source),
            category: "Import".to_owned(),
            title: title.clone(),
            subtitle: Some(subtitle.clone()),
            shortcut: None,
            search_haystack: format!("Import {title} {subtitle}"),
        });
    }

    for rec_action in RecordingAction::ALL {
        let title = rec_action.title().to_owned();
        let subtitle = rec_action.subtitle().to_owned();
        entries.push(PaletteEntry {
            kind: PaletteEntryKind::Recording(rec_action),
            category: "Recording".to_owned(),
            title: title.clone(),
            subtitle: Some(subtitle.clone()),
            shortcut: None,
            search_haystack: format!("Recording REC cast log {title} {subtitle}"),
        });
    }

    entries
}

/// Build palette items for switching focus directly to open center terminal tabs.
pub fn build_open_tab_entries(tabs: &[(SessionId, String)]) -> Vec<PaletteEntry> {
    tabs.iter()
        .map(|(session_id, title)| PaletteEntry {
            kind: PaletteEntryKind::OpenTab {
                session_id: *session_id,
                title: title.clone(),
            },
            category: "Open Tab".to_owned(),
            title: format!("Switch to Tab: {title}"),
            subtitle: Some("Focus active terminal tab".to_owned()),
            shortcut: None,
            search_haystack: format!("Open Tab Switch Focus {title}"),
        })
        .collect()
}

/// Build palette items for quick-launching saved vault sessions.
pub fn build_session_entries(sessions: &[SessionProfile]) -> Vec<PaletteEntry> {
    sessions
        .iter()
        .map(|profile| {
            let proto = match profile.protocol {
                ProtocolKind::Ssh => "SSH",
                ProtocolKind::LocalPty => "LOCAL",
                ProtocolKind::Serial => "SER",
                ProtocolKind::Telnet => "TEL",
            };
            let folder = if profile.folder.is_empty() {
                String::new()
            } else {
                format!("[{}] ", profile.folder.join("/"))
            };
            let target = match profile.protocol {
                ProtocolKind::LocalPty => "Local PTY".to_owned(),
                ProtocolKind::Serial => {
                    let cfg = profile.effective_serial_config();
                    if cfg.port_name.trim().is_empty() {
                        cfg.summary()
                    } else {
                        format!("{} · {}", cfg.port_name, cfg.summary())
                    }
                }
                ProtocolKind::Telnet => {
                    let cfg = profile.effective_telnet_config();
                    if cfg.port != core_types::DEFAULT_TELNET_PORT {
                        format!("{}:{}", cfg.host, cfg.port)
                    } else {
                        cfg.host
                    }
                }
                ProtocolKind::Ssh => {
                    let user = profile
                        .username
                        .as_deref()
                        .filter(|u| !u.is_empty())
                        .map(|u| format!("{u}@"))
                        .unwrap_or_default();
                    if profile.port > 0 && profile.port != 22 {
                        format!("{user}{}:{}", profile.host, profile.port)
                    } else {
                        format!("{user}{}", profile.host)
                    }
                }
            };
            let tags = profile.tags.join(" ");
            PaletteEntry {
                kind: PaletteEntryKind::SavedSession {
                    session_id: profile.id,
                    protocol: profile.protocol,
                },
                category: format!("Session · {proto}"),
                title: profile.name.clone(),
                subtitle: Some(format!("{folder}{target}")),
                shortcut: None,
                search_haystack: format!(
                    "Session {proto} {} {folder} {target} {tags}",
                    profile.name
                ),
            }
        })
        .collect()
}

/// Filter and rank `entries` by descending fuzzy relevance against `query`.
///
/// When `query` is empty, preserves the input's natural section order without filtering.
pub fn rank_palette_entries(entries: &[PaletteEntry], query: &str) -> Vec<PaletteEntry> {
    if query.trim().is_empty() {
        return entries.to_vec();
    }

    let mut scored: Vec<(i64, usize, &PaletteEntry)> = entries
        .iter()
        .enumerate()
        .filter_map(|(idx, entry)| {
            let haystack_score = fuzzy_match_score(query, &entry.search_haystack)?;
            let title_bonus = fuzzy_match_score(query, &entry.title).unwrap_or(0) * 2;
            Some((haystack_score + title_bonus, idx, entry))
        })
        .collect();

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored
        .into_iter()
        .map(|(_, _, entry)| entry.clone())
        .collect()
}

/// Active mode of [`CommandPaletteOverlay`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteMode {
    CommandSearch,
    Settings,
    KeybindingsEditor,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EditorBannerKind {
    Info,
    Error,
}

struct KeybindingRowEdit {
    command: CommandId,
    input: Entity<InputState>,
    error: Option<String>,
    _sub: Subscription,
}

/// Modal overlay hosting both fuzzy command/session launch and live keybinding customization.
pub struct CommandPaletteOverlay {
    mode: PaletteMode,
    focus_handle: FocusHandle,
    workspace: WeakEntity<WorkspaceView>,
    keybinding_store: KeybindingStore,
    search_input: Entity<InputState>,
    all_entries: Vec<PaletteEntry>,
    filtered_entries: Vec<PaletteEntry>,
    selected_index: usize,
    row_edit: Option<KeybindingRowEdit>,
    editor_banner: Option<(EditorBannerKind, String)>,
    _subscriptions: Vec<Subscription>,
}

impl CommandPaletteOverlay {
    /// Create a focused modal palette / keybinding overlay inside `WorkspaceView`.
    pub fn new(
        mode: PaletteMode,
        all_entries: Vec<PaletteEntry>,
        keybinding_store: KeybindingStore,
        workspace: WeakEntity<WorkspaceView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Type a command, theme, open tab, or saved session...")
        });

        let search_sub =
            cx.subscribe_in(
                &search_input,
                window,
                |this, _, event, window, cx| match event {
                    InputEvent::Change => {
                        this.refilter(cx);
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        this.execute_selected(window, cx);
                    }
                    _ => {}
                },
            );

        let focus_target = if mode == PaletteMode::CommandSearch {
            search_input.read(cx).focus_handle(cx)
        } else {
            cx.focus_handle()
        };
        let filtered_entries = all_entries.clone();

        let overlay = Self {
            mode,
            focus_handle: cx.focus_handle(),
            workspace,
            keybinding_store,
            search_input,
            all_entries,
            filtered_entries,
            selected_index: 0,
            row_edit: None,
            editor_banner: None,
            _subscriptions: vec![search_sub],
        };
        window.focus(&focus_target, cx);
        overlay
    }

    pub fn mode(&self) -> PaletteMode {
        self.mode
    }

    pub fn switch_mode(&mut self, mode: PaletteMode, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = mode;
        self.row_edit = None;
        if mode == PaletteMode::CommandSearch {
            let config = active_keybindings(cx);
            self.refresh_command_shortcuts(&config);
            self.refilter(cx);
            let fh = self.search_input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        } else {
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    fn refresh_command_shortcuts(&mut self, config: &KeybindingConfig) {
        for entry in &mut self.all_entries {
            if let PaletteEntryKind::Command(cmd) = entry.kind {
                let formatted = config.display_shortcut(cmd);
                entry.shortcut = (!formatted.is_empty()).then_some(formatted);
                let raw_chord = config.primary_binding(cmd).unwrap_or_default();
                entry.search_haystack = format!("{} {} {raw_chord}", entry.category, entry.title);
            }
        }
    }

    fn refilter(&mut self, cx: &App) {
        let query = self.search_input.read(cx).value().to_string();
        self.filtered_entries = rank_palette_entries(&self.all_entries, &query);
        self.selected_index = 0;
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.filtered_entries.len();
        if len == 0 {
            self.selected_index = 0;
            return;
        }
        let next = if delta < 0 {
            self.selected_index
                .checked_sub(delta.unsigned_abs())
                .unwrap_or(len - 1)
        } else {
            (self.selected_index + delta as usize) % len
        };
        self.selected_index = next;
        cx.notify();
    }

    fn execute_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(entry) = self.filtered_entries.get(self.selected_index).cloned() {
            self.execute_entry(entry, window, cx);
        }
    }

    fn execute_entry(&mut self, entry: PaletteEntry, window: &mut Window, cx: &mut Context<Self>) {
        let ws_weak = self.workspace.clone();
        let _ = ws_weak.update(cx, |workspace, cx| {
            workspace.execute_palette_entry(entry, window, cx);
        });
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws_weak = self.workspace.clone();
        let _ = ws_weak.update(cx, |workspace, cx| {
            workspace.close_command_palette(window, cx);
        });
    }

    fn begin_edit_command(&mut self, cmd: CommandId, window: &mut Window, cx: &mut Context<Self>) {
        let existing_raw = active_keybindings(cx).bindings_for(cmd).join(", ");
        let input = cx.new(|cx| {
            let mut state =
                InputState::new(window, cx).placeholder("e.g. cmd-shift-p or ctrl-alt-k");
            if !existing_raw.is_empty() {
                state.set_value(existing_raw, window, cx);
            }
            state
        });
        let sub = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save_row_edit(window, cx);
            }
        });
        let fh = input.read(cx).focus_handle(cx);
        self.row_edit = Some(KeybindingRowEdit {
            command: cmd,
            input,
            error: None,
            _sub: sub,
        });
        window.focus(&fh, cx);
        cx.notify();
    }

    fn save_row_edit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.row_edit.as_ref() else {
            return;
        };
        let cmd = edit.command;
        let raw = edit.input.read(cx).value().to_string();
        let mut config = active_keybindings(cx);

        if let Err(err) = config.set_binding(cmd, &raw) {
            if let Some(edit) = self.row_edit.as_mut() {
                edit.error = Some(err.to_string());
            }
            cx.notify();
            return;
        }

        if let Err(err) = self.keybinding_store.save(&config) {
            self.editor_banner = Some((
                EditorBannerKind::Error,
                format!("Failed to save keybindings.json: {err}"),
            ));
            cx.notify();
            return;
        }

        bind_workspace_keys(&config, cx);
        self.refresh_command_shortcuts(&config);
        self.row_edit = None;
        self.editor_banner = Some((
            EditorBannerKind::Info,
            format!("Updated shortcut for '{}'.", cmd.title()),
        ));
        cx.notify();
    }

    fn reset_keybindings(&mut self, cx: &mut Context<Self>) {
        match self.keybinding_store.reset_defaults() {
            Ok(defaults) => {
                bind_workspace_keys(&defaults, cx);
                self.refresh_command_shortcuts(&defaults);
                self.row_edit = None;
                self.editor_banner = Some((
                    EditorBannerKind::Info,
                    "Restored all keybindings to OS defaults.".to_owned(),
                ));
            }
            Err(err) => {
                self.editor_banner = Some((
                    EditorBannerKind::Error,
                    format!("Failed to reset keybindings.json: {err}"),
                ));
            }
        }
        cx.notify();
    }

    fn copy_keybindings_json(&mut self, cx: &mut Context<Self>) {
        let config = active_keybindings(cx);
        match config.export_json() {
            Ok(json) => {
                cx.write_to_clipboard(ClipboardItem::new_string(json));
                self.editor_banner = Some((
                    EditorBannerKind::Info,
                    "Copied keybindings JSON to clipboard.".to_owned(),
                ));
            }
            Err(err) => {
                self.editor_banner = Some((
                    EditorBannerKind::Error,
                    format!("Failed to serialize keybindings JSON: {err}"),
                ));
            }
        }
        cx.notify();
    }

    fn import_keybindings_from_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(raw) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            self.editor_banner = Some((
                EditorBannerKind::Error,
                "Clipboard does not contain text keybindings JSON.".to_owned(),
            ));
            cx.notify();
            return;
        };

        match KeybindingConfig::import_json(&raw) {
            Ok(config) => {
                if let Err(err) = self.keybinding_store.save(&config) {
                    self.editor_banner = Some((
                        EditorBannerKind::Error,
                        format!("Imported JSON, but failed to save: {err}"),
                    ));
                    cx.notify();
                    return;
                }
                bind_workspace_keys(&config, cx);
                self.refresh_command_shortcuts(&config);
                self.row_edit = None;
                self.editor_banner = Some((
                    EditorBannerKind::Info,
                    "Imported and applied keybindings JSON from clipboard.".to_owned(),
                ));
            }
            Err(err) => {
                self.editor_banner = Some((EditorBannerKind::Error, err.to_string()));
            }
        }
        cx.notify();
    }

    fn render_command_search(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let bg = theme.background;
        let secondary = theme.secondary;
        let accent = theme.accent;
        let accent_fg = theme.accent_foreground;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let border = theme.border;

        let mut list = div()
            .id("command-palette-list")
            .max_h(px(360.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .p(px(6.0));

        if self.filtered_entries.is_empty() {
            list = list.child(
                div()
                    .px(px(8.0))
                    .py(px(14.0))
                    .text_xs()
                    .text_color(muted)
                    .child("No matching commands, themes, open tabs, or saved sessions."),
            );
        } else {
            for (idx, entry) in self.filtered_entries.iter().enumerate() {
                let selected = idx == self.selected_index;
                let row_bg = if selected { accent } else { bg };
                let entry_click = entry.clone();

                list = list.child(
                    div()
                        .id(("palette-row", idx))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(4.0))
                        .bg(row_bg)
                        .on_click(cx.listener(move |this, _ev, window, cx| {
                            this.execute_entry(entry_click.clone(), window, cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .flex_1()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(3.0))
                                        .bg(secondary)
                                        .text_xs()
                                        .text_color(accent_fg)
                                        .child(entry.category.clone()),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(fg)
                                                .child(entry.title.clone()),
                                        )
                                        .children(entry.subtitle.as_ref().map(|sub| {
                                            div().text_xs().text_color(muted).child(sub.clone())
                                        })),
                                ),
                        )
                        .children(entry.shortcut.as_ref().map(|sc| {
                            div()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(3.0))
                                .border_1()
                                .border_color(border)
                                .text_xs()
                                .text_color(muted)
                                .child(sc.clone())
                        })),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .w_full()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .p(px(8.0))
                    .border_b_1()
                    .border_color(border)
                    .child(div().flex_1().child(Input::new(&self.search_input).small()))
                    .child(
                        Button::new("palette-open-settings")
                            .xsmall()
                            .ghost()
                            .label("Settings")
                            .on_click(cx.listener(|this, _ev, window, cx| {
                                this.switch_mode(PaletteMode::Settings, window, cx);
                            })),
                    )
                    .child(
                        Button::new("palette-open-keybindings")
                            .xsmall()
                            .ghost()
                            .label("Keybindings")
                            .on_click(cx.listener(|this, _ev, window, cx| {
                                this.switch_mode(PaletteMode::KeybindingsEditor, window, cx);
                            })),
                    )
                    .child(
                        Button::new("palette-close-btn")
                            .xsmall()
                            .ghost()
                            .label("Esc")
                            .on_click(cx.listener(|this, _ev, window, cx| {
                                this.dismiss(window, cx);
                            })),
                    ),
            )
            .child(list)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(10.0))
                    .py(px(5.0))
                    .border_t_1()
                    .border_color(border)
                    .text_xs()
                    .text_color(muted)
                    .child("Up/Down navigate  |  Enter execute  |  Esc close")
                    .child(format!("{} item(s)", self.filtered_entries.len())),
            )
    }

    fn render_settings_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let border = theme.border;
        let secondary = theme.secondary;

        let current_theme = active_theme_id(cx);
        let show_line_numbers = cx
            .try_global::<TerminalDisplaySettings>()
            .is_some_and(|s| s.show_line_numbers);
        let (autocomplete_enabled, keyword_hl_enabled, sftp_follow_cwd) = self
            .workspace
            .upgrade()
            .map(|ws| {
                let r = ws.read(cx);
                (
                    r.autocomplete_enabled(),
                    r.keyword_highlighting_enabled(),
                    r.sftp_follow_cwd(),
                )
            })
            .unwrap_or((true, true, true));

        let mut theme_row = div().flex().flex_row().flex_wrap().gap(px(4.0));
        for (idx, theme_id) in ThemeId::ALL.into_iter().enumerate() {
            let selected = current_theme == theme_id;
            let btn = Button::new(("settings-theme-btn", idx)).xsmall();
            let btn = if selected {
                btn.primary()
            } else {
                btn.secondary()
            };
            theme_row = theme_row.child(btn.label(theme_id.label()).on_click(cx.listener(
                move |this, _ev, _window, cx| {
                    let ws_weak = this.workspace.clone();
                    let _ = ws_weak.update(cx, |ws, cx| {
                        ws.set_theme(theme_id, cx);
                    });
                    cx.notify();
                },
            )));
        }

        type SettingToggleFn =
            Box<dyn Fn(&mut CommandPaletteOverlay, bool, &mut Context<CommandPaletteOverlay>)>;
        let setting_row = |id: &'static str,
                           title: &'static str,
                           desc: &'static str,
                           checked: bool,
                           on_toggle: SettingToggleFn| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .p(px(10.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(border)
                .bg(secondary)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .flex_1()
                        .min_w_0()
                        .child(div().text_xs().text_color(fg).child(title))
                        .child(div().text_xs().text_color(muted).child(desc)),
                )
                .child(Switch::new(id).checked(checked).on_click(cx.listener(
                    move |this, next: &bool, _window, cx| {
                        on_toggle(this, *next, cx);
                    },
                )))
        };

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .p(px(8.0))
            .border_b_1()
            .border_color(border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        Button::new("settings-tab-settings")
                            .xsmall()
                            .secondary()
                            .label("Settings"),
                    )
                    .child(
                        Button::new("settings-tab-keybindings")
                            .xsmall()
                            .ghost()
                            .label("Keybindings")
                            .on_click(cx.listener(|this, _ev, window, cx| {
                                this.switch_mode(PaletteMode::KeybindingsEditor, window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        Button::new("settings-to-palette")
                            .xsmall()
                            .ghost()
                            .label("Palette")
                            .on_click(cx.listener(|this, _ev, window, cx| {
                                this.switch_mode(PaletteMode::CommandSearch, window, cx);
                            })),
                    )
                    .child(
                        Button::new("settings-close-btn")
                            .xsmall()
                            .ghost()
                            .label("Close")
                            .on_click(cx.listener(|this, _ev, window, cx| {
                                this.dismiss(window, cx);
                            })),
                    ),
            );

        let body = div()
            .id("settings-panel-body")
            .max_h(px(380.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(12.0))
            .child(setting_row(
                "settings-show-line-numbers",
                "Show Shell Line Numbers",
                "Display line number gutter on the left side of terminal views.",
                show_line_numbers,
                Box::new(|this, next, cx| {
                    let ws_weak = this.workspace.clone();
                    let _ = ws_weak.update(cx, |ws, cx| {
                        ws.set_show_line_numbers(next, cx);
                    });
                    cx.notify();
                }),
            ))
            .child(setting_row(
                "settings-autocomplete",
                "Autocomplete Suggestions",
                "Show inline ghost text and command completion popup while typing.",
                autocomplete_enabled,
                Box::new(|this, _next, cx| {
                    let ws_weak = this.workspace.clone();
                    let _ = ws_weak.update(cx, |ws, cx| {
                        ws.toggle_autocomplete(cx);
                    });
                    cx.notify();
                }),
            ))
            .child(setting_row(
                "settings-keyword-highlight",
                "Built-in Keyword Highlighting",
                "Highlight ERROR, WARN, INFO, URLs, IPv4 addresses, and UUIDs automatically.",
                keyword_hl_enabled,
                Box::new(|this, _next, cx| {
                    let ws_weak = this.workspace.clone();
                    let _ = ws_weak.update(cx, |ws, cx| {
                        ws.toggle_keyword_highlighting(cx);
                    });
                    cx.notify();
                }),
            ))
            .child(setting_row(
                "settings-sftp-follow-cwd",
                "SFTP Follow Terminal CWD",
                "Automatically synchronize the SFTP Explorer path when changing directory in shell.",
                sftp_follow_cwd,
                Box::new(|this, next, cx| {
                    let ws_weak = this.workspace.clone();
                    let _ = ws_weak.update(cx, |ws, cx| {
                        ws.set_sftp_follow_cwd(next, cx);
                    });
                    cx.notify();
                }),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .p(px(10.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(border)
                    .bg(secondary)
                    .child(div().text_xs().text_color(fg).child("Application Theme"))
                    .child(theme_row),
            );

        div()
            .flex()
            .flex_col()
            .w_full()
            .child(header)
            .child(body)
            .child(
                div()
                    .px(px(10.0))
                    .py(px(5.0))
                    .border_t_1()
                    .border_color(border)
                    .text_xs()
                    .text_color(muted)
                    .child("Changes are saved automatically to settings.json"),
            )
    }

    fn render_keybindings_editor(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let border = theme.border;
        let danger = theme.danger;
        let secondary = theme.secondary;
        let accent_fg = theme.accent_foreground;

        let config = active_keybindings(cx);
        let conflicts = config.detect_conflicts();
        let mut conflicting_cmds = HashSet::new();
        for conflict in &conflicts {
            for &cmd in &conflict.commands {
                conflicting_cmds.insert(cmd);
            }
        }

        let mut rows = div()
            .id("keybindings-editor-list")
            .max_h(px(360.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .p(px(8.0));

        for (idx, cmd) in CommandId::ALL.iter().copied().enumerate() {
            let is_conflict = conflicting_cmds.contains(&cmd);
            let editing_this = self.row_edit.as_ref().is_some_and(|e| e.command == cmd);
            let raw_bindings = config.bindings_for(cmd);
            let shortcut_text = if raw_bindings.is_empty() {
                "(Unbound)".to_owned()
            } else {
                raw_bindings
                    .iter()
                    .map(|chord| format!("{} ({chord})", format_shortcut_display(chord)))
                    .collect::<Vec<_>>()
                    .join(", ")
            };

            let mut row = div()
                .id(("kb-row", idx))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .p(px(6.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(if is_conflict { danger } else { border })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .flex_1()
                                .child(
                                    div()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(3.0))
                                        .bg(secondary)
                                        .text_xs()
                                        .text_color(accent_fg)
                                        .child(cmd.category()),
                                )
                                .child(div().text_xs().text_color(fg).child(cmd.title())),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(if is_conflict { danger } else { muted })
                                        .child(shortcut_text),
                                )
                                .child(
                                    Button::new(("kb-edit-btn", idx))
                                        .xsmall()
                                        .ghost()
                                        .label(if editing_this { "Editing" } else { "Edit" })
                                        .on_click(cx.listener(move |this, _ev, window, cx| {
                                            this.begin_edit_command(cmd, window, cx);
                                        })),
                                ),
                        ),
                );

            if editing_this && let Some(edit) = &self.row_edit {
                let mut edit_box = div().flex().flex_col().gap(px(4.0)).pt(px(2.0)).child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(div().flex_1().child(Input::new(&edit.input).xsmall()))
                        .child(
                            Button::new("kb-edit-save")
                                .xsmall()
                                .primary()
                                .label("Save")
                                .on_click(cx.listener(|this, _ev, window, cx| {
                                    this.save_row_edit(window, cx);
                                })),
                        )
                        .child(
                            Button::new("kb-edit-cancel")
                                .xsmall()
                                .ghost()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    this.row_edit = None;
                                    cx.notify();
                                })),
                        ),
                );
                if let Some(err) = &edit.error {
                    edit_box =
                        edit_box.child(div().text_xs().text_color(danger).child(err.clone()));
                }
                row = row.child(edit_box);
            }

            rows = rows.child(row);
        }

        let mut container = div().flex().flex_col().w_full().child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .p(px(8.0))
                .border_b_1()
                .border_color(border)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            Button::new("kb-tab-settings")
                                .xsmall()
                                .ghost()
                                .label("Settings")
                                .on_click(cx.listener(|this, _ev, window, cx| {
                                    this.switch_mode(PaletteMode::Settings, window, cx);
                                })),
                        )
                        .child(
                            Button::new("kb-tab-keybindings")
                                .xsmall()
                                .secondary()
                                .label("Keybindings"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            Button::new("kb-copy-json")
                                .xsmall()
                                .ghost()
                                .label("Copy JSON")
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    this.copy_keybindings_json(cx);
                                })),
                        )
                        .child(
                            Button::new("kb-import-clipboard")
                                .xsmall()
                                .ghost()
                                .label("Import Clipboard")
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    this.import_keybindings_from_clipboard(cx);
                                })),
                        )
                        .child(
                            Button::new("kb-reset-defaults")
                                .xsmall()
                                .ghost()
                                .label("Reset Defaults")
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    this.reset_keybindings(cx);
                                })),
                        )
                        .child(
                            Button::new("kb-to-palette")
                                .xsmall()
                                .secondary()
                                .label("Palette")
                                .on_click(cx.listener(|this, _ev, window, cx| {
                                    this.switch_mode(PaletteMode::CommandSearch, window, cx);
                                })),
                        )
                        .child(
                            Button::new("kb-close-btn")
                                .xsmall()
                                .ghost()
                                .label("Close")
                                .on_click(cx.listener(|this, _ev, window, cx| {
                                    this.dismiss(window, cx);
                                })),
                        ),
                ),
        );

        if !conflicts.is_empty() {
            let summary = conflicts
                .iter()
                .map(|c| {
                    let names = c
                        .commands
                        .iter()
                        .map(|cmd| cmd.title())
                        .collect::<Vec<_>>()
                        .join(" vs ");
                    format!("{} ({names})", c.keystroke)
                })
                .collect::<Vec<_>>()
                .join("; ");
            container = container.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(border)
                    .bg(secondary)
                    .text_xs()
                    .text_color(danger)
                    .child(format!("Keybinding conflict detected: {summary}")),
            );
        }

        if let Some((kind, text)) = &self.editor_banner {
            let color = match kind {
                EditorBannerKind::Info => fg,
                EditorBannerKind::Error => danger,
            };
            container = container.child(
                div()
                    .px(px(10.0))
                    .py(px(5.0))
                    .border_b_1()
                    .border_color(border)
                    .text_xs()
                    .text_color(color)
                    .child(text.clone()),
            );
        }

        container.child(rows).child(
            div()
                .px(px(10.0))
                .py(px(5.0))
                .border_t_1()
                .border_color(border)
                .text_xs()
                .text_color(muted)
                .child(format!(
                    "Saved to {}",
                    self.keybinding_store.path().display()
                )),
        )
    }
}

impl Focusable for CommandPaletteOverlay {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.mode == PaletteMode::CommandSearch {
            self.search_input.read(cx).focus_handle(cx)
        } else {
            self.focus_handle.clone()
        }
    }
}

impl Render for CommandPaletteOverlay {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let bg = theme.background;
        let border = theme.border;
        let backdrop = Hsla {
            h: 0.0,
            s: 0.0,
            l: 0.0,
            a: 0.45,
        };

        let card_body = match self.mode {
            PaletteMode::CommandSearch => self.render_command_search(cx).into_any_element(),
            PaletteMode::Settings => self.render_settings_panel(cx).into_any_element(),
            PaletteMode::KeybindingsEditor => self.render_keybindings_editor(cx).into_any_element(),
        };

        div()
            .id("command-palette-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .items_center()
            .pt(px(56.0))
            .bg(backdrop)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _ev, window, cx| {
                    this.dismiss(window, cx);
                }),
            )
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let key = ev.keystroke.key.as_str();
                match key {
                    "escape" => {
                        cx.stop_propagation();
                        if this.row_edit.is_some() {
                            this.row_edit = None;
                            cx.notify();
                        } else {
                            this.dismiss(window, cx);
                        }
                    }
                    "up" if this.mode == PaletteMode::CommandSearch => {
                        cx.stop_propagation();
                        this.move_selection(-1, cx);
                    }
                    "down" if this.mode == PaletteMode::CommandSearch => {
                        cx.stop_propagation();
                        this.move_selection(1, cx);
                    }
                    _ => {}
                }
            }))
            .child(
                div()
                    .id("command-palette-card")
                    .w(px(620.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(border)
                    .bg(bg)
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(card_body),
            )
    }
}

#[cfg(test)]
mod tests {
    use core_types::{AuthMethod, ProtocolKind, SessionProfile, new_session_id};

    use super::*;

    #[test]
    fn fuzzy_match_ranks_exact_and_prefix_above_subsequence() {
        let exact = fuzzy_match_score("split", "Split").expect("exact");
        let prefix = fuzzy_match_score("split", "Split Terminal Right").expect("prefix");
        let subseq =
            fuzzy_match_score("split", "Some Path Label In Terminal").expect("subsequence");

        assert!(exact > prefix, "exact={exact} prefix={prefix}");
        assert!(prefix > subseq, "prefix={prefix} subseq={subseq}");
        assert!(fuzzy_match_score("zzz", "Split Terminal Right").is_none());
    }

    #[test]
    fn fuzzy_match_is_case_insensitive_and_handles_multi_token_queries() {
        assert_eq!(fuzzy_match_score("   ", "Anything"), Some(0));
        assert!(fuzzy_match_score("tHeMe dRaC", "Theme: Dracula").is_some());
        assert!(fuzzy_match_score("left dock", "Toggle Left Dock (Sessions / SFTP)").is_some());
        assert!(fuzzy_match_score("left missing", "Toggle Left Dock").is_none());
    }

    #[test]
    fn rank_palette_entries_preserves_order_on_empty_query_and_filters_by_category_and_session() {
        let config = KeybindingConfig::default_for_host();
        let mut entries = build_command_and_theme_entries(&config);
        let prod_session = SessionProfile {
            id: new_session_id(),
            name: "prod-bastion-eu".to_owned(),
            protocol: ProtocolKind::Ssh,
            folder: vec!["Prod".to_owned()],
            tags: vec!["bastion".to_owned()],
            tab_color: None,
            host: "10.0.0.10".to_owned(),
            port: 22,
            username: Some("deploy".to_owned()),
            auth: AuthMethod::Agent,
            jump_hosts: Vec::new(),
            port_forwards: Vec::new(),
            forward_agent: false,
            keepalive_interval_secs: Some(15),
            serial: None,
            telnet: None,
            expect_rules: Vec::new(),
        };
        entries.extend(build_session_entries(&[prod_session]));

        // Empty query returns full list in original section order
        let unfiltered = rank_palette_entries(&entries, "");
        assert_eq!(unfiltered.len(), entries.len());
        assert_eq!(
            unfiltered[0].kind,
            PaletteEntryKind::Command(CommandId::OpenCommandPalette)
        );

        // Category/session filtering surfaces the SSH session directly
        let session_matches = rank_palette_entries(&entries, "bastion");
        assert_eq!(session_matches.len(), 1);
        assert!(matches!(
            session_matches[0].kind,
            PaletteEntryKind::SavedSession {
                protocol: ProtocolKind::Ssh,
                ..
            }
        ));

        // Theme filtering surfaces Dracula at the top
        let theme_matches = rank_palette_entries(&entries, "dracula");
        assert_eq!(
            theme_matches.first().map(|e| &e.kind),
            Some(&PaletteEntryKind::Theme(ThemeId::Dracula))
        );
    }
}
