#!/usr/bin/env bash
# Binary dynamic-link audit gate (M2 DoD): verify that compiled binaries do not
# dynamically link forbidden C crypto, SSH, database, or WebView libraries.
set -euo pipefail

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
  echo "Usage: $0 <binary-path> [target-triple]" >&2
  exit 2
fi

bin="$1"
target="${2:-}"

if [ ! -f "$bin" ]; then
  echo "::error::Binary not found: $bin" >&2
  exit 1
fi

forbidden='(libssl|libcrypto|openssl|libssh2|libsodium|sqlite3|webkit2gtk|WebView2)'

detect_platform() {
  case "$target" in
    *-apple-darwin) echo "darwin" ;;
    *-unknown-linux-*) echo "linux" ;;
    *-pc-windows-*) echo "windows" ;;
    "")
      case "$bin" in
        *.exe) echo "windows" ;;
        *)
          case "$(uname -s)" in
            Darwin) echo "darwin" ;;
            Linux) echo "linux" ;;
            MINGW*|MSYS*|CYGWIN*|Windows_NT) echo "windows" ;;
            *) echo "unknown" ;;
          esac
          ;;
      esac
      ;;
    *) echo "unknown" ;;
  esac
}

find_windows_inspector() {
  if command -v dumpbin >/dev/null 2>&1; then
    echo "dumpbin"
    return 0
  fi
  local vswhere='/c/Program Files (x86)/Microsoft Visual Studio/Installer/vswhere.exe'
  if [ -x "$vswhere" ]; then
    local vc_dumpbin
    vc_dumpbin="$("$vswhere" -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -find '**/Hostx64/**/dumpbin.exe' 2>/dev/null | head -n 1 || true)"
    if [ -n "$vc_dumpbin" ] && [ -x "$vc_dumpbin" ]; then
      echo "$vc_dumpbin"
      return 0
    fi
  fi
  if command -v llvm-objdump >/dev/null 2>&1; then
    echo "llvm-objdump"
    return 0
  fi
  if command -v objdump >/dev/null 2>&1; then
    echo "objdump"
    return 0
  fi
  return 1
}

platform="$(detect_platform)"
linked_libs=""

case "$platform" in
  darwin)
    if ! command -v otool >/dev/null 2>&1; then
      echo "::error::otool is required to audit macOS binaries ($bin)" >&2
      exit 1
    fi
    linked_libs="$(otool -L "$bin" | tail -n +2 | sed -E 's/^[[:space:]]+//; s/[[:space:]]+\(compatibility.*$//')"
    ;;
  linux)
    if command -v readelf >/dev/null 2>&1; then
      linked_libs="$(readelf -d "$bin" | grep '(NEEDED)' | sed -E 's/.*Shared library: \[([^]]+)\].*/\1/' || true)"
    elif command -v ldd >/dev/null 2>&1; then
      linked_libs="$(ldd "$bin" | awk 'NF {print $1}')"
    else
      echo "::error::readelf or ldd is required to audit Linux binaries ($bin)" >&2
      exit 1
    fi
    ;;
  windows)
    inspector="$(find_windows_inspector || true)"
    if [ -z "$inspector" ]; then
      echo "::error::dumpbin, llvm-objdump, or objdump is required to audit Windows binaries ($bin)" >&2
      exit 1
    fi
    if [[ "$inspector" == *dumpbin* ]]; then
      linked_libs="$("$inspector" /nologo /dependents "$bin" | grep -iE '\.dll\r?$' | tr -d '\r' | sed -E 's/^[[:space:]]+//; s/[[:space:]]+$//' || true)"
    else
      linked_libs="$("$inspector" -p "$bin" | grep -iE 'DLL Name:' | sed -E 's/.*DLL Name:[[:space:]]*//' | tr -d '\r' || true)"
    fi
    ;;
  *)
    echo "::error::Unsupported platform/target for binary link audit: target='${target}' binary='${bin}'" >&2
    exit 1
    ;;
esac

echo "=== Dynamic Link Audit ($platform): $bin ==="
if [ -n "$linked_libs" ]; then
  printf '%s\n' "$linked_libs" | sed 's/^/  /'
else
  echo "  (no dynamically linked shared libraries reported)"
fi

offending="$(printf '%s\n' "$linked_libs" | grep -iE "$forbidden" || true)"
if [ -n "$offending" ]; then
  echo "::error::Forbidden dynamically linked libraries detected in $bin:" >&2
  printf '%s\n' "$offending" >&2
  exit 1
fi

echo "Binary dynamic-link audit passed ($platform): no forbidden libraries linked."
