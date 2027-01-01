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
    static COPIED_BUTTON: RefCell<Option<(CopyButton, u64)>> = const { RefCell::new(None) };
    static COPY_CLICKS: Cell<u64> = const { Cell::new(0) };
}

/// A button by its place and what it copies: with another text it was not pressed yet. The place
/// must differ from that of every other copy button on the screen.
#[derive(Clone, PartialEq, Eq)]
pub struct CopyButton {
    place: SharedString,
    text: SharedString,
}

impl CopyButton {
    pub fn new(place: impl Into<SharedString>, text: impl Into<SharedString>) -> Self {
        CopyButton {
            place: place.into(),
            text: text.into(),
        }
    }

    /// Copies the text and shows "Copied" at this button.
    pub fn copy(&self, cx: &mut App) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.text.to_string()));
        show_copied(self.clone(), cx);
    }

    pub fn is_copied(&self) -> bool {
        self.copy_click().is_some()
    }

    /// The words on the button. Its spoken name should stay the same all the time.
    pub fn label(&self, label: String) -> String {
        match self.is_copied() {
            true => tr("common.copied"),
            false => label,
        }
    }

    /// Belongs beside the button. Nothing is drawn.
    pub fn news(&self) -> Option<impl IntoElement + use<>> {
        let click = self.copy_click()?;
        Some(announcement(("copied", click), tr("common.copied")))
    }

    fn copy_click(&self) -> Option<u64> {
        COPIED_BUTTON.with_borrow(|shown| {
            let (copied, click) = shown.as_ref()?;
            (copied == self).then_some(*click)
        })
    }
}

fn show_copied(button: CopyButton, cx: &mut App) {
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

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;

    use super::{COPIED_SHOWN, CopyButton};

    /// The same place can show another link, code or call right after the press.
    #[gpui_kit::test]
    fn only_the_copied_text_counts_as_copied(cx: &mut TestAppContext) {
        let first = CopyButton::new("copy-link", "https://example.com/a");
        let next = CopyButton::new("copy-link", "https://example.com/b");
        let beside = CopyButton::new("copy-code", "https://example.com/a");
        cx.update(|cx| first.copy(cx));
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some("https://example.com/a"));
        assert!(first.is_copied() && !next.is_copied() && !beside.is_copied());

        cx.update(|cx| next.copy(cx));
        assert!(next.is_copied() && !first.is_copied());
        cx.executor().advance_clock(COPIED_SHOWN);
        cx.run_until_parked();
        assert!(!next.is_copied());
    }
}
