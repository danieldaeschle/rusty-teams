#!/usr/bin/env bash
# Usage: scripts/time-rebuild.sh [--runs 3] [--tests] FILE...
# Times an incremental `cargo build -p app` after a line is inserted at the top of each FILE.
# --tests also times building all test binaries, which is what `cargo t <filter>` waits for.
# Prints the lowest wall and CPU time of the runs. Compare CPU time when other builds share the machine.
# FILE is restored.
set -euo pipefail

runs=3
with_tests=
while [[ $# -gt 0 ]]; do
  case $1 in
    --runs) runs=$2; shift 2 ;;
    --tests) with_tests=1; shift ;;
    --) shift; break ;;
    *) break ;;
  esac
done
[[ $# -gt 0 ]] || { sed -n '2,6s/^# //p' "$0"; exit 2; }

file=
backup=$(mktemp)
errors=$(mktemp)
restore() {
  [[ -n $file ]] && cat "$backup" >"$file"
  rm -f "$backup" "$errors"
}
trap restore EXIT

fastest() {
  local best='' sample comment='//' TIMEFORMAT='%R %U %S'
  [[ $file == *.yml ]] && comment='#'
  for ((run = 1; run <= runs; run++)); do
    { printf '%s time-rebuild %s\n' "$comment" "$EPOCHREALTIME"; cat "$backup"; } >"$file"
    sample=$({ time "$@" >/dev/null 2>"$errors"; } 2>&1) || { cat "$errors" >&2; return 1; }
    best=$(awk -v best="$best" '{ wall = $1; cpu = $2 + $3; split(best, old, " ")
      if (best != "" && old[1] < wall) wall = old[1]
      if (best != "" && old[2] < cpu) cpu = old[2]
      printf "%.1f %.1f", wall, cpu }' <<<"$sample")
  done
  printf '%s s (CPU %s s)' ${best}
}

build=(cargo build --quiet -p app)
tests=(cargo t --quiet --no-run)
"${build[@]}"
[[ -z $with_tests ]] || "${tests[@]}"

echo "| Edit in | App build |${with_tests:+ Test build |}"
echo "|---|---|${with_tests:+---|}"
for path in "$@"; do
  file=$path
  cat "$file" >"$backup"
  row="| \`$file\` | $(fastest "${build[@]}") |"
  [[ -z $with_tests ]] || row+=" $(fastest "${tests[@]}") |"
  cat "$backup" >"$file"
  file=
  echo "$row"
done
