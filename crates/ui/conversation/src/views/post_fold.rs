use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::theme;

pub const POST_FOLD_TAG: &str = "post-fold";
pub const POST_FOLD_BUTTON_TAG: &str = "post-fold/button";

/// The heights at which Teams cuts a post and a reply in a channel.
pub const POST_HEIGHT: f32 = 200.;
pub const REPLY_HEIGHT: f32 = 80.;

#[derive(Default)]
struct Folds {
    open: HashSet<String>,
    heights: HashMap<String, f32>,
}

/// Which long posts are open, and how high each one is in full.
#[derive(Clone, Default)]
pub struct PostFolds(Rc<RefCell<Folds>>);

impl PostFolds {
    pub fn is_open(&self, key: &str) -> bool {
        self.0.borrow().open.contains(key)
    }

    pub fn open(&self, key: &str) -> bool {
        self.0.borrow_mut().open.insert(key.to_owned())
    }

    fn toggle(&self, key: &str) {
        let mut folds = self.0.borrow_mut();
        if !folds.open.remove(key) {
            folds.open.insert(key.to_owned());
        }
    }

    fn is_long(&self, key: &str, limit: f32) -> bool {
        self.0
            .borrow()
            .heights
            .get(key)
            .is_some_and(|height| *height > limit)
    }

    /// Whether the lower end of the post is hidden.
    pub fn cuts(&self, key: &str, limit: f32) -> bool {
        self.is_long(key, limit) && !self.is_open(key)
    }

    /// True when the post turned from short to long or back.
    fn measured(&self, key: &str, height: f32, limit: f32) -> bool {
        let before = self.is_long(key, limit);
        self.0.borrow_mut().heights.insert(key.to_owned(), height);
        before != (height > limit)
    }
}

#[derive(Clone)]
pub struct PostFold {
    pub folds: PostFolds,
    pub refresh: Rc<dyn Fn(&mut App)>,
}

pub fn folded(content: Div, key: &str, limit: f32, fold: &PostFold) -> Div {
    let open = fold.folds.is_open(key);
    let long = fold.folds.is_long(key, limit);
    let (measured, measured_key) = (fold.clone(), key.to_owned());
    let measure = canvas(
        move |bounds, _, cx| {
            let height = bounds.size.height.as_f32();
            if measured.folds.measured(&measured_key, height, limit) {
                let refresh = measured.refresh.clone();
                cx.defer(move |cx| refresh(cx));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0();
    let (pressed, pressed_key) = (fold.clone(), key.to_owned());
    v_flex()
        .w_full()
        .min_w_0()
        .gap(px(4.))
        .child(
            v_flex()
                .debug_selector(|| POST_FOLD_TAG.into())
                .w_full()
                .when(!open, |cut| cut.max_h(px(limit)).overflow_hidden())
                .child(content.relative().w_full().flex_none().child(measure)),
        )
        .when(long, |block| {
            let label = tr(if open {
                "conversation.see_less"
            } else {
                "conversation.see_more"
            });
            block.child(
                div().flex().child(
                    div()
                        .id(ElementId::Name(format!("post-fold-{key}").into()))
                        .debug_selector(|| POST_FOLD_BUTTON_TAG.into())
                        .cursor_pointer()
                        .text_size(theme::text_label())
                        .text_color(theme::accent_text())
                        .hover(|button| button.underline())
                        .button_named(label.clone())
                        .on_press(move |_, _, cx| {
                            pressed.folds.toggle(&pressed_key);
                            (pressed.refresh)(cx);
                        })
                        .child(label),
                ),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::{POST_HEIGHT, PostFolds};

    #[test]
    fn a_post_is_long_only_above_the_limit() {
        let folds = PostFolds::default();
        assert!(!folds.measured("a", 200., POST_HEIGHT));
        assert!(folds.measured("a", 201., POST_HEIGHT));
        assert!(!folds.measured("a", 300., POST_HEIGHT));
        assert!(folds.measured("a", 90., POST_HEIGHT));
    }

    #[test]
    fn a_press_opens_and_closes_a_post() {
        let folds = PostFolds::default();
        folds.toggle("a");
        assert!(folds.is_open("a"));
        folds.toggle("a");
        assert!(!folds.is_open("a"));
    }
}
