//! The caret, clicks and selection in a text box like the composer, with right-to-left text.

use std::ops::Range;
use std::sync::Arc;

use gpui_kit::component::input::{
    InlineToken, RangeDecoration, RangeDecorationStyle, Textarea, TextareaState,
};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, EntityInputHandler as _,
    HeadlessAppContext, Hsla, IntoElement, NoopTextSystem, ParentElement as _, Pixels, Render,
    Styled as _, Window, div, hsla, point, px, size,
};

use super::rtl_tests::{GlyphOrder, ReorderingTextSystem};

const ADVANCE: f32 = 10.;
const FONT_SIZE: f32 = 16.;
const PILL_PADDING: f32 = 2.;
/// The room a text box keeps left of its text.
const TEXT_LEFT: f32 = 10.;
const ORDERS: [GlyphOrder; 2] = [GlyphOrder::LeftToRight, GlyphOrder::FromParagraphStart];
const PERSIAN: &str = "سلام دنیا";

#[test]
fn a_replaced_value_does_not_use_the_previous_caret_layout() {
    let mut typed = Typed::new("אב", 300., GlyphOrder::LeftToRight);
    let state = typed.state.clone();
    typed.with_window(|window, cx| {
        state.update(cx, |state, cx| {
            state.set_value("abcd", window, cx);
            assert!(!state.arrow_key_ends_the_text(false));
        });
    });
}

/// The key with the modifier that makes it go by word.
fn by_word(key: &str) -> String {
    let modifier = if cfg!(target_os = "macos") {
        "alt"
    } else {
        "ctrl"
    };
    format!("{modifier}-{key}")
}

struct TextBox {
    state: Entity<TextareaState>,
    width: f32,
}

impl Render for TextBox {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(self.width))
            .text_size(px(FONT_SIZE))
            .child(Textarea::new(&self.state).appearance(false).bordered(false))
    }
}

struct Typed {
    cx: HeadlessAppContext,
    window: AnyWindowHandle,
    state: Entity<TextareaState>,
    text: &'static str,
}

