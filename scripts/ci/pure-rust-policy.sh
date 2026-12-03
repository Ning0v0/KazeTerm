#!/usr/bin/env bash
# Pure-Rust policy gate (AGENTS.md §1): fail if forbidden C-sys or WebView crates
# appear in the workspace dependency graph on any of the 6 supported targets.
#
# Each target triple is scanned individually rather than via `--target all` so
# impossible cross-OS cfg intersections (e.g. Linux `gpui-pre-linux` -> `notify-rust`
# -> Windows-only `tauri-winrt-notification`) do not trigger false positives.
set -euo pipefail

forbidden='^(openssl-sys|libssh2-sys|libsodium-sys|libsqlite3-sys|tauri|tauri-.*|wry|webkit2gtk|webkit2gtk-.*)$'

targets=(
  x86_64-pc-windows-msvc
  aarch64-pc-windows-msvc
  x86_64-apple-darwin
  aarch64-apple-darwin
  x86_64-unknown-linux-gnu
  aarch64-unknown-linux-gnu
)

failed=0
total_scanned=0

for target in "${targets[@]}"; do
  deps="$(cargo tree --workspace --locked -e normal,build --target "$target" --prefix none --format '{p}')"
  unique_crates="$(printf '%s\n' "$deps" | awk 'NF {print $1}' | sort -u)"
  matches="$(printf '%s\n' "$unique_crates" | grep -E "$forbidden" || true)"
  count="$(printf '%s\n' "$unique_crates" | wc -l | tr -d ' ')"
  total_scanned=$((total_scanned + count))

  if [ -n "$matches" ]; then
    echo "::error::Forbidden crates detected for target ${target}:"
    printf '%s\n' "$matches"
    failed=1
  fi
done

if [ "$failed" -ne 0 ]; then
  exit 1
fi

echo "Pure-Rust policy gate passed across ${#targets[@]} targets (${total_scanned} target-crate entries scanned, no forbidden crates)."
