# gpui-pre-linux 0.3.8 patches

Upstream: crates.io `gpui-pre-linux 0.3.8`. Wired in via `[patch.crates-io]` in the root `Cargo.toml`.

## Changed files

| File | Change | Why |
|---|---|---|
| `src/linux/wayland/window.rs` | `WaylandSurfaceState::new` sets the toplevel's title and app id right after `get_toplevel`, instead of `WaylandWindowState::new` setting them after the renderer is created | Creating the wgpu renderer can take seconds; until the app id arrives, GNOME taskbars (Dash to Panel, Simple Taskbar) show the new window as an unknown app without an icon |