impl Typed {
    fn new(text: &'static str, width: f32, order: GlyphOrder) -> Self {
        let mut cx = HeadlessAppContext::new(Arc::new(ReorderingTextSystem {
            fallback: NoopTextSystem::new(),
            order,
            ligatures: true,
        }));
        cx.update(gpui_kit::init);
        let mut state = None;
        let window = cx
            .open_window(size(px(600.), px(400.)), |window, cx: &mut App| {
                let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 8));
                input.update(cx, |input, cx| {
                    input.set_value(text, window, cx);
                    input.focus(window, cx);
                });
                state = Some(input.clone());
                let view = cx.new(|_| TextBox {
                    state: input,
                    width,
                });
                cx.new(|cx| gpui_kit::base::Root::new(view, window, cx))
            })
            .expect("open a headless window")
            .into();
        let state = state.expect("the window was built");
        Self {
            cx,
            window,
            state,
            text,
        }
    }

    fn with_window<T>(&mut self, act: impl FnOnce(&mut Window, &mut App) -> T) -> T {
        self.cx
            .update_window(self.window, |_, window, cx| {
                window.render_frame(cx);
                act(window, cx)
            })
            .expect("the window is open")
    }

    /// The index of a byte offset in characters.
    fn characters(&self, offset: usize) -> usize {
        self.text[..offset].chars().count()
    }

    fn offset(&self, character: usize) -> usize {
        self.text
            .char_indices()
            .nth(character)
            .map_or(self.text.len(), |(offset, _)| offset)
    }

    fn mention(&mut self, characters: Range<usize>) {
        let range = self.offset(characters.start)..self.offset(characters.end);
        let token = InlineToken::new("mention", &self.text[range.clone()]);
        let state = self.state.clone();
        self.with_window(|window, cx| {
            state
                .update(cx, |state, cx| {
                    state.replace_range_with_token(range, token, window, cx)
                })
                .expect("a mention in the text");
        });
    }

    fn place_caret(&mut self, character: usize) {
        let offset = self.offset(character);
        let state = self.state.clone();
        self.with_window(|_, cx| {
            state.update(cx, |state, cx| state.set_selected_range(offset..offset, cx));
        });
    }

    /// How far a text of one row stands from the left. A text of several rows is measured from
    /// the left of the box.
    fn inset(&mut self) -> f32 {
        let units = self.text.encode_utf16().count();
        let state = self.state.clone();
        self.with_window(|window, cx| {
            state.update(cx, |state, cx| {
                let places: Vec<_> = (0..=units)
                    .filter_map(|unit| {
                        state.bounds_for_range(unit..unit, Bounds::default(), window, cx)
                    })
                    .map(|bounds| (bounds.left().as_f32(), bounds.top()))
                    .collect();
                let is_one_row = places.iter().all(|(_, top)| *top == places[0].1);
                let left = places
                    .iter()
                    .map(|(left, _)| *left)
                    .fold(f32::MAX, f32::min);
                if is_one_row { left } else { 0. }
            })
        })
    }

    /// The distance of a caret place from the left of the box.
    fn caret_left(&mut self, character: usize) -> f32 {
        let state = self.state.clone();
        self.with_window(|window, cx| {
            state.update(cx, |state, cx| {
                state
                    .bounds_for_range(character..character, Bounds::default(), window, cx)
                    .expect("in the text")
                    .left()
                    .as_f32()
            })
        })
    }

    /// The stretches a highlight takes from the left of the text, as left and right edge and the top of its row.
    fn highlight(&mut self, characters: Range<usize>) -> Vec<(f32, f32, f32)> {
        let color: Hsla = hsla(0.1, 1., 0.5, 1.);
        let range = self.offset(characters.start)..self.offset(characters.end);
        let text_left = TEXT_LEFT + self.inset();
        let state = self.state.clone();
        self.with_window(|window, cx| {
            let pills = state.update(cx, |state, cx| {
                let pill = RangeDecoration::new(range)
                    .with_style(RangeDecorationStyle::Pill)
                    .with_color(color);
                state.create_range_decorations_collection(vec![pill], cx)
            });
            window.render_frame(cx);
            let scale = window.scale_factor();
            let stretches = window
                .painted_quads()
                .iter()
                .filter(|quad| quad.background == color.into())
                .map(|quad| {
                    let left = quad.bounds.origin.x.as_f32() / scale;
                    let right = left + quad.bounds.size.width.as_f32() / scale;
                    let top = quad.bounds.origin.y.as_f32() / scale;
                    (
                        left + PILL_PADDING - text_left,
                        right - PILL_PADDING - text_left,
                        top,
                    )
                })
                .collect();
            pills.set(Vec::new(), cx);
            stretches
        })
    }

    fn columns(&mut self, characters: Range<usize>) -> Vec<(f32, f32)> {
        self.highlight(characters)
            .into_iter()
            .map(|(left, right, _)| (left / ADVANCE, right / ADVANCE))
            .collect()
    }

    fn caret_column(&mut self, character: usize) -> f32 {
        // Columns count characters, and all of them take one UTF-16 unit here.
        (self.caret_left(character) - self.inset()) / ADVANCE
    }

    fn click(&mut self, x: f32, y: f32) -> usize {
        self.drag(x, x, y).end
    }

    fn drag(&mut self, from: f32, to: f32, y: f32) -> Range<usize> {
        let text_left = TEXT_LEFT + self.inset();
        let state = self.state.clone();
        let selected = self.with_window(|window, cx| {
            let at = |x: f32| point(px(text_left + x), px(y));
            window.drag(at(from), at(to), cx);
            state.read(cx).selected_range()
        });
        self.characters(selected.start)..self.characters(selected.end)
    }

    /// The caret after each press of a key, until it stops moving.
    fn walk(&mut self, key: &str) -> Vec<usize> {
        let mut carets = vec![];
        loop {
            let caret = self.press(key).end;
            if carets.last() == Some(&caret) {
                return carets;
            }
            carets.push(caret);
            assert!(carets.len() < 100, "{key} turns back: {carets:?}");
        }
    }

    fn press(&mut self, key: &str) -> Range<usize> {
        let state = self.state.clone();
        let selected = self.with_window(|window, cx| {
            window.press(key, cx);
            state.read(cx).selected_range()
        });
        self.characters(selected.start)..self.characters(selected.end)
    }
}

