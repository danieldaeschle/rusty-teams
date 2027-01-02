//! The review card in a window: everything that is sent can be reached, the buttons stay on screen.

use std::cell::Cell;
use std::rc::Rc;

use chrono::Utc;
use gpui_kit::component::input::InputState;
use gpui_kit::{
    AppContext as _, Bounds, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Point, Render, ScrollDelta, ScrollWheelEvent, Styled as _,
    TestAppContext, VisualTestContext, Window, WindowOptions, div, point, px, size,
};

use super::{
    ASKED_LINE_HEIGHT, BODY_LINE_HEIGHT, BODY_MIN_LINES, BUTTON_HEIGHT, CARD_PADDING, CardActions,
    FeedbackField, PROPOSAL_ASKED, PROPOSAL_ASKED_TEXT, PROPOSAL_BEFORE, PROPOSAL_BUTTONS,
    PROPOSAL_CARD, PROPOSAL_CONTENT, PROPOSAL_MORE, PROPOSAL_MORE_ASKED, PROPOSAL_MORE_BUTTONS,
    PROPOSAL_PICTURE_ROWS, PROPOSAL_THUMBNAILS, PROPOSAL_VIEW, max_height, render, sample_entry,
    sample_png,
};
use crate::agent_api::{ProposalEntry, ProposalStatus};
use crate::render::{
    CODE_LINES_TAG, TABLE_BEFORE_TAG, TABLE_MORE_TAG, TABLE_SCROLL_TAG, TABLE_TAG,
};
use crate::views::proposal_parts::CardAction;

const COMPOSER: &str = "test-composer";
/// The smallest pop-out, the smallest main window, that one at 125 % and 150 % zoom, a usual one,
/// and the chat pane beside the sidebar in the small ones.
const SIZES: [(f32, f32); 7] = [
    (420., 480.),
    (640., 480.),
    (360., 480.),
    (512., 384.),
    (294., 384.),
    (427., 320.),
    (1280., 800.),
];
const ROUNDING: Pixels = px(1.);

struct Host {
    store: std::sync::Arc<store::Store>,
    entry: ProposalEntry,
    quote: Option<String>,
    feedback: Option<Entity<InputState>>,
    sent: Rc<Cell<usize>>,
}

impl Render for Host {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let nothing: CardAction = Rc::new(|_, _| {});
        let sent = self.sent.clone();
        let actions = CardActions {
            store: self.store.clone(),
            send: Rc::new(move |_, _| sent.set(sent.get() + 1)),
            edit: nothing.clone(),
            discard: nothing.clone(),
            allow: Some(Rc::new(|_, _, _| {})),
            request_changes: nothing.clone(),
        };
        let field = self.feedback.clone().map(|input| FeedbackField {
            input,
            submit: nothing.clone(),
            cancel: nothing.clone(),
        });
        let card = render(
            &self.entry,
            self.quote.clone(),
            actions,
            field.as_ref(),
            Utc::now(),
            px(max_height(f32::from(window.viewport_size().height))),
            cx,
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(div().flex_1().min_h_0())
            .child(div().flex_none().child(card))
            .child(
                div()
                    .h(px(90.))
                    .flex_none()
                    .debug_selector(|| COMPOSER.into()),
            )
    }
}

struct Card<'a> {
    window_cx: &'a mut VisualTestContext,
    host: Entity<Host>,
    sent: Rc<Cell<usize>>,
}

