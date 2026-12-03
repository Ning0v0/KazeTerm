# Project Specification: Pure-Rust Cross-Platform IDE SSH Terminal (WindTerm Clone)

> Project Name: `KazeTerm`

## 1. Mission & Non-Negotiable Constraints

**Objective**: Build a 100% pure-Rust, clean-room implementation of a cross-platform terminal and SSH/SFTP manager that delivers full parity with WindTerm in functionality, responsiveness, and IDE-style workspace layout.

### Hard Constraints (Strictly Enforced — Agents Must Never Violate)

* **Zero WebView**: Tauri, Electron, CEF, and HTML/CSS/JS UI rendering are strictly prohibited. All UI must be natively GPU-accelerated.
* **Zero C/C++ Business Dependencies**: Do not introduce `openssl-sys`, `libssh2-sys`, `libsodium-sys`, or C crates requiring complex cross-compilation sysroots (OS-native graphics and windowing APIs managed internally by GPUI are exempt).
* **Mandatory 6-Target Compatibility**: All code and dependencies must compile cleanly across all 6 Rust targets:
  * `x86_64-pc-windows-msvc`
  * `aarch64-pc-windows-msvc`
  * `x86_64-apple-darwin`
  * `aarch64-apple-darwin`
  * `x86_64-unknown-linux-gnu`
  * `aarch64-unknown-linux-gnu`
* **Performance Budgets**:
  * Cold start time: `< 300ms`.
  * Idle memory (single local tab): `< 60MB`.
  * Throughput stress: While receiving a sustained `50MB/s` terminal output stream, UI must maintain `60Hz` to `120Hz` with zero dropped frames and keystroke input latency `< 8ms`.
* **Copyright Red Line**: Replicate WindTerm's workflow and layout ergonomics completely, but never copy any WindTerm source code, reverse-engineered logic, or icon assets. All icons must use MIT/Apache-licensed vector icons (e.g., Lucide SVGs) or be custom-drawn.

## 2. Approved Tech Stack (Crate Allowlist)

Agents must prioritize crates from the approved list below when adding dependencies. Any crate outside this list must be verified to build on all 6 targets with zero C toolchain dependencies.

| Domain | Approved Crates | Purpose & Requirements |
| --- | --- | --- |
| GUI & IDE Docking | `gpui`, `gpui-component` (formerly `gpui-kit`) | GPU rendering, Dock system, tree views, virtualized scrolling, Rope editor |
| Terminal State Machine | `alacritty_terminal` | VT100/VT220/xterm/24-bit TrueColor parsing and grid buffer |
| SSH2 / SFTP | `russh`, `russh-sftp`, `russh-keys` | Pure-Rust async SSH2 protocol, single-connection multiplexing, SFTP subsystem |
| Local PTY | `portable-pty` | Unified wrapper over Windows ConPTY and Unix `openpty` |
| Serial / Networking | `serialport`, `tokio`, `bytes` | Serial port communication, async multi-threaded I/O pool, zero-copy byte buffers |
| Security & Vault | `redb`, `argon2`, `aes-gcm`, `zeroize` | Pure-Rust embedded ACID database, master-password KDF, key encryption, memory zeroization |
| Concurrency & IPC | `parking_lot`, `flume` (or `async-channel`) | Low-contention locking (`FairMutex`), bounded channels, and backpressure control |
| Text & Config | `serde`, `toml`, `serde_json`, `regex`, `tracing` | Config serialization, command completion dictionaries, log highlighting rules, structured diagnostics |

## 3. Cargo Workspace Architecture & Dependency DAG

Strictly follow a directed acyclic dependency graph (DAG). Reverse cross-layer imports are forbidden, and business logic must never be placed in `ui` or `apps/desktop`.

