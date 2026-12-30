# The settings file

Theme, colours, zoom and font are in one file for all your accounts on this computer. You can edit it by hand, and keep it with your dotfiles.

| System | File |
|---|---|
| Linux | `~/.config/rusty-teams/settings.toml` |
| macOS | `~/Library/Application Support/rusty-teams/settings.toml` |
| Windows | `%APPDATA%\rusty-teams\settings.toml` |

The app writes it as soon as you change one of these settings.

```toml
theme = "light"            # dark, light, system, contrast
color_scheme = "teams"     # rusty-teams, teams or the id of your own scheme
zoom = 110                 # percent, 50 to 400
font = "teams"             # teams or system

# Started with --account work
[accounts.work]
color_scheme = "rusty-teams"
```

- What you leave out has its default: `dark`, `rusty-teams`, 100 percent, and the font `system` on Linux or `teams` elsewhere.
- A change counts at once, without a restart.
- Your comments and the order stay when the app changes a value.
- The file can be a link. When it cannot be written, a change in the app lasts until the restart.
- Mistakes are shown in **Settings > Appearance and accessibility**, with the name of the setting.

`RUSTY_TEAMS_SETTINGS_FILE` names another file. The same settings can be changed with [`teams setting`](command-line.md#settings-of-this-device).
