# PROGRESS.md — KazeTerm Development Progress & Verification Log

* **Current Stage**: M3 Complete (Tasks 1–5 verified: 5-region IDE Dock workspace, multi-theme engine, live `VaultStore` Session Manager, customizable keybindings + fuzzy Command Palette, OpenSSH/PuTTY/Xshell importers, and M3 DoD multi-session/persistence suite) -> Ready for M4 Task 1
* **Execution Rules**: Follow `PLAN.md` Sections 6 & 7 strictly. Advance sequentially from M0 → M6, implement one checkbox item at a time, and update this file only after passing all pre-completion quality gates.

---

## M0: Workspace Skeleton & 6-Target CI Pipeline

* [x] Initialize the Cargo Workspace with the 6 internal crates plus `apps/desktop` skeleton.
* [x] Implement core shared types and the `SessionTransport` trait in `crates/core-types`.
* [x] Create `.github/workflows/ci.yml` configuring the automated build and test matrix for all 6 targets (Windows x64/ARM64, macOS x64/ARM64, Linux x64/ARM64; pin an older glibc container or use `cargo-zigbuild` for Linux).
* [x] Create a minimal blank GPUI window verifying startup and HiDPI scaling across platforms.

## M1: High-Speed Local Terminal Engine MVP

* [x] Wrap `alacritty_terminal::Term` and `FairMutex` in `crates/term-engine`, implementing resize, scrollback buffer (50,000 lines default), and clipboard selection (including rectangular block selection).
* [x] Implement `LocalPtyTransport` (using `portable-pty`) in `crates/protocol`.
* [x] Implement a custom GPUI `TerminalView` canvas in `crates/ui` with dirty-flag throttled redraw, glyph/font caching, CJK double-width, and Nerd Fonts alignment.
* [x] Write a high-throughput stress test dumping 100MB of randomized ANSI colorized text locally, measuring FPS and peak memory usage.

## M2: Pure-Rust SSH2, Multiplexing, ProxyJump & Encrypted Vault

* [x] Implement `redb` storage and `argon2` + `aes-gcm` encryption in `crates/vault`, supporting master password initialization, verification, rotation, and secure key/password access (with `zeroize` throughout).
* [x] Implement session tree CRUD structures and an OpenSSH `~/.ssh/config` parser/importer.
* [x] Implement `SshTransport` (using `russh`) in `crates/protocol`: password auth, Ed25519/RSA/ECDSA private keys, SSH Agent Forwarding, KeepAlive, and automatic reconnect.
* [x] Implement single `russh::client::Handle` channel multiplexing, multi-hop jump hosts (`direct-tcpip` ProxyJump), and Local / Remote / Dynamic SOCKS5 port forwarding.
* [x] Build an in-memory mock SSH server using `russh::server` in the test suite for end-to-end integration tests.

## M3: WindTerm-Style 5-Zone IDE Dock Interface

* [x] Integrate the `gpui-component` Dock system to construct a collapsible, draggable, serializable 5-zone layout (left/center/right/bottom).
* [x] Implement tab group coloring, nested multi-pane splitting, frameless titlebar, and built-in themes (Dark / Light / Dracula / OneDark).
* [x] Implement the left Session Manager tree panel (add/edit/drag categorization/live filter search) and double-click to connect.
* [x] Implement a global keybinding dispatcher (supporting export/customization) and Command Palette.
* [x] Add PuTTY and Xshell configuration importers.

## M4: Multiplexed SFTP, Auto-cd Tracking & Live Remote Editing

* [ ] Wrap `russh-sftp` in `crates/protocol` to implement `SftpClient`, reusing the active `SshTransport` session handle with chunked concurrent read/write and `TCP_NODELAY`.
* [ ] Implement the left SFTP Explorer and bottom Transfer Queue panel in `crates/ui` (progress, transfer speed, cancel, overwrite/resume policies, visual file permission editor).
* [ ] Implement the live edit workflow: double-click remote file → download to local temp → watch file changes via `notify` → automatically upload back to server on save.
* [ ] Implement OSC 7 parsing (plus prompt regex fallback when OSC is absent) in `crates/term-engine` to keep terminal `cd` and the SFTP directory synchronized bidirectionally.

## M5: WindTerm Smart Productivity Features

* [ ] Implement OSC 133 command boundary tracking in `crates/term-engine`, enabling collapsible command output blocks and right-side History Outline jump-to-line navigation.
* [ ] Implement offline command dictionary loading (TOML/JSON) in `crates/intelligence`, integrating command history and cached remote paths into a cursor-anchored low-latency autocomplete popup in `crates/ui`.
* [ ] Implement background remote resource monitoring via `exec_oneshot` polling `/proc/stat`, `/proc/meminfo`, and `/proc/net/dev` every 2 seconds (with macOS/BSD fallback commands), rendering live status-bar sparklines.
* [ ] Implement the bottom multi-line Sender (Rope + syntax highlighting) supporting Current Tab / Same Group / Broadcast All modes, plus parameterized script buttons in the right Quick Bar.
* [ ] Implement the terminal Regex keyword highlighting engine (built-in `ERROR`/`WARN`/`INFO`/IP/URL rules plus user-defined rules).

## M6: Protocol Completion, Endurance Stress Testing & 6-Platform Packaging

* [ ] Implement `SerialTransport` (baud rate / parity / flow control settings) and `TelnetTransport` (IAC state machine).
* [ ] Implement Zmodem (`rz`/`sz`) protocol detection and transfer, Expect-style login automation rules, and plain-text / asciinema session recording.
* [ ] Run full 6-target cross-platform regression tests (including Wayland / X11, macOS Apple Silicon ProMotion 120Hz, and Windows ARM64 DirectWrite IME).
* [ ] Complete automated release pipelines: Windows MSI (WiX) + Portable ZIP, macOS Universal/split signed & notarized DMG, and Linux AppImage + `.deb` + `.rpm`.

---

## Verification & Handoff Log

### 2026-12-03 — Project Initialization
* Created repository root at `/Volumes/MSI M483 2TB/Sourcetree/KazeTerm`.
* Authored `PLAN.md` (full specification), `AGENTS.md` (mirrored Sections 1, 3, and 7), `PROGRESS.md` (milestone tracker & handoff log), and `.gitignore` in English.
* Initialized Git repository on `main` and prepared initial commit for private GitHub remote (`KazeTerm`).
* Next recommended task: Start M0 Task 1 — Initialize the Cargo Workspace (`Cargo.toml`) and create the 6 internal crates (`core-types`, `vault`, `protocol`, `term-engine`, `intelligence`, `ui`) + `apps/desktop` skeleton.

### 2026-12-03 — M0 Task 1: Cargo Workspace Skeleton
* Verification gates passed: `cargo fmt --all -- --check`, `cargo check --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` (6 passing layer unit tests). `cargo run -p desktop` outputs `KazeTerm 0.1.0 (workspace skeleton)`.
* Workspace structure: package names match directory names (`core-types`, `vault`, `protocol`, `term-engine`, `intelligence`, `ui`, `desktop`), with library idents `core_types` and `term_engine`, and binary `kazeterm` in `apps/desktop`.
* Dependencies & lints: internal crate dependencies route through root `[workspace.dependencies]` path entries; workspace lints set `unsafe_code = "deny"` and `clippy::all = warn` (any future crate requiring `unsafe` must opt out explicitly with justification).
* DAG enforcement & toolchain: each library crate exposes `pub const LAYER: u8` (`0`..`3`) with unit tests verifying dependency layering; workspace uses `edition = "2024"`, `resolver = "3"`, and `rust-version = "1.85"`.
* Deferred external dependencies: no external crates are pinned yet; `gpui` / `gpui-component` version and source (crates.io `0.2.x` vs. Zed git) must be chosen and verified across all 6 targets in M0 Task 4, while M0 Task 2 will add `bytes`, `uuid`, `async-trait`, `anyhow`, and `serde` to `[workspace.dependencies]`.
* Next task: M0 Task 2 — Implement core shared types and the `SessionTransport` trait in `crates/core-types`.

