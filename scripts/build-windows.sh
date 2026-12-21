#!/usr/bin/env bash
# Cross-build a GPUI crate to a Windows .exe from WSL/Linux. No admin, no Visual Studio.
# Usage: scripts/build-windows.sh [crate-dir, default spikes/gpui-list] [binary-or-example-name, default: the crate's only binary]
set -euo pipefail
repoRoot="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
crateDir="$(realpath "${1:-$repoRoot/spikes/gpui-list}")"
binaryName="${2:-}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$crateDir/target}"
export PATH="$HOME/.cargo/bin:$PATH"
export XWIN_ACCEPT_LICENSE=1
export GPUI_FXC_PATH="$repoRoot/scripts/fxc-wsl.sh"
targetName=x86_64-pc-windows-msvc

# embed-resource looks for plain `llvm-rc`, cc-rs (sqlite) for plain `llvm-lib`; Debian/Ubuntu only ship <tool>-<ver>.
toolShimDir="$(mktemp -d)"; trap 'rm -rf "$toolShimDir"' EXIT
for tool in llvm-rc llvm-lib; do
  for candidate in /usr/lib/llvm-*/bin/$tool /usr/bin/$tool-*; do
    [ -x "$candidate" ] && ln -sf "$candidate" "$toolShimDir/$tool" && break
  done
done
export PATH="$toolShimDir:$PATH"

command -v cargo-xwin >/dev/null || cargo install cargo-xwin --locked
rustup target add "$targetName"

# gpui-pre-windows/build.rs gates shader compilation on the HOST os. Patch a copy to gate on the target.
patchedDir="$CARGO_TARGET_DIR/patched/gpui-pre-windows"
sourceDir="$(cd "$crateDir" && cargo metadata --format-version 1 --filter-platform "$targetName" |
  python3 -c 'import json,sys; print(next(p["manifest_path"] for p in json.load(sys.stdin)["packages"] if p["name"]=="gpui-pre-windows"))' | xargs dirname)"
stagingDir="$(mktemp -d)/gpui-pre-windows"; cp -r "$sourceDir" "$stagingDir"; chmod -R u+w "$stagingDir"
python3 - "$stagingDir/build.rs" <<'PY'
import re, sys
path = sys.argv[1]
text = open(path).read()
text = text.replace('#[cfg(all(target_os = "windows", not(debug_assertions)))]', '#[cfg(not(debug_assertions))]')
text = re.sub(r'fn main\(\) \{.*?\n\}\n', 'fn main() {\n    #[cfg(not(debug_assertions))]\n    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {\n        compile_shaders();\n    }\n}\n', text, count=1, flags=re.S)
text = re.sub(r'(pub fn find_latest_windows_sdk_binary\(.*?\) -> Result<[^{]*\{).*?(\n    /// You can set)', r'\1\n        let _ = binary;\n        Ok(None)\n    }\n\2', text, count=1, flags=re.S)
open(path, 'w').write(text)
PY
for patchFile in "$repoRoot"/scripts/gpui-windows-patches/*.patch; do
  patch --directory="$stagingDir" --strip=1 --forward --batch --no-backup-if-mismatch --quiet < "$patchFile"
done
# A fresh copy gets new mtimes, and Cargo then rebuilds gpui and everything above it.
if ! diff -rq "$stagingDir" "$patchedDir" >/dev/null 2>&1; then
  rm -rf "$patchedDir"; mkdir -p "$(dirname "$patchedDir")"; cp -rp "$stagingDir" "$patchedDir"
fi
rm -rf "$(dirname "$stagingDir")"

# ONNX Runtime (background effects) goes into the exe as an embedded DLL, see tools/onnxruntime-dll.
(cd "$repoRoot/tools/onnxruntime-dll" && RUSTFLAGS="-C target-feature=-crt-static" cargo xwin build --release --target "$targetName")
export CALLING_ONNXRUNTIME_DLL="$CARGO_TARGET_DIR/$targetName/release/onnxruntime.dll"

cd "$crateDir"
binaryArguments=()
outputDir="$CARGO_TARGET_DIR/$targetName/release"
if [ -n "$binaryName" ] && [ -f "$crateDir/examples/$binaryName.rs" ]; then
  binaryArguments=(--example "$binaryName")
  outputDir="$outputDir/examples"
elif [ -n "$binaryName" ]; then
  binaryArguments=(--bin "$binaryName")
fi
export TEAMS_BUILD_COMMIT="$(git -C "$crateDir" rev-parse --short HEAD)"
cargo xwin build --release --target "$targetName" "${binaryArguments[@]}" \
  --config "patch.crates-io.gpui-pre-windows.path=\"$patchedDir\""
ls -la "$outputDir/"*.exe
