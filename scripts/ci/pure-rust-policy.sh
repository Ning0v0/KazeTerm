#!/usr/bin/env bash
# Pure-Rust policy gate (AGENTS.md §1): fail if forbidden C-sys or WebView crates
# appear anywhere in the workspace dependency graph, across ALL target platforms.
set -euo pipefail

forbidden='^(openssl-sys|libssh2-sys|libsodium-sys|libsqlite3-sys|tauri|tauri-.*|wry|webkit2gtk|webkit2gtk-.*)$'

deps="$(cargo tree --workspace --locked -e normal,build --target all --prefix none --format '{p}')"
matches="$(printf '%s\n' "$deps" | awk 'NF {print $1}' | sort -u | grep -E "$forbidden" || true)"

if [ -n "$matches" ]; then
  echo "::error::Forbidden crates detected in dependency graph:"
  printf '%s\n' "$matches"
  exit 1
fi

count="$(printf '%s\n' "$deps" | awk 'NF {print $1}' | sort -u | wc -l | tr -d ' ')"
echo "Pure-Rust policy gate passed (${count} unique crates scanned, no forbidden crates)."