### 2026-12-03 — M0 Task 2: Core Types, Secrets & Transport Contracts
* Verification gates passed: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` (20 passing unit tests total: 15 in `core-types` + 5 layer tests in the remaining crates).
* Layer 0 dependency purity: `cargo tree -p core-types -e normal` and `cargo tree -p core-types -e normal,build --target all` confirmed zero runtime/I/O/UI or C-sys crates (`CLEAN`). A one-time network `cargo fetch` was run to retrieve `zeroize_derive`.
* Workspace dependencies added (resolved versions in `Cargo.lock`): `async-trait v0.1.92`, `bytes v1.12.2`, `serde v1.0.229` (`derive`), `serde_json v1.0.154` (dev), `thiserror v2.0.21`, `uuid v1.26.1` (`v4`, `serde`), `zeroize v1.9.2` (`derive`, `zeroize_derive v1.5.0`).
* Public API summary (`crates/core-types`):
  * `error`: `#[non_exhaustive]` `TransportError`, `VaultError`, `CoreError` plus `TransportResult<T>`, `VaultResult<T>`, `CoreResult<T>`.
  * `secret`: `SecretString` (`Zeroize`, `ZeroizeOnDrop`, custom `Debug` printing `[REDACTED]`, no `Display`/`Serialize`/`PartialEq`).
  * `session`: `SessionId` (`Uuid`), `new_session_id()`, `ProtocolKind`, `TerminalSize`, `ConnectionState`, `TabColor` (`PROD_RED`, `STAGING_YELLOW`, `DEV_GREEN`), `AuthMethod`, `PortForwardRule`, `SessionProfile`.
  * `event`: `PromptMarkKind` (OSC 133 `A`..=`D`), `RemoteMetrics`, `SessionEvent`.
  * `transport`: `FilePermissions`, `SftpFileType`, `SftpEntry`, `TransferProgress`, `SessionTransport`, `SftpClient`.
  * `lib.rs`: re-exports all public items plus `async_trait::async_trait` and `bytes::Bytes`, keeping `LAYER = 0`.
* Design notes & deviations from `PLAN.md` §4.2:
  * Trait methods return typed `TransportResult<T>` instead of `anyhow::Result<T>`.
  * Remote SFTP paths use POSIX `&str`/`String` rather than `PathBuf` (avoiding Windows separator mangling); `SessionEvent::CwdChanged(PathBuf)` remains unchanged.
  * `SessionProfile` and `AuthMethod` contain no plaintext secrets (vault owns plaintext credentials keyed by `SessionId`).
  * `SessionEvent` does not derive `Serialize`/`Deserialize`; event delivery uses a constructor-supplied channel (to be finalized in M1).
  * Async trait dyn-compatibility tests poll mock futures with `std::task::Waker::noop` so `core-types` stays free of any async runtime.
* Next task: M0 Task 3 — Create `.github/workflows/ci.yml` for the 6-target automated build and test matrix.

### 2026-12-03 — M0 Task 3: 6-Target CI Workflow
* Files added: `.github/workflows/ci.yml` and `scripts/ci/pure-rust-policy.sh`.
* Triggers & concurrency: runs on `push` (`main`), `pull_request`, and `workflow_dispatch`, with `concurrency` (`cancel-in-progress: true`) per workflow and ref, and `permissions: contents: read`.
* Jobs configured:
  * `lint-and-policy` (`ubuntu-24.04`): runs `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, and `bash scripts/ci/pure-rust-policy.sh` (scanning `cargo tree --workspace --locked -e normal,build --target all` for `openssl-sys`, `libssh2-sys`, `libsodium-sys`, `libsqlite3-sys`, `tauri*`, `wry`, and `webkit2gtk*`).
  * `build-and-test` (`RUSTFLAGS=-D warnings`, `--locked`, per-target `Swatinem/rust-cache@v2` key, and binary existence verification):
    | Target | Runner | Tests | Binary |
    | --- | --- | --- | --- |
    | `x86_64-pc-windows-msvc` | `windows-latest` | Run (`cargo test`) | `kazeterm.exe` |
    | `aarch64-pc-windows-msvc` | `windows-11-arm` | Run (`cargo test`) | `kazeterm.exe` |
    | `aarch64-apple-darwin` | `macos-15` | Run (`cargo test`) | `kazeterm` |
    | `x86_64-apple-darwin` | `macos-15` | Compile-only (`--no-run`) | `kazeterm` |
    | `x86_64-unknown-linux-gnu` | `ubuntu-24.04` | Run (`cargo test`) | `kazeterm` |
    | `aarch64-unknown-linux-gnu` | `ubuntu-24.04-arm` | Run (`cargo test`) | `kazeterm` |
  * `ci-status` (`if: always()`, `needs: [lint-and-policy, build-and-test]`): single aggregate required check for branch protection.
* Runner & Linux notes: `windows-11-arm` and `ubuntu-24.04-arm` are available on public repos (private repos on GitHub Free plans can switch `aarch64-pc-windows-msvc` to cross-compilation on `windows-latest` with `run_tests: false`, documented inline); `x86_64-apple-darwin` cross-compiles on `macos-15` with `--no-run` tests; Linux jobs include a placeholder step where M0 Task 4 will install `gpui` system libraries (Vulkan/Wayland/X11/fontconfig/freetype).
* Local verification: Ruby/Psych YAML structural check passed (`6` matrix targets, `3` jobs); `actionlint` was not installed locally (recommend running `actionlint` before first push); `bash scripts/ci/pure-rust-policy.sh` exited `0` (`25` unique crates scanned, plus negative regex self-test); `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` (`20` tests) passed.
* Pending remote verification: the M0 DoD criterion "CI successfully produces executable binaries for all 6 targets" remains unverified until the workflow runs on GitHub after a push.
* Next task: M0 Task 4 — Create a minimal blank GPUI window verifying startup and HiDPI scaling across platforms.

### 2026-12-03 — M0 Task 4: Minimal GPUI-Kit Desktop Window & Linux CI Deps
* Housekeeping: confirmed via `git ls-files` that `validate_ci.rb` is not present in the repository (only lives in the agent scratch directory).
* Unified GPUI stack & MSRV:
  * Added `gpui-kit = "0.12.0"` (`gpui-pre v0.3.15`, `gpui-pre-platform v0.3.15`, `gpui-component v0.12.0`, `gpui-kit-assets v0.12.0`) to root `[workspace.dependencies]` and inherited it solely in `crates/ui/Cargo.toml` (strict DAG isolation verified across `core-types`, `vault`, `protocol`, `term-engine`, and `intelligence`).
  * Bumped workspace `rust-version = "1.100"` (local toolchain upgraded to `rustc 1.100.1`) because `gpui-pre-macros =0.3.15` calls `str::trim_prefix` (`trim_prefix_suffix`, stabilized in Rust 1.100).
  * Added `[profile.dev.package]` `opt-level = 3` overrides in root `Cargo.toml` for `gpui-pre`, `gpui-pre-platform`, `gpui-component`, `gpui-kit`, `harfrust` (replaces `rustybuzz` in 0.12), `resvg`, and `taffy`.
  * Added compile-time DAG assertions (`const _: () = assert!(LAYER > ...);`) in Layer 1–3 skeleton `lib.rs` files to satisfy Cargo 1.100's new default `cargo::unused_dependencies` manifest lint cleanly with zero warnings.
* UI & CLI API conventions (`crates/ui` + `apps/desktop`):
  * `crates/ui/src/app.rs` (re-exported from `crates/ui/src/lib.rs`): `run_desktop_app()`, `KazeTermRootView`, `Quit` action (`gpui_kit::actions!(kazeterm, [Quit])`), `WINDOW_TITLE` (`"KazeTerm — Pure Rust SSH IDE"`), `DEFAULT_WINDOW_WIDTH` (`1200.0`), `DEFAULT_WINDOW_HEIGHT` (`800.0`), and `QUIT_KEYSTROKE` (`cmd-q` on macOS, `ctrl-q` on Windows/Linux).
  * Window initialization uses `gpui_kit::application().with_assets(gpui_kit::assets::Assets)`, `gpui_kit::init(cx)`, `WindowBounds::centered(...)`, and `gpui_kit::open_window(...)`; `KazeTermRootView` renders live `window.scale_factor()`, logical/physical viewport dimensions, `OS / ARCH`, and an interactive `gpui_kit::component::button::Button` (`ButtonVariants::primary`) click counter.
  * `apps/desktop/src/main.rs` supports `--smoke-check`, `--version`, and `-V` for headless CI execution (`KazeTerm 0.1.0`, exit `0`) while default invocation calls `ui::run_desktop_app()`. Workspace remains `unsafe_code = "deny"`.
* CI & Pure-Rust policy updates:
  * Updated `scripts/ci/pure-rust-policy.sh` (with user approval) to scan each of the 6 target triples individually instead of `--target all`, avoiding an impossible `linux (gpui-pre-linux) -> notify-rust -> windows (tauri-winrt-notification)` cfg intersection while keeping the strict forbidden regex unchanged.
  * Updated `.github/workflows/ci.yml` to install Ubuntu 24.04 Linux GPUI system libraries (`pkg-config`, `libxkbcommon-dev`, `libxkbcommon-x11-dev`, `libxcb1-dev`, `libxcb-xkb-dev`, `libxcb-render0-dev`, `libxcb-shape0-dev`, `libxcb-xfixes0-dev`, `libx11-xcb-dev`, `libwayland-dev`, `libfontconfig1-dev`, `libfreetype-dev`, `libasound2-dev`, `libvulkan-dev`, `libvulkan1`) in both `lint-and-policy` and Linux `build-and-test` jobs, plus a headless `"$bin" --smoke-check` step when `matrix.run_tests == true`.
* Local verification gates passed: `cargo fmt --all -- --check`, `cargo check --workspace` (zero warnings), `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`23` unit tests passed), `cargo run -p desktop -- --smoke-check` and `--version`, `bash scripts/ci/pure-rust-policy.sh` (`2491` target-crate entries scanned across 6 targets, clean), Ruby/Psych YAML check (`ci.yml OK`), and `cargo tree` DAG isolation check.
* Pending remote verification: M0 is code-complete locally; remote 6-runner CI verification will run on push.
* Next task: M1 Task 1 — Wrap `alacritty_terminal::Term` and `FairMutex` in `crates/term-engine`.

