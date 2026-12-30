#!/usr/bin/env bash
# Smoke test for packaging/linux/AppRun: the AppImage's desktop integration writes
# and refreshes the host .desktop entry and icons, is idempotent, honours the opt-out
# and an unwritable HOME, and always launches the app.
#
# Runs in seconds with no build (CI: .github/workflows/packaging-lint.yml).
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_ID=rusty-teams

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# Fake AppDir with the real AppRun, .desktop template, icons, and a stub binary.
APPDIR="$TMP/RustyTeams.AppDir"
mkdir -p "$APPDIR/usr/bin"
install -Dm755 "$HERE/AppRun" "$APPDIR/AppRun"
install -Dm644 "$HERE/$APP_ID.desktop" "$APPDIR/usr/share/applications/$APP_ID.desktop"
mkdir -p "$APPDIR/usr/share/icons"
cp -R "$HERE/hicolor" "$APPDIR/usr/share/icons/"
printf '#!/bin/sh\necho "stub: $*"\n' >"$APPDIR/usr/bin/teams"
chmod +x "$APPDIR/usr/bin/teams"

APPIMAGE="$TMP/rusty teams test.AppImage" # spaces on purpose: Exec must stay quoted
: >"$APPIMAGE"
export APPIMAGE
export HOME="$TMP/home"
export XDG_DATA_HOME="$HOME/.local/share"
unset DESKTOPINTEGRATION RUSTY_TEAMS_NO_DESKTOP_INTEGRATION
mkdir -p "$HOME"

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

# 1. Launch works and passes arguments through.
out="$("$APPDIR/AppRun" open file.png)" || fail "AppRun exited non-zero"
[[ "$out" = "stub: open file.png" ]] || fail "arguments not forwarded: $out"

DESKTOP="$XDG_DATA_HOME/applications/$APP_ID.desktop"
[[ -f "$DESKTOP" ]] || fail "desktop entry not installed"

# 2. Exec rewritten to the AppImage (quoted, spaces intact), TryExec dropped,
#    everything else preserved from the packaged entry.
expected_exec="Exec=\"$(readlink -f "$APPIMAGE")\""
grep -Fxq "$expected_exec" "$DESKTOP" || fail "Exec not rewritten: $(grep '^Exec=' "$DESKTOP")"
grep -q '^TryExec=' "$DESKTOP" && fail "TryExec kept, the entry would be hidden"
grep -Fxq "Icon=$APP_ID" "$DESKTOP" || fail "Icon line lost"
grep -Fxq "X-AppImage-Integrate=false" "$DESKTOP" || fail "X-AppImage-Integrate=false missing"
grep -Fxq 'Categories=Network;InstantMessaging;Chat;' "$DESKTOP" || fail "metadata lines lost"
if command -v desktop-file-validate >/dev/null; then
  desktop-file-validate "$DESKTOP" || fail "generated desktop entry is invalid"
fi

# 3. Icons landed under the name the .desktop entry references.
for f in "16x16/apps/$APP_ID.png" "256x256/apps/$APP_ID.png"; do
  [[ -f "$XDG_DATA_HOME/icons/hicolor/$f" ]] || fail "icon missing: $f"
done

# 4. Idempotent: a second launch must not rewrite anything (inode unchanged).
before="$(stat -c %i "$DESKTOP")"
out="$("$APPDIR/AppRun")" || fail "second launch exited non-zero"
[[ "$out" = "stub: " ]] || fail "second launch output: $out"
after="$(stat -c %i "$DESKTOP")"
[[ "$before" = "$after" ]] || fail "desktop entry rewritten although unchanged"

# 5. Moving the AppImage refreshes Exec.
mv "$APPIMAGE" "$TMP/moved.AppImage"
export APPIMAGE="$TMP/moved.AppImage"
"$APPDIR/AppRun" >/dev/null || fail "launch after move exited non-zero"
grep -Fxq "Exec=\"$(readlink -f "$APPIMAGE")\"" "$DESKTOP" || fail "Exec not refreshed after move"

