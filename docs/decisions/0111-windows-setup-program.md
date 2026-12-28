# 0111 - Windows gets a setup program per user, made with Inno Setup

Status: accepted (2026-12-27), [#961](https://github.com/danieldaeschle/rusty-teams/issues/961)

## Context

On Windows there was only the bare `teams.exe`. It ran from the download folder, and Windows did not know it as an installed app, so there was nothing to uninstall.

## Decision

- A setup program per user beside the bare file: `%LOCALAPPDATA%\Programs\Rusty Teams`, start menu, Installed apps. No admin rights, so the app can go on replacing its own file when it updates.
- Made with Inno Setup (`packaging/windows/rusty-teams.iss`). The Windows machines of GitHub have it already.
- Its file name ends in `-setup.exe`. Every version of the app looks for an update by the ending `-windows-amd64.exe`, so it never takes the setup program for one.
- After an update the app writes its version into the list of installed apps.
- Uninstall closes the app and removes what belongs to this copy: files, waiting update, autostart, link handler. Entries of another copy stay.
- Messages, settings, sign-in and calendar passwords go only after a separate question. The default is to keep them. Without windows they stay, unless `/DELETEDATA` is given.

## Not done

- MSI. It would suit a company that rolls out the app centrally. Per user it brings nothing, and Windows Installer repairs files it installed, which gets in the way of an app that replaces itself.
- Signing, see [#876](https://github.com/danieldaeschle/rusty-teams/issues/876). Until then SmartScreen warns about the setup program as it does about the bare file.

## Test

`.github/workflows/windows-setup.yml` installs, updates and removes a small test program on a Windows machine of GitHub.