```text
workspace-root/
├── Cargo.toml                  # Workspace definition and unified dependency versions (workspace.dependencies)
├── PLAN.md                     # This specification
├── PROGRESS.md                 # Agent-maintained task progress and verification log
├── .github/workflows/ci.yml    # 6-target build and test matrix
├── assets/
│   ├── icons/                  # Vector SVG icons (MIT/Apache)
│   ├── themes/                 # Built-in light/dark UI and terminal color schemes (TOML/JSON)
│   └── completions/            # Offline command completion dictionaries (linux, docker, git, kubectl...)
├── apps/
│   └── desktop/                # Thin entry point: initializes Tracing, Tokio Runtime, and GPUI App
└── crates/
    ├── core-types/             # [Layer 0] Shared data types, IDs, config, event enums, errors (zero I/O or UI deps)
    ├── vault/                  # [Layer 1] Depends on core-types: redb + argon2 + aes-gcm encrypted vault, session tree CRUD, external importers
    ├── protocol/               # [Layer 1] Depends on core-types: SSH/SFTP/LocalPTY/Serial/Telnet, ProxyJump, port forwarding, remote metrics
    ├── term-engine/            # [Layer 1] Depends on core-types: alacritty_terminal wrapper, OSC 7/133 interception, output folding index, Regex highlight
    ├── intelligence/           # [Layer 2] Depends on core-types, term-engine: completion engine, History Outline, Sender broadcast routing
    └── ui/                     # [Layer 3] Depends on all crates: GPUI canvas, 5-zone Dock layout, panels, themes, and keybinding dispatch
```

### Dependency Direction Rules

* `core-types` must not depend on any other internal crate.
* `vault`, `protocol`, and `term-engine` are mutually independent and communicate solely via types defined in `core-types`.
* `ui` coordinates runtime state and ViewModels across crates, but must never directly manipulate network sockets or disk encryption logic.

## 4. Core Interface Contracts & Concurrency Model

Agents implementing lower-level modules must align with the following core interfaces and threading model so that every module remains independently testable and replaceable.

### 4.1 Threading & Frame Pacing Contract

* **Thread 0 (GPUI Main Thread)**: Handles only UI state updates, input events, and GPU rendering. Synchronous file I/O, database transactions, SSH handshakes, and long-held mutex locks are strictly forbidden on the main thread.
* **Tokio Worker Pool (Background Threads)**: Hosts all `russh`, `russh-sftp`, and `portable-pty` I/O loops as well as background resource monitoring.
* **Backpressure & Redraw Throttling (Dirty-Flag Coalescing)**:
  * After reading PTY/SSH output, background workers acquire `term-engine`'s `FairMutex` and feed bytes into `alacritty_terminal::Term`.
  * Upon completion, workers only set an `AtomicBool` dirty flag and trigger GPUI redraw via a coalesced pacing timer (capped at `8ms` or `16ms` depending on display refresh rate).
  * **Never** emit a UI redraw event for every incoming network/PTY packet.

### 4.2 Core Trait Contracts (Located in `crates/core-types` & `crates/protocol`)

```rust
use bytes::Bytes;
use std::path::PathBuf;
use uuid::Uuid;

pub type SessionId = Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

#[derive(Debug, Clone)]
pub enum SessionEvent {
    /// Raw terminal byte stream
    Output(Bytes),
    /// Remote working directory detected via OSC 7 or heuristic fallback
    CwdChanged(PathBuf),
    /// Command block boundary detected via OSC 133 (for output folding and Outline navigation)
    PromptMark { kind: PromptMarkKind, line: i32, exit_code: Option<i32> },
    /// Live remote system resource metrics
    SysMetrics(RemoteMetrics),
    /// Connection lifecycle state change (reconnecting, authenticated, etc.)
    StateChanged(ConnectionState),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptMarkKind {
    PromptStart,     // OSC 133;A
    CommandStart,    // OSC 133;B
    OutputStart,     // OSC 133;C
    CommandFinished, // OSC 133;D
}

#[derive(Debug, Clone, Default)]
pub struct RemoteMetrics {
    pub cpu_percent: f32,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    pub net_rx_bps: u64,
    pub net_tx_bps: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    Connecting,
    Connected,
    Reconnecting { attempt: u32 },
    Disconnected { reason: String },
}

/// Unified abstraction across all transport types (SSH / LocalPTY / Serial / Telnet)
#[async_trait::async_trait]
pub trait SessionTransport: Send + Sync {
    async fn send_input(&self, data: Bytes) -> anyhow::Result<()>;
    async fn resize(&self, size: TerminalSize) -> anyhow::Result<()>;
    /// When SFTP is supported (SSH sessions), multiplex an SFTP channel over the existing encrypted handle
    async fn open_sftp(&self) -> anyhow::Result<Option<Box<dyn SftpClient>>>;
    /// Open a lightweight exec channel on the same connection (used for background metrics and completion path discovery)
    async fn exec_oneshot(&self, cmd: &str) -> anyhow::Result<String>;
    async fn close(&self) -> anyhow::Result<()>;
}
```

