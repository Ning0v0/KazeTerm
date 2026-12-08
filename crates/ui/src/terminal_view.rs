//! GPU-accelerated GPUI `TerminalView` canvas wired to [`TerminalEngine`] and [`SessionTransport`].

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    hash::Hash,
    ops::Range,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use core_types::{
    Bytes, ConnectionState, ExpectRule, RecordingFormat, RecordingStatus, SessionEvent,
    SessionTransport, TerminalSize, ZmodemDirection, ZmodemProgress, ZmodemState,
};
use gpui_kit::{
    App, BorderStyle, Bounds, ClipboardItem, Context, ElementInputHandler, EntityInputHandler,
    FocusHandle, Focusable, Font, FontFallbacks, FontFeatures, FontStyle, FontWeight, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, Keystroke, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, PathPromptOptions, Pixels, Point, Render,
    ScrollDelta as GpuiScrollDelta, ScrollEvent, ShapedLine, SharedString,
    StatefulInteractiveElement as _, StrikethroughStyle, Styled, Task, TextAlign, TextRun,
    UTF16Selection, UnderlineStyle, Window, canvas, component::ActiveTheme as _, div, fill,
    outline, point, px, size,
};
use intelligence::{CompletionKind, ExpectEngine};
use protocol::{
    SessionEventReceiver, TransportZmodemChannel, ZMODEM_CANCEL_SEQ, ZmodemDetector,
    ZmodemProgressCallback, receive_zmodem, send_zmodem,
};
use term_engine::{
    CellFlags, CellSide, CursorShape, HighlightEngine, HighlightStyle, ScrollDelta, SelectionKind,
    SessionRecorder, TerminalColor, TerminalEngine, TerminalNamedColor, TerminalSnapshot,
};

use crate::{
    prompt_tracker::{
        AutocompletePopupState, PromptInputTracker, PromptTrackerOutcome, compute_accept_delta,
    },
    terminal_input::{encode_keystroke, encode_paste, is_copy_shortcut, is_paste_shortcut},
    terminal_palette::{TerminalPalette, coalesce_row_backgrounds_with_highlights, rgb_bytes},
    workspace::WorkspaceHighlightHandle,
    workspace::intelligence_state::WorkspaceIntelligenceHandle,
    workspace::session_manager::WorkspaceVaultHandle,
};

fn record_terminal_vault_activity(cx: &App) {
    if let Some(handle) = cx.try_global::<WorkspaceVaultHandle>() {
        handle.idle_lock.record_activity();
    }
}

const FRAME_PACING_INTERVAL: Duration = Duration::from_millis(8);
/// Direction A terminal canvas inner padding (12px).
pub const TERMINAL_PADDING: f32 = 12.0;
pub const MAX_GLYPH_CACHE_ENTRIES: usize = 4096;
pub const GLYPH_CACHE_GEN_CAP: usize = MAX_GLYPH_CACHE_ENTRIES / 2;

pub(crate) fn tokio_handle() -> tokio::runtime::Handle {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .thread_name("kazeterm-io")
                .build()
                .expect("failed to initialize KazeTerm Tokio runtime")
        })
        .handle()
        .clone()
}

/// Encode `command` bytes for PTY injection, optionally appending `\r` when `execute` is `true`.
pub fn encode_injected_command(command: &str, execute: bool) -> Vec<u8> {
    if command.is_empty() && !execute {
        return Vec::new();
    }
    if execute {
        let mut buf = Vec::with_capacity(command.len() + 1);
        buf.extend_from_slice(command.as_bytes());
        buf.push(b'\r');
        buf
    } else {
        command.as_bytes().to_vec()
    }
}

pub type SessionStateHook = Arc<dyn Fn(&ConnectionState) + Send + Sync>;
pub type ZmodemSendPicker =
    Arc<dyn Fn() -> tokio::sync::oneshot::Receiver<Option<PathBuf>> + Send + Sync>;

/// Default host directory for auto-received Zmodem (`sz`) files.
pub fn default_downloads_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join("Downloads"))
        .unwrap_or_else(|| crate::workspace::layout::default_config_dir().join("downloads"))
}

/// Optional runtime hooks wired into [`spawn_session_pump_with_options`].
#[derive(Clone)]
pub struct SessionPumpOptions {
    pub on_state_change: Option<SessionStateHook>,
    pub expect_rules: Vec<ExpectRule>,
    pub recorder: Arc<Mutex<Option<Arc<SessionRecorder>>>>,
    pub zmodem_progress: Arc<Mutex<Option<ZmodemProgress>>>,
    pub zmodem_cancel: Arc<AtomicBool>,
    pub zmodem_send_picker: Option<ZmodemSendPicker>,
    pub zmodem_download_dir: PathBuf,
}

impl Default for SessionPumpOptions {
    fn default() -> Self {
        Self {
            on_state_change: None,
            expect_rules: Vec::new(),
            recorder: Arc::new(Mutex::new(None)),
            zmodem_progress: Arc::new(Mutex::new(None)),
            zmodem_cancel: Arc::new(AtomicBool::new(false)),
            zmodem_send_picker: None,
            zmodem_download_dir: default_downloads_dir(),
        }
    }
}

/// Spawn the background Tokio loop feeding PTY/SSH output into [`TerminalEngine`]
/// and flushing terminal query replies (e.g. DSR `\x1b[6n`) back to the transport.
pub fn spawn_session_pump(
    engine: Arc<TerminalEngine>,
    transport: Arc<dyn SessionTransport>,
    events: SessionEventReceiver,
) -> tokio::task::JoinHandle<()> {
    spawn_session_pump_with_options(engine, transport, events, SessionPumpOptions::default())
}

/// Spawn the PTY/SSH output pump while invoking `on_state_change` on connection state transitions.
pub fn spawn_session_pump_with_state_hook(
    engine: Arc<TerminalEngine>,
    transport: Arc<dyn SessionTransport>,
    events: SessionEventReceiver,
    on_state_change: Option<SessionStateHook>,
) -> tokio::task::JoinHandle<()> {
    let options = SessionPumpOptions {
        on_state_change,
        ..SessionPumpOptions::default()
    };
    spawn_session_pump_with_options(engine, transport, events, options)
}

async fn process_normal_terminal_bytes(
    bytes: &[u8],
    engine: &Arc<TerminalEngine>,
    transport: &Arc<dyn SessionTransport>,
    recorder: &Arc<Mutex<Option<Arc<SessionRecorder>>>>,
    expect_engine: &mut ExpectEngine,
) {
    if bytes.is_empty() {
        return;
    }
    engine.feed_bytes(bytes);
    for reply in engine.drain_pty_writes() {
        let _ = transport.send_input(Bytes::from(reply)).await;
    }
    let active_recorder = recorder.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(rec) = active_recorder {
        let _ = rec.record_output(bytes);
    }
    if expect_engine.is_active() {
        let actions = expect_engine.feed_bytes(bytes);
        for action in actions {
            let tx = Arc::clone(transport);
            tokio_handle().spawn(async move {
                if action.delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(action.delay_ms)).await;
                }
                let _ = tx
                    .send_input(Bytes::copy_from_slice(action.expose_bytes()))
                    .await;
            });
        }
    }
}

