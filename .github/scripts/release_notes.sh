#!/usr/bin/env bash
# Release notes for a v* tag (build.yml, release job): usage release_notes.sh <tag> <git-cliff binary>.
# Every release has the same shape:
#   nightly:            one line, "## All changes" open, full changelog link
#   release:            "## Highlights" from the chore(release) commit, "All changes" folded, full changelog link
#   release, no bullets: "## All changes" open, full changelog link
set -euo pipefail

tag="$1"
cliff="$2"

# Only the bullet lines of the release commit: trailers (Co-Authored-By, Claude-Session, ...) never reach users.
highlights="$(git log -1 --format=%b "$tag" | grep -E '^- ' | grep -v -e 'Workspace version' || true)"

# The previous release, never a nightly: a nightly lists everything since the last release.
previous="$(git -c versionsort.suffix=- tag --merged "$tag^" --sort=-v:refname |
  grep -E '^v[0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+)?$' | head -n 1 || true)"

changes="$("$cliff" --config cliff.toml --tag "$tag" --strip all "${previous:+$previous..}$tag")"

if [[ "$tag" == *-nightly.* ]]; then
  printf 'Nightly build of main at %s. Not a release.\n\n' "$(git rev-parse --short "$tag^{commit}")"
fi

if [[ -n "$highlights" && "$tag" != *-nightly.* ]]; then
  printf '## Highlights\n\n%s\n\n<details>\n<summary>All changes</summary>\n\n%s\n\n</details>\n' "$highlights" "$changes"
else
  printf '## All changes\n\n%s\n' "$changes"
fi

if [[ -n "$previous" ]]; then
  printf '\n**Full changelog**: https://github.com/danieldaeschle/rusty-teams/compare/%s...%s\n' "$previous" "$tag"
fi