### 2026-12-03 — M1 Task 1: Thread-Safe Terminal Engine (`crates/term-engine`)
* Dependencies & dev profile: added `alacritty_terminal = "0.26.0"` (`vte v0.15.0`) and `parking_lot = "0.12.5"` to root `[workspace.dependencies]` and inherited them only in `crates/term-engine/Cargo.toml` (plus `core-types`). Added `alacritty_terminal` and `vte` (`opt-level = 3`) to `[profile.dev.package]`.
* Layer 1 isolation & policy: verified `bash scripts/ci/pure-rust-policy.sh` passed across all 6 targets (`2529` target-crate entries scanned, clean) and `cargo tree -p term-engine -e normal` contains zero `gpui*`, `tokio`, `russh`, `redb`, or `portable-pty`.
* Public API summary (`crates/term-engine`, re-exported at crate root):
  * `config`: `DEFAULT_SCROLLBACK_LINES` (`50_000`), `TerminalConfig` (`new`, `with_scrollback`, `scrolling_history`, `semantic_escape_chars`, `kitty_keyboard`).
  * `engine`: `TerminalEngine` wrapping `alacritty_terminal::Term<EngineEventProxy>` in `parking_lot::FairMutex` and `vte::ansi::Processor` in `parking_lot::Mutex` (strict lock ordering `parser -> term`; feeds large inputs in 64 KiB chunks so high-throughput bursts cannot starve UI frames). Exposes `feed_bytes`, `resize`, `size`, `scroll_display(ScrollDelta)`, `scroll_to_bottom`, `display_offset`, `history_size`, `start_selection(row, col, SelectionKind, CellSide)`, `update_selection`, `clear_selection`, `selected_text`, lock-free `is_dirty`, `take_dirty`, `generation`, `drain_pty_writes`, `drain_events`, and `snapshot`.
  * `events`: `ClipboardTarget`, `TerminalOutputEvent` (`TitleChanged`, `TitleReset`, `Bell`, `ClipboardStore`, `Exit`) plus PTY query write-back queue (`Event::PtyWrite` for DSR `\x1b[6n` replies).
  * `snapshot`: UI-agnostic `TerminalSnapshot` (`cols`, `rows`, `display_offset`, `history_size`, `cursor: CursorState`, `selection: Option<SelectionBounds>`, `alt_screen`, `bracketed_paste`, `app_cursor_mode`, `generation`, `lines: Vec<Vec<SnapshotCell>>`, `cell()`, `line_text()`), `SnapshotCell`, `CellFlags` (pure-Rust bitflags including `WIDE_CHAR` / `WIDE_CHAR_SPACER` / underline variants), `TerminalColor` (`Named` / `Indexed` / `Rgb`), `TerminalNamedColor`, `CursorShape`, `GridPoint`, and `SelectionBounds::contains_viewport_cell`.
* Edge case noted: `alacritty_terminal::term::point_to_viewport` checks `>= 0` but not `< screen_lines`; `TerminalEngine::snapshot()` explicitly bounds-checks `vp.line < rows && vp.column.0 < cols` so scrolled-off cursors accurately report `visible = false`.
* Verification gates passed: `cargo fmt --all -- --check`, `cargo check --workspace` (zero warnings), `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` (`29` tests total: `7` in `term-engine` covering TrueColor/SGR/CUP, split-UTF-8 CJK wide cells, scrollback navigation, normal & rectangular block selection, DSR write-back & output events, resize & dirty-flag coalescing, plus DAG layer check).
* Next task: M1 Task 2 — Implement `LocalPtyTransport` (using `portable-pty`) in `crates/protocol`.

### 2026-12-03 — M1 Task 2: Local PTY Transport (`crates/protocol`)
* Dependencies & Layer 1 isolation: added `portable-pty = "0.9.0"` and `tokio = { version = "1.54", features = ["rt", "rt-multi-thread", "sync", "time", "macros"] }` to root `[workspace.dependencies]` and inherited them in `crates/protocol/Cargo.toml` (with `core-types` only). Confirmed `bash scripts/ci/pure-rust-policy.sh` passed across all 6 targets (`2585` target-crate entries scanned, clean) and `cargo tree -p protocol -e normal` contains zero `term-engine`, `vault`, `intelligence`, or `gpui*`.
* Public API summary (`crates/protocol::local_pty`, re-exported at crate root):
  * `LocalPtyConfig`: `program: Option<String>`, `args: Vec<String>`, `cwd: Option<PathBuf>`, `env: Vec<(String, String)>`, `size: TerminalSize`, builder helpers, and `resolve_shell()` (Unix: `$SHELL`, `/bin/zsh` on macOS, `/bin/bash` on Linux, `/bin/sh` fallback; Windows: `pwsh.exe`, `powershell.exe`, `%COMSPEC%`, `cmd.exe` fallback; defaults `TERM=xterm-256color` and `COLORTERM=truecolor`).
  * `SessionEventReceiver`: bounded `tokio::sync::mpsc::Receiver<SessionEvent>` wrapper (capacity `256`) exposing `recv()`, `try_recv()`, and `close()`.
  * `LocalPtyTransport::spawn(config) -> TransportResult<(Self, SessionEventReceiver)>`: implements `core_types::SessionTransport` (`send_input`, `resize`, `open_sftp() -> Ok(None)`, `exec_oneshot() -> Err(TransportError::Unsupported)`, idempotent `close()` plus `Drop` cleanup).
* Cross-platform PTY & concurrency notes:
  * Drops `pair.slave` immediately after spawning the child so Unix PTYs observe EOF reliably on child exit instead of hanging.
  * Routes blocking `portable-pty` reads/writes onto dedicated OS threads (`kazeterm-pty-reader` with 16 KiB buffer and `kazeterm-pty-writer` via a bounded 256-message channel) so `send_input` never blocks Tokio or GPUI threads and preserves FIFO input ordering.
  * Reader thread reaps the child via `child.wait()` (avoiding Unix zombies) and handles `ErrorKind::Interrupted` and Linux slave-close `EIO` cleanly before emitting `ConnectionState::Disconnected { reason }`.
* Verification gates passed: `cargo fmt --all -- --check`, `cargo check --workspace` (zero warnings), `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` (`32` unit tests total: `4` in `protocol` verifying shell resolution, real PTY command output + `Connected`/`Disconnected` lifecycle, interactive `send_input` + `resize` + idempotent `close()`, `open_sftp`, and `exec_oneshot`, plus DAG layer check).
* Next task: M1 Task 3 — Implement custom GPUI `TerminalView` canvas in `crates/ui` with dirty-flag throttled redraw, glyph/font caching, CJK double-width, and Nerd Fonts alignment.

### 2026-12-03 — M1 Task 3: GPU `TerminalView` Canvas & Live Local Shell (`crates/ui`)
* Dependencies & Layer 3 isolation: added `tokio.workspace = true` to `crates/ui/Cargo.toml` (no `portable-pty` or `alacritty_terminal` in `ui` or `desktop`; `core-types`, `vault`, `protocol`, `term-engine`, and `intelligence` remain free of `gpui-kit`). Verified `bash scripts/ci/pure-rust-policy.sh` passed across all 6 targets (`2585` target-crate entries scanned, clean).
* New modules & public APIs (`crates/ui`, re-exported at crate root):
  * `terminal_palette`: `TerminalPalette` (OneDark/WindTerm dark scheme mapping `Named`, 256-color `Indexed` 6×6×6 cube + grayscale ramp, and 24-bit `Rgb` to `Hsla`, handling `INVERSE`, `DIM`, `HIDDEN`, and selection highlight) and `coalesce_row_backgrounds()` (`BackgroundRun` horizontal quad coalescing).
  * `terminal_input`: `encode_keystroke()` (Enter, Backspace, Tab/Shift+Tab, Escape, Arrows with `app_cursor_mode` + xterm CSI modifiers, Home/End, PageUp/PageDown/Insert/Delete, F1–F12, `Ctrl+A..Z` & control chords, `Alt+<char>`, printable UTF-8/CJK), `encode_paste()` (with bracketed-paste framing), `is_copy_shortcut()`, and `is_paste_shortcut()` (`Cmd+C/V` on macOS, `Ctrl+Shift+C/V` elsewhere).
  * `terminal_view`: `TerminalFontConfig` (OS default monospace family `Menlo`/`Cascadia Mono`/`DejaVu Sans Mono` + `JetBrains Mono`, `Symbols Nerd Font Mono`, CJK, and Emoji fallback chain), `spawn_session_pump()` (Tokio pump feeding `SessionEvent::Output` into `TerminalEngine::feed_bytes` and flushing `drain_pty_writes()` back to `SessionTransport`), and `TerminalView` (`Focusable` + `Render`).