/// Spawn the background session I/O pump with Expect automation, Recording, and Zmodem hooks.
pub fn spawn_session_pump_with_options(
    engine: Arc<TerminalEngine>,
    transport: Arc<dyn SessionTransport>,
    mut events: SessionEventReceiver,
    options: SessionPumpOptions,
) -> tokio::task::JoinHandle<()> {
    tokio_handle().spawn(async move {
        let mut expect_engine = ExpectEngine::new_lossy(options.expect_rules);
        let mut zmodem_detector = ZmodemDetector::new();

        while let Some(event) = events.recv().await {
            match event {
                SessionEvent::Output(bytes) => {
                    let outcome = zmodem_detector.feed(&bytes);
                    if !outcome.passthrough.is_empty() {
                        process_normal_terminal_bytes(
                            &outcome.passthrough,
                            &engine,
                            &transport,
                            &options.recorder,
                            &mut expect_engine,
                        )
                        .await;
                    }

                    if let Some(detected) = outcome.detected {
                        options.zmodem_cancel.store(false, Ordering::Release);
                        let progress_slot = Arc::clone(&options.zmodem_progress);
                        *progress_slot.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(ZmodemProgress {
                                direction: detected.direction,
                                file_name: "negotiating".to_owned(),
                                bytes_transferred: 0,
                                total_bytes: None,
                                state: ZmodemState::Detecting,
                            });

                        let progress_cb: ZmodemProgressCallback = {
                            let slot = Arc::clone(&progress_slot);
                            Arc::new(move |prog| {
                                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(prog);
                            })
                        };

                        let status_msg = match detected.direction {
                            ZmodemDirection::Receive => {
                                let mut channel = TransportZmodemChannel {
                                    events: &mut events,
                                    transport: &transport,
                                    on_state_change: options.on_state_change.as_deref(),
                                };
                                match receive_zmodem(
                                    &mut channel,
                                    &detected.trigger_bytes,
                                    &options.zmodem_download_dir,
                                    &options.zmodem_cancel,
                                    Some(&progress_cb),
                                )
                                .await
                                {
                                    Ok(files) if files.is_empty() => {
                                        "\r\n[KazeTerm Zmodem] Transfer finished (0 files)\r\n"
                                            .to_owned()
                                    }
                                    Ok(files) => {
                                        let summary: Vec<String> = files
                                            .into_iter()
                                            .map(|f| {
                                                format!(
                                                    "{} ({} bytes -> {})",
                                                    f.file_name,
                                                    f.bytes,
                                                    f.saved_path.display()
                                                )
                                            })
                                            .collect();
                                        format!(
                                            "\r\n[KazeTerm Zmodem] Received {}\r\n",
                                            summary.join(", ")
                                        )
                                    }
                                    Err(err) => {
                                        format!("\r\n[KazeTerm Zmodem] Receive stopped: {err}\r\n")
                                    }
                                }
                            }
                            ZmodemDirection::Send => {
                                let selected_path = match &options.zmodem_send_picker {
                                    Some(picker) => picker().await.ok().flatten(),
                                    None => None,
                                };
                                if let Some(path) = selected_path {
                                    let mut channel = TransportZmodemChannel {
                                        events: &mut events,
                                        transport: &transport,
                                        on_state_change: options.on_state_change.as_deref(),
                                    };
                                    match send_zmodem(
                                        &mut channel,
                                        &detected.trigger_bytes,
                                        &path,
                                        &options.zmodem_cancel,
                                        Some(&progress_cb),
                                    )
                                    .await
                                    {
                                        Ok(sent) => format!(
                                            "\r\n[KazeTerm Zmodem] Sent {} ({} bytes)\r\n",
                                            sent.file_name, sent.bytes
                                        ),
                                        Err(err) => {
                                            format!("\r\n[KazeTerm Zmodem] Send stopped: {err}\r\n")
                                        }
                                    }
                                } else {
                                    let _ = transport
                                        .send_input(Bytes::from_static(ZMODEM_CANCEL_SEQ))
                                        .await;
                                    "\r\n[KazeTerm Zmodem] Upload cancelled\r\n".to_owned()
                                }
                            }
                        };

                        *progress_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        zmodem_detector.reset();
                        engine.feed_bytes(status_msg.as_bytes());
                    }
                }
                SessionEvent::StateChanged(state) => {
                    if let Some(hook) = &options.on_state_change {
                        hook(&state);
                    }
                    if matches!(state, ConnectionState::Disconnected { .. }) {
                        break;
                    }
                }
                SessionEvent::CwdChanged(_)
                | SessionEvent::PromptMark { .. }
                | SessionEvent::SysMetrics(_) => {}
            }
        }
    })
}

/// Monospace font configuration with Nerd Font and CJK fallback chain.
#[derive(Debug, Clone)]
pub struct TerminalFontConfig {
    pub family: SharedString,
    pub fallbacks: Vec<String>,
    pub size_px: f32,
    pub line_height_ratio: f32,
}