## 5. WindTerm Functional & UI Parity Specification

The UI must implement WindTerm's full 5-zone IDE dock workspace, and all panel state (widths, collapsed states, dock positions, split ratios) must be serializable to local configuration files:

| UI Zone | Core Components | Required Detailed Features |
| --- | --- | --- |
| Top & Center Workspace | Frameless Titlebar + Dock Tabs + Terminal Canvas | 1. Frameless window support with custom titlebar.<br>2. Tab group coloring (e.g., Prod red, Staging yellow, Dev green).<br>3. Arbitrary horizontal/vertical nested drag-and-drop splits and tear-off into independent windows.<br>4. GPU terminal canvas: font ligatures, CJK double-width and Nerd Fonts alignment, free-type cursor click positioning, rectangular block selection, live Regex search highlighting, and collapsible command output blocks. |
| Left Dock | Session Manager + SFTP Explorer | 1. Session Manager: folder tree, tags, fuzzy search, right-click session cloning, and importers for OpenSSH (`~/.ssh/config`) / PuTTY / Xshell.<br>2. SFTP Explorer: multiplexed over the active SSH connection (no duplicate 2FA prompt), tree and list views, drag-and-drop upload/download, visual `chmod` permission editor, automatic directory tracking (`cd` sync on `CwdChanged`), and double-click remote file editing (download to temp + file-watcher auto-upload on save). |
| Right Dock | History & Outline + Quick Bar | 1. Outline: lists all commands executed in the session with exit status indicators (green success / red failure); clicking jumps the terminal viewport to that command line.<br>2. Quick Bar: customizable operational command buttons with placeholder parameter prompt dialogs and group categorization. |
| Bottom Dock | Sender + Transfer Queue + Status Bar | 1. Sender: multi-line syntax-highlighted input box supporting routing modes for Current Tab, Same Group, and Broadcast to All Tabs.<br>2. Transfer Queue: multi-threaded async SFTP queue with speed/progress bars, pause/resume, and overwrite policies.<br>3. Status Bar: character encoding, network latency, reconnect indicator, and live remote CPU / Memory / Network sparklines. |
| Floating Overlays | Autocomplete Popup + Command Palette + Vault Modal | 1. Cursor-anchored autocomplete popup combining offline dictionaries, command history, and cached remote paths with ultra-low latency.<br>2. Global Command Palette triggering all UI actions and session switching via keyboard shortcuts.<br>3. Master-password Vault modal with Argon2id unlock, idle auto-lock, and `ZeroizeOnDrop` for sensitive strings. |

## 6. Phased Execution Plan & Verification Gates

Agents must progress strictly in order from M0 → M6. Do not begin the next milestone until all Definition of Done (DoD) gates for the current milestone pass.

### M0: Workspace Skeleton & 6-Target CI Pipeline

* **Atomic Tasks**:
  * [ ] Initialize the Cargo Workspace with the 6 internal crates plus `apps/desktop` skeleton.
  * [ ] Implement core shared types and the `SessionTransport` trait in `crates/core-types`.
  * [ ] Create `.github/workflows/ci.yml` configuring the automated build and test matrix for all 6 targets (Windows x64/ARM64, macOS x64/ARM64, Linux x64/ARM64; pin an older glibc container or use `cargo-zigbuild` for Linux).
  * [ ] Create a minimal blank GPUI window verifying startup and HiDPI scaling across platforms.
