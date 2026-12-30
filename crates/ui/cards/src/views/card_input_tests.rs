use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::http_client::{FakeHttpClient, Response};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, ClipboardEntry, Context, Entity, InteractiveElement as _, IntoElement,
    Modifiers, MouseButton, ParentElement as _, Render, TestAppContext, VisualTestContext, Window,
    div, point, px,
};
use serde_json::json;
use store::Store;
use teams_core::AdaptiveCard;

use crate::app_state::{AppHandle, AppState, Mode};
use crate::card_actions::CardTask;
use crate::card_inputs::InputField;
use crate::card_state::{CardScope, Surface};
use crate::views::adaptive_card::card_view;

struct Harness {
    app: Entity<AppState>,
    scope: CardScope,
    card: AdaptiveCard,
}

impl Render for Harness {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.app.update(cx, |state, cx| {
            state.ensure_card_inputs(&self.scope, &self.card, window, cx)
        });
        let share = (self.scope.surface == Surface::Message).then(|| {
            Rc::new(|cx: &mut gpui_kit::App| {
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("shared".into()))
            }) as super::image_menu::ImageShare
        });
        div()
            .on_mouse_down(MouseButton::Right, |_, _, cx| {
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("row".into()))
            })
            .child(card_view(&self.card, &self.scope, share, cx))
    }
}

fn form_card() -> AdaptiveCard {
    let card = json!({
        "body": [
            {"type": "Input.Text", "id": "name", "label": "Name", "isRequired": true, "errorMessage": "Name needed"},
            {"type": "Input.Toggle", "id": "agree", "title": "Agree"}
        ],
        "actions": [
            {"type": "Action.Submit", "title": "Save", "data": {"action": "save"}},
            {"type": "Action.Submit", "title": "Skip", "associatedInputs": "none", "data": {"action": "skip"}}
        ]
    });
    AdaptiveCard::parse(&card.to_string()).unwrap()
}

fn typed_card() -> AdaptiveCard {
    let card = json!({
        "body": [
            {"type": "Input.Text", "id": "code", "maxLength": 3, "regex": "^[a-z]+$", "errorMessage": "Letters only"},
            {"type": "Input.Date", "id": "day", "value": "2026-11-02", "min": "2026-10-01", "max": "2026-12-31"},
            {"type": "Input.Time", "id": "hour", "value": "09:30", "min": "10:00", "errorMessage": "Too early"},
            {"type": "Input.Number", "id": "count", "value": 4},
            {"type": "Input.Rating", "id": "stars", "value": 2, "allowHalf": true}
        ],
        "actions": [{"type": "Action.Submit", "title": "Save", "data": {"action": "save"}}]
    });
    AdaptiveCard::parse(&card.to_string()).unwrap()
}

fn open(
    cx: &mut TestAppContext,
    surface: Surface,
) -> (
    &mut VisualTestContext,
    Entity<AppState>,
    CardScope,
    AdaptiveCard,
) {
    open_card(cx, surface, form_card())
}

fn open_card(
    cx: &mut TestAppContext,
    surface: Surface,
    card: AdaptiveCard,
) -> (
    &mut VisualTestContext,
    Entity<AppState>,
    CardScope,
    AdaptiveCard,
) {
    cx.update(gpui_kit::init);
    let store = Arc::new(Store::open_in_memory().unwrap());
    let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
    cx.update(|cx| cx.set_global(AppHandle(app.clone())));
    let scope = CardScope {
        surface,
        ..CardScope::message("19:chat@thread.v2", "m1", 0)
    };
    let (_, window_cx) = cx.add_window_view({
        let (app, scope, card) = (app.clone(), scope.clone(), card.clone());
        move |_, _| Harness { app, scope, card }
    });
    window_cx.update(|window, cx| window.draw(cx).clear(cx));
    (window_cx, app, scope, card)
}

fn focus_name_field(cx: &mut VisualTestContext, app: &Entity<AppState>, scope: &CardScope) {
    let key = scope.input_key("name");
    let field = cx.update(|_, cx| app.read(cx).cards.input_field(&key).cloned());
    let Some(InputField::Line(line)) = field else {
        panic!("name is a single line field");
    };
    cx.update(|window, cx| line.update(cx, |state, cx| state.focus(window, cx)));
}

fn serve_image(cx: &mut TestAppContext) -> image::RgbaImage {
    let original = image::RgbaImage::from_pixel(800, 200, image::Rgba([200, 30, 10, 128]));
    let mut png = std::io::Cursor::new(Vec::new());
    original
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    cx.update(|cx| {
        cx.set_http_client(FakeHttpClient::create(move |_| {
            let bytes = png.get_ref().clone();
            async move { Ok(Response::new(bytes.into())) }
        }));
    });
    original
}

fn open_image_menu(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, cx| window.render_frame(cx));
    let position = point(px(30.), px(30.));
    visual.simulate_mouse_down(position, MouseButton::Right, Modifiers::none());
    visual.simulate_mouse_up(position, MouseButton::Right, Modifiers::none());
    visual.update(|window, cx| window.render_frame(cx));
}

