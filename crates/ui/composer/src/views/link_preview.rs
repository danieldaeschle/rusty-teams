use crate::i18n::tr;
use crate::views::image_memory::preview as scaled_preview;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{LinkPreview, first_public_link};

use super::widgets::icon;
use crate::app_state::AppHandle;
use crate::data::Directory;
use crate::theme;

const CARD_WIDTH: f32 = 360.;
const THUMB_WIDTH: f32 = 112.;
const THUMB_WIDTH_COMPACT: f32 = 72.;
const THUMB_MAX_WIDTH_RATIO: f32 = 0.4;
const THUMB_MIN_HEIGHT: f32 = 48.;
const THUMB_MAX_HEIGHT: f32 = 112.;
const THUMB_RADIUS: f32 = 6.;
const CLOSE_SIZE: f32 = 28.;
const JOIN_CHIP_HEIGHT: f32 = 28.;

pub type CloseHandler = Rc<dyn Fn(&mut Window, &mut App)>;

pub fn thumbnail_size(declared: Option<(u32, u32)>, width: f32) -> (f32, f32) {
    let aspect = declared.map_or(0.6, |(image_width, image_height)| {
        image_height as f32 / image_width as f32
    });
    (
        width,
        (width * aspect)
            .clamp(THUMB_MIN_HEIGHT, THUMB_MAX_HEIGHT)
            .round(),
    )
}

fn thumbnail(
    preview: &LinkPreview,
    id: &str,
    directory: &Directory,
    width: f32,
) -> Option<AnyElement> {
    let image = preview.image()?;
    let entry = directory.image(&image.url);
    let declared = image
        .width
        .zip(image.height)
        .filter(|(width, height)| *width > 0 && *height > 0);
    let (width, height) = thumbnail_size(declared, width);
    let frame = div()
        .id(ElementId::Name(format!("{id}-thumbnail").into()))
        .w(px(width))
        .h(px(height))
        .flex_none()
        .max_w(relative(THUMB_MAX_WIDTH_RATIO))
        .rounded(px(THUMB_RADIUS))
        .overflow_hidden()
        .bg(theme::background());
    Some(match entry {
        Some(entry) => frame
            .child(
                img(scaled_preview(entry.path.clone()))
                    .size_full()
                    .object_fit(if declared.is_some() {
                        ObjectFit::Cover
                    } else {
                        ObjectFit::Contain
                    }),
            )
            .into_any_element(),
        None => frame
            .flex()
            .items_center()
            .justify_center()
            .child(icon(IconName::Image, 18., theme::text_muted()))
            .into_any_element(),
    })
}

pub fn link_preview_card(
    preview: &LinkPreview,
    id: String,
    directory: &Directory,
    compact: bool,
    close: Option<CloseHandler>,
) -> AnyElement {
    let thumb_width = if compact {
        THUMB_WIDTH_COMPACT
    } else {
        THUMB_WIDTH
    };
    let url = preview.url.clone();
    let open_url = url.clone();
    let title = preview.title.clone().unwrap_or_else(|| preview.domain());
    let close_button = close.map(|close| {
        div()
            .id(ElementId::Name(format!("{id}-close").into()))
            .absolute()
            .top(px(8.))
            .right(px(8.))
            .size(px(CLOSE_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(7.))
            .cursor_pointer()
            .hover(|button| button.bg(theme::popup_hover()))
            .child(icon(IconName::Close, 14., theme::text_muted()))
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                close(window, cx);
            })
    });
    let card = h_flex()
        .id(ElementId::Name(id.clone().into()))
        .relative()
        .overflow_hidden()
        .w_full()
        .when(!compact, |card| card.max_w(px(CARD_WIDTH)))
        .gap(px(12.))
        .p(px(8.))
        .items_start()
        .rounded(px(10.))
        .bg(theme::surface())
        .cursor_pointer()
        .hover(|card| card.bg(theme::row_hover()))
        .children(thumbnail(preview, &id, directory, thumb_width))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .when(close_button.is_some(), |column| column.pr(px(CLOSE_SIZE)))
                .child(
                    div()
                        .line_clamp(2)
                        .text_ellipsis()
                        .text_size(theme::text_label())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_strong())
                        .child(title),
                )
                .children(preview.description.clone().map(|description| {
                    div()
                        .line_clamp(2)
                        .text_ellipsis()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(description)
                }))
                .child(
                    div()
                        .truncate()
                        .text_size(theme::text_caption())
                        .text_color(theme::text_muted())
                        .child(preview.domain()),
                ),
        )
        .children(close_button)
        .on_click(move |_, _, cx| app_ui_kit::render::hooks::open_link(&open_url, cx));
    app_ui_kit::render::link_menu::with_link_menu(card, url)
}

