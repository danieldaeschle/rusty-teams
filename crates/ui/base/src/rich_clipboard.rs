use std::sync::{Mutex, PoisonError};

use gpui_kit::{App, ClipboardItem};

/// On Linux the text is served from this object for as long as another program may paste it.
static CLIPBOARD: Mutex<Option<arboard::Clipboard>> = Mutex::new(None);

/// Text with its formatting for other programs; plain text alone where that fails.
pub fn write(text: String, html: String, cx: &mut App) {
    if !cx.is_test() && write_both(&text, &html) {
        return;
    }
    cx.write_to_clipboard(ClipboardItem::new_string(text));
}

fn write_both(text: &str, html: &str) -> bool {
    let mut clipboard = CLIPBOARD.lock().unwrap_or_else(PoisonError::into_inner);
    if clipboard.is_none() {
        *clipboard = arboard::Clipboard::new().ok();
    }
    let Some(open) = clipboard.as_mut() else {
        return false;
    };
    match open.set().html(html, Some(text)) {
        Ok(()) => true,
        Err(error) => {
            log::warn!("copying with formatting failed: {error}");
            false
        }
    }
}
