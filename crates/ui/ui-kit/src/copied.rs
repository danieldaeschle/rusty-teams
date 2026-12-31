//! "Copied" at a copy button, drawn and said for a moment after the press.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use gpui_kit::*;

use crate::spoken::announcement;
use app_base::ui_locale::tr;

const COPIED_SHOWN: Duration = Duration::from_millis(1500);

// shortcut: one "Copied" at a time app-wide, which is all a click can produce.
// The click number lets a later click on the same button keep "Copied" for its full time.
thread_local! {
    static COPIED_BUTTON: RefCell<Option<(String, u64)>> = const { RefCell::new(None) };
    static COPY_CLICKS: Cell<u64> = const { Cell::new(0) };
}

/// Copies the text and shows "Copied" at this button. The name must differ from that of every
/// other copy button on the screen.
pub fn copy_at_button(button: &str, text: String, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    show_copied(button.to_owned(), cx);
}

pub fn is_copied(button: &str) -> bool {
    copy_click(button).is_some()
}

/// The words on a copy button. Its spoken name should stay the same all the time.
pub fn copy_label(button: &str, label: String) -> String {
    match is_copied(button) {
        true => tr("common.copied"),
        false => label,
    }
}

/// Belongs beside the button. Nothing is drawn.
pub fn copied_news(button: &str) -> Option<impl IntoElement> {
    copy_click(button).map(|click| announcement(("copied", click), tr("common.copied")))
}

fn copy_click(button: &str) -> Option<u64> {
    COPIED_BUTTON.with_borrow(|shown| {
        let (copied, click) = shown.as_ref()?;
        (copied == button).then_some(*click)
    })
}

fn show_copied(button: String, cx: &mut App) {
    let click = COPY_CLICKS.get() + 1;
    COPY_CLICKS.set(click);
    COPIED_BUTTON.set(Some((button, click)));
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(COPIED_SHOWN).await;
        let ended =
            COPIED_BUTTON.with_borrow_mut(|shown| shown.take_if(|copied| copied.1 == click));
        if ended.is_some() {
            cx.update(|cx| cx.refresh_windows());
        }
    })
    .detach();
}
