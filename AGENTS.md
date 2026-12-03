# AGENTS.md — KazeTerm Global Instructions

> This document mirrors Sections 1, 3, and 7 of `PLAN.md` as global instructions for all AI Coding Agents. Refer to `PLAN.md` in the repository root for the full technical specification (crate allowlist, trait contracts, WindTerm UI parity details, and M0–M6 verification gates), and `PROGRESS.md` for current task status.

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

## 3. Cargo Workspace Architecture & Dependency DAG

Strictly follow a directed acyclic dependency graph (DAG). Reverse cross-layer imports are forbidden, and business logic must never be placed in `ui` or `apps/desktop`.

```text
workspace-root/
├── Cargo.toml                  # Workspace definition and unified dependency versions (workspace.dependencies)
├── PLAN.md                     # Full specification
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
