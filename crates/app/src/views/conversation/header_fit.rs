use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui_kit::*;

use super::{HEADER_GAP, HEADER_PADDING};

/// The title keeps at least this much room before the chat header folds its buttons into the
/// More menu.
pub(super) const TITLE_MIN_WIDTH: f32 = 120.;

/// What the chat header needs to show every button and still leave the title readable.
///
/// Measured only while the header shows every button, so the folded header keeps the width the
/// full one needs and does not flip back and forth.
#[derive(Default)]
pub(super) struct HeaderFit {
    chat_id: RefCell<Option<String>>,
    header_left: Rc<Cell<f32>>,
    title: Rc<Cell<f32>>,
    tabs_slot: Rc<Cell<f32>>,
    tabs: Rc<Cell<f32>>,
    content_end: Rc<Cell<f32>>,
}

impl HeaderFit {
    /// Width the header needs to show every button, or `None` before `chat_id` was measured.
    pub(super) fn needed_width(&self, chat_id: &str) -> Option<f32> {
        if self.chat_id.borrow().as_deref() != Some(chat_id) || self.content_end.get() <= 0. {
            return None;
        }
        let content = self.content_end.get() - HEADER_GAP - self.header_left.get() + HEADER_PADDING;
        let tab_slack = (self.tabs_slot.get() - self.tabs.get()).max(0.);
        Some(content - self.title.get() - tab_slack + TITLE_MIN_WIDTH)
    }

    /// Marks the coming measurements as belonging to `chat_id`. True when that is a change, so
    /// the caller draws once more with the new widths.
    pub(super) fn measure_for(&self, chat_id: &str) -> bool {
        let mut measured = self.chat_id.borrow_mut();
        if measured.as_deref() == Some(chat_id) {
            return false;
        }
        *measured = Some(chat_id.to_owned());
        self.content_end.set(0.);
        true
    }

    pub(super) fn record_header(&self) -> impl IntoElement {
        record(&self.header_left, |bounds| f32::from(bounds.left()))
    }

    pub(super) fn record_title(&self) -> impl IntoElement {
        record(&self.title, |bounds| f32::from(bounds.size.width))
    }

    pub(super) fn record_tabs_slot(&self) -> impl IntoElement {
        record(&self.tabs_slot, |bounds| f32::from(bounds.size.width))
    }

    pub(super) fn record_tabs(&self) -> impl IntoElement {
        record(&self.tabs, |bounds| f32::from(bounds.size.width))
    }

    /// A zero-width last child: its left edge is where the header's content ends, also when the
    /// content runs past the header.
    pub(super) fn content_end_marker(&self) -> impl IntoElement {
        div()
            .relative()
            .flex_none()
            .w(px(0.))
            .h_full()
            .child(record(&self.content_end, |bounds| f32::from(bounds.left())))
    }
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
    use super::{HEADER_GAP, HEADER_PADDING, HeaderFit, TITLE_MIN_WIDTH};

    fn fit(left: f32, title: f32, tabs_slot: f32, tabs: f32, end: f32) -> HeaderFit {
        let fit = HeaderFit::default();
        fit.measure_for("chat");
        fit.header_left.set(left);
        fit.title.set(title);
        fit.tabs_slot.set(tabs_slot);
        fit.tabs.set(tabs);
        fit.content_end.set(end);
        fit
    }

    #[test]
    fn a_squeezed_title_counts_as_its_minimum() {
        let fit = fit(100., 0., 150., 150., 800. + HEADER_GAP);
        let content = 800. - 100. + HEADER_PADDING;
        assert_eq!(fit.needed_width("chat"), Some(content + TITLE_MIN_WIDTH));
    }

    #[test]
    fn room_the_tabs_took_from_spare_width_is_not_needed() {
        let fit = fit(0., 200., 400., 150., 900. + HEADER_GAP);
        let content = 900. + HEADER_PADDING;
        assert_eq!(
            fit.needed_width("chat"),
            Some(content - 200. - 250. + TITLE_MIN_WIDTH)
        );
    }

    #[test]
    fn another_chat_has_no_width_until_it_was_drawn() {
        let fit = fit(0., 200., 0., 0., 500.);
        assert_eq!(fit.needed_width("other"), None);
        assert!(fit.measure_for("other"));
        assert_eq!(fit.needed_width("other"), None);
        assert!(!fit.measure_for("other"));
    }
}