pub fn meeting_join_chip(id: String, url: String) -> AnyElement {
    h_flex()
        .id(ElementId::Name(id.into()))
        .flex_none()
        .self_start()
        .h(px(JOIN_CHIP_HEIGHT))
        .px(px(12.))
        .gap(px(4.))
        .items_center()
        .rounded_full()
        .bg(theme::accent())
        .text_size(theme::text_small())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::on_accent())
        .cursor_pointer()
        .hover(|chip| chip.opacity(0.85))
        .child(icon(IconName::Video, 13., theme::on_accent()))
        .child(tr("common.join"))
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            let Some(handle) = cx.try_global::<AppHandle>() else {
                return;
            };
            let app = handle.0.clone();
            app.update(cx, |state, cx| state.join_meeting_link(&url, cx));
        })
        .into_any_element()
}

#[derive(Default)]
pub struct ComposeLink {
    url: Option<String>,
    preview: Option<LinkPreview>,
    dismissed: Option<String>,
    pub meeting: Option<String>,
    pub lookup: Option<Task<()>>,
}

impl ComposeLink {
    pub fn shown(&self) -> Option<&LinkPreview> {
        self.preview.as_ref()
    }

    /// The link to look up when the draft's link changed.
    pub fn observe(&mut self, link: Option<String>, draft_blank: bool) -> Option<String> {
        if draft_blank {
            self.reset();
            return None;
        }
        let Some(link) = link else {
            self.url = None;
            self.preview = None;
            self.lookup = None;
            return None;
        };
        if self.url.as_deref() == Some(link.as_str()) {
            return None;
        }
        self.preview = None;
        self.lookup = None;
        self.url = Some(link.clone());
        (self.dismissed.as_deref() != Some(link.as_str())).then_some(link)
    }

    pub fn apply(&mut self, url: &str, preview: Option<LinkPreview>) -> bool {
        let current = self.url.as_deref() == Some(url) && self.dismissed.as_deref() != Some(url);
        if current {
            self.preview = preview;
        }
        current
    }

    pub fn dismiss(&mut self) {
        self.dismissed = self.url.clone();
        self.preview = None;
        self.lookup = None;
    }

    pub fn restore(&mut self, preview: Option<LinkPreview>) {
        self.dismissed = None;
        self.lookup = None;
        self.url = preview.as_ref().map(|preview| preview.url.clone());
        self.preview = preview;
    }

    pub fn reset(&mut self) {
        *self = ComposeLink::default();
    }
}

pub fn draft_link(draft: &teams_core::Draft) -> Option<String> {
    first_public_link(&draft.to_html()).or_else(|| {
        draft
            .plain_text()
            .split_whitespace()
            .map(|word| word.trim_end_matches(['.', ',', ';', ':', '!', '?', ')']))
            .find(|word| {
                let lower = word.to_ascii_lowercase();
                (lower.starts_with("http://") || lower.starts_with("https://"))
                    && teams_core::is_public_link(word)
            })
            .map(str::to_owned)
    })
}

#[cfg(test)]
mod tests {
    use teams_core::LinkPreview;

    use super::{ComposeLink, THUMB_MAX_HEIGHT, THUMB_MIN_HEIGHT, draft_link, thumbnail_size};

    fn preview(url: &str) -> LinkPreview {
        LinkPreview {
            url: url.to_owned(),
            title: Some("Title".to_owned()),
            description: None,
            image_url: None,
            image_width: None,
            image_height: None,
        }
    }

    #[test]
    fn thumbnails_keep_the_aspect_within_bounds() {
        assert_eq!(thumbnail_size(Some((320, 160)), 112.), (112., 56.));
        assert_eq!(
            thumbnail_size(Some((100, 400)), 112.),
            (112., THUMB_MAX_HEIGHT)
        );
        assert_eq!(
            thumbnail_size(Some((400, 20)), 112.),
            (112., THUMB_MIN_HEIGHT)
        );
        assert_eq!(thumbnail_size(None, 100.), (100., 60.));
    }

    #[test]
    fn a_new_link_is_looked_up_once() {
        let mut link = ComposeLink::default();
        assert_eq!(
            link.observe(Some("https://a.example".into()), false),
            Some("https://a.example".into())
        );
        assert_eq!(link.observe(Some("https://a.example".into()), false), None);
        assert!(link.apply("https://a.example", Some(preview("https://a.example"))));
        assert!(link.shown().is_some());
        assert_eq!(
            link.observe(Some("https://b.example".into()), false),
            Some("https://b.example".into())
        );
        assert!(link.shown().is_none());
    }

    #[test]
    fn a_late_answer_for_an_old_link_is_ignored() {
        let mut link = ComposeLink::default();
        link.observe(Some("https://a.example".into()), false);
        link.observe(Some("https://b.example".into()), false);
        assert!(!link.apply("https://a.example", Some(preview("https://a.example"))));
        assert!(link.shown().is_none());
    }

