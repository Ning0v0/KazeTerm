# KazeTerm M6 Cross-Platform Manual Regression & Endurance Checklist

This checklist pairs with the automated regression suite ([`crates/ui/tests/m6_regression_and_endurance.rs`](../crates/ui/tests/m6_regression_and_endurance.rs)) and endurance harness ([`crates/ui/examples/endurance_soak.rs`](../crates/ui/examples/endurance_soak.rs)) to validate KazeTerm across all 6 release targets.

---

## 1. macOS (`aarch64-apple-darwin` Apple Silicon & `x86_64-apple-darwin` Intel)

- [ ] **Unsigned `.app` / DMG Gatekeeper clearance**:
  - Mount release DMG, drag `KazeTerm.app` to `/Applications`, and if macOS Gatekeeper warns on unsigned beta builds, clear quarantine attribute or allow in *System Settings → Privacy & Security*:
    ```bash
    xattr -dr com.apple.quarantine /Applications/KazeTerm.app
    ```
- [ ] **ProMotion 120Hz scrolling & frame pacing**:
  - Stream dense colored output (`yes $'\e[32mKazeTerm 120Hz\e[0m' | head -n 50000`) inside a LocalPTY/SSH tab.
  - Scroll trackpad smoothly through 50,000-line scrollback; verify zero tearing, stutter, or dropped frames.
- [ ] **CJK IME preedit & commit**:
  - Switch input source to Simplified Chinese (Pinyin), Japanese (Romaji/Kana), or Korean.
  - Type preedit syllables, confirm inline composition overlay tracks the terminal cursor, autocomplete popup/ghost text suppresses during composition, and candidate selection commits cleanly without duplicate characters.
- [ ] **5-Zone Direction A Layout & Reset**:
  - Resize/drag panels, switch themes (`Dark` / `Light` / `Dracula` / `OneDark`), click `Reset` layout in the titlebar/Command Palette, and restart to verify clean layout restoration.

---

## 2. Windows (`x86_64-pc-windows-msvc` & `aarch64-pc-windows-msvc`)

- [ ] **DirectWrite CJK IME**:
  - Enable Microsoft Pinyin / IME inside Windows 11 x64 and Windows 11 ARM64.
  - Verify preedit candidate window positioning matches the padded terminal cursor row/col and commits UTF-8 CJK characters accurately to PowerShell/ConPTY.
- [ ] **ConPTY interactive `Ctrl+C` interrupt**:
  - Launch PowerShell and run `ping -t 127.0.0.1` (or `while ($true) { Get-Date }`).
  - Press `Ctrl+C` cleanly while output is streaming and verify immediate termination back to prompt (`< 2s`).
- [ ] **HiDPI Scaling (`1.50x` / `2.00x`)**:
  - Set Windows Display Scale to `150%` and move window between monitors (`100%` <-> `150%`).
  - Verify sharp glyph rasterization, crisp `12px` terminal inner padding, and exact mouse click/drag-selection alignment against rendered cell boundaries.

---

## 3. Linux (`x86_64-unknown-linux-gnu` & `aarch64-unknown-linux-gnu`)

- [ ] **Wayland & X11 rendering and clipboard**:
  - Launch under native Wayland (`WAYLAND_DISPLAY` set) and X11 (`XDG_SESSION_TYPE=x11`).
  - Verify smooth GPUI rendering, frameless window controls, drag/resize, primary/clipboard copy-paste (`Ctrl+Shift+C` / `Ctrl+Shift+V`), and mouse selection.
- [ ] **Input Method (IBus / Fcitx5)**:
  - Verify preedit overlay & CJK commit cleanly via `EntityInputHandler` under both Wayland (`text-input-v3`) and X11.
- [ ] **Pure-Rust dynamic library audit (Zero C-sys business deps)**:
  - Run the CI binary link audit on the release Linux binary and verify zero linkage to `libudev`, `libssl`, `libcrypto`, or `libssh2`:
    ```bash
    bash scripts/ci/pure-rust-policy.sh
    bash scripts/ci/check-binary-links.sh target/release/kazeterm
    ldd target/release/kazeterm
    ```

---

## 4. Multi-Connection Endurance & Memory-Leak Soak

Run against release optimizations (`--release`) so `alacritty_terminal`, `HighlightEngine`, `ExpectEngine`, `SessionRecorder`, `Russh`, `TelnetTransport`, and GPUI frame prep reflect real production CPU and heap behavior.

### Quick 30-Second Smoke Soak
```bash
cargo run --release -p ui --example endurance_soak -- --duration-secs 30 --sessions 8
```

### Full 24-Hour Soak Test (`8` Concurrent Sessions)
```bash
cargo run --release -p ui --example endurance_soak -- \
  --duration-secs 86400 \
  --sessions 8 \
  --sample-interval-secs 300 \
  --json-out target/soak-24h-report.json
```

### Pass Criteria
- **Zero panics / exit code `0`**.
- **Bounded Memory Structures**:
  - `max_scrollback_lines <= 50,000`
  - `max_command_blocks <= 2,048` (`MAX_COMMAND_BLOCKS`)
  - `max_expect_buffer_bytes <= 4,096` (`MAX_EXPECT_BUFFER_BYTES`)
  - `max_glyph_cache_entries <= 4,096` (`MAX_GLYPH_CACHE_ENTRIES`)
- **Steady-State RSS Stability**: Post-warmup RSS delta `<= 64.0 MiB` (`steady_state_rss_delta_mib`).
- **120Hz Frame-Prep Latency**: `p99_frame_prep_ms < 8.0 ms` under sustained concurrent multi-session output.
- **Protocol Reconnect Health**: Continuous mock SSH & Telnet connect/resize/I/O/close cycles increment cleanly without handle/task leaks (`ssh_reconnects > 0`, `telnet_reconnects > 0`).
