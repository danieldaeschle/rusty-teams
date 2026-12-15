# gpui-pre-macos 0.3.8 patches

Upstream: crates.io `gpui-pre-macos 0.3.8`. Wired in via `[patch.crates-io]` in the root `Cargo.toml`.

| File | Change | Why |
|---|---|---|
| `src/window.rs` | Accessibility uses `accesskit_macos::Adapter` attached to `GPUIView` instead of `accesskit_macos::SubclassingAdapter`. `GPUIView` implements `accessibilityChildren`, `accessibilityFocusedUIElement` and `accessibilityHitTest:` itself and forwards them to the adapter, falling back to `NSView` when accessibility is off, not set up yet, or torn down. The adapter sits behind `Rc<RefCell<_>>` so these methods release the window state lock before calling into AccessKit | `SubclassingAdapter` swaps the content view's class at runtime and restores it when dropped. That corrupts the KVO isa-swizzling AppKit's Touch Bar support applies to the same view, so AppKit throws from `-[_NSTouchBarFinderObservation invalidate]` and the app aborts on Macs with a Touch Bar (issue 488). Port of zed-industries/zed#65186 (zed-industries/gpui#163) |
| `src/window.rs` | `drop_window_state` sets the `windowState` ivar to null before it frees the state | `dealloc_view` and `dealloc_window` left a dangling pointer in the ivar while `[super dealloc]` ran; the accessibility methods' null check now also covers teardown |

Drop this fork when a `gpui-pre-macos` release carries the upstream fix.