* **DoD (Acceptance Criteria)**:
  * `cargo check --workspace` and `cargo clippy --workspace --all-targets -- -D warnings` pass with zero warnings.
  * CI successfully produces executable binaries for all 6 targets.

### M1: High-Speed Local Terminal Engine MVP

* **Atomic Tasks**:
  * [ ] Wrap `alacritty_terminal::Term` and `FairMutex` in `crates/term-engine`, implementing resize, scrollback buffer (50,000 lines default), and clipboard selection (including rectangular block selection).
  * [ ] Implement `LocalPtyTransport` (using `portable-pty`) in `crates/protocol`.
  * [ ] Implement a custom GPUI `TerminalView` canvas in `crates/ui` with dirty-flag throttled redraw, glyph/font caching, CJK double-width, and Nerd Fonts alignment.
  * [ ] Write a high-throughput stress test dumping 100MB of randomized ANSI colorized text locally, measuring FPS and peak memory usage.
* **DoD (Acceptance Criteria)**:
  * Local PowerShell / Bash / Zsh smoothly run `vim`, `htop`, and `tmux` with accurate colors and cursor positioning.
  * Under the 100MB output stress test, the UI never freezes and keyboard interrupts (`Ctrl+C`) respond immediately.

### M2: Pure-Rust SSH2, Multiplexing, ProxyJump & Encrypted Vault

* **Atomic Tasks**:
  * [ ] Implement `redb` storage and `argon2` + `aes-gcm` encryption in `crates/vault`, supporting master password initialization, verification, rotation, and secure key/password access (with `zeroize` throughout).
  * [ ] Implement session tree CRUD structures and an OpenSSH `~/.ssh/config` parser/importer.
  * [ ] Implement `SshTransport` (using `russh`) in `crates/protocol`: password auth, Ed25519/RSA/ECDSA private keys, SSH Agent Forwarding, KeepAlive, and automatic reconnect.
  * [ ] Implement single `russh::client::Handle` channel multiplexing, multi-hop jump hosts (`direct-tcpip` ProxyJump), and Local / Remote / Dynamic SOCKS5 port forwarding.
  * [ ] Build an in-memory mock SSH server using `russh::server` in the test suite for end-to-end integration tests.
* **DoD (Acceptance Criteria)**:
  * `cargo test -p vault -p protocol` passes completely, covering encryption correctness, invalid password rejection, ProxyJump, and port forwarding tests.
  * Verify build artifacts have zero dynamic linkage to OpenSSL / libssh2 (Linux `ldd`, macOS `otool -L`, Windows `dumpbin`).

### M3: WindTerm-Style 5-Zone IDE Dock Interface

* **Atomic Tasks**:
  * [ ] Integrate the `gpui-component` Dock system to construct a collapsible, draggable, serializable 5-zone layout (left/center/right/bottom).
  * [ ] Implement tab group coloring, nested multi-pane splitting, frameless titlebar, and built-in themes (Dark / Light / Dracula / OneDark).
  * [ ] Implement the left Session Manager tree panel (add/edit/drag categorization/live filter search) and double-click to connect.
  * [ ] Implement a global keybinding dispatcher (supporting export/customization) and Command Palette.
  * [ ] Add PuTTY and Xshell configuration importers.
* **DoD (Acceptance Criteria)**:
  * Restarting the application restores the previous window splits and dock layout intact.
  * All core workflows can be driven via keyboard shortcuts, and switching among 10+ concurrent open SSH tabs remains smooth.

### M4: Multiplexed SFTP, Auto-cd Tracking & Live Remote Editing

* **Atomic Tasks**:
  * [ ] Wrap `russh-sftp` in `crates/protocol` to implement `SftpClient`, reusing the active `SshTransport` session handle with chunked concurrent read/write and `TCP_NODELAY`.
  * [ ] Implement the left SFTP Explorer and bottom Transfer Queue panel in `crates/ui` (progress, transfer speed, cancel, overwrite/resume policies, visual file permission editor).
  * [ ] Implement the live edit workflow: double-click remote file → download to local temp → watch file changes via `notify` → automatically upload back to server on save.
  * [ ] Implement OSC 7 parsing (plus prompt regex fallback when OSC is absent) in `crates/term-engine` to keep terminal `cd` and the SFTP directory synchronized bidirectionally.