# Customized launch options and metadata survive launches and relocation .
old_path="$(readlink -f "$APPIMAGE")"
sed -i "s|^Exec=.*|Exec=env WAYLAND_DISPLAY= \"$old_path\" --custom|; s|^Name=.*|Name=My Teams|" "$DESKTOP"
printf '\nX-User-Setting=keep me\n' >>"$DESKTOP"
cp "$DESKTOP" "$TMP/custom.desktop"
before="$(stat -c %i "$DESKTOP")"
"$APPDIR/AppRun" >/dev/null
cmp -s "$DESKTOP" "$TMP/custom.desktop" || fail "customized launcher overwritten"
[ "$before" = "$(stat -c %i "$DESKTOP")" ] || fail "custom launcher rewritten although unchanged"
mv "$APPIMAGE" "$TMP/new version.AppImage"
export APPIMAGE="$TMP/new version.AppImage"
"$APPDIR/AppRun" >/dev/null
grep -Fxq "Exec=env WAYLAND_DISPLAY= \"$APPIMAGE\" --custom" "$DESKTOP" || fail "custom Exec not relocated"
grep -Fxq 'Name=My Teams' "$DESKTOP" || fail "custom Name lost"
grep -Fxq 'X-User-Setting=keep me' "$DESKTOP" || fail "custom key lost"

# Packaged updates apply only to untouched keys; user deletions stay deleted.
sed -i '/^Comment=/d' "$DESKTOP"
sed -i 's/^Name=.*/Name=Packaged update/; s/^Categories=.*/Categories=Graphics;/; s/^Comment=.*/Comment=Updated description/' "$APPDIR/usr/share/applications/$APP_ID.desktop"
printf '\nX-New-Packaged-Key=added\n' >>"$APPDIR/usr/share/applications/$APP_ID.desktop"
"$APPDIR/AppRun" >/dev/null
grep -Fxq 'Name=My Teams' "$DESKTOP" || fail "packaged update erased custom Name"
grep -Fxq 'Categories=Graphics;' "$DESKTOP" || fail "untouched metadata not updated"
grep -q '^Comment=' "$DESKTOP" && fail "user deletion undone"
grep -Fxq 'X-New-Packaged-Key=added' "$DESKTOP" || fail "new packaged key missing"
if command -v desktop-file-validate >/dev/null; then
  desktop-file-validate "$DESKTOP" || fail "customized entry is invalid"
fi

# A replaced executable may mention the old AppImage as an argument: leave it.
sed -i "s|^Exec=.*|Exec=\"/custom/wrapper\" \"$APPIMAGE\"|" "$DESKTOP"
expected_wrapper="$(grep '^Exec=' "$DESKTOP")"
mv "$APPIMAGE" "$TMP/another version.AppImage"
export APPIMAGE="$TMP/another version.AppImage"
"$APPDIR/AppRun" >/dev/null
grep -Fxq "$expected_wrapper" "$DESKTOP" || fail "wrapper argument mistaken for managed executable"

# Existing launchers from before snapshots: bootstrap without losing edits.
rm -f "$XDG_DATA_HOME/applications/.$APP_ID.generated"
cp "$DESKTOP" "$TMP/legacy.desktop"
"$APPDIR/AppRun" >/dev/null
cmp -s "$DESKTOP" "$TMP/legacy.desktop" || fail "legacy custom launcher overwritten"
rm -f "$XDG_DATA_HOME/applications/.$APP_ID.generated"
sed -i 's|^Exec=.*|Exec="/custom/wrapper"|' "$DESKTOP"
"$APPDIR/AppRun" >/dev/null
grep -Fxq 'Exec="/custom/wrapper"' "$DESKTOP" || fail "legacy executable customization overwritten"


# Empty or malformed snapshots must never resurrect user-deleted keys.
for invalid in empty garbage missing-exec; do
  baseline="$XDG_DATA_HOME/applications/.$APP_ID.generated"
  case "$invalid" in
    empty) : >"$baseline" ;;
    garbage) printf 'not a desktop entry\n' >"$baseline" ;;
    missing-exec) printf '[Desktop Entry]\nType=Application\nName=Rusty Teams\n' >"$baseline" ;;
  esac
  sed -i '/^Comment=/d; /^StartupNotify=/d' "$DESKTOP"
  cp "$DESKTOP" "$TMP/before-invalid.desktop"
  "$APPDIR/AppRun" >/dev/null || fail "invalid baseline blocked launch"
  cmp -s "$DESKTOP" "$TMP/before-invalid.desktop" || fail "$invalid baseline changed user launcher"