#[test]
fn a_click_puts_the_caret_beside_the_persian_letter_under_the_pointer() {
    let length = PERSIAN.chars().count();
    for order in ORDERS {
        let mut typed = Typed::new(PERSIAN, 400., order);
        for letter in 0..length {
            let right_edge = (length - letter) as f32 * ADVANCE;
            assert_eq!(typed.click(right_edge - 2., 10.), letter);
            assert_eq!(typed.click(right_edge - 8., 10.), letter + 1);
        }
        assert_eq!(typed.click(95., 10.), 0, "right of the text is its start");
    }
}

#[test]
fn the_caret_is_drawn_where_the_next_persian_letter_goes() {
    let length = PERSIAN.chars().count();
    for order in ORDERS {
        let mut typed = Typed::new(PERSIAN, 400., order);
        for letter in 0..=length {
            assert_eq!(typed.caret_column(letter), (length - letter) as f32);
        }
        let mut lone = Typed::new("ن", 400., order);
        assert_eq!((lone.caret_column(0), lone.caret_column(1)), (1., 0.));
    }
}

#[test]
fn a_highlight_covers_the_selected_persian_letters() {
    for order in ORDERS {
        let mut typed = Typed::new(PERSIAN, 400., order);
        assert_eq!(typed.columns(0..9), [(0., 9.)]);
        assert_eq!(typed.columns(0..4), [(5., 9.)]);
        assert_eq!(typed.columns(5..9), [(0., 4.)]);
        assert_eq!(typed.columns(2..3), [(6., 7.)], "the second letter of لا");
    }
}

#[test]
fn a_drag_selects_the_persian_letters_it_passes() {
    for order in ORDERS {
        let mut typed = Typed::new(PERSIAN, 400., order);
        assert_eq!(typed.drag(89., 51., 10.), 0..4);
        assert_eq!(typed.drag(1., 39., 10.), 5..9);
    }
}

#[test]
fn mixed_text_is_clicked_and_highlighted_in_its_own_direction() {
    for order in ORDERS {
        let mut typed = Typed::new("abc سلام", 400., order);
        assert_eq!(typed.click(12., 10.), 1);
        assert_eq!(typed.click(78., 10.), 4);
        assert_eq!(typed.click(52., 10.), 7);
        assert_eq!(typed.columns(0..6), [(0., 4.), (6., 8.)]);
    }
}

#[test]
fn left_goes_forward_in_a_persian_line_and_back_in_an_english_one() {
    for order in ORDERS {
        let mut typed = Typed::new(PERSIAN, 400., order);
        typed.place_caret(2);
        assert_eq!(typed.press("left"), 3..3);
        assert_eq!(typed.press("right"), 2..2);
        assert_eq!(typed.press("shift-left"), 2..3);
        assert_eq!(typed.press("left"), 3..3);

        let mut latin = Typed::new("abcd", 400., order);
        latin.place_caret(2);
        assert_eq!(latin.press("left"), 1..1);
        assert_eq!(latin.press("shift-right"), 1..2);
        assert_eq!(latin.press("right"), 2..2);
    }
}

#[test]
fn each_row_of_a_wrapped_persian_text_has_its_own_caret_places() {
    for order in ORDERS {
        let mut typed = Typed::new("سلام دنیا سلام دنیا", 120., order);
        let rows = typed.highlight(0..19);
        assert!(rows.len() > 1, "the text wraps: {rows:?}");
        let (_, right, top) = rows[1];
        let first = typed.click(right - 2., top + 5.);
        assert!(first > 0);
        assert_eq!(typed.click(right - 8., top + 5.), first + 1);
    }
}

