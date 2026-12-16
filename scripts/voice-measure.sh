#!/usr/bin/env bash
# Voice measurement for #816, headless: one speech clip through Teams web and through our engine
# (Echo test call each), and offline through our mic chain; prints the band tables.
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
cargo build -q -p calling --release --example echo_call --example mic_chain_wav --example voice_bands --manifest-path "$repo/Cargo.toml"
examples="$(cd "$repo" && realpath -m "${CARGO_TARGET_DIR:-target}")/release/examples"

OWN_CDP="$endpoint" node "$repo/scripts/voice-echo-web.mjs" "$speech" "$work/web-received.wav" 50 >/dev/null
CDP_ENDPOINT="$endpoint" CALLING_AUDIO=file CALLING_AUDIO_FILE="$speech" "$examples/echo_call" --wav "$work/ours-received.wav" --seconds 45 >"$work/echo_call.log"
rm -rf "$work/chain"
"$examples/mic_chain_wav" "$speech" "$work/chain" 2>/dev/null

echo "## Receive only (Echo bot prompt)"
"$examples/voice_bands" --part prompt "$work/web-received.wav" "$work/ours-received.wav"
echo
echo "## Send and receive (our clip played back by the bot)"
"$examples/voice_bands" --part echo "$work/web-received.wav" "$work/ours-received.wav"
echo
echo "## Our mic chain, offline (raw, then each stage)"
"$examples/voice_bands" "$work"/chain/*-1-raw.wav "$work"/chain/*-2-*.wav "$work"/chain/*-3-*.wav "$work"/chain/*-4-*.wav
