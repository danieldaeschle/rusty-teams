//! When each quick view shows above the chat list, as in Teams: always, when unread, or never.

use gpui_kit::Context;
use store::Store;

use crate::app_state::{AppEvent, AppState, QuickView};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum QuickViewDisplay {
    #[default]
    Always,
    WhenUnread,
    Hidden,
}

impl QuickViewDisplay {
    pub fn label(self) -> String {
        app_base::ui_locale::tr(match self {
            QuickViewDisplay::Always => "sidebar.quick_view_always",
            QuickViewDisplay::WhenUnread => "sidebar.quick_view_unread",
            QuickViewDisplay::Hidden => "sidebar.quick_view_hide",
        })
    }

    fn as_meta(self) -> &'static str {
        match self {
            QuickViewDisplay::Always => "always",
            QuickViewDisplay::WhenUnread => "unread",
            QuickViewDisplay::Hidden => "hide",
        }
    }

    fn from_meta(stored: Option<&str>) -> Self {
        match stored {
            Some("unread") => QuickViewDisplay::WhenUnread,
            Some("hide") => QuickViewDisplay::Hidden,
            _ => QuickViewDisplay::Always,
        }
    }
}

impl QuickView {
    pub const ALL: [QuickView; 4] = [
        QuickView::Mentions,
        QuickView::Drafts,
        QuickView::Saved,
        QuickView::Reminders,
    ];

    fn display_key(self) -> &'static str {
        match self {
            QuickView::Mentions => "sidebar.quick_view.mentions",
            QuickView::Drafts => "sidebar.quick_view.drafts",
            QuickView::Saved => "sidebar.quick_view.saved",
            QuickView::Reminders => "sidebar.quick_view.reminders",
        }
    }

    /// Only mentions can be unread.
    pub fn displays(self) -> &'static [QuickViewDisplay] {
        match self {
            QuickView::Mentions => &[
                QuickViewDisplay::Always,
                QuickViewDisplay::WhenUnread,
                QuickViewDisplay::Hidden,
            ],
            QuickView::Drafts | QuickView::Saved | QuickView::Reminders => {
                &[QuickViewDisplay::Always, QuickViewDisplay::Hidden]
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QuickViewDisplays {
    mentions: QuickViewDisplay,
    drafts: QuickViewDisplay,
    saved: QuickViewDisplay,
    reminders: QuickViewDisplay,
}

impl QuickViewDisplays {
    pub(crate) fn stored(store: &Store) -> Self {
        let mut displays = QuickViewDisplays::default();
        for view in QuickView::ALL {
            let stored = store.meta(view.display_key()).ok().flatten();
            *displays.slot(view) = QuickViewDisplay::from_meta(stored.as_deref());
        }
        displays
    }

    fn slot(&mut self, view: QuickView) -> &mut QuickViewDisplay {
        match view {
            QuickView::Mentions => &mut self.mentions,
            QuickView::Drafts => &mut self.drafts,
            QuickView::Saved => &mut self.saved,
            QuickView::Reminders => &mut self.reminders,
        }
    }

    pub fn of(mut self, view: QuickView) -> QuickViewDisplay {
        *self.slot(view)
    }

    /// The view on screen stays in the list until the user leaves it.
    pub fn shows(self, view: QuickView, unread: bool, open: bool) -> bool {
        open || match self.of(view) {
            QuickViewDisplay::Always => true,
            QuickViewDisplay::WhenUnread => unread,
            QuickViewDisplay::Hidden => false,
        }
    }
}

impl AppState {
    pub fn set_quick_view_display(
        &mut self,
        view: QuickView,
        display: QuickViewDisplay,
        cx: &mut Context<Self>,
    ) {
        if self.quick_view_displays.of(view) == display {
            return;
        }
        *self.quick_view_displays.slot(view) = display;
        let _ = self.store.set_meta(view.display_key(), display.as_meta());
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use store::Store;

    use super::{QuickViewDisplay, QuickViewDisplays};
    use crate::app_state::QuickView;

    #[test]
    fn each_quick_view_keeps_its_own_choice() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(
            QuickViewDisplays::stored(&store),
            QuickViewDisplays::default()
        );
        store
            .set_meta(
                QuickView::Saved.display_key(),
                QuickViewDisplay::Hidden.as_meta(),
            )
            .unwrap();
        store
            .set_meta(
                QuickView::Mentions.display_key(),
                QuickViewDisplay::WhenUnread.as_meta(),
            )
            .unwrap();
        let displays = QuickViewDisplays::stored(&store);
        assert_eq!(
            displays.of(QuickView::Mentions),
            QuickViewDisplay::WhenUnread
        );
        assert_eq!(displays.of(QuickView::Drafts), QuickViewDisplay::Always);
        assert_eq!(displays.of(QuickView::Saved), QuickViewDisplay::Hidden);
    }

    #[test]
    fn a_hidden_view_shows_while_it_is_open() {
        let displays = QuickViewDisplays {
            mentions: QuickViewDisplay::WhenUnread,
            drafts: QuickViewDisplay::Hidden,
            saved: QuickViewDisplay::Always,
            reminders: QuickViewDisplay::Always,
        };
        assert!(!displays.shows(QuickView::Mentions, false, false));
        assert!(displays.shows(QuickView::Mentions, true, false));
        assert!(!displays.shows(QuickView::Drafts, true, false));
        assert!(displays.shows(QuickView::Drafts, false, true));
        assert!(displays.shows(QuickView::Saved, false, false));
    }
}
