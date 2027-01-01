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

/// Where the columns of a card's first column set start and end, from the left of the first one.
fn edges(visual: &mut VisualTestContext, columns: &[&'static str]) -> Vec<(f32, f32)> {
    height(visual);
    let bounds: Vec<_> = columns
        .iter()
        .map(|column| visual.debug_bounds(column).expect("column"))
        .collect();
    let start = f32::from(bounds[0].left());
    bounds
        .iter()
        .map(|column| {
            let (left, right) = (f32::from(column.left()), f32::from(column.right()));
            (left - start, right - start)
        })
        .collect()
}

#[gpui_kit::test]
fn columns_keep_the_gap_and_the_line_the_card_asks_for(cx: &mut TestAppContext) {
    let app = app(cx);
    let column = |spacing: &str, separator: bool| {
        json!({"type": "Column", "width": "40px", "spacing": spacing, "separator": separator,
               "items": [text()]})
    };
    let columns = [
        column("extraLarge", true),
        column("default", false),
        column("none", false),
        column("large", true),
    ];
    let body = json!([{"type": "ColumnSet", "columns": columns}]);
    let (visual, _) = open(cx, &app, "m1", body);
    let names = [
        "m1-card-0-0-0",
        "m1-card-0-0-1",
        "m1-card-0-0-2",
        "m1-card-0-0-3",
    ];
    // The first column has nothing before it. A line is one pixel, in the middle of its gap.
    assert_eq!(
        edges(visual, &names),
        [(0., 40.), (48., 88.), (88., 128.), (145., 185.)]
    );
}

#[gpui_kit::test]
fn an_empty_column_pushes_the_next_one_to_the_right(cx: &mut TestAppContext) {
    let app = app(cx);
    let body = json!([{"type": "ColumnSet", "columns": [
        {"type": "Column", "width": "stretch"},
        {"type": "Column", "width": "40px", "spacing": "none", "items": [text()]}
    ]}]);
    let (visual, _) = open(cx, &app, "m1", body);
    let found = edges(visual, &["m1-card-0-0-0", "m1-card-0-0-1"]);
    let card = f32::from(visual.debug_bounds(CARD).expect("card").size.width);
    // Twelve pixels of padding and one of border on either side of the card.
    assert_eq!(found[1].1, card - 26.);
}

#[gpui_kit::test]
fn an_empty_column_with_a_colour_is_as_high_as_the_row(cx: &mut TestAppContext) {
    let app = app(cx);
    let body = json!([{"type": "ColumnSet", "columns": [
        {"type": "Column", "width": "auto", "style": "attention",
         "selectAction": {"type": "Action.OpenUrl", "url": "https://example.com"}},
        {"type": "Column", "width": "stretch", "items": [text(), text(), text()]}
    ]}]);
    let (visual, _) = open(cx, &app, "m1", body);
    height(visual);
    let mut size = |name| visual.debug_bounds(name).expect("column").size;
    let (colour, texts) = (size("m1-card-0-0-0"), size("m1-card-0-0-1"));
    // Eight pixels of padding on either side.
    assert_eq!(f32::from(colour.width), 16.);
    assert_eq!(colour.height, texts.height);
    assert_eq!(size("m1-card-0-0-0-area"), colour);
}

#[gpui_kit::test]
fn an_empty_column_takes_no_room_once_the_others_are_hidden(cx: &mut TestAppContext) {
    let app = app(cx);
    let (plain, _) = open(cx, &app, "m1", json!([text()]));
    let plain = height(plain);
    let mut set = hidden_column_set();
    set.as_object_mut().unwrap().remove("style");
    let columns = set["columns"].as_array_mut().unwrap();
    columns.push(json!({"type": "Column", "width": "stretch"}));
    let (with_set, _) = open(cx, &app, "m2", json!([text(), set]));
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