#[test]
fn an_arrow_key_reaches_every_place_of_a_text() {
    let texts = [
        ("سلام\n\nدنیا", 400.),
        ("12\nسلام", 400.),
        ("سلام دنیا GitHub را باز کن", 120.),
        ("open سلام دنیا in the other window", 120.),
        ("سلام hello دنیا", 400.),
        ("abc سلام def\nghi سلام", 400.),
    ];
    for order in ORDERS {
        for (text, width) in texts {
            let length = text.chars().count();
            for (there, back) in [("left", "right"), ("right", "left")] {
                let mut typed = Typed::new(text, width, order);
                typed.place_caret(0);
                typed.walk(back);
                let mut walked = typed.walk(there);
                walked.extend(typed.walk(back).last());
                walked.sort_unstable();
                walked.dedup();
                assert_eq!(walked, (0..=length).collect::<Vec<_>>(), "{there}: {text}");
            }
        }
    }
}

#[test]
fn both_ends_of_a_word_in_a_line_of_the_other_direction_have_a_caret_place() {
    for order in ORDERS {
        for text in [
            "سلام hello دنیا",
            "abc سلام def",
            "سلام hello",
            "abc سلام 12 دنیا",
        ] {
            let mut typed = Typed::new(text, 400., order);
            let length = text.chars().count();
            let mut columns: Vec<_> = (0..=length)
                .map(|character| typed.caret_column(character))
                .collect();
            for (character, column) in columns.iter().enumerate() {
                let inside = if *column == 0. { 1. } else { -1. };
                let clicked = typed.click(column * ADVANCE + inside, 10.);
                assert_eq!(clicked, character, "{text}");
            }
            columns.sort_by(f32::total_cmp);
            let places: Vec<_> = (0..=length).map(|column| column as f32).collect();
            assert_eq!(columns, places, "{text}");
        }
        let mut typed = Typed::new("سلام hello دنیا", 400., order);
        assert_eq!((typed.caret_column(5), typed.caret_column(10)), (5., 10.));
        typed.place_caret(9);
        assert_eq!(typed.press("right"), 10..10);
    }
}

#[test]
fn a_persian_name_in_a_mention_does_not_turn_an_english_message_around() {
    for order in ORDERS {
        for (text, width, mention) in [
            ("@علی hello there my friend", 120., 0..4),
            ("first\n@علی hello\nthird", 400., 6..10),
        ] {
            let length = text.chars().count();
            let mut typed = Typed::new(text, width, order);
            typed.mention(mention.clone());
            let places: Vec<_> = (0..=length)
                .filter(|place| *place <= mention.start || *place >= mention.end)
                .collect();
            typed.place_caret(0);
            assert_eq!(typed.walk("right"), places[1..], "{text}");
            let back: Vec<_> = places[..places.len() - 1].iter().rev().copied().collect();
            assert_eq!(typed.walk("left"), back, "{text}");
        }
    }
}

#[test]
fn the_bounds_of_persian_letters_start_on_their_left() {
    for order in ORDERS {
        let mut typed = Typed::new("سلام :", 400., order);
        for (letters, left, right) in [(0..4, 2., 6.), (5..6, 0., 1.)] {
            let range = typed.offset(letters.start)..typed.offset(letters.end);
            let state = typed.state.clone();
            let bounds = typed
                .with_window(|_, cx| state.read(cx).range_to_bounds(&range))
                .expect("in the text");
            let text_left = TEXT_LEFT + typed.inset();
            let column = |x: Pixels| (x.as_f32() - text_left) / ADVANCE;
            assert_eq!(
                (column(bounds.left()), column(bounds.right())),
                (left, right)
            );
            assert!(bounds.size.height > px(0.));
        }
    }
}

#[test]
fn a_click_beside_a_mixed_line_finds_its_start_or_end() {
    for order in ORDERS {
        for (text, left, right) in [("سلام hello", 10, 0), ("abc سلام", 0, 8), ("12 سلام", 7, 0)]
        {
            let mut typed = Typed::new(text, 400., order);
            assert_eq!(typed.click(-5., 10.), left, "left of {text}");
            let beside = text.chars().count() as f32 * ADVANCE + 5.;
            assert_eq!(typed.click(beside, 10.), right, "right of {text}");
        }
    }
}