done

# External integration must preserve customized and unknown legacy entries.
for baseline_kind in valid missing empty; do
  baseline="$XDG_DATA_HOME/applications/.$APP_ID.generated"
  case "$baseline_kind" in
    missing) rm -f "$baseline" ;;
    empty) : >"$baseline" ;;
  esac
  cp "$DESKTOP" "$TMP/before-external.desktop"
  DESKTOPINTEGRATION=AppImageLauncher "$APPDIR/AppRun" >/dev/null
  cmp -s "$DESKTOP" "$TMP/before-external.desktop" || fail "DESKTOPINTEGRATION changed $baseline_kind custom entry"
  ext="$XDG_DATA_HOME/applications/external.desktop"
  printf '[Desktop Entry]\nType=Application\nName=External\nExec="%s"\n' "$APPIMAGE" >"$ext"
  "$APPDIR/AppRun" >/dev/null
  cmp -s "$DESKTOP" "$TMP/before-external.desktop" || fail "external desktop removed $baseline_kind custom entry"
  rm -f "$ext"
done

# Linked launchers and snapshots are externally owned, even when their bytes
# match a generated entry. Check both normal refresh and external deduplication.
for integration in normal external; do
  for linked in launcher dangling-launcher baseline dangling-baseline; do
    rm -rf "$XDG_DATA_HOME"
    "$APPDIR/AppRun" >/dev/null
    baseline="$XDG_DATA_HOME/applications/.$APP_ID.generated"
    target="$TMP/linked-target"
    cp "$DESKTOP" "$target"
    case "$linked" in
      launcher|dangling-launcher) link="$DESKTOP" ;;
      baseline|dangling-baseline) link="$baseline" ;;
    esac
    rm -f "$link"
    case "$linked" in dangling-*) rm -f "$target" ;; esac
    ln -s "$target" "$link"
    [ ! -f "$target" ] || cp "$target" "$TMP/linked-target-before"
    # A packaged metadata change would otherwise cause a symlink to be replaced.
    template="$APPDIR/usr/share/applications/$APP_ID.desktop"
    cp "$template" "$TMP/link-template-before"
    printf '\nX-Link-Refresh=changed\n' >>"$template"
    if [ "$integration" = external ]; then
      ext="$XDG_DATA_HOME/applications/external.desktop"
      printf '[Desktop Entry]\nType=Application\nName=External\nExec="%s"\n' "$APPIMAGE" >"$ext"
      DESKTOPINTEGRATION=AppImageLauncher "$APPDIR/AppRun" >/dev/null
    else
      "$APPDIR/AppRun" >/dev/null
    fi
    [ -L "$link" ] || fail "$integration replaced or removed $linked"
    [ "$(readlink "$link")" = "$target" ] || fail "$integration retargeted $linked"
    case "$linked" in
      dangling-*) [ ! -e "$target" ] || fail "$integration created dangling target" ;;
      *) cmp -s "$target" "$TMP/linked-target-before" || fail "$integration changed linked target" ;;
    esac
    [ -f "$XDG_DATA_HOME/icons/hicolor/256x256/apps/$APP_ID.png" ] || fail "link preservation skipped icons"
    cp "$TMP/link-template-before" "$template"
  done
done

# Reset the stub fixture so the duplicate-removal test starts with an untouched entry.
rm -rf "$XDG_DATA_HOME"
"$APPDIR/AppRun" >/dev/null