#[gpui_kit::test]
fn failed_card_image_leaves_the_right_click_to_the_row(cx: &mut TestAppContext) {
    let card = json!({"body": [{"type": "Image", "url": "https://example.test/missing.png"}]});
    let (visual, ..) = open_card(
        cx,
        Surface::Message,
        AdaptiveCard::parse(&card.to_string()).unwrap(),
    );
    open_image_menu(visual);
    visual.update(|window, _| assert!(window.try_find("popup-menu").is_none()));
    assert_eq!(
        visual.cx.read_from_clipboard().unwrap().text().as_deref(),
        Some("row")
    );
}

#[gpui_kit::test]
fn message_card_image_offers_share_without_triggering_the_row(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("card.png");
    image::RgbaImage::new(80, 40).save(&path).unwrap();
    let url = "https://example.test/image.png";
    let card = json!({"body": [{"type": "Image", "url": url,
        "selectAction": {"type": "Action.OpenUrl", "url": "https://example.test/"}}]});
    let (visual, app, ..) = open_card(
        cx,
        Surface::Message,
        AdaptiveCard::parse(&card.to_string()).unwrap(),
    );
    visual.update(|window, cx| {
        app.update(cx, |state, _| state.directory.set_image(url, &path));
        window.render_frame(cx);
    });
    open_image_menu(visual);
    assert!(visual.cx.read_from_clipboard().is_none());
    visual.update(|window, cx| {
        let mut menu = window.within("popup-menu");
        assert_eq!(menu.find(2usize).label(), Some("Share"));
        menu.click(2usize, cx);
    });
    visual.run_until_parked();
    assert!(visual.cx.opened_url().is_none());
    assert_eq!(
        visual.cx.read_from_clipboard().unwrap().text().as_deref(),
        Some("shared")
    );
    visual.update(|_, cx| app.update(cx, |state, _| state.mode.read_only = true));
    open_image_menu(visual);
    visual.update(|window, _| {
        let menu = window.within("popup-menu");
        assert_eq!(menu.find(1usize).label(), Some("Download"));
        assert!(menu.try_find(2usize).is_none());
    });
}

#[gpui_kit::test]
fn card_image_menu_copies_and_downloads_full_size_pixels(cx: &mut TestAppContext) {
    let original = serve_image(cx);
    let card = json!({"body": [{"type": "ImageSet", "images": [
        {"type": "Image", "url": "https://example.test/image.png", "size": "medium"}
    ]}]});
    let (visual, app, ..) = open_card(
        cx,
        Surface::Dialog,
        AdaptiveCard::parse(&card.to_string()).unwrap(),
    );
    let cache = tempfile::tempdir().unwrap();
    let cached = cache.path().join("image.png");
    original.save(&cached).unwrap();
    visual.update(|window, cx| {
        app.update(cx, |state, _| {
            state
                .directory
                .set_image("https://example.test/image.png", &cached)
        });
        window.render_frame(cx);
    });
    for index in 0..2usize {
        open_image_menu(visual);
        visual.update(|window, cx| {
            let mut menu = window.within("popup-menu");
            assert_eq!(menu.find(0usize).label(), Some("Copy image"));
            assert_eq!(menu.find(1usize).label(), Some("Download"));
            assert!(menu.try_find(2usize).is_none());
            menu.click(index, cx);
        });
        visual.run_until_parked();
    }
    let copied = visual
        .cx
        .read_from_clipboard()
        .unwrap()
        .into_entries()
        .find_map(|entry| match entry {
            ClipboardEntry::Image(image) => Some(image),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        image::load_from_memory(copied.bytes())
            .unwrap()
            .into_rgba8(),
        original
    );
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("saved.png");
    visual
        .cx
        .simulate_new_path_selection(|_| Some(target.clone()));
    visual.run_until_parked();
    assert_eq!(image::open(target).unwrap().into_rgba8(), original);
}

fn task_for(
    cx: &mut VisualTestContext,
    app: &Entity<AppState>,
    scope: &CardScope,
    card: &AdaptiveCard,
    action_index: usize,
) -> Option<CardTask> {
    let action = card.actions[action_index].clone();
    let inputs = card.own_inputs();
    cx.update(|_, cx| app.update(cx, |state, cx| state.card_task(scope, action, &inputs, cx)))
}

fn object(pairs: &[(&str, &str)]) -> serde_json::Value {
    serde_json::Value::Object(
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), serde_json::Value::from(*value)))
            .collect(),
    )
}

fn error_of(cx: &mut VisualTestContext, app: &Entity<AppState>, key: &str) -> Option<String> {
    cx.update(|_, cx| app.read(cx).cards.input_error(key).map(str::to_owned))
}

fn type_name(cx: &mut VisualTestContext, app: &Entity<AppState>, scope: &CardScope, text: &str) {
    focus_name_field(cx, app, scope);
    cx.simulate_input(text);
}