impl Default for TerminalFontConfig {
    fn default() -> Self {
        #[cfg(target_os = "macos")]
        let family = SharedString::from("Menlo");
        #[cfg(target_os = "windows")]
        let family = SharedString::from("Cascadia Mono");
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let family = SharedString::from("DejaVu Sans Mono");

        Self {
            family,
            fallbacks: vec![
                "JetBrains Mono".to_owned(),
                "Symbols Nerd Font Mono".to_owned(),
                "PingFang SC".to_owned(),
                "Hiragino Sans GB".to_owned(),
                "Microsoft YaHei".to_owned(),
                "Noto Sans CJK SC".to_owned(),
                "Apple Color Emoji".to_owned(),
                "Segoe UI Emoji".to_owned(),
                "Noto Color Emoji".to_owned(),
            ],
            size_px: 14.0,
            line_height_ratio: 1.35,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct GlyphKey {
    ch: char,
    zerowidth: Option<Box<[char]>>,
    bold: bool,
    italic: bool,
    underline: bool,
    wavy: bool,
    strikethrough: bool,
    fg_bits: [u32; 4],
}

/// Format a base cell character plus any trailing zero-width combining codepoints
/// (combining diacritics, variation selectors, or Emoji ZWJ sequences) for shaping.
pub fn format_cell_cluster(ch: char, zerowidth: Option<&[char]>) -> String {
    match zerowidth {
        None | Some([]) => {
            let mut s = String::with_capacity(ch.len_utf8());
            s.push(ch);
            s
        }
        Some(extra) => {
            let mut s = String::with_capacity(ch.len_utf8() + extra.len() * 4);
            s.push(ch);
            for &zw in extra {
                s.push(zw);
            }
            s
        }
    }
}

/// Bounded two-generation LRU cache (`hot` + `cold`, total `<= 2 * half_cap`) avoiding full-cache flush cliffs.
#[derive(Debug, Clone)]
pub struct BoundedGlyphMap<K, V> {
    half_cap: usize,
    hot: HashMap<K, V>,
    cold: HashMap<K, V>,
}

impl<K: Eq + Hash, V> BoundedGlyphMap<K, V> {
    pub fn new(half_cap: usize) -> Self {
        let cap = half_cap.max(1);
        Self {
            half_cap: cap,
            hot: HashMap::with_capacity(cap),
            cold: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.hot.len() + self.cold.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hot.is_empty() && self.cold.is_empty()
    }

    pub fn clear(&mut self) {
        self.hot.clear();
        self.cold.clear();
    }

    pub fn get(&mut self, key: &K) -> Option<&V>
    where
        K: Clone,
    {
        if self.hot.contains_key(key) {
            return self.hot.get(key);
        }
        let val = self.cold.remove(key)?;
        if self.hot.len() >= self.half_cap {
            self.cold = std::mem::take(&mut self.hot);
        }
        self.hot.insert(key.clone(), val);
        self.hot.get(key)
    }

    pub fn insert(&mut self, key: K, val: V) {
        self.cold.remove(&key);
        if !self.hot.contains_key(&key) && self.hot.len() >= self.half_cap {
            self.cold = std::mem::take(&mut self.hot);
        }
        self.hot.insert(key, val);
    }
}

struct GlyphCache {
    font_size_bits: u32,
    scale_bits: u32,
    entries: BoundedGlyphMap<GlyphKey, ShapedLine>,
}

impl GlyphCache {
    fn new() -> Self {
        Self {
            font_size_bits: 0,
            scale_bits: 0,
            entries: BoundedGlyphMap::new(GLYPH_CACHE_GEN_CAP),
        }
    }

    fn ensure_scale(&mut self, font_size: f32, scale_factor: f32) {
        let f_bits = font_size.to_bits();
        let s_bits = scale_factor.to_bits();
        if self.font_size_bits != f_bits || self.scale_bits != s_bits {
            self.entries.clear();
            self.font_size_bits = f_bits;
            self.scale_bits = s_bits;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn get_or_shape(
        &mut self,
        ch: char,
        zerowidth: Option<&[char]>,
        flags: CellFlags,
        fg: Hsla,
        font_size: Pixels,
        base_font: &Font,
        window: &Window,
    ) -> ShapedLine {
        let normalized_zw = zerowidth
            .filter(|z| !z.is_empty())
            .map(|z| z.to_vec().into_boxed_slice());
        let key = GlyphKey {
            ch,
            zerowidth: normalized_zw,
            bold: flags.is_bold(),
            italic: flags.is_italic(),
            underline: flags.has_any_underline(),
            wavy: flags.contains(CellFlags::UNDERCURL),
            strikethrough: flags.is_strikethrough(),
            fg_bits: [
                fg.h.to_bits(),
                fg.s.to_bits(),
                fg.l.to_bits(),
                fg.a.to_bits(),
            ],
        };

        if let Some(cached) = self.entries.get(&key) {
            return cached.clone();
        }

        let mut font = base_font.clone();
        if key.bold {
            font.weight = FontWeight::BOLD;
        }
        if key.italic {
            font.style = FontStyle::Italic;
        }

        let text = format_cell_cluster(ch, key.zerowidth.as_deref());
        let run = TextRun {
            len: text.len(),
            font,
            color: fg,
            background_color: None,
            underline: key.underline.then_some(UnderlineStyle {
                thickness: px(1.0),
                color: Some(fg),
                wavy: key.wavy,
            }),
            strikethrough: key.strikethrough.then_some(StrikethroughStyle {
                thickness: px(1.0),
                color: Some(fg),
            }),
        };

        let shaped = window
            .text_system()
            .shape_line(text.into(), font_size, &[run], None);
        self.entries.insert(key, shaped.clone());
        shaped
    }
}

pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

pub fn utf16_offset_to_byte(s: &str, utf16_offset: usize) -> usize {
    let mut acc = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if acc >= utf16_offset {
            return byte_idx;
        }
        acc += ch.len_utf16();
    }
    s.len()
}

pub fn utf16_range_to_utf8(s: &str, range_utf16: Range<usize>) -> (Range<usize>, Range<usize>) {
    let total = utf16_len(s);
    let start_16 = range_utf16.start.min(total);
    let end_16 = range_utf16.end.clamp(start_16, total);
    let start_b = utf16_offset_to_byte(s, start_16);
    let end_b = utf16_offset_to_byte(s, end_16);
    (start_16..end_16, start_b..end_b)
}

/// Pure-Rust IME preedit/marked composition buffer for [`TerminalView`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ImeState {
    marked_text: Option<String>,
    marked_selected_utf16: Option<Range<usize>>,
}

impl ImeState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_composing(&self) -> bool {
        self.marked_text.as_deref().is_some_and(|s| !s.is_empty())
    }

    pub fn marked_text(&self) -> Option<&str> {
        self.marked_text.as_deref().filter(|s| !s.is_empty())
    }

    pub fn marked_range_utf16(&self) -> Option<Range<usize>> {
        self.marked_text().map(|s| 0..utf16_len(s))
    }

    pub fn selected_range_utf16(&self) -> UTF16Selection {
        match self.marked_text() {
            Some(text) => {
                let total = utf16_len(text);
                let range = self
                    .marked_selected_utf16
                    .as_ref()
                    .map(|r| r.start.min(total)..r.end.min(total))
                    .unwrap_or(total..total);
                UTF16Selection {
                    range,
                    reversed: false,
                }
            }
            None => UTF16Selection {
                range: 0..0,
                reversed: false,
            },
        }
    }

    pub fn text_for_range_utf16(&self, range: Range<usize>) -> Option<(Range<usize>, String)> {
        let text = self.marked_text()?;
        let (adj_16, byte_range) = utf16_range_to_utf8(text, range);
        Some((adj_16, text[byte_range].to_owned()))
    }

    pub fn set_marked(&mut self, new_text: &str, new_selected_range: Option<Range<usize>>) {
        if new_text.is_empty() {
            self.unmark();
            return;
        }
        let total = utf16_len(new_text);
        self.marked_text = Some(new_text.to_owned());
        self.marked_selected_utf16 = new_selected_range
            .map(|r| r.start.min(total)..r.end.min(total))
            .or(Some(total..total));
    }

    pub fn unmark(&mut self) {
        self.marked_text = None;
        self.marked_selected_utf16 = None;
    }

    pub fn commit(&mut self, text: &str) -> String {
        self.unmark();
        text.to_owned()
    }
}

/// Return `true` when autocomplete popup/queries must be suppressed (IME preedit, alt-screen, etc.).
pub fn should_suppress_autocomplete(
    autocomplete_enabled: bool,
    is_alt_screen: bool,
    ime: &ImeState,
    prompt: &PromptInputTracker,
) -> bool {
    !autocomplete_enabled
        || is_alt_screen
        || ime.is_composing()
        || prompt.is_suppressed()
        || prompt.buffer().is_empty()
        || prompt.buffer().starts_with(char::is_whitespace)
}

/// Compute effective inline ghost text, suppressed whenever the OS IME is actively composing.
pub fn effective_autocomplete_ghost_text(
    ime: &ImeState,
    popup: &AutocompletePopupState,
    prompt: &PromptInputTracker,
) -> Option<String> {
    if ime.is_composing() {
        None
    } else {
        popup.ghost_text(prompt.buffer(), prompt.cursor_byte())
    }
}

/// Return `true` when `ks` is an unmodified printable keystroke that should flow through
/// the OS IME / `EntityInputHandler` rather than being sent raw from `handle_key_down`.
pub fn is_direct_text_keystroke(ks: &Keystroke) -> bool {
    let mods = ks.modifiers;
    if mods.control || mods.alt || mods.platform || mods.function {
        return false;
    }
    let key_lower = ks.key.to_ascii_lowercase();
    if matches!(
        key_lower.as_str(),
        "enter"
            | "return"
            | "tab"
            | "backspace"
            | "escape"
            | "delete"
            | "insert"
            | "up"
            | "down"
            | "left"
            | "right"
            | "home"
            | "end"
            | "pageup"
            | "pagedown"
    ) {
        return false;
    }
    ks.key_char
        .as_deref()
        .is_some_and(|s| !s.is_empty() && !s.chars().all(char::is_control))
        || key_lower == "space"
}

/// Map a window-space pointer position against the padded inner terminal canvas bounds.
pub fn cell_from_viewport_position(
    position: Point<Pixels>,
    bounds: Bounds<Pixels>,
    cell_w: Pixels,
    cell_h: Pixels,
    cols: usize,
    rows: usize,
) -> (usize, usize, CellSide) {
    let cw = f32::from(cell_w).max(1.0);
    let ch = f32::from(cell_h).max(1.0);
    let rel_x = (f32::from(position.x) - f32::from(bounds.origin.x)).max(0.0);
    let rel_y = (f32::from(position.y) - f32::from(bounds.origin.y)).max(0.0);
    let col = ((rel_x / cw).floor() as usize).min(cols.saturating_sub(1));
    let row = ((rel_y / ch).floor() as usize).min(rows.saturating_sub(1));
    let frac_x = rel_x - (col as f32) * cw;
    let side = if frac_x < cw * 0.5 {
        CellSide::Left
    } else {
        CellSide::Right
    };
    (row, col, side)
}

/// Compute grid dimensions from the padded inner canvas bounds.
pub fn grid_size_from_bounds(bounds: Bounds<Pixels>, cell_w: Pixels, cell_h: Pixels) -> (u16, u16) {
    let cw = f32::from(cell_w).max(1.0);
    let ch = f32::from(cell_h).max(1.0);
    (
        ((f32::from(bounds.size.width) / cw).floor() as u16).max(2),
        ((f32::from(bounds.size.height) / ch).floor() as u16).max(1),
    )
}

struct TerminalPrepaintState {
    snapshot: TerminalSnapshot,
    cell_width: Pixels,
    cell_height: Pixels,
}

/// GPU-accelerated GPUI terminal view rendering a [`TerminalEngine`] backed by [`SessionTransport`].
pub struct TerminalView {
    engine: Arc<TerminalEngine>,
    transport: Arc<dyn SessionTransport>,
    session_label: Option<String>,
    focus_handle: FocusHandle,
    palette: TerminalPalette,
    font_config: TerminalFontConfig,
    base_font: Font,
    glyph_cache: Rc<RefCell<GlyphCache>>,
    bounds_cell: Rc<Cell<Bounds<Pixels>>>,
    cell_metrics: Rc<Cell<(Pixels, Pixels)>>,
    last_cursor: Rc<Cell<(usize, usize)>>,
    last_size: Rc<Cell<TerminalSize>>,
    prompt_tracker: PromptInputTracker,
    autocomplete: AutocompletePopupState,
    ime: ImeState,
    last_ime_cursor: Option<(usize, usize)>,
    highlight_enabled: bool,
    is_selecting: bool,
    scroll_pixel_remainder: f32,
    recorder: Arc<Mutex<Option<Arc<SessionRecorder>>>>,
    zmodem_progress: Arc<Mutex<Option<ZmodemProgress>>>,
    zmodem_cancel: Arc<AtomicBool>,
    pump_task: tokio::task::JoinHandle<()>,
    _zmodem_picker_task: Task<()>,
    _pacing_task: Task<()>,
}

impl TerminalView {
    /// Construct a new [`TerminalView`], launching both the PTY output pump and ~120Hz dirty-flag pacing timer.
    pub fn new(
        engine: Arc<TerminalEngine>,
        transport: Arc<dyn SessionTransport>,
        events: SessionEventReceiver,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_state_hook(engine, transport, events, None, cx)
    }

    /// Construct a [`TerminalView`] with an optional [`SessionStateHook`] triggered on reconnect transitions.
    pub fn new_with_state_hook(
        engine: Arc<TerminalEngine>,
        transport: Arc<dyn SessionTransport>,
        events: SessionEventReceiver,
        on_state_change: Option<SessionStateHook>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_options(engine, transport, events, on_state_change, Vec::new(), cx)
    }

    /// Construct a [`TerminalView`] with reconnect hook and Expect login automation rules.
    pub fn new_with_options(
        engine: Arc<TerminalEngine>,
        transport: Arc<dyn SessionTransport>,
        events: SessionEventReceiver,
        on_state_change: Option<SessionStateHook>,
        expect_rules: Vec<ExpectRule>,
        cx: &mut Context<Self>,
    ) -> Self {
        let recorder = Arc::new(Mutex::new(None));
        let zmodem_progress = Arc::new(Mutex::new(None));
        let zmodem_cancel = Arc::new(AtomicBool::new(false));
        let (zmodem_pick_tx, mut zmodem_pick_rx) =
            tokio::sync::mpsc::unbounded_channel::<tokio::sync::oneshot::Sender<Option<PathBuf>>>();
        let zmodem_picker_task = cx.spawn(async move |_this, cx| {
            while let Some(reply_tx) = zmodem_pick_rx.recv().await {
                let receiver = cx.update(|cx| {
                    cx.prompt_for_paths(PathPromptOptions {
                        files: true,
                        directories: false,
                        multiple: false,
                        prompt: Some("Select file to upload via Zmodem (rz)".into()),
                    })
                });
                let picked = receiver
                    .await
                    .ok()
                    .and_then(|res| res.ok())
                    .flatten()
                    .and_then(|paths| paths.into_iter().next());
                let _ = reply_tx.send(picked);
            }
        });
        let zmodem_send_picker: ZmodemSendPicker = Arc::new(move || {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let _ = zmodem_pick_tx.send(tx);
            rx
        });

        let pump_task = spawn_session_pump_with_options(
            Arc::clone(&engine),
            Arc::clone(&transport),
            events,
            SessionPumpOptions {
                on_state_change,
                expect_rules,
                recorder: Arc::clone(&recorder),
                zmodem_progress: Arc::clone(&zmodem_progress),
                zmodem_cancel: Arc::clone(&zmodem_cancel),
                zmodem_send_picker: Some(zmodem_send_picker),
                zmodem_download_dir: default_downloads_dir(),
            },
        );
        let pacing_engine = Arc::clone(&engine);
        let pacing_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(FRAME_PACING_INTERVAL).await;
                if pacing_engine.take_dirty() {
                    let keep_going = this.update(cx, |_, cx| cx.notify()).is_ok();
                    if !keep_going {
                        break;
                    }
                } else if this.upgrade().is_none() {
                    break;
                }
            }
        });

        let font_config = TerminalFontConfig::default();
        let base_font = Font {
            family: font_config.family.clone(),
            features: FontFeatures::default(),
            fallbacks: Some(FontFallbacks::from_fonts(font_config.fallbacks.clone())),
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
        };

        let (cols, rows) = engine.size();
        let initial_size = TerminalSize::new(cols as u16, rows as u16);

        Self {
            engine,
            transport,
            session_label: None,
            focus_handle: cx.focus_handle(),
            palette: TerminalPalette::default(),
            font_config,
            base_font,
            glyph_cache: Rc::new(RefCell::new(GlyphCache::new())),
            bounds_cell: Rc::new(Cell::new(Bounds::default())),
            cell_metrics: Rc::new(Cell::new((px(8.0), px(18.0)))),
            last_cursor: Rc::new(Cell::new((0, 0))),
            last_size: Rc::new(Cell::new(initial_size)),
            prompt_tracker: PromptInputTracker::new(),
            autocomplete: AutocompletePopupState::new(),
            ime: ImeState::default(),
            last_ime_cursor: None,
            highlight_enabled: true,
            is_selecting: false,
            scroll_pixel_remainder: 0.0,
            recorder,
            zmodem_progress,
            zmodem_cancel,
            pump_task,
            _zmodem_picker_task: zmodem_picker_task,
            _pacing_task: pacing_task,
        }
    }