impl Card<'_> {
    fn draw(&mut self) {
        self.window_cx
            .update(|window, cx| window.draw(cx).clear(cx));
    }

    fn resize(&mut self, (width, height): (f32, f32)) {
        self.window_cx.simulate_resize(size(px(width), px(height)));
        self.draw();
    }

    fn show(&mut self, entry: ProposalEntry) {
        self.window_cx.update(|_, cx| {
            self.host.update(cx, |host, cx| {
                host.entry = entry;
                cx.notify();
            })
        });
        self.draw();
    }

    fn bounds(&mut self, selector: &'static str) -> Bounds<Pixels> {
        self.window_cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not on screen"))
    }

    fn shows(&mut self, selector: &'static str) -> bool {
        self.window_cx.debug_bounds(selector).is_some()
    }

    fn wheel_at(&mut self, position: Point<Pixels>, (x, y): (f32, f32)) {
        self.window_cx.simulate_event(ScrollWheelEvent {
            position,
            delta: ScrollDelta::Pixels(point(px(x), px(y))),
            ..Default::default()
        });
        self.draw();
    }

    fn wheel(&mut self, delta_y: f32) {
        let position = self.bounds(PROPOSAL_VIEW).center();
        self.wheel_at(position, (0., delta_y));
    }

    fn send_button(&mut self) -> Bounds<Pixels> {
        Bounds::new(
            self.bounds(PROPOSAL_BUTTONS).origin,
            size(px(40.), px(BUTTON_HEIGHT)),
        )
    }

    fn click_send(&mut self) {
        let send = self.send_button().center();
        self.window_cx.simulate_click(send, Default::default());
    }

    fn check(&mut self, case: &str) {
        self.check_places(case);
        self.check_asked(case);
        self.check_content(case);
        self.check_buttons(case);
    }

    fn check_places(&mut self, case: &str) {
        let (card, composer) = (self.bounds(PROPOSAL_CARD), self.bounds(COMPOSER));
        assert!(card.top() >= px(0.), "{case}: card starts above the window");
        assert!(
            card.bottom() <= composer.top(),
            "{case}: card covers the composer"
        );
        let (view, send) = (self.bounds(PROPOSAL_VIEW), self.send_button());
        assert!(
            send.top() >= view.bottom() && send.bottom() < card.bottom(),
            "{case}: send {send:?} leaves the card {card:?}"
        );
        let content = self.bounds(PROPOSAL_CONTENT);
        let least = content
            .size
            .height
            .min(px(BODY_LINE_HEIGHT * BODY_MIN_LINES));
        assert!(
            view.size.height >= least - ROUNDING,
            "{case}: {view:?} shows less than three lines of {content:?}"
        );
        assert!(content.left() >= card.left() && content.right() <= card.right());
    }

    fn asks_to_write(&mut self) -> bool {
        self.window_cx.update(|_, cx| {
            let host = self.host.read(cx);
            host.feedback.is_none() && host.entry.proposal.free_writing_ask.is_some()
        })
    }

    /// The asked permission stays between the draft and the buttons, wherever the draft scrolls.
    fn check_asked(&mut self, case: &str) {
        let asks = self.asks_to_write();
        assert_eq!(self.shows(PROPOSAL_ASKED), asks, "{case}: the permission");
        if !asks {
            return;
        }
        let (view, asked) = (self.bounds(PROPOSAL_VIEW), self.bounds(PROPOSAL_ASKED));
        let send = self.send_button();
        assert!(
            asked.top() >= view.bottom() && asked.bottom() <= send.top(),
            "{case}: {asked:?} is not between {view:?} and {send:?}"
        );
        assert!(asked.size.height >= px(ASKED_LINE_HEIGHT), "{case}");
        let start = self.bounds(PROPOSAL_ASKED_TEXT);
        assert_eq!(start.top(), asked.top(), "{case}: its first line");
        self.wheel(-300.);
        assert_eq!(self.bounds(PROPOSAL_ASKED), asked, "{case}: it moved");
        assert_eq!(self.bounds(PROPOSAL_ASKED_TEXT), start, "{case}: it moved");
        self.wheel(100_000.);
        self.wheel_at(asked.center(), (0., -100_000.));
        assert!(
            self.bounds(PROPOSAL_ASKED_TEXT).bottom() <= asked.bottom() + ROUNDING,
            "{case}: the end of the reason stays hidden"
        );
        self.wheel_at(asked.center(), (0., 100_000.));
    }

    /// A line from one edge of the card to the other.
    fn check_line(&mut self, selector: &'static str, case: &str) {
        let (line, card) = (self.bounds(selector), self.bounds(PROPOSAL_CARD));
        assert_eq!(
            (line.left(), line.right(), line.size.height),
            (card.left(), card.right(), px(1.)),
            "{case}: {selector}"
        );
    }

    /// Each line shows while content is hidden behind its edge, and only then.
    fn check_content(&mut self, case: &str) {
        let (view, start) = (self.bounds(PROPOSAL_VIEW), self.bounds(PROPOSAL_CONTENT));
        let buttons = self.bounds(PROPOSAL_BUTTONS);
        let hidden = start.bottom() > view.bottom() + ROUNDING;
        assert_eq!(self.shows(PROPOSAL_MORE), hidden, "{case}: the mark");
        if hidden {
            let mark = self.bounds(PROPOSAL_MORE);
            assert_eq!(mark.bottom(), view.bottom(), "{case}: the lower line");
            self.check_line(PROPOSAL_MORE, case);
            assert!(!self.shows(PROPOSAL_BEFORE), "{case}: a line at the start");
            self.wheel(-1.);
            assert!(self.shows(PROPOSAL_MORE), "{case}: the mark after a bit");
        }
        self.wheel(-100_000.);
        let end = self.bounds(PROPOSAL_CONTENT).bottom();
        assert!(
            end <= view.bottom() + ROUNDING,
            "{case}: the content ends at {end}, hidden below {view:?}"
        );
        assert!(!self.shows(PROPOSAL_MORE), "{case}: the mark at the end");
        assert_eq!(
            self.shows(PROPOSAL_BEFORE),
            hidden,
            "{case}: the upper line"
        );
        if hidden {
            let line = self.bounds(PROPOSAL_BEFORE);
            assert_eq!(line.top(), view.top(), "{case}: the upper line");
            self.check_line(PROPOSAL_BEFORE, case);
        }
        assert_eq!(
            self.bounds(PROPOSAL_BUTTONS),
            buttons,
            "{case}: buttons moved"
        );
        self.wheel(100_000.);
        assert_eq!(self.bounds(PROPOSAL_CONTENT), start, "{case}: back up");
    }

    fn check_buttons(&mut self, case: &str) {
        let start = self.bounds(PROPOSAL_BUTTONS);
        let room_ends = self.bounds(PROPOSAL_CARD).bottom() - px(CARD_PADDING);
        let hidden = start.bottom() > room_ends + ROUNDING;
        assert_eq!(
            self.shows(PROPOSAL_MORE_BUTTONS),
            hidden,
            "{case}: the mark over the buttons"
        );
        let over_send = self.send_button().center();
        self.wheel_at(over_send, (0., -100_000.));
        assert!(
            self.bounds(PROPOSAL_BUTTONS).bottom() <= room_ends + ROUNDING,
            "{case}: the last buttons stay hidden"
        );
        assert!(!self.shows(PROPOSAL_MORE_BUTTONS), "{case}: at the end");
        self.wheel_at(over_send, (0., 100_000.));
        assert_eq!(self.bounds(PROPOSAL_BUTTONS), start, "{case}: back up");
    }
}

