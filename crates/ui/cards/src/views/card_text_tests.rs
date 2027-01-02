use std::sync::Arc;

use gpui_kit::{AppContext as _, Entity, TestAppContext};
use serde_json::{Value, json};
use store::Store;
use teams_core::{AdaptiveCard, CardPropertyChange, Span};

use crate::app_state::{AppHandle, AppState, Mode};
use crate::card_state::{CardScope, CardState};
use crate::views::adaptive_card::cards_text;

const CHAT: &str = "19:chat@thread.v2";
const MESSAGE: &str = "m1";

struct Shown {
    app: Entity<AppState>,
    card: AdaptiveCard,
}

impl Shown {
    fn new(cx: &mut TestAppContext, card: Value) -> Self {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        cx.update(|cx| cx.set_global(AppHandle(app.clone())));
        let card = AdaptiveCard::parse(&card.to_string()).unwrap();
        Self { app, card }
    }

    fn change(&self, cx: &mut TestAppContext, change: impl FnOnce(&mut CardState, String)) {
        let key = CardScope::message(CHAT, MESSAGE, 0).card_key();
        self.app
            .update(cx, |state, _| change(&mut state.cards, key));
    }

    fn text(&self, cx: &mut TestAppContext) -> String {
        let cards = std::slice::from_ref(&self.card);
        cx.update(|cx| cards_text(cards, CHAT, MESSAGE, cx).remove(0))
    }
}

fn text(text: &str) -> Value {
    json!({"type": "TextBlock", "text": text})
}

fn opens(title: &str, card: Value) -> Value {
    json!({"type": "Action.ShowCard", "title": title, "card": card})
}

#[gpui_kit::test]
fn only_the_page_on_the_screen_is_read(cx: &mut TestAppContext) {
    let page = |words: &str| json!({"type": "CarouselPage", "items": [text(words)]});
    let shown = Shown::new(
        cx,
        json!({"body": [text("Builds"), {
            "type": "Carousel",
            "initialPageIndex": 1,
            "pages": [page("Linux"), page("Windows"), page("macOS")]
        }]}),
    );
    assert_eq!(shown.text(cx), "Builds\nWindows");
    shown.change(cx, |state, key| state.set_slot(&format!("{key}-1-page"), 2));
    assert_eq!(shown.text(cx), "Builds\nmacOS");
}

#[gpui_kit::test]
fn what_the_width_of_the_card_leaves_out_is_not_read(cx: &mut TestAppContext) {
    let column = |width: &str, words: &str| json!({"type": "Column", "targetWidth": width, "items": [text(words)]});
    let body = json!([
        {"type": "TextBlock", "text": "Small", "targetWidth": "veryNarrow"},
        {"type": "TextBlock", "text": "Large", "targetWidth": "atLeast:narrow"},
        {"type": "ColumnSet", "columns": [
            column("veryNarrow", "Small column"),
            column("atLeast:narrow", "Large column")
        ]},
        {"type": "TextBlock", "text": "Only full width", "targetWidth": "wide"}
    ]);
    let narrow = Shown::new(cx, json!({"body": body}));
    assert_eq!(narrow.text(cx), "Large\nLarge column");
    let full = json!({"body": body, "msteams": {"width": "Full"}});
    let wide = Shown::new(cx, full);
    assert_eq!(wide.text(cx), "Large\nLarge column\nOnly full width");
}

#[gpui_kit::test]
fn an_opened_card_is_read_until_it_is_closed(cx: &mut TestAppContext) {
    let steps = json!({"body": [text("Steps")]});
    let log = json!({
        "body": [text("Log"), {"type": "ActionSet", "actions": [opens("Steps", steps)]}]
    });
    let shown = Shown::new(
        cx,
        json!({
            "body": [text("Build"), {
                "type": "ActionSet",
                "actions": [opens("Owner", json!({"body": [text("Mara")]}))]
            }],
            "actions": [opens("Log", log), opens("Help", json!({"body": [text("Ask Jonas")]}))]
        }),
    );
    let toggle = |cx: &mut TestAppContext, actions: &str, index| {
        shown.change(cx, |state, key| {
            state.toggle_open_card(&format!("{key}-{actions}"), index)
        })
    };
    assert_eq!(shown.text(cx), "Build");
    toggle(cx, "1", 0);
    assert_eq!(shown.text(cx), "Build\nMara");
    toggle(cx, "actions", 0);
    assert_eq!(shown.text(cx), "Build\nMara\nLog");
    toggle(cx, "actions-show-1", 0);
    assert_eq!(shown.text(cx), "Build\nMara\nLog\nSteps");
    toggle(cx, "actions", 1);
    assert_eq!(shown.text(cx), "Build\nMara\nAsk Jonas");
    toggle(cx, "actions", 1);
    toggle(cx, "1", 0);
    assert_eq!(shown.text(cx), "Build");
}