* Rendering, alignment & frame-pacing details:
  * Measures monospace `cell_width` from `'M'` advance and `cell_height` from `size_px * line_height_ratio`; places every cell strictly on `(origin.x + col * cell_width, origin.y + row * cell_height)` with `2.0 * cell_width` allocation for `WIDE_CHAR` and skipping `WIDE_CHAR_SPACER` cells; caches shaped `ShapedLine`s in a scale-aware bounded `GlyphCache` (4096 entries).
  * Auto-resizes both `TerminalEngine` and `SessionTransport` on canvas dimension changes; runs an ~8ms (120Hz) foreground timer calling `cx.notify()` only when `engine.take_dirty()` is `true`; supports left-drag `Normal`/`Semantic`/`Lines`/`Block` (`Alt`-held) selection and scroll wheel navigation.
  * Updated `KazeTermRootView` in `crates/ui/src/app.rs` to host a full-viewport live `TerminalView` backed by `LocalPtyTransport::spawn(LocalPtyConfig::default())` with a slim 28px top telemetry strip (`OS / ARCH`, HiDPI `scale_factor`, `cols×rows`, Quit hint), keeping `apps/desktop -- --smoke-check` headless.
* GPUI Kit 0.12 API note: `ScrollWheelEvent` / `on_scroll_wheel` were deprecated in `gpui-pre 0.3.15` in favor of `ScrollEvent` / `on_scroll`.
* Verification gates passed: `cargo fmt --all -- --check`, `cargo check --workspace` (zero warnings), `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`38` unit tests total: `9` in `ui` covering palette resolution, row quad coalescing, keystroke/paste encoding, and headless `LocalPtyTransport` -> `spawn_session_pump` -> `TerminalEngine` snapshot + `take_dirty()` verification), `cargo run -p desktop -- --smoke-check`, `bash scripts/ci/pure-rust-policy.sh`, and Layer 3 DAG isolation check.
* Next task: M1 Task 4 — Write a 100MB ANSI throughput stress test measuring FPS and peak memory usage.

### 2026-12-03 — M1 Task 4: 100 MiB ANSI Stress Benchmark, Ctrl+C Test & M1 Closure
* Dependencies & policy: added `memory-stats = "1.2.0"` (`MIT OR Apache-2.0`) to root `[workspace.dependencies]` and ONLY under `[dev-dependencies]` in `crates/ui/Cargo.toml`. Confirmed `bash scripts/ci/pure-rust-policy.sh` passed across all 6 targets (`2585` target-crate entries scanned, clean).
* Benchmark & integration tests added:
  * `crates/ui/examples/throughput_stress.rs`: deterministic 100 MiB (configurable `--mb`, `--chunk-kib`, `--cols`, `--rows`) ANSI 24-bit TrueColor + 256-color + CJK UTF-8 stress harness running a concurrent 8ms (~120Hz) UI pacing thread (`take_dirty()` -> `snapshot()` -> `coalesce_row_backgrounds()` + `effective_colors()`), measuring throughput, snapshot/frame latency percentiles, RSS via `memory-stats`, and `DEFAULT_SCROLLBACK_LINES` enforcement.
  * `crates/ui/tests/throughput_and_interrupt.rs`: CI-safe `concurrent_4mb_throughput_scrollback_cap_and_frame_pacing`, real-PTY `ctrl_c_interrupts_streaming_pty_promptly` (sends `\x03` while streaming through `LocalPtyTransport` + `spawn_session_pump`, asserting prompt interrupt within 2s), and `#[ignore]`d `stress_100mb_ansi_throughput_and_scrollback_cap`.
* Real `--release` 100 MiB benchmark results (`cargo run --release -p ui --example throughput_stress -- --mb 100`):
  * Host: `macos / aarch64` (`release`), Viewport: `120x40` (`32 KiB` chunks).
  * Throughput: `100.0 MiB` in `0.535 s` = **`186.75 MiB/s`** (budget: `>= 50 MiB/s`).
  * UI Pacing: `66` dirty frames rendered (**`123.3 FPS` effective**).
  * Snapshot Lock latency: `mean=0.141 ms | P95=0.318 ms | P99=0.417 ms | max=0.690 ms`.
  * UI Frame Prep latency: `mean=0.211 ms | P95=0.386 ms | P99=0.487 ms | max=0.764 ms` (budget: `< 8 ms`).
  * Memory RSS (`memory-stats`): `baseline=12.88 MiB | peak=172.78 MiB | post=172.77 MiB`.
  * Scrollback cap: `50000 / 50000` lines strictly enforced.
  * Optimization check: all budgets cleared comfortably on the existing `FairMutex` + 64 KiB feed-chunk + `coalesce_row_backgrounds` pipeline; no extra hot-path rewrite needed.
* Verification gates passed: `cargo fmt --all -- --check`, `cargo check --workspace` (zero warnings), `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`40` non-ignored tests passed across workspace unit + integration suites; `1` explicit `#[ignore]` 100 MiB test), `bash scripts/ci/pure-rust-policy.sh`, and `cargo run -p desktop -- --smoke-check`.
* Next task: M2 Task 1 — Implement `redb` storage and `argon2` + `aes-gcm` encryption in `crates/vault` (with `zeroize` throughout).

### 2026-12-03 — M2 Task 1: Encrypted Vault (`redb` + `argon2` + `aes-gcm`)
* Dependencies & Layer 1 isolation: added `redb = "5.0.1"`, `argon2 = { version = "0.6.0", features = ["zeroize"] }`, `aes-gcm = { version = "0.11.1", features = ["zeroize"] }`, `getrandom = "0.4.3"`, and `tempfile = "3.27.0"` (dev) to root `[workspace.dependencies]` and inherited them only in `crates/vault/Cargo.toml` (with `core-types`, `parking_lot`, `serde`, `serde_json`, `uuid`, `zeroize`). Confirmed `bash scripts/ci/pure-rust-policy.sh` passed across all 6 targets (`2687` target-crate entries scanned, clean) and `cargo tree -p vault -e normal` contains zero `tokio`, `russh`, `term-engine`, `intelligence`, `gpui*`, or C-sys crates.
* Cryptographic design (`crates/vault/src/crypto.rs`):
  * Two-tier KEK + DEK key hierarchy: random 256-bit DEK wrapped by an Argon2id (`Version::V0x13`, 16-byte random salt) KEK via `Aes256Gcm` with fresh 96-bit nonces and `DEK_WRAP_AAD = b"kazeterm-vault-dek-v1"`.
  * `KdfParams`: `KdfParams::production()` (OWASP-aligned `65_536 KiB` = 64 MiB, `t=3`, `p=4`) as `Default`, plus `KdfParams::for_testing()` (`1_024 KiB`, `t=1`, `p=1`).
  * Each secret entry encrypts with the active DEK, a fresh random 96-bit nonce, and AAD bound to `id.as_bytes()` (`Uuid`) to prevent cross-entry ciphertext substitution. All intermediate keys and plaintext buffers are wrapped in `zeroize::Zeroizing`.
* Public API summary (`crates/vault`, re-exported at crate root):
  * `KdfParams` (`production`, `for_testing`, `to_argon2_params`), `VaultStatus` (`Uninitialized`, `Locked`, `Unlocked`), and thread-safe (`Send + Sync`, redacted `Debug`) `VaultStore`:
    * `open(path)`, `open_with_kdf(path, kdf)` (pre-creates new Unix files with `0o600` permissions before `redb::Database::create`), `status()`, `initialize(&SecretString)`, `unlock(&SecretString)`, `lock()`, `change_master_password(&current, &new)` (atomic header re-wrap), `put_secret(id, &SecretString)`, `get_secret(id)`, `delete_secret(id)`, `list_secret_ids()`.
* Verification gates passed: `cargo fmt --all -- --check`, `cargo check --workspace` (zero warnings), `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`44` non-ignored tests passed across workspace, including `5` in `vault` covering lifecycle/lock/unlock/`0o600`/`Debug` redaction, persistence across drop & reopen, master password rotation, and ciphertext/nonce/cross-entry-AAD tamper detection; `1` explicit `#[ignore]` 100 MiB test), and `bash scripts/ci/pure-rust-policy.sh`.
* Next task: M2 Task 2 — Implement session tree CRUD structures and an OpenSSH `~/.ssh/config` parser/importer in `crates/vault`.

