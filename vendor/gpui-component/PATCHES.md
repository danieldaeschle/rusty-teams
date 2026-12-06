# gpui-component 0.7.1 patches

Upstream: crates.io `gpui-component 0.7.1`. Wired in via `[patch.crates-io]` in the root `Cargo.toml`.

| File | Change | Why |
|---|---|---|
| `src/styled.rs` | `popover_style`: no `.shadow(popover_shadow(..))`, radius `theme.radius_lg` | popups have no ring or shadow, radius 10 via `radius_lg` without touching buttons and inputs |
| `src/styled.rs` | `#[allow(dead_code)]` on `popover_shadow` | no caller left |
| `src/popover.rs` | `dropdown_popup`: no animated shadow, `cx` renamed `_cx`, drop `popover_shadow` import | same as `popover_style` |
| `src/menu/menu_item.rs` | hover and selected use `tokens.sidebar_accent` / `sidebar_accent_foreground` instead of `accent` | menu hover is `POPUP_HOVER`, `accent` stays for buttons and lists |
| `src/menu/popup_menu.rs` | separator `border_b(1px)` in `tokens.sidebar_accent` | 1px `POPUP_HOVER` line, full width |
| `src/menu/popup_menu.rs` | `PopupMenuItem::keep_open` / `keeps_open` for element items with an `on_click` handler: `confirm` runs the handler, re-renders and skips `dismiss`; `confirm` also skips items that are not clickable | switch rows in call menus toggle in place; Enter on a hovered disabled row did nothing visible but still triggered it |
| `src/menu/popup_menu.rs`, `src/menu/menu_item.rs` | `PopupMenuItem::inactive_when(Fn(&App) -> bool)` / `is_inactive` for element items, read on every render and at click time: `confirm` runs no handler and keeps the menu open, the row has no hover highlight and a default cursor, its content (check mark, icon, label) is dimmed to 0.4 opacity, keeps the arrow-key highlight and stays reachable by arrows | a row blocked by state that changes while the menu is open (the mic switches under Music mode, the standout row while the camera is off) looks and acts disabled and follows that state without reopening the menu |
| `src/menu/popup_menu.rs` | `PopupMenuItem::aria_label` for element items, used as the `menuitem` node's accessible name | element rows had no accessible name |
| `src/menu/popup_menu.rs`, `src/menu/menu_item.rs` | `PopupMenuItem::toggled_when(Fn(&App) -> bool)` / `is_toggled` for element items, read on every render: the row's node is a `menuitemcheckbox` with that toggled state | screen readers announce whether a switch row is on or off |
| `src/tooltip.rs` | no `border_1`, `border_color`, `shadow_md` | tooltips match borderless popups |
| `src/button/button.rs` | pointer cursor on every interactive button, not only link/text | consistent with the app's own clickable elements |
| `src/tooltip.rs` | `PopupTriggerTooltip` (`popup_trigger_tooltip`, `popup_trigger_tooltip_text`): no tooltip while the element's popup is open | a tooltip never covers the menu its trigger opened, and does not come back while it is open |
| `src/button/button.rs` | no managed tooltip while the button is held `open` by its popover or dropdown menu | same, for Button triggers |
| `src/tooltip.rs` | managed tooltip requests carry a liveness token from the trigger's element state (`while_alive`); `TOOLTIP_DEBUG_SELECTOR` on `Tooltip` | a tooltip closes when its trigger is no longer rendered (e.g. "Jump to newest" after the button vanished); tests find tooltips |
| `src/message_scroller.rs` | `wheel_mask(bool)` builder, default on; off skips the `ScrollableMask` child | the mask scrolls the list in the capture phase, so an editor inside a row (channel thread reply) never got the wheel |
| `src/message_scroller.rs` | `MessageScrollerState::item_bounds(index)` | the typing bubble sits right under the last row and sticks above the composer once that row scrolls away |
| `src/title_bar.rs` | no `TITLE_BAR_LEFT_PADDING` in fullscreen on macOS | macOS hides the traffic lights in fullscreen, the 80px inset left an empty gap before the title bar content |