#[test]
fn the_rows_of_a_persian_list_item_stay_in_the_box() {
    for order in ORDERS {
        let mut typed = Typed::new("• سلام دنیا سلام دنیا", 120., order);
        let state = typed.state.clone();
        let marker = 0.."• ".len();
        typed.with_window(|_, cx| {
            state.update(cx, |state, cx| state.set_hanging_indents(vec![marker], cx));
        });
        let rows = typed.highlight(0..21);
        assert!(rows.len() > 1, "the item wraps: {rows:?}");
        for (row, (left, right, _)) in rows.into_iter().enumerate() {
            let hanging = if row == 0 { 0. } else { 2. * ADVANCE };
            assert_eq!(right, 90. - hanging, "beside the bullet");
            assert!(left >= 0., "from {left} to {right}");
        }
    }
}

#[test]
fn an_arrow_key_goes_on_from_the_end_of_a_wrapped_row() {
    for order in ORDERS {
        for (text, key, to_right) in [
            ("سلام دنیا سلام دنیا", "left", false),
            ("open سلام دنیا in the other window", "right", true),
        ] {
            let mut typed = Typed::new(text, 120., order);
            let (left, right, top) = typed.highlight(0..text.chars().count())[0];
            let edge = if to_right { right + 20. } else { left - 5. };
            let end_of_row = typed.click(edge, top + 5.);
            let next = typed.press(key).end;
            assert!(next > end_of_row, "{key} in {text}: {end_of_row} to {next}");
        }
    }
}

#[test]
fn arrow_keys_do_nothing_in_an_empty_box_with_a_persian_placeholder() {
    for order in ORDERS {
        let mut typed = Typed::new("", 400., order);
        let state = typed.state.clone();
        typed.with_window(|window, cx| {
            state.update(cx, |state, cx| state.set_placeholder(PERSIAN, window, cx));
        });
        for key in ["left", "right", "shift-left"] {
            assert_eq!(typed.press(key), 0..0, "{key}");
            assert_eq!(typed.press(&by_word(key)), 0..0, "{key} by word");
        }
    }
}

#[test]
fn an_arrow_key_passes_a_windows_line_end() {
    for order in ORDERS {
        let mut typed = Typed::new("سلام\r\nدنیا", 400., order);
        typed.place_caret(3);
        let walked = typed.walk("left");
        assert_eq!(walked, [4, 6, 7, 8, 9, 10]);
    }
}

#[test]
fn arrow_keys_move_to_their_side_inside_each_word_of_a_mixed_line() {
    for order in ORDERS {
        for text in ["سلام hello دنیا", "abc سلام def"] {
            let mut typed = Typed::new(text, 400., order);
            typed.place_caret(0);
            typed.walk("left");
            let mut column = 0.;
            for caret in typed.walk("right") {
                let next = typed.caret_column(caret);
                assert!(next >= column, "{text}: from {column} to {next}");
                column = next;
            }
            assert_eq!(column, text.chars().count() as f32);
        }
        let mut typed = Typed::new("سلام hello", 400., order);
        typed.place_caret(7);
        assert_eq!(typed.press("right"), 8..8);
        assert_eq!(typed.press("shift-left"), 7..8);
        assert_eq!(typed.press("right"), 8..8);
        assert_eq!(typed.press(&by_word("left")), 5..5);
    }
}

#[test]
fn word_keys_move_to_their_side() {
    for order in ORDERS {
        let mut typed = Typed::new(PERSIAN, 400., order);
        typed.place_caret(0);
        assert_eq!(typed.press(&by_word("left")), 4..4);
        assert_eq!(typed.press(&by_word("shift-left")), 4..9);
        assert_eq!(typed.press(&by_word("right")), 5..5);
    }
}

#[test]
fn the_caret_after_a_mention_stands_at_the_end_of_the_persian_text() {
    for order in ORDERS {
        let mut typed = Typed::new("@Ali سلام", 400., order);
        typed.mention(0..4);
        let first_letter = typed.caret_column(5);
        let end = typed.caret_column(9);
        assert_eq!(typed.caret_column(6), first_letter - 1.);
        assert_eq!(end, first_letter - 4., "left of the last letter");
        assert_eq!(typed.click(end * ADVANCE + 2., 10.), 9);
        typed.place_caret(0);
        let beside = RIGHT_EDGE - typed.inset() + 5.;
        assert_eq!(
            typed.click(beside, 10.),
            9,
            "the line starts with a Latin name"
        );
        typed.place_caret(9);
        assert_eq!(typed.press("left"), 0..0, "over the mention");
        assert_eq!(typed.press("right"), 9..9);
        assert_eq!(typed.press("right"), 8..8, "over the last letter");
    }
}

