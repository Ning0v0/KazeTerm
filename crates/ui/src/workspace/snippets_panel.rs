//! Live Right-dock Snippets & Command History panel (`PANEL_QUICK_BAR`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, WeakEntity, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::{BasePanel, Panel, PanelEvent},
        input::{Input, InputEvent, InputState},
    },
    div, px,
};
use intelligence::{HistoryEntry, Snippet, SnippetDraft, TemplateVar, extract_template_vars};
use uuid::Uuid;

use crate::workspace::WorkspaceView;
use crate::workspace::intelligence_state::{WorkspaceIntelligence, WorkspaceIntelligenceHandle};
use crate::workspace::layout::PANEL_QUICK_BAR;

const SNIPPETS_POLL_INTERVAL: Duration = Duration::from_millis(150);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PanelTab {
    Snippets,
    History,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NoticeKind {
    Info,
    Error,
}

struct SnippetEditorState {
    editing_id: Option<Uuid>,
    name_input: Entity<InputState>,
    folder_input: Entity<InputState>,
    command_input: Entity<InputState>,
    desc_input: Entity<InputState>,
    auto_execute: bool,
}

struct ParamPromptState {
    snippet: Snippet,
    execute: bool,
    vars: Vec<(TemplateVar, Entity<InputState>)>,
}

/// Right-dock Snippets & Command History manager with `{{variable}}` template expansion
/// and one-click Insert / Run into the active terminal.
pub struct SnippetsPanel {
    focus_handle: FocusHandle,
    intel: Option<Arc<WorkspaceIntelligence>>,
    workspace: Option<WeakEntity<WorkspaceView>>,
    active_tab: PanelTab,
    search_input: Entity<InputState>,
    folder_filter: Option<String>,
    snippets: Vec<Snippet>,
    folders: Vec<String>,
    history_items: Vec<HistoryEntry>,
    last_seen_gen: u64,
    editor: Option<SnippetEditorState>,
    param_prompt: Option<ParamPromptState>,
    notice: Option<(NoticeKind, String)>,
    _subscriptions: Vec<Subscription>,
    _poll_task: Task<()>,
}

impl SnippetsPanel {
    /// Construct the live Snippets & Command History panel sharing workspace intelligence state.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (intel, workspace) = match cx.try_global::<WorkspaceIntelligenceHandle>() {
            Some(h) => (Some(Arc::clone(&h.state)), Some(h.workspace.clone())),
            None => (None, None),
        };

        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter snippets or history..."));
        let search_sub = cx.subscribe(&search_input, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.reload_lists(cx);
                cx.notify();
            }
        });

        let poll_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(SNIPPETS_POLL_INTERVAL).await;
                let keep_going = cx.update(|cx| {
                    let Some(panel) = this.upgrade() else {
                        return false;
                    };
                    panel.update(cx, |panel, cx| {
                        panel.refresh_if_changed(cx);
                    });
                    true
                });
                if !keep_going {
                    break;
                }
            }
        });

        let mut panel = Self {
            focus_handle: cx.focus_handle(),
            intel,
            workspace,
            active_tab: PanelTab::Snippets,
            search_input,
            folder_filter: None,
            snippets: Vec::new(),
            folders: Vec::new(),
            history_items: Vec::new(),
            last_seen_gen: u64::MAX,
            editor: None,
            param_prompt: None,
            notice: None,
            _subscriptions: vec![search_sub],
            _poll_task: poll_task,
        };
        panel.refresh_if_changed(cx);
        panel
    }

    fn refresh_if_changed(&mut self, cx: &mut Context<Self>) {
        let Some(intel) = &self.intel else {
            return;
        };
        let current_gen = intel.generation();
        if current_gen == self.last_seen_gen {
            return;
        }
        self.last_seen_gen = current_gen;
        self.reload_lists(cx);
        cx.notify();
    }

    fn reload_lists(&mut self, cx: &App) {
        let Some(intel) = self.intel.as_ref().cloned() else {
            return;
        };
        let query = self.search_input.read(cx).value().to_string();
        let snippet_store = intel.snippet_store();
        self.folders = snippet_store.folders();
        self.snippets = snippet_store.search(&query, self.folder_filter.as_deref());
        self.history_items = if query.trim().is_empty() {
            intel.history_store().recent(100)
        } else {
            intel.history_store().search(&query, 100)
        };
        self.last_seen_gen = intel.generation();
    }

    fn active_terminal_context(&self, cx: &App) -> (Option<String>, Option<String>) {
        let Some(ws_weak) = &self.workspace else {
            return (None, None);
        };
        let Some(ws) = ws_weak.upgrade() else {
            return (None, None);
        };
        match ws.read(cx).active_terminal_context(cx) {
            Some((title, cwd)) => (cwd, Some(title)),
            None => (None, None),
        }
    }

    fn open_editor_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.param_prompt = None;
        let default_folder = self
            .folder_filter
            .clone()
            .unwrap_or_else(|| "General".to_owned());
        self.open_editor_with(None, "", &default_folder, "", "", false, window, cx);
    }

    fn open_editor_for(&mut self, snippet: &Snippet, window: &mut Window, cx: &mut Context<Self>) {
        self.param_prompt = None;
        self.open_editor_with(
            Some(snippet.id),
            &snippet.name,
            &snippet.folder,
            &snippet.command,
            &snippet.description,
            snippet.auto_execute,
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn open_editor_with(
        &mut self,
        editing_id: Option<Uuid>,
        name: &str,
        folder: &str,
        command: &str,
        description: &str,
        auto_execute: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name_val = name.to_owned();
        let folder_val = folder.to_owned();
        let cmd_val = command.to_owned();
        let desc_val = description.to_owned();

        let name_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("Snippet name");
            st.set_value(name_val, window, cx);
            st
        });
        let folder_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("Folder (e.g. Docker)");
            st.set_value(folder_val, window, cx);
            st
        });
        let command_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx)
                .placeholder("Command template (supports {{var:default}}, {{cwd}}, {{session}})");
            st.set_value(cmd_val, window, cx);
            st
        });
        let desc_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("Optional description");
            st.set_value(desc_val, window, cx);
            st
        });

        let fh = name_input.read(cx).focus_handle(cx);
        self.editor = Some(SnippetEditorState {
            editing_id,
            name_input,
            folder_input,
            command_input,
            desc_input,
            auto_execute,
        });
        window.focus(&fh, cx);
        cx.notify();
    }

    fn save_editor(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.editor else {
            return;
        };
        let Some(intel) = self.intel.as_ref().cloned() else {
            return;
        };
        let name = editor.name_input.read(cx).value().to_string();
        let folder = editor.folder_input.read(cx).value().to_string();
        let command = editor.command_input.read(cx).value().to_string();
        let desc = editor.desc_input.read(cx).value().to_string();
        let draft = SnippetDraft::new(name, command)
            .with_folder(folder)
            .with_description(desc)
            .with_auto_execute(editor.auto_execute);

        let result = match editor.editing_id {
            Some(id) => intel.update_snippet(id, draft).map(|opt| opt.is_some()),
            None => intel.create_snippet(draft).map(|_| true),
        };

        match result {
            Ok(true) => {
                self.editor = None;
                self.notice = Some((NoticeKind::Info, "Snippet saved.".to_owned()));
                self.reload_lists(cx);
            }
            Ok(false) => {
                self.editor = None;
                self.notice = Some((NoticeKind::Error, "Snippet no longer exists.".to_owned()));
            }
            Err(err) => {
                self.notice = Some((NoticeKind::Error, err.to_string()));
            }
        }
        cx.notify();
    }

    fn trigger_snippet(
        &mut self,
        snippet: Snippet,
        execute: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let custom_vars: Vec<TemplateVar> = extract_template_vars(&snippet.command)
            .into_iter()
            .filter(|v| v.name != "cwd" && v.name != "session")
            .collect();

        if custom_vars.is_empty() {
            let empty_overrides = HashMap::new();
            self.dispatch_rendered_snippet(&snippet, &empty_overrides, execute, window, cx);
            return;
        }

        self.editor = None;
        let mut inputs = Vec::with_capacity(custom_vars.len());
        let mut first_fh: Option<FocusHandle> = None;
        for var in custom_vars {
            let placeholder = match &var.default_value {
                Some(def) => format!("{} (default: {def})", var.name),
                None => var.name.clone(),
            };
            let initial_val = var.default_value.clone().unwrap_or_default();
            let input = cx.new(|cx| {
                let mut st = InputState::new(window, cx).placeholder(placeholder);
                st.set_value(initial_val, window, cx);
                st
            });
            if first_fh.is_none() {
                first_fh = Some(input.read(cx).focus_handle(cx));
            }
            inputs.push((var, input));
        }

        self.param_prompt = Some(ParamPromptState {
            snippet,
            execute,
            vars: inputs,
        });
        if let Some(fh) = first_fh {
            window.focus(&fh, cx);
        }
        cx.notify();
    }

    fn submit_param_prompt(
        &mut self,
        execute_override: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self.param_prompt.take() else {
            return;
        };
        let mut overrides = HashMap::with_capacity(prompt.vars.len());
        for (var, input) in &prompt.vars {
            overrides.insert(var.name.clone(), input.read(cx).value().to_string());
        }
        let execute = execute_override.unwrap_or(prompt.execute);
        self.dispatch_rendered_snippet(&prompt.snippet, &overrides, execute, window, cx);
    }

    fn dispatch_rendered_snippet(
        &mut self,
        snippet: &Snippet,
        overrides: &HashMap<String, String>,
        execute: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(intel) = self.intel.as_ref().cloned() else {
            return;
        };
        let (cwd, session) = self.active_terminal_context(cx);
        let rendered = intel.render_snippet_for_context(
            &snippet.command,
            overrides,
            cwd.as_deref(),
            session.as_deref(),
        );
        self.dispatch_command(&rendered, execute, Some(snippet.id), window, cx);
    }

    fn dispatch_command(
        &mut self,
        command: &str,
        execute: bool,
        snippet_id: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ws_entity) = self.workspace.as_ref().and_then(|w| w.upgrade()) else {
            self.notice = Some((NoticeKind::Error, "Workspace unavailable.".to_owned()));
            cx.notify();
            return;
        };

        let result = ws_entity.update(cx, |ws, cx| {
            ws.dispatch_command_to_active_terminal(command, execute, window, cx)
        });

        match result {
            Ok((title, cwd)) => {
                if let Some(intel) = &self.intel {
                    if let Some(id) = snippet_id {
                        let _ = intel.record_snippet_usage(id);
                    }
                    if execute {
                        intel.record_command(command.to_owned(), Some(title), cwd);
                    }
                    self.reload_lists(cx);
                }
                self.notice = Some((
                    NoticeKind::Info,
                    if execute {
                        format!("Ran: {command}")
                    } else {
                        format!("Inserted: {command}")
                    },
                ));
            }
            Err(err) => {
                self.notice = Some((NoticeKind::Error, err));
            }
        }
        cx.notify();
    }
}

