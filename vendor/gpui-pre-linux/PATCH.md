# gpui-pre-linux 0.3.8 patches

Upstream: crates.io `gpui-pre-linux 0.3.8`. Wired in via `[patch.crates-io]` in the root `Cargo.toml`.

## Changed files

| File | Change | Why |
|---|---|---|
| `src/linux/wayland/window.rs` | `WaylandSurfaceState::new` sets the toplevel's title and app id right after `get_toplevel`, instead of `WaylandWindowState::new` setting them after the renderer is created | Creating the wgpu renderer can take seconds; until the app id arrives, GNOME taskbars (Dash to Panel, Simple Taskbar) show the new window as an unknown app without an icon |
| `src/linux/wayland/window.rs` | `configure_size` (unit-tested): a non-resizable toplevel keeps its own size on a plain configure, follows the compositor while tiled or maximized, and returns to `own_size` (the size the app last set while floating, in `PlatformWindow::resize`) on unmaximize and untile | GNOME re-sends the size it saw at mapping on every focus change, which shrank grown toast and call cards back; restoring the app's size keeps the movable Mini and Gallery windows from staying screen-sized after a maximize or tile |
| `src/linux/wayland/window.rs` | `WaylandWindowState::set_geometry_from_bounds`; `PlatformWindow::resize` sets the window geometry again from the new bounds after the async resize | a configure acked between the resize call and the bounds update set the geometry from the old size, so the compositor showed the window clipped |
| `src/linux/x11/window.rs` | `set_wm_hints` writes the `_NET_WM_STATE` property itself until `map_window` ran (`map_requested`), instead of sending the state message; `zoom` and `toggle_fullscreen` go through it | `Window::new` maximizes before it maps the window; xfwm4 ignores a state message for an unmapped window, so a window saved as maximized reopened windowed on XFCE |
| `src/linux/x11/client.rs`, `src/linux/x11/xsettings.rs` | `get_scale_factor` reads `Xft/DPI` from the XSETTINGS manager (unit-tested parser) when there is no `Xft.dpi` X resource, before the RandR physical-size guess | GNOME publishes its DPI through XSETTINGS only, so the guess scaled the app to 1.75 on a 1080p laptop panel the desktop draws at 1.0 |
| `src/linux/x11/clipboard.rs` | `get_any` returns the text next to a picture when the clipboard has both (`decode_text`) | LibreOffice and other office apps offer copied cells as a picture, text and HTML; with the picture alone the composer pasted an image instead of the table |
| `src/linux/wayland/client.rs` | `axis_source` is an `Option` that belongs to one pointer frame and is taken at `Frame`; a frame without a source scrolls by its pixels, or by its steps when it has both | naming the source is optional: remote desktops (krfb through the portal and KWin) send a plain `axis` event, which was dropped because the source started as `Wheel` and stayed at the last value |
