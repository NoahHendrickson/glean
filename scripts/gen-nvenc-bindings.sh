#!/usr/bin/env bash
# Regenerate src/platform/nvenc_sys.rs from third_party/nvenc/nvEncodeAPI.h.
# Uses the MSVC x64 layout rules, with _WIN32 undefined so the header uses
# its own GUID/RECT typedefs instead of pulling in <windows.h>.
set -euo pipefail
cd "$(dirname "$0")/.."
# MSVC CRT headers from cargo-xwin's cache (run `cargo xwin build` once first).
XWIN="${XWIN_CACHE:-$HOME/Library/Caches/cargo-xwin/xwin}"
export LIBCLANG_PATH="${LIBCLANG_PATH:-/Library/Developer/CommandLineTools/usr/lib}"
bindgen third_party/nvenc/nvEncodeAPI.h \
  --allowlist-type 'NV_ENC.*|NVENC.*|_NV_ENC.*|GUID|_NVENC.*|NV_ENCODE.*|_NV_ENCODE.*|NV_.*' \
  --allowlist-var 'NVENCAPI_(MAJOR|MINOR)_VERSION' \
  --blocklist-item 'NV_ENC_.*_GUID' \
  --default-enum-style consts \
  --no-prepend-enum-name \
  --no-doc-comments \
  --raw-line '#![allow(non_camel_case_types, non_snake_case, non_upper_case_globals, dead_code, unused_imports, clippy::all)]' \
  -o src/platform/nvenc_sys.rs \
  -- --target=x86_64-pc-windows-msvc -U_WIN32 \
  -isystem "$XWIN/crt/include" -isystem "$XWIN/sdk/include/ucrt"
echo "wrote src/platform/nvenc_sys.rs"
