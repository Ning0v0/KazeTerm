# PROGRESS.md — KazeTerm Development Progress & Verification Log

* **Current Stage**: M0 in progress (Task 1 complete: Cargo workspace skeleton)
* **Execution Rules**: Follow `PLAN.md` Sections 6 & 7 strictly. Advance sequentially from M0 → M6, implement one checkbox item at a time, and update this file only after passing all pre-completion quality gates.

---

## M0: Workspace Skeleton & 6-Target CI Pipeline

* [x] Initialize the Cargo Workspace with the 6 internal crates plus `apps/desktop` skeleton.
* [ ] Implement core shared types and the `SessionTransport` trait in `crates/core-types`.
* [ ] Create `.github/workflows/ci.yml` configuring the automated build and test matrix for all 6 targets (Windows x64/ARM64, macOS x64/ARM64, Linux x64/ARM64; pin an older glibc container or use `cargo-zigbuild` for Linux).
* [ ] Create a minimal blank GPUI window verifying startup and HiDPI scaling across platforms.

## M1: High-Speed Local Terminal Engine MVP

* [ ] Wrap `alacritty_terminal::Term` and `FairMutex` in `crates/term-engine`, implementing resize, scrollback buffer (50,000 lines default), and clipboard selection (including rectangular block selection).
* [ ] Implement `LocalPtyTransport` (using `portable-pty`) in `crates/protocol`.
* [ ] Implement a custom GPUI `TerminalView` canvas in `crates/ui` with dirty-flag throttled redraw, glyph/font caching, CJK double-width, and Nerd Fonts alignment.
* [ ] Write a high-throughput stress test dumping 100MB of randomized ANSI colorized text locally, measuring FPS and peak memory usage.

## M2: Pure-Rust SSH2, Multiplexing, ProxyJump & Encrypted Vault

* [ ] Implement `redb` storage and `argon2` + `aes-gcm` encryption in `crates/vault`, supporting master password initialization, verification, rotation, and secure key/password access (with `zeroize` throughout).
* [ ] Implement session tree CRUD structures and an OpenSSH `~/.ssh/config` parser/importer.
* [ ] Implement `SshTransport` (using `russh`) in `crates/protocol`: password auth, Ed25519/RSA/ECDSA private keys, SSH Agent Forwarding, KeepAlive, and automatic reconnect.
* [ ] Implement single `russh::client::Handle` channel multiplexing, multi-hop jump hosts (`direct-tcpip` ProxyJump), and Local / Remote / Dynamic SOCKS5 port forwarding.
* [ ] Build an in-memory mock SSH server using `russh::server` in the test suite for end-to-end integration tests.

## M3: WindTerm-Style 5-Zone IDE Dock Interface

* [ ] Integrate the `gpui-component` Dock system to construct a collapsible, draggable, serializable 5-zone layout (left/center/right/bottom).
* [ ] Implement tab group coloring, nested multi-pane splitting, frameless titlebar, and built-in themes (Dark / Light / Dracula / OneDark).
* [ ] Implement the left Session Manager tree panel (add/edit/drag categorization/live filter search) and double-click to connect.
* [ ] Implement a global keybinding dispatcher (supporting export/customization) and Command Palette.
* [ ] Add PuTTY and Xshell configuration importers.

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
