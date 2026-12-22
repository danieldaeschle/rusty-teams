use std::sync::Arc;

use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Styled as _, TestAppContext, VisualTestContext, Window, div, px,
};
use serde_json::{Value, json};
use store::Store;
use teams_core::AdaptiveCard;

use crate::app_state::{AppHandle, AppState, Mode};
use crate::card_state::CardScope;
use crate::views::adaptive_card::card_view;

const CARD: &str = "column-card";

struct Harness {
    scope: CardScope,
    card: AdaptiveCard,
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(480.))
            .child(div().debug_selector(|| CARD.into()).child(card_view(
                &self.card,
                &self.scope,
                None,
                cx,
            )))
    }
}

fn app(cx: &mut TestAppContext) -> Entity<AppState> {
    cx.update(gpui_kit::init);
    let store = Arc::new(Store::open_in_memory().unwrap());
    let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
    cx.update(|cx| cx.set_global(AppHandle(app.clone())));
    app
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    app: &Entity<AppState>,
    message: &str,
    body: Value,
) -> (&'a mut VisualTestContext, CardScope) {
    let card = AdaptiveCard::parse(&json!({ "body": body }).to_string()).unwrap();
    let scope = CardScope::message("19:chat@thread.v2", message, 0);
    let (_, visual) = cx.add_window_view({
        let (app, scope) = (app.clone(), scope.clone());
        move |_, cx| {
            cx.observe(&app, |_, _, cx| cx.notify()).detach();
            Harness { scope, card }
        }
    });
    (visual, scope)
}

fn height(visual: &mut VisualTestContext) -> f32 {
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    f32::from(visual.debug_bounds(CARD).expect("card").size.height)
}

fn text() -> Value {
    json!({"type": "TextBlock", "text": "Release notes"})
}

fn hidden_column_set() -> Value {
    json!({"type": "ColumnSet", "style": "emphasis", "columns": [
        {"type": "Column", "id": "notes", "isVisible": false, "items": [
            {"type": "TextBlock", "text": "Owner notes"}
        ]}
    ]})
}

#[gpui_kit::test]
fn a_column_set_with_every_column_hidden_takes_no_room(cx: &mut TestAppContext) {
    let app = app(cx);
    let (plain, _) = open(cx, &app, "m1", json!([text()]));
    let plain = height(plain);
    let (with_set, _) = open(cx, &app, "m2", json!([text(), hidden_column_set()]));
    assert_eq!(height(with_set), plain);
}

#[gpui_kit::test]
fn a_toggle_shows_a_hidden_column_and_hides_it_again(cx: &mut TestAppContext) {
    let app = app(cx);
    let (visual, scope) = open(cx, &app, "m1", json!([text(), hidden_column_set()]));
    let hidden = height(visual);
    let toggle = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                let elements = vec![("notes".to_owned(), false, None)];
                state.toggle_card_elements(&scope, &scope.card_key(), elements, cx)
            })
        })
    };
    toggle(visual);
    assert!(height(visual) > hidden);
    toggle(visual);
    assert_eq!(height(visual), hidden);
}
