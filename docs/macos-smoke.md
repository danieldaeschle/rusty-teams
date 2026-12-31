# macOS smoke checklist

Run on a real Mac (`.app` from `scripts/build-macos.sh` or a release zip). Unit tests on the `macos-arm64` Forgejo runner cover picker frames and browser discovery; this list is the live gate for a daily-driver RC.

## Sign-in

1. No Google Chrome installed (or rename it) — only Helium / Edge / Brave / Vivaldi under `/Applications`.
2. Cold start without `--endpoint`: managed browser opens, splash shows a connecting phase, Microsoft login completes.
3. Quit and start again: sidebar paints from cache without a spinner wall; browser stays headless.
4. Second Dock click focuses the existing window (single instance).

## Calls and screen share

1. Echo / test call: mic and speaker work; hang up cleans up.
2. Start screen share: ScreenCaptureKit picker stays open until you pick or cancel (no portal-unavailable flash).
3. Pick a display or window: share banner shows; stop share leaves the call up.
4. Cancel the picker: no share, call stays connected, no error toast.
5. Prefer a second person for 1:1 ring / accept when available.
6. Camera on, no blur, standout, auto framing, brightness, or soft focus, and no share, for one minute. The call report (`host load`, every two seconds) names the threads that used CPU, says those effects are off, and states thermal state `nominal`, `fair`, `serious`, or `critical`. The next capture change follows the hottest thread in that report. This minute is the gate; it is not a substitute for guessing a GPU path.

## Desktop integration

1. Menu-bar tray icon appears; Open / presence / Quit work. "Hide this icon" removes it and opens Settings → General, also when the window was closed into the tray; the switch there brings it back.
2. Settings → General → Close to tray: close hides/reopens via the tray (new window path like Linux).
3. Settings → Notifications → "Use system notifications" on, then "Send test notification": macOS asks for permission and shows the test.
4. A chat message, a message reminder that comes due, a calendar invitation and a followed person's status each show in Notification Center. A click opens the message, the event or the chat. A new message of the same chat leaves the reminder there.
5. Notifications blocked in System Settings: the same alerts come as the app's own cards.
6. A ringing call, a meeting reminder and an agent result keep the app's own cards.

## Packaging

### Standard .app bundle

1. Ad hoc signed local build (no `MACOS_CODESIGN_IDENTITY`): TCC prompts for mic / camera / screen when first used. Each rebuild changes the code hash, so macOS may ask again; `tccutil reset ScreenCapture app.rusty-teams.teams` (or `Camera` / `Microphone`) clears a stale entry.
2. Signed + notarized build (when `MACOS_CODESIGN_IDENTITY` / `MACOS_NOTARY_PROFILE` are set): Gatekeeper opens without a right-click override.

### Nix

1. The default Nix app is ad hoc signed, like a local build. TCC prompts for mic / camera / screen when first used, and macOS may ask again after rebuilds because the code hash changes.
2. To keep permissions across rebuilds, opt in to the `stableMacIdentity` package: `nix build .#packages.aarch64-darwin.stableMacIdentity`. This uses a designated requirement containing only the bundle identifier. That is less safe than a Developer ID requirement: any program on the machine that ad-hoc signs itself with the same identifier could satisfy it and inherit the camera, microphone, and screen-recording permissions granted to Rusty Teams. Enable it only if that trade-off is acceptable. `tccutil reset ScreenCapture app.rusty-teams.teams` (or `Camera` / `Microphone`) clears a stale entry.

The compiled requirement is generated on macOS with Xcode Command Line Tools:

```sh
csreq -r '=identifier "app.rusty-teams.teams"' -b scripts/macos/rusty-teams-identifier.csreq
```

Regenerate it if the app's `CFBundleIdentifier` changes. To check a built app, run `codesign -d -r- "result/Applications/Rusty Teams.app/Contents/MacOS/teams"` and confirm the designated requirement uses that identifier.

## Report

Note the app version, the OS version, the browser used for sign-in, which checklist rows passed, and anything skipped. No real names, chats, ids or tokens in tickets or screenshots — use `--demo` for UI shots.