impl EventEmitter<PanelEvent> for SnippetsPanel {}

impl Focusable for SnippetsPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for SnippetsPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_QUICK_BAR
    }

    fn closable(&self, _cx: &App) -> bool {
        false
    }

    fn zoomable(&self, _cx: &App) -> bool {
        false
    }
}

impl Panel for SnippetsPanel {
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Snippets"))
    }

    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        "Snippets"
    }

    fn inner_padding(&self, _cx: &App) -> bool {
        true
    }
}

impl Render for SnippetsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Copy all theme colors upfront before attaching `cx.listener` handlers.
        let theme = cx.theme();
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let border = theme.border;
        let accent_fg = theme.accent_foreground;
        let secondary = theme.secondary;
        let danger = theme.danger;

        let is_snippets_tab = self.active_tab == PanelTab::Snippets;
        let tab_header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child({
                        let btn = Button::new("snippets-tab-snippets").xsmall();
                        if is_snippets_tab {
                            btn.secondary()
                        } else {
                            btn.ghost()
                        }
                        .label(format!("Snippets ({})", self.snippets.len()))
                        .on_click(cx.listener(|this, _ev, _w, cx| {
                            this.active_tab = PanelTab::Snippets;
                            cx.notify();
                        }))
                    })
                    .child({
                        let btn = Button::new("snippets-tab-history").xsmall();
                        if !is_snippets_tab {
                            btn.secondary()
                        } else {
                            btn.ghost()
                        }
                        .label(format!("History ({})", self.history_items.len()))
                        .on_click(cx.listener(|this, _ev, _w, cx| {
                            this.active_tab = PanelTab::History;
                            cx.notify();
                        }))
                    }),
            )
            .child(if is_snippets_tab {
                Button::new("snippets-act-new")
                    .xsmall()
                    .primary()
                    .label("+ New")
                    .on_click(cx.listener(|this, _ev, win, cx| {
                        this.open_editor_new(win, cx);
                    }))
            } else {
                Button::new("history-act-clear")
                    .xsmall()
                    .ghost()
                    .label("Clear")
                    .on_click(cx.listener(|this, _ev, _w, cx| {
                        if let Some(intel) = &this.intel {
                            let removed = intel.clear_history();
                            this.reload_lists(cx);
                            this.notice = Some((
                                NoticeKind::Info,
                                format!("Cleared {removed} history item(s)."),
                            ));
                            cx.notify();
                        }
                    }))
            });

        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .overflow_hidden()
            .child(tab_header)
            .child(Input::new(&self.search_input).xsmall());

        if let Some((kind, text)) = &self.notice {
            let color = match kind {
                NoticeKind::Info => fg,
                NoticeKind::Error => danger,
            };
            root = root.child(
                div()
                    .px(px(6.0))
                    .py(px(4.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(border)
                    .text_xs()
                    .text_color(color)
                    .child(text.clone()),
            );
        }

        if is_snippets_tab {
            let mut folder_bar = div().flex().flex_row().flex_wrap().gap(px(4.0)).child({
                let active = self.folder_filter.is_none();
                let btn = Button::new("snippets-folder-all").xsmall();
                if active { btn.secondary() } else { btn.ghost() }
                    .label("All")
                    .on_click(cx.listener(|this, _ev, _w, cx| {
                        this.folder_filter = None;
                        this.reload_lists(cx);
                        cx.notify();
                    }))
            });

            for (idx, folder) in self.folders.iter().enumerate() {
                let active = self
                    .folder_filter
                    .as_deref()
                    .is_some_and(|f| f.eq_ignore_ascii_case(folder));
                let target_folder = folder.clone();
                let btn = Button::new(("snippets-folder", idx)).xsmall();
                let btn = if active { btn.secondary() } else { btn.ghost() }
                    .label(folder.clone())
                    .on_click(cx.listener(move |this, _ev, _w, cx| {
                        this.folder_filter = Some(target_folder.clone());
                        this.reload_lists(cx);
                        cx.notify();
                    }));
                folder_bar = folder_bar.child(btn);
            }
            root = root.child(folder_bar);
        }

        if let Some(editor) = &self.editor {
            let form_title = if editor.editing_id.is_some() {
                "Edit Snippet"
            } else {
                "New Snippet"
            };
            let auto_label = if editor.auto_execute {
                "Auto-run: ON"
            } else {
                "Auto-run: OFF"
            };
            let auto_btn = {
                let btn = Button::new("snippets-editor-auto").xsmall();
                if editor.auto_execute {
                    btn.secondary()
                } else {
                    btn.ghost()
                }
                .label(auto_label)
                .on_click(cx.listener(|this, _ev, _w, cx| {
                    if let Some(ed) = &mut this.editor {
                        ed.auto_execute = !ed.auto_execute;
                        cx.notify();
                    }
                }))
            };

            root = root.child(
                div()
                    .p(px(6.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(border)
                    .bg(secondary)
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(div().text_xs().text_color(accent_fg).child(form_title))
                    .child(Input::new(&editor.name_input).xsmall())
                    .child(Input::new(&editor.folder_input).xsmall())
                    .child(Input::new(&editor.command_input).xsmall())
                    .child(Input::new(&editor.desc_input).xsmall())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(4.0))
                            .child(auto_btn)
                            .child(
                                Button::new("snippets-editor-save")
                                    .xsmall()
                                    .primary()
                                    .label("Save")
                                    .on_click(cx.listener(|this, _ev, _w, cx| {
                                        this.save_editor(cx);
                                    })),
                            )
                            .child(
                                Button::new("snippets-editor-cancel")
                                    .xsmall()
                                    .ghost()
                                    .label("Cancel")
                                    .on_click(cx.listener(|this, _ev, _w, cx| {
                                        this.editor = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        }

        if let Some(prompt) = &self.param_prompt {
            let (cwd, session) = self.active_terminal_context(cx);
            let mut preview_vals = HashMap::with_capacity(prompt.vars.len());
            for (var, input) in &prompt.vars {
                preview_vals.insert(var.name.clone(), input.read(cx).value().to_string());
            }
            let preview_cmd = self
                .intel
                .as_ref()
                .map(|intel| {
                    intel.render_snippet_for_context(
                        &prompt.snippet.command,
                        &preview_vals,
                        cwd.as_deref(),
                        session.as_deref(),
                    )
                })
                .unwrap_or_else(|| prompt.snippet.command.clone());

            let mut box_el = div()
                .p(px(6.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(border)
                .bg(secondary)
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_xs()
                        .text_color(accent_fg)
                        .child(format!("Fill Variables — {}", prompt.snippet.name)),
                );

            for (var, input) in &prompt.vars {
                box_el = box_el
                    .child(div().text_xs().text_color(muted).child(var.name.clone()))
                    .child(Input::new(input).xsmall());
            }

            box_el = box_el
                .child(div().text_xs().text_color(fg).child(preview_cmd))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(4.0))
                        .child(
                            Button::new("snippets-param-insert")
                                .xsmall()
                                .secondary()
                                .label("Insert")
                                .on_click(cx.listener(|this, _ev, win, cx| {
                                    this.submit_param_prompt(Some(false), win, cx);
                                })),
                        )
                        .child(
                            Button::new("snippets-param-run")
                                .xsmall()
                                .primary()
                                .label("Run")
                                .on_click(cx.listener(|this, _ev, win, cx| {
                                    this.submit_param_prompt(Some(true), win, cx);
                                })),
                        )
                        .child(
                            Button::new("snippets-param-cancel")
                                .xsmall()
                                .ghost()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _ev, _w, cx| {
                                    this.param_prompt = None;
                                    cx.notify();
                                })),
                        ),
                );
            root = root.child(box_el);
        }

        let mut list = div()
            .id("snippets-history-scroll-list")
            .flex_1()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .rounded(px(4.0))
            .border_1()
            .border_color(border)
            .p(px(4.0));

        if is_snippets_tab {
            if self.snippets.is_empty() {
                list = list.child(
                    div()
                        .p(px(8.0))
                        .text_xs()
                        .text_color(muted)
                        .child("No snippets match the current filter."),
                );
            } else {
                for (idx, snippet) in self.snippets.iter().enumerate() {
                    let s_insert = snippet.clone();
                    let s_run = snippet.clone();
                    let s_edit = snippet.clone();
                    let delete_id = snippet.id;
                    let usage_label = if snippet.usage_count > 0 {
                        format!("{}  ·  ×{}", snippet.folder, snippet.usage_count)
                    } else {
                        snippet.folder.clone()
                    };

                    list = list.child(
                        div()
                            .id(("snippet-row", idx))
                            .p(px(6.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(border)
                            .bg(secondary)
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(4.0))
                                    .child(
                                        div().text_xs().text_color(fg).child(snippet.name.clone()),
                                    )
                                    .child(
                                        div().text_xs().text_color(accent_fg).child(usage_label),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(snippet.command.clone()),
                            )
                            .children((!snippet.description.is_empty()).then(|| {
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(snippet.description.clone())
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap(px(4.0))
                                    .child(
                                        Button::new(("snippet-insert", idx))
                                            .xsmall()
                                            .secondary()
                                            .label("Insert")
                                            .on_click(cx.listener(move |this, _ev, win, cx| {
                                                this.trigger_snippet(
                                                    s_insert.clone(),
                                                    false,
                                                    win,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new(("snippet-run", idx))
                                            .xsmall()
                                            .primary()
                                            .label("Run")
                                            .on_click(cx.listener(move |this, _ev, win, cx| {
                                                this.trigger_snippet(s_run.clone(), true, win, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new(("snippet-edit", idx))
                                            .xsmall()
                                            .ghost()
                                            .label("Edit")
                                            .on_click(cx.listener(move |this, _ev, win, cx| {
                                                this.open_editor_for(&s_edit, win, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new(("snippet-del", idx))
                                            .xsmall()
                                            .ghost()
                                            .label("Del")
                                            .on_click(cx.listener(move |this, _ev, _w, cx| {
                                                if let Some(intel) = &this.intel
                                                    && intel
                                                        .delete_snippet(delete_id)
                                                        .unwrap_or(false)
                                                {
                                                    this.reload_lists(cx);
                                                    this.notice = Some((
                                                        NoticeKind::Info,
                                                        "Snippet deleted.".to_owned(),
                                                    ));
                                                    cx.notify();
                                                }
                                            })),
                                    ),
                            ),
                    );
                }
            }
        } else if self.history_items.is_empty() {
            list = list.child(
                div()
                    .p(px(8.0))
                    .text_xs()
                    .text_color(muted)
                    .child("No recorded commands yet."),
            );
        } else {
            for (idx, entry) in self.history_items.iter().enumerate() {
                let cmd_insert = entry.command.clone();
                let cmd_run = entry.command.clone();
                let entry_id = entry.id;
                let meta = match (
                    &entry.session_label,
                    &entry.working_dir,
                    entry.execution_count,
                ) {
                    (Some(s), Some(d), n) => format!("{s} · {d} · ×{n}"),
                    (Some(s), None, n) => format!("{s} · ×{n}"),
                    (None, Some(d), n) => format!("{d} · ×{n}"),
                    (None, None, n) => format!("×{n}"),
                };

                list = list.child(
                    div()
                        .id(("history-row", idx))
                        .p(px(6.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(border)
                        .bg(secondary)
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(div().text_xs().text_color(fg).child(entry.command.clone()))
                        .child(div().text_xs().text_color(muted).child(meta))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(4.0))
                                .child(
                                    Button::new(("history-insert", idx))
                                        .xsmall()
                                        .secondary()
                                        .label("Insert")
                                        .on_click(cx.listener(move |this, _ev, win, cx| {
                                            this.dispatch_command(
                                                &cmd_insert,
                                                false,
                                                None,
                                                win,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new(("history-run", idx))
                                        .xsmall()
                                        .primary()
                                        .label("Run")
                                        .on_click(cx.listener(move |this, _ev, win, cx| {
                                            this.dispatch_command(&cmd_run, true, None, win, cx);
                                        })),
                                )
                                .child(
                                    Button::new(("history-del", idx))
                                        .xsmall()
                                        .ghost()
                                        .label("×")
                                        .on_click(cx.listener(move |this, _ev, _w, cx| {
                                            if let Some(intel) = &this.intel
                                                && intel.delete_history(entry_id)
                                            {
                                                this.reload_lists(cx);
                                                cx.notify();
                                            }
                                        })),
                                ),
                        ),
                );
            }
        }

        root.child(list).into_any_element()
    }
}