# Seeing the AppImage in an argument, a longer name, or a desktop action
# does not mean that this entry starts it from the menu.
ext="$XDG_DATA_HOME/applications/custom.desktop"
for other in "Exec=/bin/echo \"$APPIMAGE\"" "Exec=\"$APPIMAGE.previous\"" \
  "Exec=env NOTE=\"$APPIMAGE\" /bin/echo" \
  "Exec=env 'NOTE=hello world' /bin/echo '$APPIMAGE'" \
  "Exec=env NOTE=hello\\\\ '$APPIMAGE' /bin/echo" \
  "Exec=env 'not an assignment' '$APPIMAGE'" \
  "Exec=env NOTE=hello\" world\" /bin/echo '$APPIMAGE'" \
  "Exec=env NOTE=hello\" world\"'$APPIMAGE'" \
  "Exec=env NOTE=hello' $APPIMAGE" \
  "Exec=env NOTE=hello%%\" %U\" '$APPIMAGE'" \
  "Exec=env -- NOTE=hello\" world\" /bin/echo '$APPIMAGE'" \
  "Exec=env -- -- '$APPIMAGE'" \
  "Exec=env NOTE=demo -- '$APPIMAGE'" \
  "Exec=env -u NOTE '$APPIMAGE'" \
  "Exec=env --unset=NOTE '$APPIMAGE'" \
  "Exec=env --not-a-delimiter '$APPIMAGE'" \
  "Exec=\"/usr/bin/env.other\" NOTE=hello \"$APPIMAGE\"" \
  "Exec=\"/usr/bin/env\" NOTE=hello /bin/echo \"$APPIMAGE\"" \
  "$(printf 'Exec=/bin/echo\n[Desktop Action Inspect]\nExec="%s"' "$APPIMAGE")" \
  "$(printf 'Exec=/bin/echo\n \t[Desktop Action Inspect] \t\nExec="%s"' "$APPIMAGE")"; do
  printf '[Desktop Entry]\nType=Application\nName=Other\n%s\n' "$other" >"$ext"
  "$APPDIR/AppRun" >/dev/null
  [[ -f "$DESKTOP" ]] || fail "unrelated launcher suppressed Rusty Teams: $other"
done

# Gear Lever prepends env and shell-quotes paths with spaces. Extra flags
# belong to the external entry; AppRun must leave that entry intact.
for command in "\"$APPIMAGE\" --demo" "env THEME=dark DESKTOPINTEGRATION=1 '$APPIMAGE' %U" \
  "env 'NOTE=hello world' '$APPIMAGE' --demo" \
  "/usr/bin/env \"NOTE=hello world\" MODE='another value' '$APPIMAGE'" \
  "env NOTE=hello\" world\" '$APPIMAGE' --demo" \
  "env NOTE=hello' big 'world '$APPIMAGE'" \
  "env 'NO'TE='hello'\" big \"world MODE=''\"\" '$APPIMAGE'" \
  "env NOTE=\"'x'\"'y'Z '$APPIMAGE'" \
  "env NOTE=75%% '$APPIMAGE'" \
  "env NOTE='75%%' '$APPIMAGE'" \
  "env NOTE=75\"%%\" '$APPIMAGE'" \
  "\"/usr/bin/env\" NOTE=hello\" world\" \"$APPIMAGE\"" \
  "'env' NOTE='hello 'world '$APPIMAGE'" \
  "env -- '$APPIMAGE' --demo" \
  "env -- NOTE=hello\" world\" '$APPIMAGE'" \
  "\"/usr/bin/env\" \"--\" NOTE=demo \"$APPIMAGE\"" \
  "/usr/bin/env '--' NOTE=demo '$APPIMAGE'"; do
  printf '[Desktop Entry]\nType=Application\nName=Custom\nExec=%s\n' "$command" >"$ext"
  cp "$ext" "$TMP/custom-before"
  "$APPDIR/AppRun" >/dev/null
  [[ ! -e "$DESKTOP" ]] || fail "kept a duplicate for $command"
  cmp -s "$ext" "$TMP/custom-before" || fail "altered external launcher"
  rm "$ext"
  "$APPDIR/AppRun" >/dev/null
done

