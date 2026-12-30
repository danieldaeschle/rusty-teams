# gpui-pre-macos 0.3.8 patches

Upstream: crates.io `gpui-pre-macos 0.3.8`. Wired in via `[patch.crates-io]` in the root `Cargo.toml`.

## Changed files

| File | Change | Why |
|---|---|---|
| `src/window.rs` | Replace `accesskit_macos::SubclassingAdapter` with `accesskit_macos::Adapter` and implement `accessibilityChildren`, `accessibilityFocusedUIElement`, and `accessibilityHitTest:` directly on `GPUIView` (port of `zed-industries/zed#65186` / `zed-industries/gpui#163`); clear `windowState` ivar in `drop_window_state` and guard reads with `try_get_window_state` | `SubclassingAdapter::drop` unconditionally restores the view's Objective-C class via `object_setClass`, stripping the `NSKVONotifying_*` wrapper that AppKit's Touch Bar finder attaches on `nextResponder` and causing `-[_NSTouchBarFinderObservation invalidate]` to throw `NSRangeException` when closing a window or popup; clearing `windowState` before `[super dealloc]` avoids a dangling ivar pointer during teardown |
| `src/system_notifications.rs` | The action `rusty-reply` is a `UNTextInputNotificationAction`; its response carries the typed text after the action id | GPUI's notification API has no text input, and the message alerts need an inline reply |
| `src/window.rs` | `activate` takes the window out of the Dock first (`deminiaturize:`) | the app brings a minimized call window back with it |

The vendored `src/display_link.rs` contains bindings derived from
[display-link](https://github.com/BrainiumLLC/display-link).
The upstream MIT terms are in `LICENSE-display-link-MIT`.