    #[test]
    fn a_dismissed_link_stays_hidden_until_the_link_changes_or_the_draft_clears() {
        let mut link = ComposeLink::default();
        link.observe(Some("https://a.example".into()), false);
        link.apply("https://a.example", Some(preview("https://a.example")));
        link.dismiss();
        assert!(link.shown().is_none());
        assert_eq!(link.observe(Some("https://a.example".into()), false), None);
        assert_eq!(link.observe(None, false), None);
        assert_eq!(link.observe(Some("https://a.example".into()), false), None);
        assert!(!link.apply("https://a.example", Some(preview("https://a.example"))));
        assert_eq!(
            link.observe(Some("https://b.example".into()), false),
            Some("https://b.example".into())
        );
        link.dismiss();
        assert_eq!(link.observe(None, true), None);
        assert_eq!(
            link.observe(Some("https://b.example".into()), false),
            Some("https://b.example".into())
        );
    }

    #[test]
    fn removing_the_link_removes_the_card() {
        let mut link = ComposeLink::default();
        link.observe(Some("https://a.example".into()), false);
        link.apply("https://a.example", Some(preview("https://a.example")));
        assert_eq!(link.observe(None, false), None);
        assert!(link.shown().is_none());
    }

    #[test]
    fn restoring_a_sent_preview_shows_it_without_a_new_lookup() {
        let mut link = ComposeLink::default();
        link.restore(Some(preview("https://a.example")));
        assert!(link.shown().is_some());
        assert_eq!(link.observe(Some("https://a.example".into()), false), None);
        assert!(link.shown().is_some());
    }

    #[test]
    fn finds_anchors_and_bare_urls_in_a_draft() {
        let marked = teams_core::Draft::from_markdown("see [docs](https://docs.example/a) now");
        assert_eq!(
            draft_link(&marked).as_deref(),
            Some("https://docs.example/a")
        );
        let bare = teams_core::Draft::plain("go to https://b.example/x, ok");
        assert_eq!(draft_link(&bare).as_deref(), Some("https://b.example/x"));
        let internal = teams_core::Draft::plain("https://contoso.sharepoint.com/x");
        assert_eq!(draft_link(&internal), None);
    }

    mod card {
        use std::cell::Cell;
        use std::rc::Rc;

        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{
            Context, InputEvent as _, InteractiveElement as _, IntoElement, Modifiers, MouseButton,
            MouseDownEvent, MouseUpEvent, ParentElement as _, Render, Styled as _, TestAppContext,
            Window, div, point, px,
        };

        use super::super::link_preview_card;
        use super::preview;
        use crate::data::Directory;

        const URL: &str = "https://a.example/page";

        struct Post {
            right_clicks: Rc<Cell<usize>>,
        }

        impl Render for Post {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let right_clicks = self.right_clicks.clone();
                div()
                    .size_full()
                    .on_mouse_down(MouseButton::Right, move |_, _, _| {
                        right_clicks.set(right_clicks.get() + 1)
                    })
                    .child(link_preview_card(
                        &preview(URL),
                        "card".into(),
                        &Directory::default(),
                        false,
                        None,
                    ))
            }
        }

        #[gpui_kit::test]
        fn right_clicking_a_link_card_offers_its_link_instead_of_the_message_menu(
            cx: &mut TestAppContext,
        ) {
            cx.update(gpui_kit::init);
            let right_clicks = Rc::new(Cell::new(0));
            let (_, cx) = cx.add_window_view({
                let right_clicks = right_clicks.clone();
                move |_, _| Post { right_clicks }
            });
            let on_card = point(px(20.), px(20.));
            cx.update(|window, cx| {
                window.render_frame(cx);
                for event in [
                    MouseDownEvent {
                        button: MouseButton::Right,
                        position: on_card,
                        modifiers: Modifiers::none(),
                        click_count: 1,
                        first_mouse: false,
                    }
                    .to_platform_input(),
                    MouseUpEvent {
                        button: MouseButton::Right,
                        position: on_card,
                        modifiers: Modifiers::none(),
                        click_count: 1,
                    }
                    .to_platform_input(),
                ] {
                    window.dispatch_event(event, cx);
                    window.render_frame(cx);
                }
            });
            assert_eq!(right_clicks.get(), 0);
            let labels = cx.update(|window, _| {
                let menu = window.within("popup-menu");
                [0usize, 1].map(|index| menu.find(index).label().map(str::to_owned))
            });
            assert_eq!(
                labels,
                [Some("Open link".to_owned()), Some("Copy link".to_owned())]
            );
            cx.update(|window, cx| window.within("popup-menu").click(1usize, cx));
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some(URL)
            );
            assert_eq!(cx.opened_url(), None);
            cx.update(|window, cx| window.drag(on_card, on_card, cx));
            assert_eq!(cx.opened_url().as_deref(), Some(URL));
        }
    }
}