# With env, a path containing "=" is an assignment, not the command.
equals_image="$TMP/team=demo.AppImage"
: >"$equals_image"
for prefix in 'env ' 'env -- ' ''; do
  printf '[Desktop Entry]\nType=Application\nName=Custom\nExec=%s"%s"\n' "$prefix" "$equals_image" >"$ext"
  APPIMAGE="$equals_image" "$APPDIR/AppRun" >/dev/null
  if [[ -n "$prefix" ]]; then
    [[ -f "$DESKTOP" ]] || fail "env assignment mistaken for executable"
  else
    [[ ! -e "$DESKTOP" ]] || fail "direct launcher with = not recognized"
  fi
done
rm "$ext"
"$APPDIR/AppRun" >/dev/null

# GIO accepts horizontal padding around the main group header.
printf '\t [Desktop Entry] \t\nType=Application\nName=Custom\nExec="%s"\n' "$APPIMAGE" >"$ext"
"$APPDIR/AppRun" >/dev/null
[[ ! -e "$DESKTOP" ]] || fail "kept a duplicate for a padded main group"
rm "$ext"
"$APPDIR/AppRun" >/dev/null

# A desktop entry copied with DOS line endings is still loadable by GIO.
printf '[Desktop Entry]\r\nType=Application\r\nName=Custom\r\nExec="%s"\r\n' "$APPIMAGE" >"$ext"
"$APPDIR/AppRun" >/dev/null
[[ ! -e "$DESKTOP" ]] || fail "kept a duplicate for a CRLF desktop entry"
rm "$ext"
"$APPDIR/AppRun" >/dev/null

# 6. External AppImage integrator: if another .desktop file in $XDG_DATA_HOME/applications
#    already launches this AppImage (e.g. AppImageLauncher's appimagekit-*.desktop), AppRun removes
#    its own duplicate .desktop entry while keeping the hicolor icons installed.
ext_desktop="$XDG_DATA_HOME/applications/appimagekit-rusty-teams.desktop"
printf '[Desktop Entry]\nType=Application\nName=Rusty Teams\nExec="%s"\nIcon=%s\n' "$(readlink -f "$APPIMAGE")" "$APP_ID" >"$ext_desktop"
"$APPDIR/AppRun" >/dev/null || fail "launch with external integrator desktop entry exited non-zero"
[[ ! -e "$DESKTOP" ]] || fail "duplicate desktop entry kept alongside external integrator entry"
[[ -f "$ext_desktop" ]] || fail "external integrator desktop entry removed"
[[ -f "$XDG_DATA_HOME/icons/hicolor/256x256/apps/$APP_ID.png" ]] || fail "icons missing with external integrator"
rm -f "$ext_desktop"

# 7. AppImageLauncher exports DESKTOPINTEGRATION even after X-AppImage-Integrate=false
#    made it skip the AppImage. That is not an existing launcher, so AppRun still
#    writes its own entry and a later launch must not delete it.
rm -rf "$XDG_DATA_HOME"
DESKTOPINTEGRATION=AppImageLauncher "$APPDIR/AppRun" >/dev/null || fail "DESKTOPINTEGRATION launch exited non-zero"
[[ -f "$DESKTOP" ]] || fail "DESKTOPINTEGRATION suppressed the desktop entry"
grep -Fxq "Exec=\"$(readlink -f "$APPIMAGE")\"" "$DESKTOP" || fail "Exec missing under DESKTOPINTEGRATION"
grep -Fxq "X-AppImage-Integrate=false" "$DESKTOP" || fail "X-AppImage-Integrate=false missing under DESKTOPINTEGRATION"
[[ -f "$XDG_DATA_HOME/icons/hicolor/256x256/apps/$APP_ID.png" ]] || fail "icons not installed under DESKTOPINTEGRATION"
before="$(stat -c %i "$DESKTOP")"
DESKTOPINTEGRATION=AppImageLauncher "$APPDIR/AppRun" >/dev/null || fail "second DESKTOPINTEGRATION launch exited non-zero"
[[ -f "$DESKTOP" ]] || fail "DESKTOPINTEGRATION removed the desktop entry on a later launch"
[[ "$before" = "$(stat -c %i "$DESKTOP")" ]] || fail "desktop entry rewritten under DESKTOPINTEGRATION although unchanged"
# A real integrator entry still wins, including when DESKTOPINTEGRATION is also set.
ext_desktop="$XDG_DATA_HOME/applications/appimagekit-rusty-teams.desktop"
printf '[Desktop Entry]\nType=Application\nName=Rusty Teams\nExec="%s"\nIcon=%s\n' "$(readlink -f "$APPIMAGE")" "$APP_ID" >"$ext_desktop"
DESKTOPINTEGRATION=AppImageLauncher "$APPDIR/AppRun" >/dev/null || fail "launch with integrator entry and DESKTOPINTEGRATION exited non-zero"
[[ ! -e "$DESKTOP" ]] || fail "duplicate desktop entry kept when an integrator entry exists"
[[ -f "$ext_desktop" ]] || fail "external integrator desktop entry removed"
[[ -f "$XDG_DATA_HOME/icons/hicolor/256x256/apps/$APP_ID.png" ]] || fail "icons missing when DESKTOPINTEGRATION and an integrator entry coexist"
rm -f "$ext_desktop"