### 2026-12-04 — M2 Task 2: Session Tree CRUD & OpenSSH Config Importer (`crates/vault`)
* `core-types` extension (`crates/core-types/src/session.rs`): added backwards-compatible `#[serde(default)]` metadata fields `forward_agent: bool` and `keepalive_interval_secs: Option<u32>` to `SessionProfile` (defaulting to `false` / `None`).
* Storage & Layer 1 isolation: added `vault_sessions` (`&[u8; 16] -> &[u8]`) and `vault_folders` (`&str -> &[u8]`) tables inside `redb::Database` with zero new external dependencies. `vault_sessions` stores solely non-secret `SessionProfile` JSON; plaintext credentials remain isolated in `vault_secrets` keyed by `SessionId`.
* Session & folder CRUD (`crates/vault/src/sessions.rs`, re-exported from `crates/vault/src/lib.rs`):
  * Path helpers: `parse_folder_path()`, `format_folder_path()`.
  * Tree types: `FolderNode { name, path, folders, sessions }` and `SessionTree { folders, root_sessions }`.
  * `VaultStore` methods: `upsert_session`, `get_session`, `delete_session`, `list_sessions`, `move_session`, `clone_session` (assigns fresh `SessionId`, never copies secrets), `create_folder`, `list_folders`, atomic `rename_folder` (updates nested folders and session paths), `delete_folder(path, recursive)` (rejects non-empty folder when `recursive = false`), `build_session_tree`, and `search_sessions(query, tag)` (case-insensitive substring match across name/host/username/folder/tags + optional exact tag filter).
* OpenSSH config parser & importer (`crates/vault/src/openssh_import.rs`):
  * Pure parser `parse_openssh_config(input, target_folder) -> OpenSshParseResult` plus `VaultStore::import_openssh_config` and `VaultStore::import_openssh_config_file` returning `ImportReport`.
  * Handles `#` comments, blank lines, quoted args, `Keyword Value` & `Keyword=Value` syntax, `~` home expansion on `IdentityFile`, multi-alias `Host`, OpenSSH "first match wins" wildcard (`*`/`?`/`!`) inheritance without creating wildcard sessions, `ProxyJump` multi-hop chains resolved to `jump_hosts: Vec<SessionId>` across both the config and existing vault sessions, `LocalForward`/`RemoteForward`/`DynamicForward`, `ForwardAgent`, `ServerAliveInterval`, and non-fatal `warnings` / `skipped_patterns`.
* Verification gates passed: `cargo fmt --all -- --check`, `cargo check --workspace` (zero warnings), `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`51` non-ignored tests passed across workspace, including `12` in `vault`: `7` new tests covering session/folder CRUD, persistence across drop & reopen, recursive rename/delete, search/tag filtering, OpenSSH first-match-wins + forwards, multi-hop `ProxyJump`, and file import; `1` explicit `#[ignore]` 100 MiB test), `bash scripts/ci/pure-rust-policy.sh`, and `VAULT ISOLATION CLEAN`.
* Next task: M2 Task 3 — Implement `SshTransport` (using `russh`) in `crates/protocol`: password auth, Ed25519/RSA/ECDSA private keys, SSH Agent Forwarding, KeepAlive, and automatic reconnect.

### 2026-12-04 — M2 Task 3: Pure-Rust `SshTransport` (`crates/protocol`)
* Dependencies & Layer 1 isolation: added `russh = { version = "0.65.4", default-features = false, features = ["flate2", "ring", "rsa"] }` (reusing `ring v0.17.14` already present in `Cargo.lock` because `russh 0.65.4` enforces either `ring` or `aws-lc-rs`; avoids `aws-lc-rs`, CMake, NASM, and `openssl-sys`), added `"net"` and `"io-util"` to workspace `tokio` features, and inherited `russh` + `zeroize` in `crates/protocol/Cargo.toml` (with `tempfile` in dev-dependencies). Confirmed `bash scripts/ci/pure-rust-policy.sh` passed across 6 targets (`3056` target-crate entries scanned, clean), zero forbidden C crypto crates in `cargo tree -p protocol -e normal,build --target all`, and Layer 1 `cargo tree -p protocol --depth 1 -e normal` contains only `core-types`, `portable-pty`, `russh`, `tokio`, and `zeroize`.
* Public API summary (`crates/protocol::ssh`, re-exported from `crates/protocol/src/lib.rs`):
  * Host key policy: `HostKeyInfo`, `HostKeyVerifier` trait, and `HostKeyPolicy` (`AcceptNew`, `Strict { verifier }`, `InsecureAcceptAll`).
  * Reconnect & auth: `ReconnectPolicy` (`disabled`, `exponential`, `delay_for_attempt` with capped exponential backoff), `SshAuthCredentials` (`None`, `Password`, `PrivateKeyFile`, `PrivateKeyPem`, `Agent`, `from_profile` — derives `Zeroize` + `ZeroizeOnDrop` with redacted `Debug`), and `SshConfig` (`new`, `from_profile`, builder helpers).
  * Transport: `SshTransport::connect(config) -> TransportResult<(Self, SessionEventReceiver)>` implementing `SessionTransport` (`send_input`, `resize`, `open_sftp() -> Ok(None)`, multiplexed 1 MiB capped `exec_oneshot`, idempotent `close()` + `Drop`), KeepAlive probes (`keepalive_interval` / `keepalive_max`), SSH agent authentication + `server_channel_open_agent_forward` relay (Unix `SSH_AUTH_SOCK`, Windows OpenSSH named pipe / Pageant), and background reconnect supervisor emitting `SessionEvent::StateChanged`.
* Multiplexing hooks for M2 Task 4 & M4: `pub(crate) async fn SshTransport::active_handle()` exposes the active `Arc<russh::client::Handle<KazeSshClientHandler>>` (for future `direct-tcpip`, port forwarding, and SFTP channels), and `pub(crate) async fn SshTransport::connect_with_stream_factory()` abstracts underlying byte streams (`TcpStream` in production; in-memory `tokio::io::duplex` streams for sandbox-safe tests and future ProxyJump channels).
* Verification gates passed: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (including `6` new `protocol::ssh::tests` covering exponential backoff capping, credential `Debug` redaction, in-memory `russh::server` password auth + PTY echo + resize + multiplexed `exec_oneshot` + idempotent close, Ed25519 PEM & file auth, wrong-password & strict host-key rejection, and unexpected-drop auto-reconnect), `bash scripts/ci/pure-rust-policy.sh`, and Layer 1 isolation checks.
* Next task: M2 Task 4 — Implement single `russh::client::Handle` channel multiplexing, multi-hop jump hosts (`direct-tcpip` ProxyJump), and Local / Remote / Dynamic SOCKS5 port forwarding.

### 2026-12-04 — M2 Task 4: Multi-Hop ProxyJump & Port Forwarding (`crates/protocol`)
* Zero new dependencies & Layer 1 isolation: built entirely on existing `tokio` (`net`, `io-util`), `russh 0.65.4`, and `core-types` (`PortForwardRule`, `SessionProfile`) with zero forbidden C-sys crates and `unsafe_code = "deny"`. `cargo tree -p protocol --depth 1 -e normal` remains strictly `core-types`, `portable-pty`, `russh`, `tokio`, and `zeroize`.
* Multi-hop ProxyJump (`crates/protocol/src/jump.rs`, re-exported at `protocol` root):
  * `JumpHopConfig` (`new`, `from_profile`, `with_port`, `with_auth`, `with_host_key_policy`, `with_keepalive`, `with_connect_timeout`) and `ProxyJumpChain` (`new`, `push`, `is_empty`, `len`, `connect`).
  * `SshTransport::connect_via_jump_chain(hops, target)`: delegates directly when `hops` is empty; otherwise connects `hop[0]`, chains each subsequent hop through `channel_open_direct_tcpip` on the preceding `Handle`, tunnels `target` over the innermost hop via `connect_with_stream_factory_and_guard`, keeps all intermediate handles alive in `JumpChainGuard`, and disconnects hops in reverse order (`innermost -> outermost`, awaiting handle close) on `SshTransport::close()` or failed setup.
* Multiplexed port forwarding & RFC 1928 SOCKS5 (`crates/protocol/src/forward.rs`, re-exported at `protocol` root):
  * `PortForwardHandle` (`rule`, `bound_addr` for ephemeral `bind_port: 0`, `remote_port` assigned by server, `is_stopped`, idempotent `stop`) and `PortForwardManager` (`new`, `register`, `active_count`, `stop_all` invoked by `SshTransport::close()`, sync abort on `Drop`).
  * `SshTransport::start_port_forward(rule: PortForwardRule)`:
    * `Local` (`-L`): binds local `TcpListener` and tunnels accepted streams via `channel_open_direct_tcpip` + `tokio::io::copy_bidirectional`.
    * `Remote` (`-R`): requests `handle.tcpip_forward(...)`, registers target mapping in `RemoteForwardRegistry` handled by `KazeSshClientHandler::server_channel_open_forwarded_tcpip`, and calls `cancel_tcpip_forward` on `stop()` / `close()`.
    * `Dynamic` (`-D`): pure-Rust RFC 1928 SOCKS5 `NO AUTH` (`0x05`/`0x00`) + `CONNECT` (`0x01`) supporting IPv4 (`0x01`), Domain (`0x03`), and IPv6 (`0x04`) over `channel_open_direct_tcpip` (returning RFC 1928 error codes on unsupported auth/command/address type).
