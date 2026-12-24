#!/usr/bin/env bash
# Usage: scripts/headless-shot.sh OUT.png [--size 1280x800] [--window WxH] [--wait 10] [--settle 1] [--bin target/debug/teams] [--] [xdotool command]...
# Runs the Linux build with --demo on a private Xvfb display and saves a screenshot.
# Example: scripts/headless-shot.sh shot.png -- "mousemove 450 740" "click 1" "type hello" "paste ```\\ncode\\n```"
# `type` cannot send a backtick (X11 treats it as a dead key and input stops); use `paste`, which expands \n.
set -euo pipefail

out=${1:?output png}
shift
size=1280x800
wait_seconds=10
window_size=
settle_seconds=1
binary=target/debug/teams
while [[ $# -gt 0 ]]; do
  case $1 in
    --size) size=$2; shift 2 ;;
    --window) window_size=$2; shift 2 ;;
    --settle) settle_seconds=$2; shift 2 ;;
    --wait) wait_seconds=$2; shift 2 ;;
    --bin) binary=$2; shift 2 ;;
    --) shift; break ;;
    *) break ;;
  esac
done

work_dir=
xvfb_pid=
app_pid=
cleanup() {
  if [[ -n $app_pid ]]; then
    kill "$app_pid" 2>/dev/null || true
  fi
  if [[ -n $xvfb_pid ]]; then
    kill "$xvfb_pid" 2>/dev/null || true
  fi
  if [[ -n $work_dir ]]; then
    rm -rf "$work_dir" || true
  fi
}
trap cleanup EXIT
work_dir=$(mktemp -d)
xvfb_errors=$work_dir/xvfb-errors

# Xvfb exits at once when its display number is taken by a running server or a stale
# lock: take another number then, so the app never starts on a dead or foreign display.
# Not `-displayfd`: it gives up where /tmp/.X11-unix is read-only, as on WSL.
display_number=
for _ in 1 2 3 4 5; do
  candidate=$((100 + RANDOM % 800))
  Xvfb ":$candidate" -screen 0 "${size}x24" -nolisten tcp >/dev/null 2>"$xvfb_errors" &
  xvfb_pid=$!
  sleep 1
  if kill -0 "$xvfb_pid" 2>/dev/null; then
    display_number=$candidate
    break
  fi
  xvfb_pid=
done
if [[ -z $display_number ]]; then
  cat "$xvfb_errors" >&2
  echo "headless-shot.sh: Xvfb did not start" >&2
  exit 1
fi

export DISPLAY=":$display_number"
unset WAYLAND_DISPLAY
export VK_ICD_FILENAMES=${VK_ICD_FILENAMES:-/usr/share/vulkan/icd.d/lvp_icd.json}
# kill -0 above says the server is alive, not that it answers X requests yet: wait
# for one before launching the app, and stop early if the server dies in between.
server_ready=false
for _ in 1 2 3 4 5 6 7 8 9 10; do
  if ! kill -0 "$xvfb_pid" 2>/dev/null; then
    break
  fi
  if timeout 1 xdotool getdisplaygeometry >/dev/null 2>&1; then
    server_ready=true
    break
  fi
  sleep 0.5
done
if [[ $server_ready != true ]]; then
  cat "$xvfb_errors" >&2
  echo "headless-shot.sh: Xvfb on :$display_number never answered an X request" >&2
  exit 1
fi
"$binary" --demo >/dev/null 2>&1 &
app_pid=$!
sleep "$wait_seconds"

if [[ -n $window_size ]]; then
  window_width=${window_size%x*}
  window_height=${window_size#*x}
  window_id=$(xdotool search --sync --onlyvisible --pid "$app_pid" --name '^Rusty Teams$' | head -n 1)
  resized=false
  for _ in 1 2 3 4 5 6 7 8; do
    xdotool windowmove "$window_id" 0 0
    xdotool windowsize "$window_id" "$window_width" "$window_height"
    sleep 1
    eval "$(xdotool getwindowgeometry --shell "$window_id")"
    if [[ $WIDTH == "$window_width" && $HEIGHT == "$window_height" ]]; then
      resized=true
      break
    fi
  done
  if [[ $resized != true ]]; then
    echo "window never reached ${window_size}, last geometry ${WIDTH}x${HEIGHT}" >&2
    exit 1
  fi
fi

for command in "$@"; do
  subcommand=${command%% *}
  rest=${command#"$subcommand"}
  rest=${rest# }
  if [[ $subcommand == click || $subcommand == key ]]; then
    # Xvfb has no window manager: keyboard focus only follows an explicit windowfocus.
    eval "$(xdotool getmouselocation --shell)"
    xdotool windowfocus --sync "$WINDOW"
  fi
  if [[ $subcommand == type ]]; then
    xdotool type --delay 20 -- "$rest"
  elif [[ $subcommand == key && $rest == *+* ]]; then
    # GPUI drops the key when the modifier and the key arrive in the same instant.
    modifier=${rest%%+*}
    xdotool keydown "$modifier"
    sleep 0.15
    xdotool key "${rest#*+}"
    sleep 0.15
    xdotool keyup "$modifier"
  elif [[ $subcommand == paste ]]; then
    printf '%b' "$rest" | xclip -selection clipboard
    xdotool key ctrl+v
  else
    read -r -a arguments <<<"$rest"
    xdotool "$subcommand" "${arguments[@]}"
  fi
  sleep 0.4
done
sleep "$settle_seconds"
if [[ -n $window_size ]]; then
  import -window root -crop "${window_size}+0+0" +repage "$out"
else
  import -window root "$out"
fi
echo "$out"
