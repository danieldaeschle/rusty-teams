#!/usr/bin/env bash
# Voice measurement for #816, headless: one speech clip through Teams web and through our engine
# (Echo test call each), and offline through our mic chain; prints the band tables and, for each
# recording, a score from 1 to 5 (Microsoft's DNSMOS model, downloaded into the target directory).
# Needs a headless, signed-in Chrome with CDP on OWN_CDP (default http://127.0.0.1:9222, voice-echo-web.mjs header).
# Both clients loop the clip from call setup, not in step with the bot's recording window, so the
# first CLIP_SECONDS (default 5) of the clip are looped: every window then holds whole repetitions.
# Usage: scripts/voice-measure.sh <speech.wav (48 kHz mono 16-bit)> <work dir>
set -euo pipefail
speech=$(realpath "$1")
work=$(realpath -m "$2")
repo=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$work"
endpoint="${OWN_CDP:-http://127.0.0.1:9222}"
python3 - "$speech" "$work/clip.wav" "${CLIP_SECONDS:-5}" <<'PYTHON'
import sys, wave
source, target, seconds = sys.argv[1], sys.argv[2], float(sys.argv[3])
with wave.open(source) as reader:
    frames = reader.readframes(int(reader.getframerate() * seconds))
    with wave.open(target, 'wb') as writer:
        writer.setparams(reader.getparams())
        writer.writeframes(frames)
PYTHON
speech="$work/clip.wav"
cargo build -q -p calling --release --example echo_call --example mic_chain_wav --example voice_bands --example voice_score --manifest-path "$repo/Cargo.toml"
examples="$(cd "$repo" && realpath -m "${CARGO_TARGET_DIR:-target}")/release/examples"
# DNSMOS P.835 (code MIT, repository CC BY 4.0), only downloaded here and never shipped.
model="$(dirname "$(dirname "$examples")")/dnsmos/sig_bak_ovr.onnx"
model_url=https://raw.githubusercontent.com/microsoft/DNS-Challenge/785ab12275d5cf9341c5e946b0eee9f8825ece3b/DNSMOS/DNSMOS/sig_bak_ovr.onnx
model_sha256=269fbebdb513aa23cddfbb593542ecc540284a91849ac50516870e1ac78f6edd
is_model() { echo "$model_sha256  $1" | sha256sum --check --status 2>/dev/null; }
if ! is_model "$model"; then
  mkdir -p "$(dirname "$model")"
  if curl -fsSL --connect-timeout 20 --speed-limit 1000 --speed-time 60 -o "$model.part" "$model_url" && is_model "$model.part"; then
    mv "$model.part" "$model"
  else
    echo "no scores: the DNSMOS model could not be downloaded" >&2
  fi
fi
score() {
  if is_model "$model"; then
    echo
    "$examples/voice_score" "$@" || true
  fi
}

OWN_CDP="$endpoint" node "$repo/scripts/voice-echo-web.mjs" "$speech" "$work/web-received.wav" 50 >/dev/null
CDP_ENDPOINT="$endpoint" CALLING_AUDIO=file CALLING_AUDIO_FILE="$speech" "$examples/echo_call" --wav "$work/ours-received.wav" --seconds 45 >"$work/echo_call.log"
rm -rf "$work/chain"
"$examples/mic_chain_wav" "$speech" "$work/chain" 2>/dev/null

echo "## Receive only (Echo bot prompt)"
"$examples/voice_bands" --part prompt "$work/web-received.wav" "$work/ours-received.wav"
score --part prompt "$model" "$work/web-received.wav" "$work/ours-received.wav"
echo
echo "## Send and receive (our clip played back by the bot)"
"$examples/voice_bands" --part echo "$work/web-received.wav" "$work/ours-received.wav"
score --part echo "$model" "$work/web-received.wav" "$work/ours-received.wav"
echo
echo "## Our mic chain, offline (raw, then each stage)"
"$examples/voice_bands" "$work"/chain/*-1-raw.wav "$work"/chain/*-2-*.wav "$work"/chain/*-3-*.wav "$work"/chain/*-4-*.wav
score "$model" "$work"/chain/*-1-raw.wav "$work"/chain/*-2-*.wav "$work"/chain/*-3-*.wav "$work"/chain/*-4-*.wav