* Verification gates passed: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`64` non-ignored tests passed including `17` in `protocol`: `7` new forwarding & ProxyJump tests covering SOCKS5 IPv4/Domain/IPv6 + rejection cases, Local forward + bound addr, Remote forward + `forwarded-tcpip` + `cancel_tcpip_forward`, Dynamic SOCKS5 + close cleanup, empty ProxyJump delegation, and 2-hop `bastion1 -> bastion2 -> target` PTY + `exec_oneshot` + reverse teardown), `bash scripts/ci/pure-rust-policy.sh` (`3056` entries across 6 targets, clean), and `PROTOCOL ISOLATION CLEAN`.
* Next task: M2 Task 5 — Build an end-to-end M2 integration suite (Vault + `OpenSshImport` + `ProxyJump` + `PortForward` + `SshTransport` mock server harness) and run binary dynamic-link / secret-hygiene audits to close out M2.

### 2026-12-04 — M2 Task 5: Cross-Crate E2E Suite, Binary Dynamic-Link Audit & M2 Closeout
* DAG preservation & protocol hooks:
  * Layer 1 crates (`vault`, `protocol`, `term-engine`) remain strictly independent (`cargo tree --depth 1 -e normal` verified); added `russh` and `tempfile` strictly under `[dev-dependencies]` in `crates/ui/Cargo.toml`.
  * Promoted `SshByteStream`, `StreamFactory`, `SshTransport::connect_with_stream_factory`, and `SshTransport::connect_via_jump_chain_with_stream_factory` to `pub`, and added `SshTransport::relay_direct_tcpip_stream` in `crates/protocol`.
* Cross-crate E2E integration suite (`crates/ui/tests/m2_vault_ssh_e2e.rs`, 2 tests):
  * `vault_import_jump_ssh_terminal_engine_and_local_forward_e2e`: initializes `VaultStore` (`KdfParams::for_testing`), imports a multi-host OpenSSH config (`bastion` + `prod-app` with `ProxyJump`, passphrase-encrypted Ed25519 `IdentityFile`, `LocalForward`, `DynamicForward`, `ForwardAgent`, `ServerAliveInterval`), exercises `vault.lock()` (`VaultError::Locked`), wrong password (`VaultError::InvalidMasterPassword`), unlock, credential hydration, `SshTransport::connect_via_jump_chain_with_stream_factory` through in-memory `russh::server` bastion + target servers, feeds PTY banner and echoed commands into `TerminalEngine` (verifying `TerminalSnapshot` + `take_dirty()`), runs concurrent multiplexed `exec_oneshot`, validates imported `-L` (`direct-tcpip` round-trip) and `-D` forwards, and verifies idempotent `close()` + reverse teardown order (`prod-app` before `bastion`).
  * `secret_hygiene_redacts_all_credentials_in_debug`: confirms `VaultStore`, `SecretString`, `JumpHopConfig`, `SshConfig`, and `SshAuthCredentials` never emit plaintext passwords, passphrases, or key PEM contents in `Debug` output.
* Cross-platform binary dynamic-link audit & CI (`scripts/ci/check-binary-links.sh`, `.github/workflows/ci.yml`):
  * Added executable `scripts/ci/check-binary-links.sh` inspecting Mach-O (`otool -L`), ELF (`readelf -d` with `ldd` fallback), and PE (`dumpbin /dependents` with `llvm-objdump` / `objdump` fallback) binaries and failing on `libssl`, `libcrypto`, `openssl`, `libssh2`, `libsodium`, `sqlite3`, `webkit2gtk`, or `WebView2`.
  * Wired `Audit dynamic library links (M2 DoD)` into `.github/workflows/ci.yml` (`build-and-test` across all 6 targets) and validated YAML with `ruby -ryaml`.
  * Local `otool -L target/debug/kazeterm` audit passed (21 macOS system frameworks/dylibs: `CoreServices`, `ApplicationServices`, `CoreFoundation`, `CoreVideo`, `Carbon`, `AppKit`, `Foundation`, `libSystem.B.dylib`, `libobjc.A.dylib`, `CoreText`, `Security`, `UserNotifications`, `CoreGraphics`, `CoreData`, `CoreImage`, `CloudKit`, `QuartzCore`, `UniformTypeIdentifiers`, `Metal`, `libiconv.2.dylib`, `ColorSync` — zero forbidden libraries).
* Verification gates passed: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`66` non-ignored tests passing across all crates + `1` explicit `#[ignore]` 100 MiB stress test), `bash scripts/ci/pure-rust-policy.sh` (`3056` target-crate entries scanned across 6 targets), `bash scripts/ci/check-binary-links.sh target/debug/kazeterm`, `cargo run -p desktop -- --smoke-check` (`KazeTerm 0.1.0`), YAML syntax check, and DAG tree audit.
* Next task (**M3 Task 1**): Integrate the `gpui-component` Dock system in `crates/ui` to construct a collapsible, draggable, serializable 5-zone IDE layout (`left`/`center`/`right`/`bottom`), connecting `VaultStore`, `SshTransport`, and `TerminalEngine`.

### 2026-12-04 — M3 Task 1: 5-Region `gpui-component` IDE Dock Workspace & Layout Persistence (`crates/ui`)
* Workspace dependencies & DAG preservation: added `serde.workspace = true` and `serde_json.workspace = true` in `crates/ui/Cargo.toml` (`[dependencies]` keeps `gpui-kit` strictly confined to Layer 3; `core-types`, `vault`, `protocol`, `term-engine`, and `intelligence` remain completely free of `gpui*` and `ui` normal deps do not pull `russh`).
* 5-region IDE Dock architecture (`crates/ui/src/workspace/`):
  * `layout.rs`: defines `WORKSPACE_LAYOUT_VERSION = 1`, `DOCK_AREA_ID = "kazeterm-workspace"`, `ALL_PANEL_DESCRIPTORS` covering all 7 unique panel IDs (`kazeterm.terminal`, `kazeterm.sessions`, `kazeterm.sftp`, `kazeterm.outline`, `kazeterm.quick_bar`, `kazeterm.sender`, `kazeterm.transfers`), `default_dock_area_state()` (Left open `260px`, Right collapsed `260px`, Bottom collapsed `200px`, Center with `"Local Shell 1"`), cross-platform `resolve_config_dir_for` / `default_config_dir()` (macOS `~/Library/Application Support/KazeTerm`, Linux `$XDG_CONFIG_HOME/kazeterm` / `~/.config/kazeterm`, Windows `%APPDATA%\KazeTerm`), and atomic temp-file-rename `WorkspaceLayoutStore` (`default_location`, `at_path`, `save`, `load`, `load_or_default`, `clear`) with schema/version validation and fallback to default layout on missing/corrupted files.
  * `panels.rs`: implements `TerminalPanel` (`BasePanel` + `gpui_component::dock::Panel`, closable & zoomable, spawns live `LocalPtyTransport` + `TerminalView`, focuses terminal on activation, calls `TerminalView::close_transport()` in `BasePanel::on_removed` so tab closes do not leak PTYs, serializes `"title"` in `dump()` and respawns a fresh shell on load), 6 typed placeholder panels (`SessionManagerPanel`, `SftpExplorerPanel`, `OutlinePanel`, `QuickBarPanel`, `SenderPanel`, `TransferQueuePanel`), and `register_workspace_panels()` wrapping all builders in `panel_handle(...)` so `DockSkin` retains full tab presentation.
  * `status_bar.rs` & `mod.rs`: `WorkspaceView` wraps `DockSkin::dock_area` (with `PanelStyle::TabBar`, close buttons, and dock toggle buttons), renders the slim top header (`"KazeTerm"`, `"+ New Local Tab"`, Left/Bottom/Right dock toggle buttons, `"Reset Layout"`, quit hint), subscribes to `DockEvent::LayoutChanged` for 250ms debounced atomic persistence, and renders the bottom `render_status_bar` footer showing dock visibility badges (`L`/`B`/`R`), `OS / ARCH`, live `scale_factor`, active terminal `cols × rows`, and tab count. Updated `KazeTermRootView` (`crates/ui/src/app.rs`) to host `WorkspaceView` inside `gpui_kit::open_window` (already Root-wrapped by `gpui-kit`) while preserving `Quit` (`Cmd+Q` / `Ctrl+Q`).
* Verification gates passed: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`70` non-ignored tests passing including `4` new `ui::workspace::layout::tests`), `bash scripts/ci/pure-rust-policy.sh`, `cargo build -p desktop && bash scripts/ci/check-binary-links.sh target/debug/kazeterm`, `cargo run -p desktop -- --smoke-check` (`KazeTerm 0.1.0`), and DAG isolation checks.
* Next task (**M3 Task 2**): Implement tab group coloring, nested multi-pane splitting UX enhancements, frameless titlebar integration, and built-in themes (Dark / Light / Dracula / OneDark).