* **DoD (Acceptance Criteria)**:
  * Opening SFTP on an active 2FA-authenticated SSH session does not trigger a second authentication prompt.
  * Running `cd /var/log` in the terminal updates the SFTP panel to `/var/log` within `200ms`.
  * Transferring a 1GB single file over SFTP does not block interactive terminal typing on the same SSH connection.

### M5: WindTerm Smart Productivity Features

* **Atomic Tasks**:
  * [ ] Implement OSC 133 command boundary tracking in `crates/term-engine`, enabling collapsible command output blocks and right-side History Outline jump-to-line navigation.
  * [ ] Implement offline command dictionary loading (TOML/JSON) in `crates/intelligence`, integrating command history and cached remote paths into a cursor-anchored low-latency autocomplete popup in `crates/ui`.
  * [ ] Implement background remote resource monitoring via `exec_oneshot` polling `/proc/stat`, `/proc/meminfo`, and `/proc/net/dev` every 2 seconds (with macOS/BSD fallback commands), rendering live status-bar sparklines.
  * [ ] Implement the bottom multi-line Sender (Rope + syntax highlighting) supporting Current Tab / Same Group / Broadcast All modes, plus parameterized script buttons in the right Quick Bar.
  * [ ] Implement the terminal Regex keyword highlighting engine (built-in `ERROR`/`WARN`/`INFO`/IP/URL rules plus user-defined rules).
* **DoD (Acceptance Criteria)**:
  * Autocomplete popup filtering latency is `< 5ms` and does not interfere with CJK IME input composition.
  * Broadcast mode reliably dispatches commands to 5 simultaneous tabs with accurate echo; folding/unfolding output blocks never corrupts cursor coordinates or text selection ranges.

### M6: Protocol Completion, Endurance Stress Testing & 6-Platform Packaging

* **Atomic Tasks**:
  * [ ] Implement `SerialTransport` (baud rate / parity / flow control settings) and `TelnetTransport` (IAC state machine).
  * [ ] Implement Zmodem (`rz`/`sz`) protocol detection and transfer, Expect-style login automation rules, and plain-text / asciinema session recording.
  * [ ] Run full 6-target cross-platform regression tests (including Wayland / X11, macOS Apple Silicon ProMotion 120Hz, and Windows ARM64 DirectWrite IME).
  * [ ] Complete automated release pipelines: Windows MSI (WiX) + Portable ZIP, macOS Universal/split signed & notarized DMG, and Linux AppImage + `.deb` + `.rpm`.
* **DoD (Acceptance Criteria)**:
  * Packaged artifacts for all 6 platforms launch cleanly on fresh target systems and pass the core acceptance checklist.
  * 24-hour continuous multi-connection endurance stress test completes with zero memory leaks.

## 7. AI Agent Operating Protocol

Every AI Agent contributing to this repository must follow this workflow for every task:

* **Read-Before-Edit**: Before modifying code, read `PROGRESS.md`, root `Cargo.toml`, and the target crate's `lib.rs` to verify compliance with Section 3's dependency DAG and Section 4's trait contracts.
* **Atomic Implementation**: Implement only **one** checkbox item at a time. Never refactor multiple unrelated crates in a single change.
* **Test-Driven Protocol & Core Layers**: Any change to `vault`, `protocol`, `term-engine`, or `intelligence` must include unit tests or mock integration tests. Never delete existing tests to force a passing build.
* **Mandatory Pre-Completion Gate**: Before declaring any task complete, execute and verify that all of the following commands exit with status `0`:
  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  ```
* **Secret Hygiene**: Any password, private key, or passphrase struct must derive `#[derive(Zeroize, ZeroizeOnDrop)]` and must never appear in `Debug` output or `tracing::debug!` / `tracing::info!` logs.
* **Progress Write-Back**: After completing a task and passing the quality gates, check off the corresponding item in `PROGRESS.md` and append a brief note documenting new public APIs or platform edge cases for the next Agent session.