fn switch_agree(cx: &mut VisualTestContext, app: &Entity<AppState>, scope: &CardScope) {
    let key = scope.input_key("agree");
    cx.update(|_, cx| {
        app.update(cx, |state, cx| {
            state.pick_card_input(scope, &key, "true".into(), cx)
        })
    });
}

fn sent_value(task: Option<CardTask>) -> serde_json::Value {
    match task {
        Some(CardTask::Action(action)) => action.invoke_payload().unwrap().value,
        Some(CardTask::Submit(data)) => data,
        Some(CardTask::FeedbackForm(_) | CardTask::Feedback(..)) | None => serde_json::Value::Null,
    }
}

#[gpui_kit::test]
fn typed_text_and_toggle_are_sent_with_the_action_data(cx: &mut TestAppContext) {
    let (cx, app, scope, card) = open(cx, Surface::Message);
    type_name(cx, &app, &scope, "Ada");
    switch_agree(cx, &app, &scope);
    let sent = sent_value(task_for(cx, &app, &scope, &card, 0));
    assert_eq!(
        sent,
        object(&[("action", "save"), ("name", "Ada"), ("agree", "true")])
    );
}

#[gpui_kit::test]
fn an_empty_required_input_blocks_the_send_until_it_changes(cx: &mut TestAppContext) {
    let (cx, app, scope, card) = open(cx, Surface::Message);
    assert!(task_for(cx, &app, &scope, &card, 0).is_none());
    let key = scope.input_key("name");
    assert_eq!(error_of(cx, &app, &key).as_deref(), Some("Name needed"));
    type_name(cx, &app, &scope, "A");
    assert_eq!(error_of(cx, &app, &key), None);
    assert!(task_for(cx, &app, &scope, &card, 0).is_some());
}

#[gpui_kit::test]
fn associated_inputs_none_skips_collection_and_validation(cx: &mut TestAppContext) {
    let (cx, app, scope, card) = open(cx, Surface::Message);
    let sent = sent_value(task_for(cx, &app, &scope, &card, 1));
    assert_eq!(sent, object(&[("action", "skip")]));
}

#[gpui_kit::test]
fn a_dialog_submit_carries_the_collected_values(cx: &mut TestAppContext) {
    let (cx, app, scope, card) = open(cx, Surface::Dialog);
    type_name(cx, &app, &scope, "Ada");
    let sent = sent_value(task_for(cx, &app, &scope, &card, 0));
    assert_eq!(
        sent,
        object(&[("action", "save"), ("name", "Ada"), ("agree", "false")])
    );
}

#[gpui_kit::test]
fn typing_past_the_max_length_is_ignored(cx: &mut TestAppContext) {
    let (cx, app, scope, _) = open_card(cx, Surface::Message, typed_card());
    let key = scope.input_key("code");
    let field = cx.update(|_, cx| app.read(cx).cards.input_field(&key).cloned());
    let Some(InputField::Line(line)) = field else {
        panic!("code is a single line field");
    };
    cx.update(|window, cx| line.update(cx, |state, cx| state.focus(window, cx)));
    cx.simulate_input("abcdef");
    assert_eq!(
        cx.update(|_, cx| app.read(cx).cards.input_text(&key, cx)),
        "abc"
    );
}

#[gpui_kit::test]
fn blur_validation_shows_the_error_message(cx: &mut TestAppContext) {
    let (cx, app, scope, card) = open_card(cx, Surface::Message, typed_card());
    let key = scope.input_key("code");
    let field = cx.update(|_, cx| app.read(cx).cards.input_field(&key).cloned());
    let Some(InputField::Line(line)) = field else {
        panic!("code is a single line field");
    };
    cx.update(|window, cx| line.update(cx, |state, cx| state.focus(window, cx)));
    cx.simulate_input("AB");
    let input = card.own_inputs().remove(0);
    cx.update(|_, cx| {
        app.update(cx, |state, cx| {
            state.validate_card_input(&scope, &key, &input, cx)
        })
    });
    assert_eq!(error_of(cx, &app, &key).as_deref(), Some("Letters only"));
}

#[gpui_kit::test]
fn date_time_and_rating_values_are_collected_with_their_types(cx: &mut TestAppContext) {
    let (cx, app, scope, card) = open_card(cx, Surface::Message, typed_card());
    let hour_key = scope.input_key("hour");
    assert!(task_for(cx, &app, &scope, &card, 0).is_none());
    assert_eq!(error_of(cx, &app, &hour_key).as_deref(), Some("Too early"));
    cx.update(|_, cx| {
        app.update(cx, |state, cx| {
            state.pick_card_input(&scope, &hour_key, "10:15".into(), cx);
            state.pick_card_input(&scope, &scope.input_key("stars"), "3.5".into(), cx);
        })
    });
    let sent = sent_value(task_for(cx, &app, &scope, &card, 0));
    assert_eq!(
        sent,
        json!({
            "action": "save", "code": "", "day": "2026-11-02", "hour": "10:15",
            "count": "4", "stars": 3.5
        })
    );
}