### 2026-12-04 — M3 Task 2: Synchronized Multi-Theme System, Tab Group Coloring, Splits & Frameless TitleBar (`crates/ui`)
* Synchronized multi-theme system & `settings.json` persistence (`crates/ui/src/theme.rs`, `crates/ui/src/terminal_palette.rs`, `crates/ui/src/terminal_view.rs`):
  * Added 4 distinct built-in `TerminalPalette` presets (`dark()`, `light()`, `dracula()`, `one_dark()`) with `Default` delegating to `one_dark()`.
  * Added `ThemeId` (`Dark`, `Light`, `Dracula`, `OneDark`), `AppThemeSpec` pairing `ThemeMode` (`Light` vs `Dark`) + `gpui-component` `ThemeColor` chrome overrides + matching `TerminalPalette`, and `ActiveAppTheme` GPUI global applied live via `apply_theme(theme_id, cx)` (`Theme::change` + `Theme::update` + `cx.set_global`).
  * Updated `TerminalView::render` to dynamically resolve `ActiveAppTheme.palette` so theme changes repaint both IDE chrome and every live terminal pane immediately without restarting sessions.
  * Implemented `AppSettings { theme: ThemeId }` and atomic `AppSettingsStore` (`settings.json` in `default_config_dir()` with temp-file-rename save and graceful default fallback).
* Tab group coloring & nested splitting (`crates/ui/src/workspace/panels.rs`, `crates/ui/src/workspace/mod.rs`):
  * Extended `TerminalPanel` with optional `core_types::TabColor`, `TerminalPanelPayload { title, tab_color }` (`build_terminal_panel_state` / `parse_terminal_panel_payload`, cleanly defaulting legacy v1 JSON without `tab_color` to `None`), colored tab dot + subtle `TitleStyle` tint, and `next_tab_color` cycling (`Default -> PROD_RED -> STAGING_YELLOW -> DEV_GREEN -> TAB_COLOR_BLUE`).
  * Added explicit `WorkspaceView::split_active_terminal(placement, window, cx)` creating a live `TerminalPanel` beside (`Placement::Right`) or below (`Placement::Bottom`) the active center tab group via `DockArea::move_panel(..., InsertTarget::Split { ... })`.
* Frameless integrated `TitleBar` & shortcuts (`crates/ui/src/workspace/titlebar.rs`, `crates/ui/src/workspace/status_bar.rs`, `crates/ui/src/app.rs`):
  * Configured `WindowOptions` via `TitleBar::window_options()` (`appears_transparent: true`, macOS traffic-light safe padding, `app_owns_titlebar_drag: true`) and built `render_workspace_titlebar` hosting `KazeTerm`, `+ New Tab`, `Split Right`, `Split Down`, `Color` selector, `Theme` switcher, `Left`/`Bottom`/`Right` dock toggles, `Reset`, and quit hint.
  * Bound GPUI actions (`NewLocalTab`, `SplitRight`, `SplitDown`, `CycleTabColor`, `CycleTheme`) and platform shortcuts (`cmd-t`/`cmd-d`/`cmd-shift-d` on macOS; `ctrl-shift-t`/`ctrl-shift-d`/`ctrl-shift-e` on Windows/Linux). Updated `render_status_bar` to consume `theme.status_bar` and `theme.status_bar_border`.
* Verification gates passed: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`73` non-ignored tests passing including `3` new tests covering the 4 built-in theme specs/contrast, `AppSettingsStore` round-trip/fallback, and `TerminalPanel` `title` + `TabColor` persistence/legacy default), `bash scripts/ci/pure-rust-policy.sh`, `cargo build -p desktop && bash scripts/ci/check-binary-links.sh target/debug/kazeterm`, `cargo run -p desktop -- --smoke-check` (`KazeTerm 0.1.0`), and DAG isolation checks.
* Next task (**M3 Task 3**): Implement the live left Session Manager tree panel backed by `VaultStore` (master-password unlock/init prompt, folder/tag search filter, add/edit/clone/delete session modals, and double-click to spawn `SshTransport` / `LocalPtyTransport` tabs).

### 2026-12-04 — M3 Task 3: Live Left-Dock Session Manager Backed by `VaultStore` (`crates/ui`)
* Zero new crate dependencies & DAG isolation: reused `vault::VaultStore`, `protocol::{SshTransport, LocalPtyTransport}`, and `gpui-kit` `Input`/`InputState`/`Button` strictly inside Layer 3 (`crates/ui`); normal `[dependencies]` remain free of `russh`, lower layers remain free of `gpui*`, `apps/desktop -- --smoke-check` remains disk-free, and `unsafe_code = "deny"` holds.
* Headless launch & ProxyJump resolver (`crates/ui/src/workspace/session_launcher.rs`, re-exported from `crates/ui/src/lib.rs`):
  * Added `default_vault_path()` (`default_config_dir().join("vault.redb")`), `default_openssh_config_path()` (`~/.ssh/config`), `LaunchError`, `SshLaunchPlan` (custom redacted `Debug`), and `resolve_ssh_launch_plan(vault, session_id)`.
  * Resolves recursive `jump_hosts` chains in outer-to-inner order (`hop[0] -> ... -> hop[N-1] -> target`) with cycle detection (`JumpCycle`), missing hop detection (`MissingJumpHost`), locked vault gating (`VaultLocked` for stored password/public-key credentials while still permitting `AuthMethod::Agent` and uninitialized public keys), and `$USER`/`$USERNAME` fallback.
* Live Session Manager panel & single-store sharing (`crates/ui/src/workspace/session_manager.rs`):
  * Added GPUI `Global` `WorkspaceVaultHandle` installed by `WorkspaceView::new_with_stores` before `DockArea::load` so only one `VaultStore` opens `vault.redb` (preventing `redb` duplicate-lock errors and surviving `Reset Layout`).
  * Added pure headless-testable helpers `SessionTreeRow`, `flatten_session_tree`, `collect_all_tags`, `build_session_rows`, and `parse_tags_csv`.
  * Replaced the `PANEL_SESSIONS` (`"kazeterm.sessions"`) placeholder with live `SessionManagerPanel`: vault status badge + masked init/unlock/lock drawer (immediately clearing password inputs after submit/lock), instant search bar + clickable tag chips, OpenSSH `~/.ssh/config` importer (`Import SSH` showing `ImportReport` summary/warnings), inline Session Create/Edit form (`Name`, `Folder`, `Protocol`, `Host`, `Port`, `Username`, `AuthMethod`, `IdentityFile`, masked `Secret`, `TabColor`, `Tags`, `JumpHost`, `ForwardAgent`, `KeepAlive`), folder Create/Rename/Move/Delete actions, clone & delete (clearing `vault_secrets` when unlocked), and double-click (`click_count >= 2`) or `Go` launch.
* Non-blocking async SSH `TerminalPanel` integration (`crates/ui/src/workspace/panels.rs`, `crates/ui/src/workspace/mod.rs`):
  * Extended `TerminalPanel` with `TerminalPanelContent::{Connecting, Live, Error}`, `spawn_local_for_session`, `from_connected_session`, `connecting`, `attach_connected_session`, `set_connection_error`, and `is_closed`.
  * Implemented `WorkspaceView::launch_session`: launches `LocalPtyTransport` directly or opens an immediate `Connecting` tab for `ProtocolKind::Ssh`, runs `SshTransport::connect_via_jump_chain` + configured `PortForwardRule`s on the background Tokio pool (`tokio_handle()`), attaches the live `TerminalView` on completion (or closes the transport cleanly if the tab was already closed), and renders actionable errors in-tab on failure.
* Verification gates passed: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`82` non-ignored tests passing including `9` new `crates/ui` unit tests: `6` in `session_launcher::tests` covering `default_vault_path`, password/key `Debug` redaction, multi-hop jump order, `VaultLocked` vs `Agent`, missing hop, and direct/indirect `JumpCycle`, plus `3` in `session_manager::tests` covering nested tree flattening/collapse, live search/tag filtering, and tag parsing; `1` explicit `#[ignore]` 100 MiB stress test), `bash scripts/ci/pure-rust-policy.sh` (`3056` target-crate entries), `cargo build -p desktop && bash scripts/ci/check-binary-links.sh target/debug/kazeterm`, `cargo run -p desktop -- --smoke-check` (`KazeTerm 0.1.0`), and DAG isolation checks.
* Next task (**M3 Task 4**): Implement a global keybinding dispatcher (supporting export/customization) and Command Palette.

