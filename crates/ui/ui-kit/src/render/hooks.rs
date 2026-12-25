use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::*;

#[derive(Clone, Copy)]
pub struct RenderHooks {
    pub open_profile_link: fn(&str, Point<Pixels>, &mut App) -> bool,
    pub jump_to_quoted: fn(String, &mut App),
    pub inline_image: fn(&str, &App) -> Option<std::path::PathBuf>,
    pub open_link: fn(&str, &mut App),
    pub copy_link: fn(&str, &mut App),
}

impl Global for RenderHooks {}

pub fn open_profile_link(url: &str, position: Point<Pixels>, cx: &mut App) -> bool {
    match cx.try_global::<RenderHooks>().copied() {
        Some(hooks) => (hooks.open_profile_link)(url, position, cx),
        None => false,
    }
}

pub fn is_openable_link(url: &str) -> bool {
    app_base::open_link::is_openable_url(url)
}

pub fn open_link(url: &str, cx: &mut App) {
    if !is_openable_link(url) {
        return;
    }
    match cx.try_global::<RenderHooks>().copied() {
        Some(hooks) => (hooks.open_link)(url, cx),
        None => app_base::open_link::open_url(cx, url),
    }
}

pub fn copy_link(url: &str, cx: &mut App) {
    let url = url.trim();
    match cx.try_global::<RenderHooks>().copied() {
        Some(hooks) => (hooks.copy_link)(url, cx),
        None => cx.write_to_clipboard(ClipboardItem::new_string(url.to_owned())),
    }
}

pub type QuoteJump = Rc<dyn Fn(String, &mut App)>;

thread_local! {
    static QUOTE_JUMP: RefCell<Option<QuoteJump>> = const { RefCell::new(None) };
}

/// Quotes drawn inside `draw` go to their message with `jump`: a view that shows another
/// conversation than the main window must not look for it there.
pub fn with_quote_jump<T>(jump: Option<QuoteJump>, draw: impl FnOnce() -> T) -> T {
    let outer = QUOTE_JUMP.replace(jump);
    let drawn = draw();
    QUOTE_JUMP.set(outer);
    drawn
}

pub fn quote_jump() -> QuoteJump {
    QUOTE_JUMP
        .with_borrow(Clone::clone)
        .unwrap_or_else(|| Rc::new(jump_in_main_window))
}

fn jump_in_main_window(message_id: String, cx: &mut App) {
    if let Some(hooks) = cx.try_global::<RenderHooks>().copied() {
        (hooks.jump_to_quoted)(message_id, cx);
    }
}

pub fn inline_image(url: &str, cx: &App) -> Option<std::path::PathBuf> {
    let hooks = cx.try_global::<RenderHooks>().copied()?;
    (hooks.inline_image)(url, cx)
}

#[cfg(test)]
mod tests {
    use super::{is_openable_link, quote_jump, with_quote_jump};

    #[gpui_kit::test]
    fn a_quote_jumps_where_it_was_drawn(cx: &mut gpui_kit::TestAppContext) {
        let jumped = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = jumped.clone();
        let own: super::QuoteJump =
            std::rc::Rc::new(move |message_id, _| seen.borrow_mut().push(message_id));
        let inside = with_quote_jump(Some(own), quote_jump);
        let outside = quote_jump();
        cx.update(|cx| {
            inside("quoted".into(), cx);
            outside("other".into(), cx);
        });
        assert_eq!(*jumped.borrow(), ["quoted"]);
    }

    #[test]
    fn only_web_mail_phone_and_teams_links_open() {
        assert!(is_openable_link("https://example.test/a"));
        assert!(is_openable_link(" HTTP://example.test"));
        assert!(is_openable_link("mailto:someone@example.test"));
        assert!(is_openable_link("msteams:/l/chat/0/0"));
        assert!(is_openable_link(
            "ms-word:ofe|u|https://example.test/a.docx"
        ));
        assert!(!is_openable_link("file:///etc/passwd"));
        assert!(!is_openable_link("search-ms:query=x"));
        assert!(!is_openable_link("javascript:alert(1)"));
        assert!(!is_openable_link("//example.test"));
    }
}
