#!/usr/bin/env bash
# Place papercut-darwin-arm64 for app-lastdb-gates (RELEASE_DIR).
# ci-required uploads papercut-darwin-arm64-$GITHUB_SHA from build-macos; download it.
# A direct workflow_dispatch has no build job. Build the same binary when this
# run has no such artifact. The download path is unchanged when the artifact exists.
# Expects GITHUB_TOKEN/GH_TOKEN from the shared workflow step environment.
set -euo pipefail

export GH_TOKEN="${GITHUB_TOKEN:?workflow token required for artifact download}"

artifact="papercut-darwin-arm64-${GITHUB_SHA:?}"
dest="${RUNNER_TEMP:?}/release"
mkdir -p "$dest"

# macos-15 images ship Rust (Cargo.toml rust-version is 1.85; the image has 1.100).
# Actions does not source ~/.bashrc, where the image records Homebrew rustup.
cargo_ok() {
  local version
  version="$(cargo --version 2>/dev/null || true)"
  case "$version" in
    "cargo "*) return 0 ;;
    *) return 1 ;;
  esac
}

ensure_cargo() {
  local prefix cargo_bin cargo_dir
  if cargo_ok; then
    return 0
  fi
  export PATH="${HOME}/.cargo/bin:${PATH}"
  if cargo_ok; then
    return 0
  fi
  if command -v brew >/dev/null 2>&1; then
    prefix="$(brew --prefix rustup 2>/dev/null || true)"
    if [ -n "$prefix" ] && [ -d "${prefix}/bin" ]; then
      export PATH="${prefix}/bin:${PATH}"
    fi
  fi
  if cargo_ok; then
    return 0
  fi
  if command -v rustup >/dev/null 2>&1; then
    cargo_bin="$(rustup which cargo 2>/dev/null || true)"
    if [ -n "$cargo_bin" ] && [ -x "$cargo_bin" ]; then
      cargo_dir="$(dirname "$cargo_bin")"
      export PATH="${cargo_dir}:${PATH}"
    fi
  fi
  if cargo_ok; then
    return 0
  fi
  echo "gates_prepare: cargo is not available on this runner" >&2
  exit 1
}

build_release() {
  local repo_root
  test "$(uname -s)-$(uname -m)" = "Darwin-arm64"
  ensure_cargo
  echo "gates_prepare: $(cargo --version) ($(command -v cargo))"
  repo_root="$(cd "$(dirname "$0")/.." && pwd)"
  (cd "$repo_root" && cargo build --locked --release)
  cp "$repo_root/target/release/papercut" "$dest/papercut-darwin-arm64"
}

download_log="$(mktemp)"
trap 'rm -f "$download_log"' EXIT

if gh run download "$GITHUB_RUN_ID" -n "$artifact" -D "$dest" >"$download_log" 2>&1; then
  cat "$download_log"
else
  if grep -Fq "no valid artifacts found to download" "$download_log"; then
    echo "gates_prepare: run ${GITHUB_RUN_ID} has no ${artifact}; building the release binary"
    build_release
  else
    cat "$download_log" >&2
    exit 1
  fi
fi

chmod +x "$dest/papercut-darwin-arm64"
test -f "$dest/papercut-darwin-arm64"
printf 'RELEASE_DIR=%s\n' "$dest" >> "$GITHUB_ENV"
