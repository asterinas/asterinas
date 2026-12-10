#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
#
# Build the nextest archive.
#
# Usage:
#   test/nixos/tests/llm-coding-agents/codex/build-nextest-archive.sh \
#     [--src /path/to/codex] [--archive /path/to/archive.tar.zst] [--jobs N]
#
# Environment defaults:
#   CODEX_SRC         codex checkout (default: /opt/codex-tests/src, fetched
#                     from source.nix if it does not exist)
#   CODEX_ARCHIVE     output archive (default: <repo>/target/codex/codex-nextest-archive.tar.zst)
#   CODEX_TARGET_DIR  cargo target dir (default: <repo>/target/codex/target)
#   CODEX_BUILD_JOBS  parallel jobs (default: 8)

set -euo pipefail

REPO_ROOT=$(cd "$(dirname "$0")/../../../../.." && pwd)
SRC=${CODEX_SRC:-/opt/codex-tests/src}
ARCHIVE=${CODEX_ARCHIVE:-$REPO_ROOT/target/codex/codex-nextest-archive.tar.zst}
TARGET_DIR=${CODEX_TARGET_DIR:-$REPO_ROOT/target/codex/target}
JOBS=${CODEX_BUILD_JOBS:-8}

usage() {
  cat <<EOF
Usage: $(basename "$0") [--src PATH] [--archive PATH] [--jobs N]

Options:
  --src PATH       codex checkout (default: $SRC)
  --archive PATH   output archive (default: $ARCHIVE)
  --jobs N         CARGO_BUILD_JOBS (default: $JOBS)
  -h, --help       show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --src) [[ -n "${2:-}" ]] || { echo "--src needs a value" >&2; exit 1; }; SRC=$2; shift 2 ;;
    --archive) [[ -n "${2:-}" ]] || { echo "--archive needs a value" >&2; exit 1; }; ARCHIVE=$2; shift 2 ;;
    --jobs) [[ -n "${2:-}" ]] || { echo "--jobs needs a value" >&2; exit 1; }; JOBS=$2; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "unknown option: $1" >&2; usage >&2; exit 1 ;;
  esac
done

VENDOR_DIR="$SRC/codex-rs/vendor"

# Fetch and extract the official source tarball via the shared source.nix, so
# the archive build and the image source tree always come from the same bytes.
if [[ ! -d "$SRC/codex-rs" ]]; then
  echo "fetching codex source via $(dirname "$0")/source.nix ..."
  src_tarball=$(nix-build --no-out-link -E '
    let
      pkgs = import '"$REPO_ROOT"'/distro/nixpkgs.nix { };
      source = import '"$REPO_ROOT"'/test/nixos/tests/llm-coding-agents/codex/source.nix;
    in
    pkgs.fetchurl { inherit (source) url hash; }
  ')
  mkdir -p "$SRC"
  tar -xzf "$src_tarball" -C "$SRC" --strip-components=1
fi

[[ -d "$SRC/codex-rs" ]] || { echo "codex sources not found at $SRC (use --src)" >&2; exit 1; }
mkdir -p "$(dirname "$ARCHIVE")"

# A fresh tarball/checkout has no Rust vendor directory (the tracked
# codex-rs/vendor only contains C dependencies). In that case the workspace's
# own .cargo/config.toml has no source replacements, so the normal cargo
# registry is used instead.
if [[ -d "$VENDOR_DIR" ]] && compgen -G "$VENDOR_DIR/serde-*" >/dev/null; then
  USE_VENDOR=1
else
  USE_VENDOR=0
  echo "no Rust vendor dir at $VENDOR_DIR, using the normal cargo registry"
fi

export CARGO_BUILD_JOBS="$JOBS"
export CARGO_TARGET_DIR="$TARGET_DIR"
export USE_VENDOR VENDOR_DIR ARCHIVE

# The codex workspace is large, keep incremental compilation off and use ld's
# --no-keep-memory to stay within the CI runner's memory.
export CARGO_INCREMENTAL=0
export RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-Wl,--no-keep-memory"

cd "$SRC/codex-rs"
nix-shell -E '
  let pkgs = import '"$REPO_ROOT"'/distro/nixpkgs.nix { }; in
  pkgs.mkShell {
    packages = [
      pkgs.rustc
      pkgs.cargo
      pkgs.cargo-nextest
      pkgs.pkg-config
      pkgs.libcap
      pkgs.alsa-lib
      pkgs.openssl
    ];
  }
' --run '
  set -eu
  rustc --version
  cargo nextest --version
  vendor_config=""
  if [ "$USE_VENDOR" = "1" ]; then
    vendor_config="--config source.vendored-sources.directory=\"$VENDOR_DIR\""
  fi
  # shellcheck disable=SC2086
  cargo nextest archive $vendor_config \
    --config profile.test.debug=0 \
    --config "profile.test.strip=\"symbols\"" \
    -p codex-cli -p codex-app-server -p codex-tui \
    -p codex-exec -p codex-linux-sandbox \
    --archive-file "$ARCHIVE"
'

echo "archive written to $ARCHIVE"
