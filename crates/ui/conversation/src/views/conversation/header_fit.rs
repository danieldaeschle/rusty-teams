use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::*;

use super::{HEADER_GAP, HEADER_PADDING};

/// The title keeps at least this much room before the chat header folds its buttons into the
/// More menu. A shorter title keeps its own width.
pub const TITLE_MIN_WIDTH: f32 = 120.;
/// Gap between the title text and its External badge or rename button.
pub(super) const TITLE_EXTRAS_GAP: f32 = 2.;

/// What the chat header needs to show every button and still leave the title readable.
///
/// Measured only while the header shows every button, so a folded header keeps the width the
/// full one needs and does not flip back and forth. Each chat keeps its own width, so going back
/// to a chat folds its header from the first frame.
#[derive(Default)]
pub(super) struct HeaderFit {
    measuring: RefCell<Option<String>>,
    needed: RefCell<HashMap<String, f32>>,
    header_left: Rc<Cell<f32>>,
    title: Rc<Cell<f32>>,
    title_extras: Rc<Cell<f32>>,
    tabs_slot: Rc<Cell<f32>>,
    /// The tabs that always show, without the ones people added.
    tabs: Rc<Cell<f32>>,
    folded_tabs: Cell<f32>,
    /// Room for tabs beside the title, also while the header is folded.
    tab_room: Rc<Cell<f32>>,
    content_end: Rc<Cell<f32>>,
}

impl HeaderFit {
    /// Width the header of `chat_id` needs to show every button, or `None` before it was drawn
    /// in full once.
    pub(super) fn needed_width(&self, chat_id: &str, title_width: f32) -> Option<f32> {
        if self.measuring.borrow().as_deref() == Some(chat_id) && self.content_end.get() > 0. {
            let content = self.content_end.get() - self.header_left.get() + HEADER_PADDING;
            let tab_slack = (self.tabs_slot.get() - self.folded_tabs_width()).max(0.);
            self.needed.borrow_mut().insert(
                chat_id.to_owned(),
                content - self.title.get() - tab_slack + self.title_extras_room(),
            );
        }
        let title_room = title_width.min(TITLE_MIN_WIDTH);
        self.needed
            .borrow()
            .get(chat_id)
            .map(|without_title| without_title + title_room)
    }

    /// The room of the badge and the rename button beside the title.
    pub(super) fn title_extras_room(&self) -> f32 {
        match self.title_extras.get() {
            width if width > 0. => width + TITLE_EXTRAS_GAP,
            _ => 0.,
        }
    }

    /// Marks the coming measurements as belonging to `chat_id`. True when that is a change, so
    /// the caller draws once more with the new widths.
    pub(super) fn measure(&self, chat_id: &str) -> bool {
        let mut measuring = self.measuring.borrow_mut();
        if measuring.as_deref() == Some(chat_id) {
            return false;
        }
        *measuring = Some(chat_id.to_owned());
        self.content_end.set(0.);
        true
    }

    /// Forgets the slot of the tabs when this frame does not draw it beside the title. Its recorder
    /// does not run then, so a value from an earlier layout would stay.
    pub(super) fn drawing(&self, inline_tabs: bool) {
        if !inline_tabs {
            self.tabs_slot.set(0.);
        }
    }

    /// True when the title had extras until now, so the caller draws once more without their room.
    pub(super) fn drawing_title_extras(&self, title_extras: bool) -> bool {
        !title_extras && self.title_extras.replace(0.) > 0.
    }

    /// `folded` is the room the added tabs need when they are all in their menu.
    pub(super) fn folded_tabs(&self, folded: f32) {
        self.folded_tabs.set(folded);
    }

    /// The width of the tabs with the added ones in their menu.
    pub(super) fn folded_tabs_width(&self) -> f32 {
        self.tabs.get() + self.folded_tabs.get()
    }

    /// How narrow the tabs can get by folding the added ones, `None` when there is none to fold:
    /// without it the tabs drawn for a wider window would keep their room from the title.
    pub(super) fn folded_width(&self) -> Option<f32> {
        (self.folded_tabs.get() > 0.).then(|| self.folded_tabs_width())
    }

    pub(super) fn tab_room(&self) -> f32 {
        self.tab_room.get()
    }

    pub(super) fn record_tab_room(&self) -> impl IntoElement {
        record(&self.tab_room, |bounds| f32::from(bounds.size.width))
    }

    pub(super) fn record_header(&self) -> impl IntoElement {
        record(&self.header_left, start_edge)
    }

    pub(super) fn record_title(&self) -> impl IntoElement {
        record(&self.title, |bounds| f32::from(bounds.size.width))
    }

    pub(super) fn record_title_extras(&self) -> impl IntoElement {
        record(&self.title_extras, |bounds| f32::from(bounds.size.width))
    }

    pub(super) fn record_tabs_slot(&self) -> impl IntoElement {
        record(&self.tabs_slot, |bounds| f32::from(bounds.size.width))
    }

