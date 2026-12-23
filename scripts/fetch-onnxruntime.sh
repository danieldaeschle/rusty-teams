#!/usr/bin/env bash
# Downloads and SHA-256-verifies Microsoft's official prebuilt ONNX Runtime
# shared library for Linux or macOS, caches it under $CARGO_TARGET_DIR/onnxruntime/,
# and prints its absolute path on stdout (logs go to stderr).
#
# Usage: scripts/fetch-onnxruntime.sh [linux-x64|linux-aarch64|osx-arm64|aarch64-apple-darwin]
set -euo pipefail

VERSION="1.31.1"
BASE_URL="https://github.com/microsoft/onnxruntime/releases/download/v${VERSION}"

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
raw_target_dir="${CARGO_TARGET_DIR:-$repo_root/target}"
mkdir -p "$raw_target_dir"
cache_root="$(cd "$raw_target_dir" && pwd)/onnxruntime"

resolve_target() {
  if [[ $# -ge 1 && -n "$1" ]]; then
    case "$1" in
      linux-x64 | x86_64-unknown-linux-gnu) echo "linux-x64" ;;
      linux-aarch64 | aarch64-unknown-linux-gnu) echo "linux-aarch64" ;;
      osx-arm64 | aarch64-apple-darwin) echo "osx-arm64" ;;
      *)
        echo "error: unsupported onnxruntime target '$1'" >&2
        exit 2
        ;;
    esac
    return
  fi

  local os arch
  os="$(uname -s)"
  arch="$(uname -m)"
  case "${os}:${arch}" in
    Linux:x86_64) echo "linux-x64" ;;
    Linux:aarch64 | Linux:arm64) echo "linux-aarch64" ;;
    Darwin:arm64 | Darwin:aarch64) echo "osx-arm64" ;;
    *)
      echo "error: unsupported host platform '${os}:${arch}'" >&2
      exit 2
      ;;
  esac
}

verify_sha256() {
  local file="$1"
  local expected="$2"
  local actual
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$file" | awk '{print $1}')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$file" | awk '{print $1}')"
  else
    echo "error: neither sha256sum nor shasum is available" >&2
    exit 1
  fi
  if [[ "$actual" != "$expected" ]]; then
    echo "error: sha256 mismatch for $file (expected $expected, got $actual)" >&2
    exit 1
  fi
}

target="$(resolve_target "${1:-}")"
case "$target" in
  linux-x64)
    archive="onnxruntime-linux-x64-${VERSION}.tgz"
    sha256="c849e36a1ef3e22d4ff217b9d1ce4a3cf5b9467b975610913ae959ad5b16bdc9"
    member="onnxruntime-linux-x64-${VERSION}/lib/libonnxruntime.so.${VERSION}"
    lib_name="libonnxruntime.so"
    ;;
  linux-aarch64)
    archive="onnxruntime-linux-aarch64-${VERSION}.tgz"
    sha256="5317505e2da99be65f8e2775ba3c2afd6d2961fd78aba1bd8f56159f48820c78"
    member="onnxruntime-linux-aarch64-${VERSION}/lib/libonnxruntime.so.${VERSION}"
    lib_name="libonnxruntime.so"
    ;;
  osx-arm64)
    archive="onnxruntime-osx-arm64-${VERSION}.tgz"
    sha256="2e1344a1926ee50eb25b38153cb6992c3567515aef0e677a1a520a1798896d6f"
    member="onnxruntime-osx-arm64-${VERSION}/lib/libonnxruntime.${VERSION}.dylib"
    lib_name="libonnxruntime.dylib"
    ;;
esac

out_dir="${cache_root}/${target}-${VERSION}"
out_lib="${out_dir}/${lib_name}"

if [[ -s "$out_lib" ]]; then
  echo "$out_lib"
  exit 0
fi

mkdir -p "$out_dir"
tmp_dir="$(mktemp -d "${out_dir}/.fetch.XXXXXX")"
trap 'rm -rf "$tmp_dir"' EXIT

tmp_tgz="${tmp_dir}/${archive}"
tmp_lib="${tmp_dir}/${lib_name}"
url="${BASE_URL}/${archive}"

echo "Downloading ${url}..." >&2
curl -fsSL --retry 3 -o "$tmp_tgz" "$url"
verify_sha256 "$tmp_tgz" "$sha256"

tar -xzOf "$tmp_tgz" "$member" > "$tmp_lib"
chmod 755 "$tmp_lib"
mv -f "$tmp_lib" "$out_lib"

echo "$out_lib"