    /// Attach a human-readable session title used to tag recorded command history entries.
    pub fn with_session_label(mut self, label: impl Into<String>) -> Self {
        let trimmed = label.into();
        if !trimmed.trim().is_empty() {
            self.session_label = Some(trimmed);
        }
        self
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    pub fn grid_size(&self) -> (usize, usize) {
        self.engine.size()
    }

    pub fn engine(&self) -> &Arc<TerminalEngine> {
        &self.engine
    }

    pub fn transport(&self) -> Arc<dyn SessionTransport> {
        Arc::clone(&self.transport)
    }

    /// Return the latest `OSC 7` working directory decoded for this terminal, if any.
    pub fn working_dir(&self) -> Option<String> {
        self.engine.working_dir()
    }

    pub fn session_label(&self) -> Option<&str> {
        self.session_label.as_deref()
    }

    pub fn set_recorder(&self, next: Option<Arc<SessionRecorder>>) -> Option<Arc<SessionRecorder>> {
        let mut slot = self.recorder.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::replace(&mut *slot, next)
    }

    pub fn recording_status(&self) -> RecordingStatus {
        match self
            .recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            Some(rec) => rec.status(),
            None => RecordingStatus::Idle,
        }
    }

    pub fn recording_format(&self) -> Option<RecordingFormat> {
        self.recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|rec| rec.is_active())
            .map(|rec| rec.metadata().format)
    }

    pub fn zmodem_progress(&self) -> Option<ZmodemProgress> {
        self.zmodem_progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn cancel_zmodem(&self) {
        self.zmodem_cancel.store(true, Ordering::Release);
    }

    /// Toggle viewport Regex keyword highlighting and return the new enabled state.
    pub fn toggle_keyword_highlighting(&mut self, cx: &mut Context<Self>) -> bool {
        let next = if let Some(handle) = cx.try_global::<WorkspaceHighlightHandle>() {
            handle
                .engine
                .write()
                .expect("highlight write lock")
                .toggle_enabled()
        } else {
            self.highlight_enabled = !self.highlight_enabled;
            self.highlight_enabled
        };
        cx.notify();
        next
    }

    /// Update the fallback terminal palette and schedule a repaint.
    pub fn set_palette(&mut self, palette: TerminalPalette, cx: &mut Context<Self>) {
        self.palette = palette;
        cx.notify();
    }

    /// Encode `command` for PTY injection, optionally appending `\r` to execute it.
    pub fn inject_command(&mut self, command: &str, execute: bool, cx: &mut Context<Self>) {
        let bytes = encode_injected_command(command, execute);
        if bytes.is_empty() {
            return;
        }

        if execute {
            self.prompt_tracker.reset();
        } else {
            self.prompt_tracker.insert_str(command);
        }
        self.autocomplete.clear();
        self.engine.scroll_to_bottom();
        self.send_bytes(bytes);
        cx.notify();
    }

    /// Abort the output pump and asynchronously close the underlying transport immediately.
    pub fn close_transport(&self) {
        self.zmodem_cancel.store(true, Ordering::Release);
        self.pump_task.abort();
        if let Some(rec) = self
            .recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            tokio_handle().spawn_blocking(move || {
                let _ = rec.finish();
            });
        }
        let transport = Arc::clone(&self.transport);
        tokio_handle().spawn(async move {
            let _ = transport.close().await;
        });
    }

    fn send_bytes(&self, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        let transport = Arc::clone(&self.transport);
        tokio_handle().spawn(async move {
            let _ = transport.send_input(Bytes::from(bytes)).await;
        });
    }

    fn point_to_cell(&self, position: Point<Pixels>) -> (usize, usize, CellSide) {
        let bounds = self.bounds_cell.get();
        let (cell_w, cell_h) = self.cell_metrics.get();
        let (cols, rows) = self.engine.size();
        cell_from_viewport_position(position, bounds, cell_w, cell_h, cols, rows)
    }

    fn refresh_autocomplete(&mut self, snap: &TerminalSnapshot, cx: &App) {
        let Some(intel) = cx.try_global::<WorkspaceIntelligenceHandle>() else {
            self.autocomplete.clear();
            return;
        };
        let buf = self.prompt_tracker.buffer();
        if should_suppress_autocomplete(
            intel.state.autocomplete_enabled(),
            snap.is_alt_screen(),
            &self.ime,
            &self.prompt_tracker,
        ) {
            self.autocomplete.clear();
            return;
        }
        let cands = intel
            .state
            .complete(buf, self.prompt_tracker.cursor_byte(), 8);
        self.autocomplete.update(buf, cands);
    }

    fn commit_text_input(&mut self, text: &str, cx: &mut Context<Self>) {
        record_terminal_vault_activity(cx);
        if text.is_empty() {
            return;
        }
        let snap = self.engine.snapshot();
        self.last_cursor.set((snap.cursor.row, snap.cursor.col));
        let cursor_row_text = snap.line_text(snap.cursor.row);
        self.prompt_tracker
            .handle_paste(text, snap.is_alt_screen(), cursor_row_text.as_deref());
        self.refresh_autocomplete(&snap, cx);
        self.engine.scroll_to_bottom();
        self.send_bytes(text.as_bytes().to_vec());
        cx.notify();
    }

    fn accept_completion_at(&mut self, idx: usize, cx: &mut Context<Self>) -> bool {
        let Some(cand) = self.autocomplete.candidates.get(idx).cloned() else {
            return false;
        };
        let Some(delta) = compute_accept_delta(
            self.prompt_tracker.buffer(),
            self.prompt_tracker.cursor_byte(),
            &cand,
        ) else {
            return false;
        };
        let bytes = delta.to_pty_bytes();
        self.prompt_tracker.apply_accept_delta(&delta);
        self.autocomplete.clear();
        self.engine.scroll_to_bottom();
        self.send_bytes(bytes);
        cx.notify();
        true
    }

    fn accept_selected_completion(&mut self, cx: &mut Context<Self>) -> bool {
        let idx = self.autocomplete.selected_index;
        self.accept_completion_at(idx, cx)
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        record_terminal_vault_activity(cx);
        if is_copy_shortcut(&event.keystroke) {
            if let Some(text) = self.engine.selected_text()
                && !text.is_empty()
            {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            cx.stop_propagation();
            return;
        }

        if is_paste_shortcut(&event.keystroke) {
            if let Some(item) = cx.read_from_clipboard()
                && let Some(text) = item.text()
                && !text.is_empty()
            {
                let snap = self.engine.snapshot();
                let cursor_row_text = snap.line_text(snap.cursor.row);
                self.prompt_tracker.handle_paste(
                    &text,
                    snap.is_alt_screen(),
                    cursor_row_text.as_deref(),
                );
                self.refresh_autocomplete(&snap, cx);
                self.engine.scroll_to_bottom();
                self.send_bytes(encode_paste(&text, snap.bracketed_paste));
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }

        let mods = event.keystroke.modifiers;
        if self.ime.is_composing() && !mods.control && !mods.alt && !mods.platform {
            // Allow OS IME candidate window to handle Enter/Escape/Backspace/Arrows/Space.
            return;
        }

        if is_direct_text_keystroke(&event.keystroke) {
            // Let unmodified printable characters flow to GPUI's `EntityInputHandler` / OS IME
            // without duplicating bytes here.
            return;
        }

        let snap = self.engine.snapshot();
        self.last_cursor.set((snap.cursor.row, snap.cursor.col));

        if snap.is_alt_screen() {
            if !self.prompt_tracker.is_empty() || self.autocomplete.is_visible() {
                self.prompt_tracker.reset();
                self.autocomplete.clear();
            }
            if let Some(bytes) = encode_keystroke(&event.keystroke, snap.app_cursor_mode) {
                self.engine.scroll_to_bottom();
                self.send_bytes(bytes);
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }

        let key_lower = event.keystroke.key.to_ascii_lowercase();

        if self.autocomplete.is_visible() {
            if key_lower == "escape" && !mods.control && !mods.alt && !mods.shift && !mods.platform
            {
                self.autocomplete.dismiss(self.prompt_tracker.buffer());
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if (key_lower == "down" && !mods.control && !mods.alt && !mods.platform)
                || (key_lower == "n" && mods.control && !mods.alt && !mods.platform)
            {
                self.autocomplete.select_next();
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if (key_lower == "up" && !mods.control && !mods.alt && !mods.platform)
                || (key_lower == "p" && mods.control && !mods.alt && !mods.platform)
            {
                self.autocomplete.select_prev();
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if key_lower == "tab"
                && !mods.control
                && !mods.alt
                && !mods.shift
                && !mods.platform
                && self.accept_selected_completion(cx)
            {
                cx.stop_propagation();
                return;
            }
        }

        if key_lower == "right"
            && !mods.control
            && !mods.alt
            && !mods.shift
            && !mods.platform
            && self
                .autocomplete
                .ghost_text(
                    self.prompt_tracker.buffer(),
                    self.prompt_tracker.cursor_byte(),
                )
                .is_some()
            && self.accept_selected_completion(cx)
        {
            cx.stop_propagation();
            return;
        }

        let cursor_row_text = snap.line_text(snap.cursor.row);
        let outcome = self.prompt_tracker.handle_keystroke(
            &event.keystroke,
            false,
            cursor_row_text.as_deref(),
        );
        match outcome {
            PromptTrackerOutcome::Updated => self.refresh_autocomplete(&snap, cx),
            PromptTrackerOutcome::Aborted => self.autocomplete.clear(),
            PromptTrackerOutcome::Submitted(maybe_cmd) => {
                self.autocomplete.clear();
                if let Some(cmd) = maybe_cmd
                    && let Some(intel) = cx.try_global::<WorkspaceIntelligenceHandle>()
                {
                    intel.state.record_command(
                        cmd,
                        self.session_label.clone(),
                        snap.working_dir.clone(),
                    );
                }
            }
            PromptTrackerOutcome::Ignored => {
                if self.prompt_tracker.is_empty() || self.prompt_tracker.is_suppressed() {
                    self.autocomplete.clear();
                }
            }
        }

        if let Some(bytes) = encode_keystroke(&event.keystroke, snap.app_cursor_mode) {
            self.engine.scroll_to_bottom();
            self.send_bytes(bytes);
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn handle_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        record_terminal_vault_activity(cx);
        window.focus(&self.focus_handle, cx);
        let (row, col, side) = self.point_to_cell(event.position);
        let snap = self.engine.snapshot();
        if let Some(block_id) = snap.summary_block_at_row(row) {
            self.engine.toggle_fold_block(block_id);
            cx.notify();
            return;
        }
        let kind = if event.modifiers.alt {
            SelectionKind::Block
        } else if event.click_count >= 3 {
            SelectionKind::Lines
        } else if event.click_count == 2 {
            SelectionKind::Semantic
        } else {
            SelectionKind::Normal
        };

        self.is_selecting = true;
        self.engine.start_selection(row, col, kind, side);
        cx.notify();
    }

    fn handle_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_selecting || event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let (row, col, side) = self.point_to_cell(event.position);
        self.engine.update_selection(row, col, side);
        cx.notify();
    }

    fn handle_mouse_up(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.is_selecting = false;
    }

    fn handle_scroll_wheel(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (_, cell_h) = self.cell_metrics.get();
        let ch = f32::from(cell_h).max(1.0);

        let lines_delta = match event.delta {
            GpuiScrollDelta::Lines(delta) => delta.y.round() as i32,
            GpuiScrollDelta::Pixels(delta) => {
                let total = self.scroll_pixel_remainder + f32::from(delta.y);
                let lines = (total / ch).trunc() as i32;
                self.scroll_pixel_remainder = total - (lines as f32) * ch;
                lines
            }
        };

        if lines_delta != 0 {
            self.engine.scroll_display(ScrollDelta::Lines(lines_delta));
            cx.notify();
        }
    }
}

impl Drop for TerminalView {
    fn drop(&mut self) {
        self.zmodem_cancel.store(true, Ordering::Release);
        self.pump_task.abort();
        if let Some(rec) = self
            .recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            tokio_handle().spawn_blocking(move || {
                let _ = rec.finish();
            });
        }
        let transport = Arc::clone(&self.transport);
        tokio_handle().spawn(async move {
            let _ = transport.close().await;
        });
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let (adj, text) = self.ime.text_for_range_utf16(range)?;
        *adjusted_range = Some(adj);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(self.ime.selected_range_utf16())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.ime.marked_range_utf16()
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.ime.is_composing() {
            self.ime.unmark();
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let committed = self.ime.commit(text);
        if committed.is_empty() {
            cx.notify();
        } else {
            self.commit_text_input(&committed, cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime.set_marked(new_text, new_selected_range);
        if self.ime.is_composing() {
            self.autocomplete.clear();
        }
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (cw, ch) = self.cell_metrics.get();
        let (row, col) = self.last_cursor.get();
        let x_offset = px(((col + range_utf16.start) as f32) * f32::from(cw));
        let y_offset = px((row as f32) * f32::from(ch));
        Some(Bounds::new(
            point(
                element_bounds.origin.x + x_offset,
                element_bounds.origin.y + y_offset,
            ),
            size(cw.max(px(1.0)), ch.max(px(1.0))),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let text = self.ime.marked_text()?;
        let bounds = self.bounds_cell.get();
        let (cw, _) = self.cell_metrics.get();
        let (_, col) = self.last_cursor.get();
        let cursor_x = f32::from(bounds.origin.x) + (col as f32) * f32::from(cw);
        let rel_cells = ((f32::from(point.x) - cursor_x) / f32::from(cw).max(1.0)).max(0.0);
        Some((rel_cells.round() as usize).min(utf16_len(text)))
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.engine.is_alt_screen()
            && (self.autocomplete.is_visible() || !self.prompt_tracker.is_empty())
        {
            self.prompt_tracker.reset();
            self.autocomplete.clear();
        }

        let engine = Arc::clone(&self.engine);
        let transport = Arc::clone(&self.transport);
        let ime_entity = cx.entity().clone();
        let ime_focus_handle = self.focus_handle.clone();
        let ime_marked_text = self.ime.marked_text().map(str::to_owned);
        let ime_composing = self.ime.is_composing();
        let palette = cx
            .try_global::<crate::theme::ActiveAppTheme>()
            .map(|active| active.palette.clone())
            .unwrap_or_else(|| self.palette.clone());
        let highlight_engine = cx
            .try_global::<WorkspaceHighlightHandle>()
            .map(|h| Arc::clone(&h.engine));
        let local_highlight_enabled = self.highlight_enabled;
        let prepaint_palette = palette.clone();
        let font_size_px = self.font_config.size_px;
        let line_height_ratio = self.font_config.line_height_ratio;
        let base_font = self.base_font.clone();
        let prepaint_base_font = base_font.clone();
        let glyph_cache = Rc::clone(&self.glyph_cache);
        let prepaint_glyph_cache = Rc::clone(&glyph_cache);
        let bounds_cell = Rc::clone(&self.bounds_cell);
        let cell_metrics = Rc::clone(&self.cell_metrics);
        let last_cursor = Rc::clone(&self.last_cursor);
        let last_size = Rc::clone(&self.last_size);
        let resize_recorder = Arc::clone(&self.recorder);
        let ghost_text =
            effective_autocomplete_ghost_text(&self.ime, &self.autocomplete, &self.prompt_tracker);

        let cur_snap_pos = self.last_cursor.get();
        if self.focus_handle.is_focused(window) {
            if self.last_ime_cursor != Some(cur_snap_pos) {
                self.last_ime_cursor = Some(cur_snap_pos);
                window.invalidate_character_coordinates();
            }
        } else if self.last_ime_cursor.is_some() {
            self.last_ime_cursor = None;
        }

        // Copy theme colors upfront before attaching popup listeners.
        let theme = cx.theme();
        let popup_bg = theme.muted;
        let popup_panel = theme.secondary;
        let popup_border = theme.border;
        let popup_fg = theme.foreground;
        let popup_muted = theme.muted_foreground;
        let popup_accent = theme.accent;
        let popup_accent_fg = theme.accent_foreground;
        let popup_success = theme.success_foreground;
        let popup_warning = theme.warning_foreground;

        let popup_el = if self.autocomplete.is_visible() && !ime_composing {
            let bounds = self.bounds_cell.get();
            let (cell_w, cell_h) = self.cell_metrics.get();
            let (cursor_row, cursor_col) = self.last_cursor.get();
            let cw = f32::from(cell_w).max(1.0);
            let ch = f32::from(cell_h).max(1.0);
            let popup_w_px = 440.0_f32;
            let row_h_px = 24.0_f32;
            let popup_h_px =
                (self.autocomplete.candidates.len() as f32 * row_h_px + 28.0).min(240.0);
            let vw = f32::from(bounds.size.width).max(popup_w_px + 16.0);
            let vh = f32::from(bounds.size.height).max(96.0);
            let left_px = ((cursor_col as f32) * cw).clamp(4.0, (vw - popup_w_px - 4.0).max(4.0))
                + TERMINAL_PADDING;
            let below_top = ((cursor_row + 1) as f32) * ch + 2.0 + TERMINAL_PADDING;
            let above_top =
                ((cursor_row as f32) * ch - popup_h_px - 2.0).max(4.0) + TERMINAL_PADDING;
            let top_px = if below_top + popup_h_px <= vh - 4.0 {
                below_top
            } else {
                above_top
            };

            let mut panel = div()
                .id("term-autocomplete-popup")
                .absolute()
                .left(px(left_px))
                .top(px(top_px))
                .w(px(popup_w_px))
                .flex()
                .flex_col()
                .rounded(px(crate::theme::RADIUS_POPUP))
                .border_1()
                .border_color(popup_border)
                .bg(popup_bg)
                .p(px(4.0))
                .gap(px(2.0));

            let selected_idx = self.autocomplete.selected_index;
            for (idx, cand) in self.autocomplete.candidates.iter().enumerate() {
                let is_sel = idx == selected_idx;
                let badge = match cand.kind {
                    CompletionKind::History => "HIST",
                    CompletionKind::Command => "CMD",
                    CompletionKind::Subcommand => "SUB",
                    CompletionKind::Flag => "FLAG",
                };
                let row_bg = if is_sel { popup_accent } else { popup_bg };
                let title_color = if is_sel { popup_accent_fg } else { popup_fg };
                let badge_fg = match cand.kind {
                    CompletionKind::History | CompletionKind::Flag => popup_accent_fg,
                    CompletionKind::Command => popup_success,
                    CompletionKind::Subcommand => popup_warning,
                };

                panel = panel.child(
                    div()
                        .id(("term-ac-item", idx))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .px(px(6.0))
                        .py(px(3.0))
                        .rounded(px(crate::theme::RADIUS_INPUT))
                        .bg(row_bg)
                        .on_click(cx.listener(move |this, _ev, _w, cx| {
                            this.accept_completion_at(idx, cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .border_1()
                                        .border_color(popup_border)
                                        .bg(popup_panel)
                                        .text_xs()
                                        .text_color(badge_fg)
                                        .child(badge),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(title_color)
                                        .child(cand.text.clone()),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(popup_muted)
                                .overflow_hidden()
                                .child(cand.description.clone()),
                        ),
                );
            }

            panel = panel.child(
                div()
                    .px(px(6.0))
                    .pt(px(2.0))
                    .border_t_1()
                    .border_color(popup_border)
                    .text_xs()
                    .text_color(popup_muted)
                    .child("Tab accept  ·  ↑↓ select  ·  Esc dismiss"),
            );
            Some(panel)
        } else {
            None
        };

        let gutter_chips: Vec<_> =
            if self.engine.has_command_blocks() && !self.engine.is_alt_screen() {
                let (_, cell_h) = self.cell_metrics.get();
                let ch = f32::from(cell_h).max(1.0);
                self.engine
                    .viewport_fold_markers()
                    .into_iter()
                    .filter(|m| !m.is_summary_row && (m.hidden_lines >= 2 || m.folded))
                    .map(|m| {
                        let block_id = m.block_id;
                        let label = if m.folded {
                            format!("▶ {}", m.hidden_lines)
                        } else {
                            "▼".to_owned()
                        };
                        let top_px = (m.viewport_row as f32) * ch + 1.0 + TERMINAL_PADDING;
                        let (chip_bg, chip_fg) = if m.folded {
                            (popup_accent, popup_accent_fg)
                        } else {
                            (popup_bg, popup_muted)
                        };
                        div()
                            .id(("term-fold-gutter", block_id))
                            .absolute()
                            .top(px(top_px))
                            .right(px(6.0 + TERMINAL_PADDING))
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(crate::theme::RADIUS_INPUT))
                            .border_1()
                            .border_color(popup_border)
                            .bg(chip_bg)
                            .text_xs()
                            .text_color(chip_fg)
                            .cursor_pointer()
                            .child(label)
                            .on_click(cx.listener(move |this, _ev, _w, cx| {
                                this.engine.toggle_fold_block(block_id);
                                cx.notify();
                            }))
                    })
                    .collect()
            } else {
                Vec::new()
            };

        div()
            .id("terminal-view")
            .relative()
            .size_full()
            .overflow_hidden()
            .p(px(TERMINAL_PADDING))
            .bg(palette.background)
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_mouse_down))
            .on_mouse_move(cx.listener(Self::handle_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_mouse_up))
            .on_scroll(cx.listener(Self::handle_scroll_wheel))
            .child(
                canvas(
                    move |bounds, window, _cx| {
                        let font_size = px(font_size_px);
                        let probe_run = TextRun {
                            len: 1,
                            font: prepaint_base_font,
                            color: prepaint_palette.foreground,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        let probe = window.text_system().shape_line(
                            "M".into(),
                            font_size,
                            &[probe_run],
                            None,
                        );
                        let cell_width = probe.width.max(px(1.0));
                        let cell_height = px((font_size_px * line_height_ratio).ceil().max(1.0));

                        bounds_cell.set(bounds);
                        cell_metrics.set((cell_width, cell_height));

                        let cw = f32::from(cell_width).max(1.0);
                        let ch = f32::from(cell_height).max(1.0);
                        let (cols, rows) = grid_size_from_bounds(bounds, cell_width, cell_height);
                        let new_size = TerminalSize {
                            cols,
                            rows,
                            cell_width: cw.round() as u16,
                            cell_height: ch.round() as u16,
                        };

                        if new_size != last_size.get() {
                            last_size.set(new_size);
                            engine.resize(new_size);
                            if let Some(rec) = resize_recorder
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .as_ref()
                                .cloned()
                            {
                                tokio_handle().spawn_blocking(move || {
                                    let _ = rec.record_resize(new_size.cols, new_size.rows);
                                });
                            }
                            let transport = Arc::clone(&transport);
                            tokio_handle().spawn(async move {
                                let _ = transport.resize(new_size).await;
                            });
                        }

                        prepaint_glyph_cache
                            .borrow_mut()
                            .ensure_scale(font_size_px, window.scale_factor());

                        let snapshot = engine.snapshot();
                        last_cursor.set((snapshot.cursor.row, snapshot.cursor.col));
                        TerminalPrepaintState {
                            snapshot,
                            cell_width,
                            cell_height,
                        }
                    },
                    move |bounds, state, window, cx| {
                        let TerminalPrepaintState {
                            snapshot,
                            cell_width,
                            cell_height,
                        } = state;

                        window.handle_input(
                            &ime_focus_handle,
                            ElementInputHandler::new(bounds, ime_entity.clone()),
                            cx,
                        );

                        window.paint_quad(fill(bounds, palette.background));

                        let cw = f32::from(cell_width);
                        let ch = f32::from(cell_height);
                        let font_size = px(font_size_px);

                        let hl_guard = if !snapshot.is_alt_screen() && local_highlight_enabled {
                            highlight_engine.as_ref().and_then(|e| e.read().ok())
                        } else {
                            None
                        };
                        let hl_engine: Option<&HighlightEngine> =
                            hl_guard.as_deref().filter(|engine| engine.is_enabled());

                        for (row_idx, row_cells) in snapshot.lines.iter().enumerate() {
                            let row_y = bounds.origin.y + px((row_idx as f32) * ch);
                            let grid_line = snapshot.row_grid_line(row_idx);
                            let row_highlights: Vec<Option<HighlightStyle>> =
                                match (grid_line, hl_engine) {
                                    (Some(_), Some(hl)) => hl.resolve_row_styles(row_cells),
                                    _ => Vec::new(),
                                };

                            for run in coalesce_row_backgrounds_with_highlights(
                                row_cells,
                                grid_line,
                                snapshot.selection,
                                &row_highlights,
                                &palette,
                            ) {
                                let x = bounds.origin.x + px((run.start_col as f32) * cw);
                                let width = px(((run.end_col - run.start_col) as f32) * cw);
                                window.paint_quad(fill(
                                    Bounds::new(point(x, row_y), size(width, cell_height)),
                                    run.color,
                                ));
                            }

                            let mut cache = glyph_cache.borrow_mut();
                            for (col_idx, cell) in row_cells.iter().enumerate() {
                                if cell.flags.is_wide_spacer()
                                    || cell.flags.contains(CellFlags::LEADING_WIDE_CHAR_SPACER)
                                {
                                    continue;
                                }

                                let has_decoration =
                                    cell.flags.has_any_underline() || cell.flags.is_strikethrough();
                                if cell.c == ' ' && cell.zerowidth.is_none() && !has_decoration {
                                    continue;
                                }

                                let selected = snapshot.is_cell_selected(row_idx, col_idx);
                                let (mut fg, _) = palette.effective_colors(cell, selected);
                                let mut cell_flags = cell.flags;

                                if !selected
                                    && !cell.flags.is_inverse()
                                    && cell.fg
                                        == TerminalColor::Named(TerminalNamedColor::Foreground)
                                    && let Some(Some(hl)) = row_highlights.get(col_idx)
                                {
                                    if let Some(rgb) = hl.fg {
                                        fg = rgb_bytes(rgb.r, rgb.g, rgb.b);
                                        if cell.flags.is_dim() {
                                            fg.a *= 0.65;
                                        }
                                    }
                                    if hl.bold {
                                        cell_flags = cell_flags.with_bold();
                                    }
                                }

                                let shaped = cache.get_or_shape(
                                    cell.c,
                                    cell.zerowidth.as_deref(),
                                    cell_flags,
                                    fg,
                                    font_size,
                                    &base_font,
                                    window,
                                );
                                let cell_x = bounds.origin.x + px((col_idx as f32) * cw);
                                let align_width = if cell.flags.is_wide() {
                                    cell_width * 2.0
                                } else {
                                    cell_width
                                };
                                let _ = shaped.paint(
                                    point(cell_x, row_y),
                                    cell_height,
                                    TextAlign::Left,
                                    Some(align_width),
                                    window,
                                    cx,
                                );
                            }
                        }

                        if snapshot.cursor.visible {
                            let cursor_x = bounds.origin.x + px((snapshot.cursor.col as f32) * cw);
                            let cursor_y = bounds.origin.y + px((snapshot.cursor.row as f32) * ch);
                            let is_wide = snapshot
                                .cell(snapshot.cursor.row, snapshot.cursor.col)
                                .is_some_and(|c| c.flags.is_wide());
                            let cursor_w = if is_wide {
                                cell_width * 2.0
                            } else {
                                cell_width
                            };

                            match snapshot.cursor.shape {
                                CursorShape::Block => {
                                    let mut cursor_bg = palette.cursor;
                                    cursor_bg.a = 0.75;
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(cursor_x, cursor_y),
                                            size(cursor_w, cell_height),
                                        ),
                                        cursor_bg,
                                    ));
                                }
                                CursorShape::HollowBlock => {
                                    window.paint_quad(outline(
                                        Bounds::new(
                                            point(cursor_x, cursor_y),
                                            size(cursor_w, cell_height),
                                        ),
                                        palette.cursor,
                                        BorderStyle::Solid,
                                    ));
                                }
                                CursorShape::Underline => {
                                    let thickness = px(2.0);
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(cursor_x, cursor_y + cell_height - thickness),
                                            size(cursor_w, thickness),
                                        ),
                                        palette.cursor,
                                    ));
                                }
                                CursorShape::Beam => {
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(cursor_x, cursor_y),
                                            size(px(2.0), cell_height),
                                        ),
                                        palette.cursor,
                                    ));
                                }
                                CursorShape::Hidden => {}
                            }

                            if let Some(preedit) = ime_marked_text.as_deref()
                                && !preedit.is_empty()
                            {
                                let run = TextRun {
                                    len: preedit.len(),
                                    font: base_font.clone(),
                                    color: palette.foreground,
                                    background_color: None,
                                    underline: Some(UnderlineStyle {
                                        thickness: px(1.5),
                                        color: Some(palette.cursor),
                                        wavy: false,
                                    }),
                                    strikethrough: None,
                                };
                                let shaped = window.text_system().shape_line(
                                    preedit.to_owned().into(),
                                    font_size,
                                    &[run],
                                    None,
                                );
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(cursor_x, cursor_y),
                                        size(shaped.width.max(cursor_w), cell_height),
                                    ),
                                    palette.background,
                                ));
                                let _ = shaped.paint(
                                    point(cursor_x, cursor_y),
                                    cell_height,
                                    TextAlign::Left,
                                    None,
                                    window,
                                    cx,
                                );
                            } else if let Some(ghost) = ghost_text.as_deref()
                                && !snapshot.is_alt_screen()
                                && snapshot.cursor.col < snapshot.cols
                            {
                                let remaining_cols =
                                    snapshot.cols.saturating_sub(snapshot.cursor.col);
                                let clipped: String = ghost.chars().take(remaining_cols).collect();
                                if !clipped.is_empty() {
                                    let mut ghost_fg = palette.foreground;
                                    ghost_fg.a = 0.42;
                                    let run = TextRun {
                                        len: clipped.len(),
                                        font: base_font.clone(),
                                        color: ghost_fg,
                                        background_color: None,
                                        underline: None,
                                        strikethrough: None,
                                    };
                                    let shaped = window.text_system().shape_line(
                                        clipped.into(),
                                        font_size,
                                        &[run],
                                        None,
                                    );
                                    let _ = shaped.paint(
                                        point(cursor_x, cursor_y),
                                        cell_height,
                                        TextAlign::Left,
                                        None,
                                        window,
                                        cx,
                                    );
                                }
                            }
                        }
                    },
                )
                .size_full(),
            )
            .children(gutter_chips)
            .children(popup_el)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{LocalPtyConfig, LocalPtyTransport};
    use term_engine::TerminalConfig;

    #[tokio::test]
    async fn headless_pty_to_engine_pipeline_updates_snapshot_and_dirty_flag() {
        #[cfg(unix)]
        let pty_cfg = LocalPtyConfig::new()
            .with_program("/bin/sh")
            .with_args(["-c", "printf 'KAZETERM_UI_PIPELINE_OK\\n'"]);
        #[cfg(windows)]
        let pty_cfg = LocalPtyConfig::new()
            .with_program("cmd.exe")
            .with_args(["/C", "echo KAZETERM_UI_PIPELINE_OK"]);

        let engine = Arc::new(TerminalEngine::new(TerminalConfig::default()));
        assert!(engine.take_dirty());

        let (pty, events) = LocalPtyTransport::spawn(pty_cfg).expect("spawn PTY");
        let transport: Arc<dyn SessionTransport> = Arc::new(pty);
        let pump = spawn_session_pump(Arc::clone(&engine), Arc::clone(&transport), events);

        tokio::time::timeout(Duration::from_secs(5), pump)
            .await
            .expect("session pump timed out")
            .expect("session pump task panicked");

        assert!(engine.take_dirty(), "expected dirty flag after PTY output");
        let snap = engine.snapshot();
        let all_text: String = (0..snap.rows)
            .filter_map(|r| snap.line_text(r))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            all_text.contains("KAZETERM_UI_PIPELINE_OK"),
            "expected snapshot to contain PTY output, got: {all_text:?}"
        );
    }

    #[test]
    fn ime_state_tracks_marked_utf16_and_commits_cjk() {
        let mut ime = ImeState::default();
        assert!(!ime.is_composing());
        assert_eq!(ime.marked_range_utf16(), None);

        // Surrogate pair + CJK composing string: "nihao😊" (5 BMP chars + 1 surrogate pair = 7 UTF-16 code units).
        ime.set_marked("nihao😊", Some(0..5));
        assert!(ime.is_composing());
        assert_eq!(ime.marked_range_utf16(), Some(0..7));
        assert_eq!(ime.selected_range_utf16().range, 0..5);
        assert_eq!(
            ime.text_for_range_utf16(5..7),
            Some((5..7, "😊".to_owned()))
        );

        let committed = ime.commit("你好😊");
        assert_eq!(committed, "你好😊");
        assert!(!ime.is_composing());
        assert_eq!(ime.marked_range_utf16(), None);
        assert_eq!(ime.selected_range_utf16().range, 0..0);
    }

    #[test]
    fn direct_text_keystroke_filters_control_and_navigation_keys() {
        let plain = Keystroke::parse("a").expect("parse a");
        let space = Keystroke::parse("space").expect("parse space");
        let enter = Keystroke::parse("enter").expect("parse enter");
        let ctrl_c = Keystroke::parse("ctrl-c").expect("parse ctrl-c");

        assert!(is_direct_text_keystroke(&space));
        assert!(!is_direct_text_keystroke(&enter));
        assert!(!is_direct_text_keystroke(&ctrl_c));
        // Synthetic Keystroke::parse("a") without platform key_char behaves cleanly.
        let mut with_char = plain;
        with_char.key_char = Some("a".to_owned());
        assert!(is_direct_text_keystroke(&with_char));
    }

    #[test]
    fn zerowidth_cluster_formats_combining_and_zwj_distinctly() {
        assert_eq!(format_cell_cluster('e', None), "e");
        assert_eq!(format_cell_cluster('e', Some(&['\u{0301}'])), "e\u{0301}");
        assert_eq!(
            format_cell_cluster('👨', Some(&['\u{200d}', '💻'])),
            "👨\u{200d}💻"
        );

        let mut map = BoundedGlyphMap::new(3);
        map.insert("hot-1", 1);
        map.insert("hot-2", 2);
        map.insert("hot-3", 3);
        // Inserting 4th rotates hot -> cold and stays within 2 * half_cap (6).
        map.insert("k-4", 4);
        assert_eq!(map.get(&"hot-1"), Some(&1)); // promoted back to hot
        map.insert("k-5", 5);
        map.insert("k-6", 6);
        map.insert("k-7", 7);
        assert!(map.len() <= 6, "len exceeded 2*half_cap: {}", map.len());
        assert_eq!(
            map.get(&"hot-1"),
            Some(&1),
            "hot entry must survive rotation"
        );
    }

    #[test]
    fn terminal_user_activity_resets_vault_idle_lock_window() {
        use core_types::SecretString;
        use vault::{KdfParams, VaultStatus, VaultStore};

        use crate::workspace::session_manager::VaultIdleLockMonitor;

        let dir = tempfile::tempdir().expect("tempdir");
        let store =
            VaultStore::open_with_kdf(dir.path().join("vault.redb"), KdfParams::for_testing())
                .expect("open vault");
        store
            .initialize(&SecretString::new("term-activity-pass"))
            .expect("init vault");

        let monitor = VaultIdleLockMonitor::with_clock(900, 1_000);
        // Active typing at t=1_700 extends idle deadline from 1_900 to 2_600.
        monitor.record_activity_at(1_700);
        assert!(!monitor.check_and_lock_at(&store, 2_000));
        assert_eq!(store.status().expect("status"), VaultStatus::Unlocked);

        // Once 900s elapse without further terminal input, vault locks at t=2_600.
        assert!(monitor.check_and_lock_at(&store, 2_600));
        assert_eq!(store.status().expect("status"), VaultStatus::Locked);
    }

    #[test]
    fn padded_terminal_bounds_map_pointer_and_grid_correctly() {
        let bounds = Bounds::new(point(px(12.0), px(12.0)), size(px(380.0), px(240.0)));
        let (cols, rows) = grid_size_from_bounds(bounds, px(10.0), px(20.0));
        assert_eq!((cols, rows), (38, 12));

        // Clicks in the 12px padding clamp to the first cell instead of underflowing.
        assert_eq!(
            cell_from_viewport_position(
                point(px(0.0), px(0.0)),
                bounds,
                px(10.0),
                px(20.0),
                38,
                12
            ),
            (0, 0, CellSide::Left)
        );
        assert_eq!(
            cell_from_viewport_position(
                point(px(12.0), px(12.0)),
                bounds,
                px(10.0),
                px(20.0),
                38,
                12
            ),
            (0, 0, CellSide::Left)
        );
        // Cell (3, 7) starts at padded origin + (70, 60); right half -> Right side.
        assert_eq!(
            cell_from_viewport_position(
                point(px(12.0 + 78.0), px(12.0 + 64.0)),
                bounds,
                px(10.0),
                px(20.0),
                38,
                12,
            ),
            (3, 7, CellSide::Right)
        );
        // Out-of-bounds positions clamp to the last visible cell.
        assert_eq!(
            cell_from_viewport_position(
                point(px(2000.0), px(2000.0)),
                bounds,
                px(10.0),
                px(20.0),
                38,
                12,
            ),
            (11, 37, CellSide::Right)
        );
    }

    #[tokio::test]
    async fn session_pump_drives_expect_recorder_and_zmodem_receive_end_to_end() {
        use core_types::{ExpectRule, SessionEvent, TerminalSize};
        use protocol::{ZRQINIT, ZmodemHeader, send_zmodem};
        use std::sync::atomic::AtomicBool;
        use term_engine::TerminalConfig;

        struct MockPumpTransport {
            tx: tokio::sync::mpsc::Sender<Vec<u8>>,
        }

        #[core_types::async_trait]
        impl SessionTransport for MockPumpTransport {
            async fn send_input(&self, data: Bytes) -> core_types::TransportResult<()> {
                let _ = self.tx.send(data.to_vec()).await;
                Ok(())
            }
            async fn resize(&self, _size: TerminalSize) -> core_types::TransportResult<()> {
                Ok(())
            }
            async fn open_sftp(
                &self,
            ) -> core_types::TransportResult<Option<Box<dyn core_types::SftpClient>>> {
                Ok(None)
            }
            async fn exec_oneshot(&self, _cmd: &str) -> core_types::TransportResult<String> {
                Err(core_types::TransportError::Unsupported("mock"))
            }
            async fn close(&self) -> core_types::TransportResult<()> {
                Ok(())
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let rec_path = dir.path().join("pump.log");
        let rec = Arc::new(
            SessionRecorder::start(&rec_path, RecordingFormat::PlainText, 80, 24, None)
                .expect("start recorder"),
        );
        let dl_dir = dir.path().join("downloads");
        let src_path = dir.path().join("hello.txt");
        tokio::fs::write(&src_path, b"zmodem-pump-ok")
            .await
            .expect("write src");

        let (in_tx, mut in_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(32);
        let transport: Arc<dyn SessionTransport> = Arc::new(MockPumpTransport { tx: in_tx });
        let (evt_tx, evt_rx) = tokio::sync::mpsc::channel::<SessionEvent>(64);
        let events = protocol::local_pty::SessionEventReceiver::new(evt_rx);
        let engine = Arc::new(TerminalEngine::new(TerminalConfig::default()));

        let recorder_slot = Arc::new(Mutex::new(Some(Arc::clone(&rec))));
        let progress_slot = Arc::new(Mutex::new(None));
        let cancel_flag = Arc::new(AtomicBool::new(false));

        let pump = spawn_session_pump_with_options(
            Arc::clone(&engine),
            Arc::clone(&transport),
            events,
            SessionPumpOptions {
                on_state_change: None,
                expect_rules: vec![ExpectRule::new("Password:", "my-expect-pw")],
                recorder: Arc::clone(&recorder_slot),
                zmodem_progress: Arc::clone(&progress_slot),
                zmodem_cancel: cancel_flag,
                zmodem_send_picker: None,
                zmodem_download_dir: dl_dir.clone(),
            },
        );

        // 1) Normal output triggers ExpectEngine + Recording
        evt_tx
            .send(SessionEvent::Output(Bytes::from_static(b"Password: ")))
            .await
            .expect("send prompt");
        let reply = tokio::time::timeout(Duration::from_secs(2), in_rx.recv())
            .await
            .expect("expect timeout")
            .expect("expect reply");
        assert_eq!(reply, b"my-expect-pw\r");

        // 2) Zmodem sz trigger flows through ZmodemDetector -> receive_zmodem -> resumes terminal
        let (z_local_tx, z_local_rx) = tokio::sync::mpsc::channel::<Bytes>(64);
        let z_fwd = tokio::spawn(async move {
            while let Some(bytes) = in_rx.recv().await {
                if z_local_tx.send(Bytes::from(bytes)).await.is_err() {
                    break;
                }
            }
        });
        struct BridgeIo {
            rx: tokio::sync::mpsc::Receiver<Bytes>,
            tx: tokio::sync::mpsc::Sender<SessionEvent>,
        }
        #[core_types::async_trait]
        impl protocol::ZmodemChannel for BridgeIo {
            async fn recv_chunk(&mut self) -> core_types::TransportResult<Option<Bytes>> {
                Ok(self.rx.recv().await)
            }
            async fn send_bytes(&mut self, data: Bytes) -> core_types::TransportResult<()> {
                self.tx
                    .send(SessionEvent::Output(data))
                    .await
                    .map_err(|_| core_types::TransportError::Closed)
            }
        }
        let mut remote_io = BridgeIo {
            rx: z_local_rx,
            tx: evt_tx.clone(),
        };
        let zrq = ZmodemHeader::from_position(ZRQINIT, 0, false).encode_hex();
        evt_tx
            .send(SessionEvent::Output(Bytes::from(zrq)))
            .await
            .expect("send zrqinit");
        let send_res = send_zmodem(
            &mut remote_io,
            &[],
            &src_path,
            &Arc::new(AtomicBool::new(false)),
            None,
        )
        .await;
        assert!(send_res.is_ok(), "send_zmodem over pump: {send_res:?}");

        // Verify downloaded file & post-Zmodem resumption
        assert_eq!(
            tokio::fs::read(dl_dir.join("hello.txt"))
                .await
                .expect("read downloaded"),
            b"zmodem-pump-ok"
        );
        evt_tx
            .send(SessionEvent::Output(Bytes::from_static(b"RESUMED\r\n")))
            .await
            .expect("send resumed");
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(remote_io);
        drop(evt_tx);
        let _ = tokio::time::timeout(Duration::from_secs(2), pump)
            .await
            .expect("pump should exit cleanly after event senders drop");
        z_fwd.abort();

        rec.finish().expect("finish recorder");
        let log = std::fs::read_to_string(&rec_path).expect("read log");
        assert!(log.contains("Password: "));
        assert!(log.contains("RESUMED"));
    }
}