    pub(super) fn record_tabs(&self) -> impl IntoElement {
        record(&self.tabs, |bounds| f32::from(bounds.size.width))
    }

    /// A zero-width last child: its left edge is where the header's content ends, also when the
    /// content runs past the header. The negative margin takes back the header's gap before it.
    pub(super) fn content_end_marker(&self) -> impl IntoElement {
        div()
            .relative()
            .flex_none()
            .w(px(0.))
            .h_full()
            .ml(px(-HEADER_GAP))
            .child(record(&self.content_end, start_edge))
    }
}

/// Grows in reading direction, so that two of them can be compared.
fn start_edge(bounds: Bounds<Pixels>) -> f32 {
    f32::from(if mirrored() {
        -bounds.right()
    } else {
        bounds.left()
    })
}

fn record(cell: &Rc<Cell<f32>>, measure: fn(Bounds<Pixels>) -> f32) -> impl IntoElement {
    let cell = cell.clone();
    canvas(
        move |bounds, window, _| {
            let measured = measure(bounds);
            if (measured - cell.replace(measured)).abs() > 0.5 {
                window.request_animation_frame();
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

#[cfg(test)]
mod tests {
    use super::{HEADER_PADDING, HeaderFit, TITLE_EXTRAS_GAP, TITLE_MIN_WIDTH};

    const LONG_TITLE: f32 = 300.;
    const SHORT_TITLE: f32 = 27.;

    fn drawn(fit: &HeaderFit, chat_id: &str, title: f32, tabs_slot: f32, tabs: f32, end: f32) {
        fit.measure(chat_id);
        fit.header_left.set(100.);
        fit.title.set(title);
        fit.tabs_slot.set(tabs_slot);
        fit.tabs.set(tabs);
        fit.content_end.set(end);
    }

    #[test]
    fn a_squeezed_title_still_gets_its_minimum() {
        let fit = HeaderFit::default();
        drawn(&fit, "chat", 0., 150., 150., 800.);
        let content = 800. - 100. + HEADER_PADDING;
        assert_eq!(
            fit.needed_width("chat", LONG_TITLE),
            Some(content + TITLE_MIN_WIDTH)
        );
    }

    #[test]
    fn spare_room_the_tabs_took_is_not_needed() {
        let fit = HeaderFit::default();
        drawn(&fit, "chat", 200., 400., 150., 900.);
        let content = 900. - 100. + HEADER_PADDING;
        assert_eq!(
            fit.needed_width("chat", LONG_TITLE),
            Some(content - 200. - 250. + TITLE_MIN_WIDTH)
        );
    }

    #[test]
    fn added_tabs_keep_the_room_of_their_menu() {
        let fit = HeaderFit::default();
        drawn(&fit, "chat", 200., 400., 150., 900.);
        let without = fit.needed_width("chat", LONG_TITLE).expect("measured");
        fit.folded_tabs(48.);
        assert_eq!(fit.needed_width("chat", LONG_TITLE), Some(without + 48.));
    }

    #[test]
    fn a_short_title_needs_only_its_own_width() {
        let fit = HeaderFit::default();
        drawn(&fit, "chat", 0., 0., 0., 600.);
        let long = fit.needed_width("chat", LONG_TITLE).expect("measured");
        let short = fit.needed_width("chat", SHORT_TITLE).expect("measured");
        assert!(short < long, "{short} is not below {long}");
    }

    #[test]
    fn a_header_without_inline_tabs_drops_the_tab_room_of_an_earlier_one() {
        let fit = HeaderFit::default();
        drawn(&fit, "wide", 200., 400., 150., 900.);
        drawn(&fit, "group", 0., 400., 150., 700.);
        fit.drawing(false);
        let content = 700. - 100. + HEADER_PADDING;
        assert_eq!(
            fit.needed_width("group", LONG_TITLE),
            Some(content + TITLE_MIN_WIDTH)
        );
    }

    #[test]
    fn the_rename_button_and_badges_keep_their_room() {
        let fit = HeaderFit::default();
        drawn(&fit, "group", 0., 0., 0., 600.);
        fit.title_extras.set(28.);
        let content = 600. - 100. + HEADER_PADDING;
        assert_eq!(
            fit.needed_width("group", SHORT_TITLE),
            Some(content + 28. + TITLE_EXTRAS_GAP + SHORT_TITLE)
        );
        fit.drawing_title_extras(false);
        assert_eq!(
            fit.needed_width("group", SHORT_TITLE),
            Some(content + SHORT_TITLE)
        );
    }

    #[test]
    fn each_chat_keeps_its_own_width() {
        let fit = HeaderFit::default();
        drawn(&fit, "first", 0., 0., 0., 600.);
        let first = fit.needed_width("first", LONG_TITLE);
        assert!(fit.measure("second"));
        assert_eq!(fit.needed_width("second", LONG_TITLE), None);
        assert!(!fit.measure("second"));
        assert_eq!(fit.needed_width("first", LONG_TITLE), first);
    }
}