# 8. Opt-out installs nothing.
rm -rf "$XDG_DATA_HOME"
RUSTY_TEAMS_NO_DESKTOP_INTEGRATION=1 "$APPDIR/AppRun" >/dev/null || fail "opt-out launch exited non-zero"
[[ ! -e "$XDG_DATA_HOME" ]] || fail "opt-out still integrated"

# 9. An unwritable data dir never blocks the launch.
mkdir -p "$TMP/ro" && chmod a-w "$TMP/ro"
out="$(XDG_DATA_HOME="$TMP/ro/data" "$APPDIR/AppRun" out.txt)" || fail "launch blocked by unwritable data dir"
[[ "$out" = "stub: out.txt" ]] || fail "stub not run against unwritable data dir: $out"
chmod u+w "$TMP/ro"

# 10. No $APPIMAGE (extracted AppDir): launch only, nothing installed.
rm -rf "$XDG_DATA_HOME"
env -u APPIMAGE "$APPDIR/AppRun" >/dev/null || fail "extracted-AppDir launch exited non-zero"
[[ ! -e "$XDG_DATA_HOME" ]] || fail "integrated without $APPIMAGE"

# 11. A path that would need Exec escaping (here a `$`): launch only, nothing installed.
rm -rf "$XDG_DATA_HOME"
odd="$TMP/odd\$(id).AppImage"
: >"$odd"
out="$(APPIMAGE="$odd" "$APPDIR/AppRun" x)" || fail "launch with an odd path exited non-zero"
[[ "$out" = "stub: x" ]] || fail "odd path: $out"
[[ ! -e "$XDG_DATA_HOME" ]] || fail "integrated an AppImage path that needs escaping"

# 12. AM / AppMan: a rusty-teams-AM.desktop launcher in the user's applications
#     dir owns the menu entry. AppRun removes its own entry left from an earlier run,
#     writes no second one and still installs the icons.
rm -rf "$XDG_DATA_HOME"
"$APPDIR/AppRun" >/dev/null || fail "launch before AM install exited non-zero"
[[ -f "$DESKTOP" ]] || fail "no desktop entry before AM install"
am_desktop="$XDG_DATA_HOME/applications/rusty-teams-AM.desktop"
printf '[Desktop Entry]
Type=Application
Name=Rusty Teams
Exec=teams
Icon=%s
' "$APP_ID" >"$am_desktop"
"$APPDIR/AppRun" >/dev/null || fail "launch with AM launcher exited non-zero"
[[ ! -e "$DESKTOP" ]] || fail "duplicate desktop entry kept alongside AM launcher"
[[ -f "$am_desktop" ]] || fail "AM launcher was removed"
[[ -f "$XDG_DATA_HOME/icons/hicolor/256x256/apps/$APP_ID.png" ]] || fail "icons missing with AM launcher"

# 13. Once AM removes its launcher, AppRun writes its own entry again.
rm -f "$am_desktop"
"$APPDIR/AppRun" >/dev/null || fail "launch after AM removal exited non-zero"
[[ -f "$DESKTOP" ]] || fail "no desktop entry after the AM launcher was removed"