#[gpui_kit::test]
fn what_a_button_has_shown_is_read_and_what_it_has_hidden_is_not(cx: &mut TestAppContext) {
    let shown = Shown::new(
        cx,
        json!({"body": [
            text("Build"),
            {"type": "Container", "id": "details", "isVisible": false, "items": [text("Details")]},
            {"type": "ColumnSet", "columns": [
                {"type": "Column", "id": "owner", "items": [text("Owner")]}
            ]},
            {"type": "Table", "columns": [{"width": 1}], "rows": [
                {"type": "TableRow", "cells": [{"type": "TableCell", "items": [text("Cell")]}]}
            ]}
        ]}),
    );
    assert_eq!(shown.text(cx), "Build\nOwner\nCell");
    shown.change(cx, |state, key| {
        state.toggle_visibility(&format!("{key}/details"), false, None);
        state.toggle_visibility(&format!("{key}/owner"), true, None);
    });
    assert_eq!(shown.text(cx), "Build\nDetails\nCell");
    shown.change(cx, |state, key| {
        state.set_note(&key, "Approved by Mara".into())
    });
    assert_eq!(shown.text(cx), "Build\nDetails\nCell\nApproved by Mara");
}

#[gpui_kit::test]
fn the_text_that_a_command_has_set_is_read(cx: &mut TestAppContext) {
    let status = json!({"type": "TextBlock", "id": "status", "text": "Running"});
    let shown = Shown::new(cx, json!({"body": [text("Build"), status]}));
    assert_eq!(shown.text(cx), "Build\nRunning");
    let done = CardPropertyChange::ElementText {
        id: "status".into(),
        spans: vec![Span::Text("Done".into())],
    };
    shown.change(cx, |state, key| {
        state.change_card(&key, &shown.card, vec![done])
    });
    assert_eq!(shown.text(cx), "Build\nDone");
}

#[gpui_kit::test]
fn a_long_code_block_is_read_as_far_as_it_is_unfolded(cx: &mut TestAppContext) {
    let log: Vec<String> = (1..=12).map(|line| format!("line {line}")).collect();
    let block = json!({"type": "CodeBlock", "codeSnippet": log.join("\n")});
    let shown = Shown::new(cx, json!({"body": [text("Build log"), block]}));
    let expected = |lines: usize| format!("Build log\n{}", log[..lines].join("\n"));
    assert_eq!(shown.text(cx), expected(10));
    shown.change(cx, |state, key| {
        state.set_slot(&format!("{key}-1-expanded"), 1)
    });
    assert_eq!(shown.text(cx), expected(12));
}

#[gpui_kit::test]
fn a_picture_is_read_by_its_description(cx: &mut TestAppContext) {
    let picture =
        |alt: Value| json!({"type": "Image", "url": "https://example.com/a.png", "altText": alt});
    let body = json!([
        picture(json!("The logo")),
        picture(Value::Null),
        text("Contoso")
    ]);
    let shown = Shown::new(cx, json!({ "body": body }));
    let missing = "Image unavailable";
    let expected = format!("The logo\n{missing}\n{missing}\nContoso");
    assert_eq!(shown.text(cx), expected);
}

#[gpui_kit::test]
fn a_rating_and_the_words_of_a_chart_are_read(cx: &mut TestAppContext) {
    let slice = |legend: &str| json!({"legend": legend, "value": 3});
    let chart = |legend: bool| json!({"type": "Chart.Pie", "title": "Failures by team", "showLegend": legend, "data": [slice("Core"), slice("Calls")]});
    let shown = Shown::new(
        cx,
        json!({"body": [
            {"type": "Rating", "value": 4.5, "count": 12},
            {"type": "Rating", "value": 2, "max": 3},
            chart(true),
            chart(false),
            {"type": "Chart.Pie", "data": [{"value": 1}, {"value": 2}]}
        ]}),
    );
    let expected = "4.5/5 (12)\n2.0/3\nFailures by team\nCore\nCalls\nFailures by team";
    assert_eq!(shown.text(cx), expected);
}

#[gpui_kit::test]
fn people_and_the_items_of_a_grid_are_read(cx: &mut TestAppContext) {
    let person = json!({"displayName": "Mara Lindqvist"});
    let area =
        |name: &str, words: &str| json!({"type": "TextBlock", "grid.area": name, "text": words});
    let hidden = json!({"type": "TextBlock", "isVisible": false, "text": "Hidden"});
    let grid = json!([{"type": "Layout.AreaGrid", "columns": [30], "areas": [
        {"name": "label"}, {"name": "amount", "column": 2}
    ]}]);
    let shown = Shown::new(
        cx,
        json!({"layouts": grid, "body": [
            area("label", "Amount"),
            area("amount", "4,200 EUR"),
            hidden,
            {"type": "Component", "name": "graph.microsoft.com/user", "properties": person}
        ]}),
    );
    assert_eq!(shown.text(cx), "Amount\n4,200 EUR\nMara Lindqvist");
}