/// Where text starts that is read from the right, in a box of 400 pixels.
const RIGHT_EDGE: f32 = 370.;

#[test]
fn a_line_that_starts_with_a_persian_letter_starts_at_the_right_edge() {
    for order in ORDERS {
        let mut typed = Typed::new(PERSIAN, 400., order);
        assert_eq!(typed.caret_left(0), RIGHT_EDGE);
        assert_eq!(typed.caret_left(9), RIGHT_EDGE - 9. * ADVANCE);
        for text in ["hello", "hello سلام", "123"] {
            let mut typed = Typed::new(text, 400., order);
            assert_eq!(typed.caret_left(0), 0., "{text}");
        }
    }
}

#[test]
fn a_line_without_letters_starts_on_the_side_of_the_line_above() {
    for order in ORDERS {
        let mut typed = Typed::new("سلام\n\nhello\n", 400., order);
        assert_eq!(typed.caret_left(5), RIGHT_EDGE, "a new line after Persian");
        assert_eq!(typed.caret_left(6), 0.);
        assert_eq!(typed.caret_left(12), 0., "a new line after English");
        let mut numbered = Typed::new("سلام\n12", 400., order);
        assert_eq!(numbered.caret_left(7), RIGHT_EDGE);
    }
}

#[test]
fn each_row_of_a_wrapped_persian_text_ends_at_the_right_edge() {
    for order in ORDERS {
        let mut typed = Typed::new("سلام دنیا سلام دنیا", 120., order);
        let rows = typed.highlight(0..19);
        assert!(rows.len() > 1, "the text wraps: {rows:?}");
        for (_, right, _) in rows {
            assert_eq!(right, 90.);
        }
    }
}

#[test]
fn a_code_block_after_a_persian_line_stays_on_the_left() {
    for order in ORDERS {
        let mut typed = Typed::new("سلام\n{\n}", 400., order);
        let state = typed.state.clone();
        let code = typed.offset(5)..typed.offset(8);
        let _block = typed.with_window(|_, cx| {
            state.update(cx, |state, cx| {
                let block = RangeDecoration::new(code).with_style(RangeDecorationStyle::Block);
                state.create_range_decorations_collection(vec![block], cx)
            })
        });
        assert_eq!(typed.caret_left(0), RIGHT_EDGE);
        assert_eq!((typed.caret_left(5), typed.caret_left(7)), (0., 0.));
    }
}

#[test]
fn a_nested_persian_line_in_a_quote_keeps_its_indent_on_the_right() {
    for order in ORDERS {
        let mut typed = Typed::new("سلام\nسلام", 400., order);
        let state = typed.state.clone();
        let (nested, end) = (typed.offset(5), typed.offset(9));
        let _quote = typed.with_window(|_, cx| {
            state.update(cx, |state, cx| {
                state.set_line_indents(vec![(0, px(12.)), (nested, px(30.))], cx);
                let bar = RangeDecoration::new(0..end)
                    .with_style(RangeDecorationStyle::Bar)
                    .with_gap(px(12.));
                state.create_range_decorations_collection(vec![bar], cx)
            })
        });
        assert_eq!(typed.caret_left(0), RIGHT_EDGE, "the gap is on the left");
        assert_eq!(typed.caret_left(5), RIGHT_EDGE - 18.);
    }
}

#[test]
fn a_selected_line_without_letters_stays_inside_the_right_edge() {
    for order in ORDERS {
        let mut typed = Typed::new("سلام\n\n12\nسلام", 400., order);
        let rows = typed.highlight(0..13);
        assert_eq!(rows.len(), 4, "{rows:?}");
        for (left, right, _) in rows {
            assert!(left < right);
            assert_eq!(right, RIGHT_EDGE);
        }
    }
}