### 2026-12-04 — M3 Task 4: Customizable Global Keybindings & Fuzzy Command Palette (`crates/ui`)
* Zero new crate dependencies & DAG isolation: built strictly in Layer 3 (`crates/ui`) reusing `gpui_kit` (`KeyBinding`, `Keystroke::parse_with_os`, `Input`/`InputState`, `ClipboardItem`), `vault::VaultStore`, `serde`/`serde_json`, keeping lower crates free of `gpui*`, `ui` normal `[dependencies]` free of `russh`, `apps/desktop -- --smoke-check` disk-free and headless, and `unsafe_code = "deny"` preserved.
* Customizable keybinding engine & `keybindings.json` persistence (`crates/ui/src/keybindings.rs`, re-exported from `crates/ui/src/lib.rs`):
  * Defined all 15 `CommandId` variants (`OpenCommandPalette`, `NewLocalTab`, `SplitRight`, `SplitDown`, `CloseActiveTab`, `ToggleLeftDock`, `ToggleRightDock`, `ToggleBottomDock`, `ResetLayout`, `CycleTabColor`, `CycleTheme`, `FocusSessionSearch`, `LockVault`, `OpenKeybindings`, `Quit`) and matching `kazeterm` GPUI actions.
  * Implemented `KeybindingConfig`, `KeybindingConflict`, `KeybindingError`, and atomic temp-file-rename `KeybindingStore` (`default_config_dir().join("keybindings.json")` + `KeybindingStore::at_path` for tests) with OS-specific defaults (`cmd-*` on macOS, `ctrl-*` / `ctrl-shift-*` on Windows/Linux, including `cmd-shift-p`/`cmd-k` and `ctrl-shift-p`/`ctrl-k`), multi-chord editing (`set_binding`), schema-validated `export_json`/`import_json`, fallback on missing/corrupted JSON, and modifier-normalized `detect_conflicts()`.
  * Added GPUI `Global` `ActiveKeybindings`, `active_keybindings()`, `display_shortcut()`, and non-destructive `bind_workspace_keys(config, cx)` (preserves existing `gpui-component` input/editor keybindings when clearing/reloading `kazeterm::*` bindings live on startup and on user edits).
* Fuzzy Command Palette & live Keybindings Editor (`crates/ui/src/workspace/command_palette.rs`):
  * Implemented pure-Rust `fuzzy_match_score(query, text)` (exact, prefix, word-boundary, sequential-run scoring; multi-token case-insensitive matching) and `rank_palette_entries` over unified `PaletteEntry` items: workspace `CommandId` actions with live shortcut badges, direct `ThemeId` switchers (`Dark`, `Light`, `Dracula`, `OneDark`), active center `TerminalPanel` tab switchers, and saved `VaultStore` SSH/LocalPTY quick-connect sessions.
  * Built `CommandPaletteOverlay` modal inside `WorkspaceView` with full keyboard control (`Up`/`Down` wrapping selection, `Enter` execute, `Escape`/backdrop click dismiss restoring active terminal focus) and an integrated `PaletteMode::KeybindingsEditor` view with live conflict banners, inline chord editing, `Reset Defaults`, clipboard `Copy JSON`, and clipboard `Import Clipboard`.
* Workspace, TitleBar & app wiring (`crates/ui/src/workspace/mod.rs`, `crates/ui/src/workspace/titlebar.rs`, `crates/ui/src/workspace/session_manager.rs`, `crates/ui/src/app.rs`):
  * Wired all 14 workspace `.on_action` handlers on `WorkspaceView`, implemented `close_active_terminal`, `activate_terminal_tab`, `focus_session_search`, `lock_vault`, `open_command_palette`, `close_command_palette`, `execute_command`, and `execute_palette_entry`; updated `TitleBar` with a clickable `Palette <shortcut>` button and live `ActiveKeybindings` quit hint; updated `run_desktop_app()` to load & bind `KeybindingStore`.
* Verification gates passed: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`89` non-ignored tests passing including `7` new tests in `crates/ui`: `4` in `keybindings::tests` covering OS default validity/conflict-freedom, store round-trip/fallback, export/import & invalid keystroke rejection, and reordered-modifier conflict detection, plus `3` in `command_palette::tests` covering fuzzy ranking, multi-token/case-insensitive matching, and category/session/theme filtering; `1` explicit `#[ignore]` 100 MiB stress test), `bash scripts/ci/pure-rust-policy.sh` (`3056` target-crate entries), `cargo build -p desktop && bash scripts/ci/check-binary-links.sh target/debug/kazeterm`, `cargo run -p desktop -- --smoke-check` (`KazeTerm 0.1.0`), and DAG isolation checks.
* Next task (**M3 Task 5**): Add PuTTY and Xshell configuration importers in `crates/vault` (plus Session Manager UI wiring and multi-tab readiness verification to close out M3).

### 2026-12-04 — M3 Task 5: PuTTY & Xshell Importers, M3 DoD Suite & Milestone 3 Closeout (`crates/vault`, `crates/ui`)
* Strict Layer 1 purity & zero new dependencies: both importers are implemented in 100% pure Rust inside `crates/vault` (zero external XML/INI crates or C-sys deps; `cargo tree -p vault --depth 1 -e normal` unchanged), `core-types`..`intelligence` remain free of `gpui*`, `ui` normal `[dependencies]` remain free of direct `russh`, `apps/desktop -- --smoke-check` remains disk-free, and `unsafe_code = "deny"` is preserved.
* PuTTY `.reg` importer (`crates/vault/src/putty_import.rs`, re-exported from `crates/vault/src/lib.rs`):
  * Added shared `decode_config_text` supporting UTF-8 (with optional BOM) and UTF-16LE/BE (BOM or BOM-less `regedit /e` exports) plus Windows Registry line-continuation joining.
  * Exposed `PuttyParseResult`, `parse_putty_reg(bytes, target_folder)`, `VaultStore::import_putty_reg`, and `VaultStore::import_putty_reg_file`. Decodes `%XX`-encoded session names, skips `"Default Settings"` into `skipped_patterns`, maps `HostName` (`user@host`), `UserName`, hex `dword:` `PortNumber`, `Protocol` (`ssh`/`telnet`/`serial`), `PublicKeyFile`, `AgentFwd`, `PingIntervalSecs`, and `PortForwardings` (`L`/`R`/`4D`/`D`) atomically into `VaultStore`.
* Xshell `.xsh` & directory importer (`crates/vault/src/xshell_import.rs`, re-exported from `crates/vault/src/lib.rs`):
  * Exposed `XshellParseResult`, `parse_xshell_xsh`, `VaultStore::import_xshell_file`, and `VaultStore::import_xshell_dir` (recursive sorted scan mirroring Xshell subfolders into KazeTerm's `SessionTree`).
  * Maps `[CONNECTION]`, `[CONNECTION:AUTHENTICATION]`, `[CONNECTION:SSH]`, `[CONNECTION:KEEPALIVE]`, and `[CONNECTION:SSH:TUNNELING]` (`Local`/`Remote`/`SOCKS`), while strictly ignoring any saved Xshell `Password` field and emitting a non-fatal warning prompting users to re-enter credentials in KazeTerm's encrypted vault.
* UI & Command Palette wiring (`crates/ui/src/workspace/session_manager.rs`, `command_palette.rs`, `mod.rs`, `lib.rs`):
  * Added `PuTTY` and `Xshell` toolbar buttons in `SessionManagerPanel` backed by GPUI `cx.prompt_for_paths(PathPromptOptions { ... })` plus `ImportSource::{OpenSsh, Putty, Xshell}` entries (`Import: OpenSSH Config`, `Import: PuTTY Sessions (.reg)`, `Import: Xshell Sessions (.xsh / folder)`) inside `CommandPaletteOverlay` -> `WorkspaceView::trigger_import`.
* M3 DoD integration suite (`crates/ui/tests/m3_workspace_dod.rs`, 2 tests):
  * `m3_full_workspace_restart_persistence_round_trip`: persists and reloads `WorkspaceLayoutStore` (`layout.json`), `AppSettingsStore` (`settings.json`), `KeybindingStore` (`keybindings.json`), and `VaultStore` (`vault.redb` with OpenSSH + UTF-16LE PuTTY + nested Xshell directory imports and encrypted secrets), verifying intact state and `rank_palette_entries` lookup across restart.
  * `m3_twelve_simultaneous_live_sessions_switching_and_frame_latency`: runs 12 concurrent in-memory `russh::server`-backed `SshTransport` + `TerminalEngine` sessions over `tokio::io::duplex` with ANSI TrueColor streaming, switches cleanly across all 12 sessions for 120 switches (`OneDark` -> `Dracula` mid-run) with observed **P99 frame-prep latency = 451.542µs (max = 517.208µs)** (`< 8ms` budget), and verifies all 12 handlers disconnect cleanly on close.
* Verification gates passed: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`95` non-ignored tests passing including `4` new `vault` importer tests and `2` M3 DoD integration tests; `1` explicit `#[ignore]` 100 MiB stress test), `bash scripts/ci/pure-rust-policy.sh` (`3056` target-crate entries), `cargo build -p desktop && bash scripts/ci/check-binary-links.sh target/debug/kazeterm`, `cargo run -p desktop -- --smoke-check` (`KazeTerm 0.1.0`), and DAG isolation checks.
* Next milestone (**M4 Task 1**): Wrap `russh-sftp` in `crates/protocol` to implement `core_types::SftpClient`, reusing `SshTransport::active_handle()` (`SftpExplorerPanel` / `TransferQueuePanel` already reserve `kazeterm.sftp` and `kazeterm.transfers` inside `layout.rs` / `panels.rs`, and `TerminalPanel::session_id()` provides the active session binding for OSC 7 directory follow).