fn open(cx: &mut TestAppContext, entry: ProposalEntry) -> Card<'_> {
    cx.update(gpui_kit::init);
    let sent = Rc::new(Cell::new(0));
    let (host, window_cx) = cx.add_window_view({
        let sent = sent.clone();
        move |_, _| Host {
            store: std::sync::Arc::new(store::Store::open_in_memory().unwrap()),
            quote: (entry.proposal.subject.is_none())
                .then(|| "Mara Lindqvist: How did the regression run go?".to_owned()),
            entry,
            feedback: None,
            sent,
        }
    });
    let mut card = Card {
        window_cx,
        host,
        sent,
    };
    card.draw();
    card
}

fn long_text() -> String {
    (1..=50)
        .map(|line| format!("Line {line} of the report"))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn wide_table() -> String {
    let row = "| Measurements ".repeat(14);
    format!("{row}|\n{}|\n{row}|\n{row}|", "|---".repeat(14))
}

fn with_request(mut entry: ProposalEntry, reason: &str) -> ProposalEntry {
    entry.proposal.free_writing_ask = Some(mcp::FreeWritingAsk {
        minutes: 30,
        reason: reason.to_owned(),
    });
    entry
}

fn with_long_request(entry: ProposalEntry) -> ProposalEntry {
    with_request(entry, &"following the talk ".repeat(20))
}

fn drafts() -> Vec<(&'static str, String)> {
    let code: String = (1..=60).map(|line| format!("let x{line} = 1;\n")).collect();
    let table: String = (1..=40).map(|row| format!("| {row} | done |\n")).collect();
    vec![
        ("short", "Done.".to_owned()),
        ("long", long_text()),
        ("unbroken line", "x".repeat(6000)),
        ("code block", format!("```rust\n{code}```")),
        (
            "long code line",
            format!("```\n{}\n```", "word ".repeat(300)),
        ),
        ("list", "- one more point\n".repeat(60)),
        ("table", format!("| Step | State |\n|---|---|\n{table}")),
        ("wide table", wide_table()),
    ]
}

#[gpui_kit::test]
fn every_draft_can_be_read_to_its_end_with_the_buttons_in_place(cx: &mut TestAppContext) {
    let _guard = crate::i18n::locale_test_lock();
    let mut card = open(cx, sample_entry("", &[], &[]));
    for locale in ["en", "de"] {
        app_base::ui_locale::apply_locale(locale);
        for size in SIZES {
            card.resize(size);
            for (name, text) in drafts() {
                for (pictures, asks) in [(0, false), (4, false), (4, true)] {
                    let images = vec![sample_png(8, 0); pictures];
                    let mut entry = sample_entry(&text, &[("u1", "Ada")], &images);
                    if asks {
                        entry = with_long_request(entry);
                    }
                    card.show(entry);
                    card.check(&format!(
                        "{locale} {size:?} {name}, {pictures} pictures, asks: {asks}"
                    ));
                }
            }
        }
    }
    app_base::ui_locale::apply_locale("en");
}

#[gpui_kit::test]
fn a_long_title_and_a_long_request_leave_the_buttons_in_the_card(cx: &mut TestAppContext) {
    let _guard = crate::i18n::locale_test_lock();
    app_base::ui_locale::apply_locale("de");
    let entry = |pictures: usize| {
        let mut entry = sample_entry(&long_text(), &[], &vec![sample_png(8, 0); pictures]);
        entry.proposal.subject = Some("Release title ".repeat(18));
        with_long_request(entry)
    };
    let mut card = open(cx, entry(0));
    let mut clicks = 0;
    for size in SIZES {
        card.resize(size);
        for pictures in 0..=4 {
            card.show(entry(pictures));
            card.check(&format!("{size:?}, {pictures} pictures"));
            card.wheel(-300.);
            card.click_send();
            card.wheel(100_000.);
            clicks += 1;
        }
    }
    assert_eq!(card.sent.get(), clicks);
    app_base::ui_locale::apply_locale("en");
}

#[gpui_kit::test]
fn the_asked_permission_stays_above_the_buttons_of_a_long_draft(cx: &mut TestAppContext) {
    let _guard = crate::i18n::locale_test_lock();
    let long_reason = "following the talk ".repeat(10);
    let mut card = open(cx, sample_entry("", &[], &[]));
    for locale in ["en", "de"] {
        app_base::ui_locale::apply_locale(locale);
        for size in SIZES {
            card.resize(size);
            for reason in ["", "to follow the talk", long_reason.as_str()] {
                card.show(with_request(sample_entry(&long_text(), &[], &[]), reason));
                let case = format!("{locale} {size:?}, reason {reason:?}");
                card.check(&case);
                let whole = !card.shows(PROPOSAL_MORE_ASKED);
                assert!(whole || !reason.is_empty(), "{case}: who asks for what");
            }
        }
        // The last size is a usual window: it has room for the whole reason and every button.
        assert!(!card.shows(PROPOSAL_MORE_ASKED), "{locale}: the reason");
        assert!(!card.shows(PROPOSAL_MORE_BUTTONS), "{locale}: the buttons");
        let (all, buttons) = (card.bounds(PROPOSAL_CARD), card.bounds(PROPOSAL_BUTTONS));
        assert!(buttons.bottom() <= all.bottom() - px(CARD_PADDING) + ROUNDING);
    }
    app_base::ui_locale::apply_locale("en");
}

#[gpui_kit::test]
fn an_outdated_a_failed_and_a_commented_draft_scroll_too(cx: &mut TestAppContext) {
    let mut card = open(cx, sample_entry(&long_text(), &[], &[]));
    for status in [
        ProposalStatus::Stale {
            answered_at: chrono::Local::now(),
        },
        ProposalStatus::Failed {
            reason: "offline".to_owned(),
        },
    ] {
        let mut entry = sample_entry(&long_text(), &[], &[]);
        entry.status = status;
        let case = format!("{:?}", entry.status);
        card.show(entry);
        card.check(&case);
    }
    let host = card.host.clone();
    card.window_cx.update(|window, cx| {
        let input = cx.new(|cx| InputState::new(window, cx));
        host.update(cx, |host, _| host.feedback = Some(input));
    });
    card.show(sample_entry(&long_text(), &[], &[]));
    card.check("asking for changes");
}

#[gpui_kit::test]
fn a_draft_that_replaces_a_scrolled_one_starts_at_its_first_line(cx: &mut TestAppContext) {
    let mut card = open(cx, sample_entry(&long_text(), &[], &[]));
    let top = card.bounds(PROPOSAL_CONTENT).top();
    card.wheel(-300.);
    assert!(card.bounds(PROPOSAL_CONTENT).top() < top);
    let mut next = sample_entry(&long_text(), &[], &[]);
    next.proposal.id = "p2".to_owned();
    card.show(next);
    assert_eq!(card.bounds(PROPOSAL_CONTENT).top(), top);
}

#[gpui_kit::test]
fn a_draft_that_ends_at_the_edge_of_the_view_says_so(cx: &mut TestAppContext) {
    let lines = |count: usize| "- point\n".repeat(count);
    let mut card = open(cx, sample_entry("", &[], &[]));
    let mut marked = Vec::new();
    for count in 5..20 {
        card.show(sample_entry(&lines(count), &[], &[]));
        card.check(&format!("{count} lines"));
        marked.push(card.shows(PROPOSAL_MORE));
    }
    assert!(!marked[0] && marked[marked.len() - 1]);
}

#[gpui_kit::test]
fn all_pictures_show_side_by_side_or_in_rows(cx: &mut TestAppContext) {
    let mut card = open(cx, sample_entry("", &[], &[]));
    for size in SIZES.into_iter().chain([(270., 480.)]) {
        card.resize(size);
        card.show(sample_entry("", &[], &vec![sample_png(8, 0); 4]));
        let (pictures, content) = (
            card.bounds(PROPOSAL_THUMBNAILS),
            card.bounds(PROPOSAL_CONTENT),
        );
        assert!(pictures.bottom() <= content.bottom(), "{size:?}");
        let one_row = 4. * 48. + 3. * 8.;
        let rows = if pictures.size.width >= px(one_row) {
            1.
        } else {
            2.
        };
        assert_eq!(
            pictures.size.height,
            px(rows * 48. + (rows - 1.) * 8.),
            "{size:?}"
        );
    }
}

#[gpui_kit::test]
fn a_long_text_does_not_hide_a_picture_read_by_path(cx: &mut TestAppContext) {
    let mut entry = sample_entry(
        &"A long answer.\n\n".repeat(40),
        &[],
        &[sample_png(8, 0), sample_png(8, 0)],
    );
    entry.images[0].path = Some(r"C:\Projects\Release 43\Very Long Folder Name\chart.png".into());
    entry.proposal.subject = Some("A subject\nof many lines".repeat(10));
    let mut card = open(cx, entry);
    for size in SIZES {
        card.resize(size);
        card.check(&format!("picture by path {size:?}"));
        card.wheel(100_000.);
        let (picture, view) = (
            card.bounds(PROPOSAL_PICTURE_ROWS),
            card.bounds(PROPOSAL_VIEW),
        );
        assert!(picture.right() <= view.right() + ROUNDING, "{size:?}");
        assert!(picture.top() >= view.top() - ROUNDING, "{size:?}");
        assert!(picture.bottom() <= view.bottom() + ROUNDING, "{size:?}");
        assert!(
            card.bounds(PROPOSAL_THUMBNAILS).top() > view.bottom(),
            "{size:?}"
        );
    }
}

#[gpui_kit::test]
fn a_long_code_line_wraps_clear_of_the_scrollbar(cx: &mut TestAppContext) {
    let mut card = open(cx, sample_entry("```\nshort\n```", &[], &[]));
    for size in SIZES {
        card.resize(size);
        card.show(sample_entry("```\nshort\n```", &[], &[]));
        let short = card.bounds(CODE_LINES_TAG).size.height;
        for line in ["word ".repeat(100), "x".repeat(500)] {
            card.show(sample_entry(&format!("```\n{line}\n```"), &[], &[]));
            let (lines, view) = (card.bounds(CODE_LINES_TAG), card.bounds(PROPOSAL_VIEW));
            assert!(lines.size.height > short * 1.5, "{size:?}: {lines:?}");
            assert!(
                lines.left() >= view.left() && lines.right() <= view.right() - px(12.),
                "{size:?}: {lines:?} in {view:?}"
            );
        }
    }
}

#[gpui_kit::test]
fn a_wide_table_marks_that_it_goes_on_until_its_last_column(cx: &mut TestAppContext) {
    let mut card = open(cx, sample_entry("", &[], &[]));
    for size in SIZES {
        card.resize(size);
        card.show(sample_entry("| a | b |\n|---|---|\n| 1 | 2 |", &[], &[]));
        assert!(!card.shows(TABLE_MORE_TAG), "{size:?}: a narrow table");
        card.show(sample_entry(&wide_table(), &[], &[]));
        let (mark, view) = (card.bounds(TABLE_MORE_TAG), card.bounds(PROPOSAL_VIEW));
        assert!(
            view.contains(&mark.origin)
                && mark.right() <= view.right()
                && mark.bottom() <= view.bottom(),
            "{size:?}: {mark:?} in {view:?}"
        );
        let content = card.bounds(PROPOSAL_CONTENT);
        card.wheel_at(mark.center(), (-100_000., 0.));
        let (table, shown) = (card.bounds(TABLE_TAG), card.bounds(TABLE_SCROLL_TAG));
        assert!(table.right() <= shown.right() + ROUNDING, "{size:?}");
        assert!(!card.shows(TABLE_MORE_TAG), "{size:?}: at the last column");
        assert!(card.shows(TABLE_BEFORE_TAG), "{size:?}: columns before it");
        assert_eq!(card.bounds(PROPOSAL_CONTENT), content, "{size:?}: moved");
        card.wheel_at(mark.center(), (100_000., 0.));
    }
}

/// For a mouse whose wheel only goes up and down.
#[gpui_kit::test]
fn the_scrollbar_of_a_wide_table_is_there_to_click(cx: &mut TestAppContext) {
    let mut card = open(cx, sample_entry(&wide_table(), &[], &[]));
    card.resize((640., 800.));
    let (table, shown) = (card.bounds(TABLE_TAG), card.bounds(TABLE_SCROLL_TAG));
    assert!(table.bottom() < shown.bottom(), "room below the last row");
    let bar = shown.bottom_right() - point(px(20.), px(6.));
    card.window_cx.simulate_click(bar, Default::default());
    card.draw();
    assert!(card.bounds(TABLE_TAG).left() < table.left());
}

/// The same card where the app shows it, over the composer of an open conversation.
#[gpui_kit::test]
fn a_long_draft_scrolls_in_an_open_chat_and_channel(cx: &mut TestAppContext) {
    use crate::app_state::{AppState, Mode, Selection};
    use crate::views::conversation::ConversationView;

    cx.update(gpui_kit::init);
    let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
    crate::demo::seed(&store);
    let chat = "demo-chat-release";
    let channel = "demo-channel-1-3";
    let picture = store::AttachmentImage {
        name: "chart.png".to_owned(),
        format: "png".to_owned(),
        bytes: sample_png(8, 0),
        width: Some(8),
        height: Some(8),
    };
    for (id, conversation_id, subject) in
        [("chat", chat, None), ("post", channel, Some("Release 43"))]
    {
        store
            .insert_agent_proposal(&store::AgentProposalRecord {
                id: id.to_owned(),
                conversation_id: conversation_id.to_owned(),
                reply_to_message_id: subject.is_none().then(|| "m5b".to_owned()),
                subject: subject.map(str::to_owned),
                text: long_text(),
                send_at: None,
                forward: None,
                messages: Vec::new(),
                importance: Default::default(),
                gif: None,
                mentions: Vec::new(),
                images: vec![picture.clone(), picture.clone()],
                agent: Some("claude".to_owned()),
                writer: None,
                session_id: None,
                created_at: Utc::now(),
                state: "pending".to_owned(),
                resolved_at: None,
            })
            .unwrap();
    }
    let (window, app) = cx.update(|cx| {
        crate::agent_api::init(store.clone(), false, cx);
        let app = cx.new(|_| {
            let mut state = AppState::new(store, Mode::default());
            state.selection = Some(Selection::Chat(chat.to_owned()));
            state
        });
        let shown = app.clone();
        let (window, _) = gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| ConversationView::new(shown, window, cx))
        })
        .unwrap();
        (window, app)
    });
    let mut visual = VisualTestContext::from_window(window, cx);
    let draw = |visual: &mut VisualTestContext| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    };
    for selection in [
        Selection::Chat(chat.to_owned()),
        Selection::Channel(channel.to_owned()),
    ] {
        app.update(&mut visual, |state, cx| state.select(selection.clone(), cx));
        for (width, height) in SIZES {
            visual.simulate_resize(size(px(width), px(height)));
            draw(&mut visual);
            let case = format!("{selection:?} {width}x{height}");
            let card = visual.debug_bounds(PROPOSAL_CARD).expect("the card");
            let view = visual.debug_bounds(PROPOSAL_VIEW).expect("the view");
            let content = visual.debug_bounds(PROPOSAL_CONTENT).expect("the content");
            let buttons = visual.debug_bounds(PROPOSAL_BUTTONS).expect("the buttons");
            assert!(
                card.top() >= px(0.) && card.bottom() <= px(height),
                "{case}"
            );
            assert!(
                view.size.height >= px(BODY_LINE_HEIGHT * BODY_MIN_LINES),
                "{case}"
            );
            assert!(
                buttons.top() + px(BUTTON_HEIGHT) <= card.bottom() - px(CARD_PADDING),
                "{case}"
            );
            for (delta_y, more) in [(-100_000., false), (100_000., true)] {
                assert_ne!(visual.debug_bounds(PROPOSAL_MORE).is_some(), more, "{case}");
                visual.simulate_event(ScrollWheelEvent {
                    position: view.center(),
                    delta: ScrollDelta::Pixels(point(px(0.), px(delta_y))),
                    ..Default::default()
                });
                draw(&mut visual);
                assert_eq!(visual.debug_bounds(PROPOSAL_MORE).is_some(), more, "{case}");
                let now = visual.debug_bounds(PROPOSAL_CONTENT).expect("the content");
                if more {
                    assert_eq!(now.top(), content.top(), "{case}: back up");
                } else {
                    assert!(
                        now.bottom() <= view.bottom() + ROUNDING,
                        "{case}: the end stays hidden"
                    );
                }
            }
        }
    }
}