# 14. The app's own install (Settings > General, ADR 0014) writes the same entry with
#     Exec pointing at ~/.local/share/rusty-teams/teams. AppRun keeps that Exec.
rm -rf "$XDG_DATA_HOME"
mkdir -p "$XDG_DATA_HOME/applications"
self_installed="$XDG_DATA_HOME/rusty-teams/teams"
printf '[Desktop Entry]\nType=Application\nName=Rusty Teams\nExec="%s"\nTryExec=%s\nIcon=%s\nStartupWMClass=%s\n' \
  "$self_installed" "$self_installed" "$APP_ID" "$APP_ID" >"$DESKTOP"
"$APPDIR/AppRun" >/dev/null || fail "launch beside a self-installed copy exited non-zero"
grep -Fxq "Exec=\"$self_installed\"" "$DESKTOP" || fail "self-installed copy's Exec replaced: $(grep '^Exec=' "$DESKTOP")"
grep -Fxq "TryExec=$self_installed" "$DESKTOP" || fail "self-installed copy's TryExec dropped"
[[ -f "$XDG_DATA_HOME/icons/hicolor/256x256/apps/$APP_ID.png" ]] || fail "icons missing beside a self-installed copy"

# 15. An interrupted icon copy must never truncate a published icon. Icons are
#     staged in their own destination directory and published with mv, like the
#     desktop entry. The cp stub emulates the interruption for copies into the icon
#     tree (partial write, marker file, failure) and delegates all else to the real cp.
rm -rf "$XDG_DATA_HOME"
mkdir -p "$TMP/cp-stub"
cat >"$TMP/cp-stub/cp" <<'CP'
#!/bin/sh
# Real cp, except that a copy into the icon tree emulates an interrupted copy:
# only the first bytes are written, a marker is dropped, then cp fails.
src=""
dst=""
for arg in "$@"; do
  case "$arg" in
    -*) ;;
    *) if [ -z "$src" ]; then src=$arg; else dst=$arg; fi ;;
  esac
done
case "$dst" in
  "$ICON_ROOT"/*)
    head -c 16 "$src" >"$dst"
    : >"$ICON_MARK"
    echo "cp: emulated interrupted icon copy" >&2
    exit 1
    ;;
  *) exec "$REAL_CP" "$@" ;;
esac
CP
chmod +x "$TMP/cp-stub/cp"

ICON_ROOT="$XDG_DATA_HOME/icons"
icon="$ICON_ROOT/hicolor/256x256/apps/$APP_ID.png"
"$APPDIR/AppRun" >/dev/null || fail "launch before icon fault injection exited non-zero"
[[ -f "$icon" ]] || fail "no icon installed before fault injection"
cp -R "$ICON_ROOT" "$TMP/icons-before"
# Change the source icon so the next launch wants to re-copy it.
printf 'changed' >>"$APPDIR/usr/share/icons/hicolor/256x256/apps/$APP_ID.png"
REAL_CP="$(command -v cp)" ICON_ROOT="$ICON_ROOT" ICON_MARK="$TMP/icon-mark" \
  PATH="$TMP/cp-stub:$PATH" "$APPDIR/AppRun" >/dev/null 2>"$TMP/icon-err" \
  || fail "launch blocked by the interrupted icon copy"
[[ -f "$TMP/icon-mark" ]] || fail "icon copy was not interrupted (stub never ran)"
if ! diff -r "$ICON_ROOT" "$TMP/icons-before" >"$TMP/icon-diff"; then
  fail "interrupted icon copy changed the published icon tree: $(cat "$TMP/icon-diff")"
fi
# The next normal launch still refreshes the icon (best-effort self-healing kept).
"$APPDIR/AppRun" >/dev/null || fail "launch after icon fault injection exited non-zero"
cmp -s "$icon" "$APPDIR/usr/share/icons/hicolor/256x256/apps/$APP_ID.png" \
  || fail "icon not refreshed after the interrupted copy"
echo "interrupted icon copy keeps the published icons ok"

echo "AppRun desktop integration ok"
