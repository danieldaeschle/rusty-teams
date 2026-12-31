use super::lines::bullet_marker;
use super::*;
use crate::html_to_spans;

fn typed(draft: &mut Draft, text: &str) {
    let mut typing: Option<TypingStyle> = None;
    for character in text.chars() {
        let cursor = draft.text().len();
        let mut next = draft.text().to_owned();
        next.push(character);
        let cursor = draft.apply_edit(&next, cursor + character.len_utf8(), typing.as_ref());
        typing = draft.convert_typed(cursor).map(|(_, style)| style);
        draft.take_edits();
    }
}

#[test]
fn object_marks_stay_in_the_html_and_leave_the_plain_text() {
    let draft = Draft::plain("a \u{FFFC} b");
    assert_eq!(draft.plain_text(), "a b");
    assert_eq!(draft.to_html(), "<p>a \u{FFFC} b</p>");
    assert!(Draft::plain("\u{FFFC}").is_blank());
}

#[test]
fn custom_emoji_survive_edits_and_round_trip_as_inline_objects() {
    let mut draft = Draft::plain("Hi ");
    let key = "team-party;demo-party";
    let end = draft.replace_with_custom_emoji(3..3, key);
    draft.replace_with_custom_emoji(end..end, key);
    draft.clear_formatting(0..draft.text().len());
    assert_eq!(draft.plain_text(), "Hi :team-party::team-party:");
    let html = draft.to_html();
    assert_eq!(html.matches("itemid=\"team-party;demo-party\"").count(), 2);
    assert_eq!(Draft::from_spans(&html_to_spans(&html)).to_html(), html);
    draft.replace(3..end, "there");
    assert_eq!(draft.plain_text(), "Hi there:team-party:");
    assert_eq!(draft.to_html().matches("<img ").count(), 1);
}

#[test]
fn custom_emoji_edits_recover_the_hosted_ams_object_but_never_guess_an_id() {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    let ams = "https://eu-api.asm.skype.com/v1/objects/0-demo-cat/views/imgt2_anim";
    let encoded = STANDARD.encode(format!("id=x_0-demo-cat,type=1,url={ams}"));
    let graph = "https://graph.microsoft.com/v1.0/chats/c/messages/m/hostedContents";
    let edit = |source: &str| {
        Draft::from_spans(&html_to_spans(&format!(
            r#"hi <customemoji id="MC13" alt="crying_cat" source="{source}"></customemoji>"#
        )))
    };
    let mut draft = edit(&format!("{graph}/{encoded}/$value"));
    draft.replace(0..2, "hello");
    assert_eq!(draft.plain_text(), "hello :crying_cat:");
    assert!(
        draft
            .to_html()
            .contains(r#"itemid="crying_cat;0-demo-cat""#)
    );
    assert_eq!(
        edit(&format!("{graph}/aWQ9/$value")).to_html(),
        "<p>hi :crying_cat:</p>"
    );
    let id = STANDARD.encode("0-weu-d3-demo");
    let by_id = Draft::from_spans(&html_to_spans(&format!(
        r#"<customemoji id="{id}" alt="cat" source="{graph}/aWQ9/$value"></customemoji>"#
    )));
    assert!(by_id.to_html().contains(r#"itemid="cat;0-weu-d3-demo""#));
    assert_eq!(
        edit("https://example.com/v1/objects/unrelated/views/imgo").to_html(),
        "<p>hi :crying_cat:</p>"
    );
    let explicit = Draft::from_spans(&html_to_spans(
        r#"<img itemtype="http://schema.skype.com/CustomEmoji" itemid="cat;demo-cat" alt="different" src="https://example.com/image">"#,
    ));
    assert!(explicit.to_html().contains(r#"itemid="cat;demo-cat""#));
}

#[test]
fn custom_emoji_in_inline_code_are_escaped_shortcodes() {
    let mut draft = Draft::plain("type ");
    let end = draft.replace_with_custom_emoji(5..5, "a&b;demo-code");
    draft.toggle(0..end, MarkKind::Code);
    assert_eq!(draft.to_html(), "<p><code>type :a&amp;b:</code></p>");
    assert_eq!(draft.plain_text(), "type :a&b:");
}

#[test]
fn markdown_custom_emoji_keep_reading_order_across_blocks_and_table_cells() {
    let mut draft = Draft::plain("**hi X**\n| icon |\n| --- |\n| X |\n`X`");
    for key in ["wave;demo-wave", "cat;demo-cat", "bird;demo-bird"] {
        let start = draft.text().find('X').unwrap();
        draft.replace_with_custom_emoji(start..start + 1, key);
    }
    let draft = draft.into_markdown();
    let html = draft.to_html();
    assert!(html.starts_with("<p><b>hi <span"));
    assert!(html.find("wave;demo-wave").unwrap() < html.find("cat;demo-cat").unwrap());
    assert!(html.contains("<code>:bird:</code>"));
    assert_eq!(draft.plain_text(), "hi :wave:\nicon\n:cat:\n:bird:");
}

#[test]
fn slices_without_objects_keep_the_formatting_of_the_rest() {
    let mut draft = Draft::plain("ab\u{FFFC}cd");
    draft.toggle(0..draft.text().len(), MarkKind::Bold);
    let lines = draft.slice_without_objects(0..draft.text().len());
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].content, "abcd");
    assert_eq!(
        lines[0].marks,
        [Mark {
            range: 0..4,
            kind: MarkKind::Bold
        }]
    );
}

#[test]
fn lines_round_trip_through_json_with_formatting() {
    let mut draft = Draft::plain("bold\nitem\nafter");
    draft.toggle(0..4, MarkKind::Bold);
    draft.set_line_kind(1, LineKind::Bullet(0), None, 0);
    let json = serde_json::to_string(&draft.to_lines()).unwrap();
    let lines: Vec<DraftLine> = serde_json::from_str(&json).unwrap();
    let restored = Draft::from_lines(&lines);
    assert_eq!(restored.text(), draft.text());
    assert_eq!(restored.to_html(), draft.to_html());
    assert_eq!(restored.lines(), draft.lines());
}

fn typed_draft(text: &str) -> Draft {
    let mut draft = Draft::default();
    typed(&mut draft, text);
    draft
}

fn mark(range: Range<usize>, kind: MarkKind) -> Mark {
    Mark { range, kind }
}

#[test]
fn one_tilde_on_each_side_strikes_the_text_through() {
    let draft = typed_draft("old ~price~ and ~~gone~~, but ~/bin and ~/lib");
    assert_eq!(draft.text(), "old price and gone, but ~/bin and ~/lib");
    let strike = |range| mark(range, MarkKind::Strike);
    assert_eq!(draft.marks(), [strike(4..9), strike(14..18)]);
    assert_eq!(typed_draft("a~b~").text(), "a~b~");
}

#[test]
fn typed_markdown_becomes_formatting() {
    let draft = typed_draft("a **bold** and *it* or _it_ ~~gone~~ `code`");
    assert_eq!(draft.text(), "a bold and it or it gone code");
    assert_eq!(
        draft.marks(),
        [
            mark(2..6, MarkKind::Bold),
            mark(11..13, MarkKind::Bold),
            mark(17..19, MarkKind::Italic),
            mark(20..24, MarkKind::Strike),
            mark(25..29, MarkKind::Code),
        ]
    );
}

#[test]
fn typed_link_keeps_the_label_and_carries_the_url() {
    let draft = typed_draft("see [docs](https://example.com)");
    assert_eq!(draft.text(), "see docs");
    assert_eq!(
        draft.marks(),
        [mark(4..8, MarkKind::Link("https://example.com".into()))]
    );
}

#[test]
fn typed_and_pasted_markdown_links_keep_balanced_parentheses() {
    let url = "https://example.com/a_(b(c))/Ticket/912";
    let markdown = format!("see [docs]({url}).");
    for draft in [typed_draft(&markdown), Draft::from_markdown(&markdown)] {
        assert_eq!(draft.text(), "see docs.");
        assert_eq!(draft.marks(), [mark(4..8, MarkKind::Link(url.into()))]);
    }

    let incomplete = "[docs](https://example.com/a_(b)/next";
    assert_eq!(typed_draft(incomplete).text(), incomplete);
}

fn typed_autolinked(draft: &mut Draft, text: &str) {
    for character in text.chars() {
        let mut next = draft.text().to_owned();
        next.push(character);
        let cursor = next.len();
        draft.apply_edit(&next, cursor, None);
        draft.autolink_typed(cursor);
        draft.take_edits();
    }
}

fn autolinked(text: &str) -> Draft {
    let mut draft = Draft::default();
    typed_autolinked(&mut draft, text);
    draft
}

fn edited(draft: &mut Draft, range: Range<usize>, replacement: &str) {
    let mut next = draft.text().to_owned();
    next.replace_range(range.clone(), replacement);
    draft.apply_edit(&next, range.start + replacement.len(), None);
}

#[test]
fn typed_url_followed_by_a_space_becomes_a_link() {
    let draft = autolinked("https://example.com ");
    assert_eq!(
        draft.marks(),
        [mark(0..19, MarkKind::Link("https://example.com".into()))]
    );
}

#[test]
fn typed_url_followed_by_a_newline_becomes_a_link() {
    let draft = autolinked("a mailto:x@y.de\n");
    assert_eq!(
        draft.marks(),
        [mark(2..15, MarkKind::Link("mailto:x@y.de".into()))]
    );
}

#[test]
fn autolink_leaves_trailing_punctuation_out_and_adds_the_scheme() {
    let draft = autolinked("see www.x.de. ");
    assert_eq!(
        draft.marks(),
        [mark(4..12, MarkKind::Link("https://www.x.de".into()))]
    );
    let wiki = autolinked("https://a.b/x_(y) ");
    assert_eq!(
        wiki.marks(),
        [mark(0..17, MarkKind::Link("https://a.b/x_(y)".into()))]
    );
    let bracketed = autolinked("https://a.b) ");
    assert_eq!(
        bracketed.marks(),
        [mark(0..11, MarkKind::Link("https://a.b".into()))]
    );
}

#[test]
fn autolink_starts_after_any_non_alphanumeric_character() {
    let bracketed = autolinked("(https://a.b) ");
    assert_eq!(
        bracketed.marks(),
        [mark(1..12, MarkKind::Link("https://a.b".into()))]
    );
    let quoted = autolinked("\"www.x.de\" ");
    assert_eq!(
        quoted.marks(),
        [mark(1..9, MarkKind::Link("https://www.x.de".into()))]
    );
    let colon = autolinked("see:https://a.b ");
    assert_eq!(
        colon.marks(),
        [mark(4..15, MarkKind::Link("https://a.b".into()))]
    );
    assert!(autolinked("xhttps://a.b ").marks().is_empty());
}

#[test]
fn a_link_labelled_with_a_bare_domain_keeps_its_url_when_relabelled() {
    let mut draft = Draft::plain("example.com");
    draft.set_link(0..11, "example.com");
    edited(&mut draft, 0..11, "our site");
    assert_eq!(
        draft.marks(),
        [mark(0..8, MarkKind::Link("https://example.com".into()))]
    );
}

#[test]
fn autolink_skips_plain_words_code_and_existing_links() {
    assert!(autolinked("example.com ").marks().is_empty());
    assert!(autolinked("http:// ").marks().is_empty());
    let mut block = Draft::from_markdown("```\nhttps://a.b");
    typed_autolinked(&mut block, " ");
    assert!(block.marks().is_empty());
    let mut code = Draft::plain("https://a.b");
    code.toggle(0..11, MarkKind::Code);
    typed_autolinked(&mut code, " ");
    assert_eq!(code.marks(), [mark(0..11, MarkKind::Code)]);
    let mut linked = Draft::plain("https://a.b");
    linked.set_link(0..11, "https://other.de");
    typed_autolinked(&mut linked, " ");
    assert_eq!(
        linked.marks(),
        [mark(0..11, MarkKind::Link("https://other.de".into()))]
    );
}

#[test]
fn markdown_import_links_bare_urls_outside_code_and_labels() {
    let draft = Draft::from_markdown("go to https://a.b now");
    assert_eq!(
        draft.marks(),
        [mark(6..17, MarkKind::Link("https://a.b".into()))]
    );
    assert_eq!(
        Draft::from_markdown("run `https://a.b` now").marks(),
        [mark(4..15, MarkKind::Code)]
    );
    let labelled = Draft::from_markdown("[https://a.b](https://c.d)");
    assert_eq!(
        labelled.marks(),
        [mark(0..11, MarkKind::Link("https://c.d".into()))]
    );
    assert!(has_markdown("x https://a.b y"));
}

#[test]
fn editing_an_auto_link_moves_its_url() {
    let mut draft = autolinked("https://a.bc ");
    edited(&mut draft, 11..12, "d");
    assert_eq!(
        draft.marks(),
        [mark(0..12, MarkKind::Link("https://a.bd".into()))]
    );
    edited(&mut draft, 11..11, "e");
    assert_eq!(
        draft.marks(),
        [mark(0..13, MarkKind::Link("https://a.bed".into()))]
    );
}

#[test]
fn editing_a_labelled_link_keeps_its_url() {
    let mut draft = typed_draft("[docs](https://example.com)");
    edited(&mut draft, 2..2, "x");
    assert_eq!(
        draft.marks(),
        [mark(0..5, MarkKind::Link("https://example.com".into()))]
    );
}

#[test]
fn breaking_an_auto_link_into_non_url_text_removes_it() {
    let mut draft = autolinked("https://a.bc ");
    edited(&mut draft, 9..9, " ");
    assert!(draft.marks().is_empty());
}

#[test]
fn an_auto_link_can_be_relabelled_or_unlinked() {
    let mut draft = autolinked("https://a.bc ");
    assert_eq!(draft.link_in(0..4), Some("https://a.bc".into()));
    draft.set_link(0..12, "https://other.de");
    assert_eq!(
        draft.marks(),
        [mark(0..12, MarkKind::Link("https://other.de".into()))]
    );
    edited(&mut draft, 12..12, "x");
    draft.set_link(0..12, "");
    assert!(draft.marks().is_empty());
}

#[test]
fn snake_case_and_spaced_stars_stay_text() {
    assert_eq!(typed_draft("snake_case_name").text(), "snake_case_name");
    assert_eq!(typed_draft("2 * 3 * 4").text(), "2 * 3 * 4");
    assert!(typed_draft("a** b**").marks().is_empty());
}

#[test]
fn typing_at_the_end_of_bold_continues_it_but_not_after_a_link() {
    let mut draft = Draft::plain("b");
    draft.toggle(0..1, MarkKind::Bold);
    typed(&mut draft, "x");
    assert_eq!(draft.marks(), [mark(0..2, MarkKind::Bold)]);
    let converted = typed_draft("**b**x");
    assert_eq!(converted.marks(), [mark(0..1, MarkKind::Bold)]);
    let mut linked = typed_draft("[a](u)");
    typed(&mut linked, "b");
    assert_eq!(
        linked.marks(),
        [mark(0..1, MarkKind::Link("https://u".into()))]
    );
}

#[test]
fn typing_style_switches_bold_on_and_off_for_the_next_text() {
    let mut draft = Draft::plain("ab");
    let typing = TypingStyle {
        at: 2,
        add: vec![MarkKind::Bold],
        remove: Vec::new(),
    };
    draft.apply_edit("abc", 3, Some(&typing));
    assert_eq!(draft.marks(), [mark(2..3, MarkKind::Bold)]);
    let off = TypingStyle {
        at: 3,
        add: Vec::new(),
        remove: vec![MarkKind::Bold],
    };
    draft.apply_edit("abcd", 4, Some(&off));
    assert_eq!(draft.marks(), [mark(2..3, MarkKind::Bold)]);
}

#[test]
fn toggle_on_a_mixed_selection_formats_all_then_clears() {
    let mut draft = Draft::plain("hello world");
    draft.toggle(0..5, MarkKind::Bold);
    assert_eq!(draft.state(0..11, &MarkKind::Bold), FormatState::Mixed);
    draft.toggle(0..11, MarkKind::Bold);
    assert_eq!(draft.state(0..11, &MarkKind::Bold), FormatState::On);
    draft.toggle(0..11, MarkKind::Bold);
    assert_eq!(draft.state(0..11, &MarkKind::Bold), FormatState::Off);
    assert!(draft.marks().is_empty());
}

#[test]
fn deleting_inside_and_across_marks_shifts_and_clips() {
    let mut draft = Draft::plain("aa bold cc");
    draft.toggle(3..7, MarkKind::Bold);
    draft.apply_edit("aa bld cc", 4, None);
    assert_eq!(draft.marks(), [mark(3..6, MarkKind::Bold)]);
    draft.apply_edit("ald cc", 1, None);
    assert_eq!(draft.marks(), [mark(1..3, MarkKind::Bold)]);
    draft.apply_edit("XXald cc", 2, None);
    assert_eq!(draft.marks(), [mark(3..5, MarkKind::Bold)]);
}

#[test]
fn repeated_characters_are_attributed_to_the_cursor() {
    let mut draft = Draft::plain("aa");
    draft.toggle(0..1, MarkKind::Bold);
    draft.apply_edit("aaa", 2, None);
    assert_eq!(draft.marks(), [mark(0..2, MarkKind::Bold)]);
}

#[test]
fn list_shortcuts_turn_lines_into_items() {
    let draft = typed_draft("- one");
    assert_eq!(draft.text(), "• one");
    assert_eq!(draft.lines(), [LineKind::Bullet(0)]);
    let numbered = typed_draft("1. one");
    assert_eq!(numbered.text(), "1. one");
    assert_eq!(numbered.lines(), [LineKind::Numbered(0)]);
    let quote = typed_draft(">said");
    assert_eq!(quote.text(), "said");
    assert_eq!(quote.lines(), [LineKind::Quote]);
    let spaced = typed_draft("> said");
    assert_eq!(spaced.text(), " said");
    assert_eq!(spaced.lines(), [LineKind::Quote]);
}

#[test]
fn enter_continues_a_list_and_ends_it_on_an_empty_item() {
    let mut draft = typed_draft("1. one");
    let cursor = draft.break_line(draft.text().len(), false).unwrap();
    assert_eq!(draft.text(), "1. one\n2. ");
    assert_eq!(cursor, draft.text().len());
    typed(&mut draft, "two");
    let cursor = draft.break_line(draft.text().len(), false).unwrap();
    let cursor = draft.break_line(cursor, false).unwrap();
    assert_eq!(draft.text(), "1. one\n2. two\n");
    assert_eq!(cursor, draft.text().len());
    assert_eq!(draft.lines()[2], LineKind::Text);
    assert_eq!(Draft::plain("x").break_line(1, false), None);
}

#[test]
fn enter_in_the_middle_of_an_item_splits_it_and_renumbers() {
    let mut draft = Draft::from_markdown("1. ab\n2. c");
    draft.break_line(4, false).unwrap();
    assert_eq!(draft.text(), "1. a\n2. b\n3. c");
    let edits = draft.take_edits();
    assert_eq!(map_offset(&edits, 4), 8);
}

#[test]
fn tab_nests_and_shift_tab_lifts_list_items() {
    let mut draft = Draft::from_markdown("- a\n- b");
    assert!(draft.indent(6..6, false));
    assert_eq!(draft.lines(), [LineKind::Bullet(0), LineKind::Bullet(1)]);
    assert_eq!(draft.text(), "• a\n◦ b");
    assert!(draft.indent(draft.text().len()..draft.text().len(), true));
    assert!(draft.indent(draft.text().len()..draft.text().len(), true));
    assert_eq!(draft.text(), "• a\nb");
    assert!(!Draft::plain("x").indent(0..0, false));
}

#[test]
fn nested_numbering_counts_per_level() {
    let draft = Draft::from_markdown("1. a\n  1. x\n  2. y\n2. b");
    assert_eq!(draft.text(), "1. a\n1. x\n2. y\n2. b");
}

#[test]
fn backspace_at_an_item_start_drops_the_bullet() {
    let mut draft = Draft::from_markdown("- a");
    let cursor = draft.backspace_at_start(bullet_marker(0).len()).unwrap();
    assert_eq!((draft.text(), cursor), ("a", 0));
    assert_eq!(draft.lines(), [LineKind::Text]);
}

#[test]
fn typing_before_a_bullet_lands_after_it() {
    let mut draft = Draft::from_markdown("- a");
    let marker = bullet_marker(0);
    let cursor = draft.apply_edit(&format!("x{marker}a"), 1, None);
    assert_eq!(draft.text(), format!("{marker}xa"));
    assert_eq!(cursor, marker.len() + 1);
    assert_eq!(
        draft.take_edits(),
        [
            (0..1, String::new()),
            (marker.len() + 1..marker.len() + 1, "x".to_owned())
        ]
    );
}

#[test]
fn a_damaged_marker_turns_the_line_into_text() {
    let mut draft = Draft::from_markdown("- a");
    draft.apply_edit("•a", 1, None);
    assert_eq!(draft.lines(), [LineKind::Text]);
}

#[test]
fn fence_and_enter_open_a_code_block_that_enter_continues() {
    let mut draft = Draft::plain("```rust");
    let cursor = draft.break_line(draft.text().len(), false).unwrap();
    assert_eq!((draft.text(), cursor), ("\u{FFF9}", 3));
    assert_eq!(draft.lines(), [LineKind::Code(Some("rust".into()))]);
    typed(&mut draft, "fn x() {}");
    let cursor = draft.break_line(draft.text().len(), false).unwrap();
    assert_eq!(draft.lines().len(), 2);
    let cursor = draft.break_line(cursor, false).unwrap();
    assert_eq!(draft.lines().len(), 3, "one empty line stays code");
    assert_eq!(draft.lines()[2], LineKind::Code(Some("rust".into())));
    let end = draft.break_line(cursor, false).unwrap();
    assert_eq!(
        draft.lines().len(),
        2,
        "the third Enter drops both empty lines"
    );
    assert_eq!(draft.lines()[1], LineKind::Text);
    assert_eq!(end, draft.line_ranges()[1].start);
    assert_eq!(
        draft.to_html(),
        "<pre class=\"language-rust skipProofing\" spellcheck=\"false\"><code>fn x() {}</code></pre>"
    );
}

#[test]
fn a_fence_opens_a_code_block_only_alone_on_a_plain_line() {
    assert_eq!(typed_draft("a ```").lines(), [LineKind::Text]);
    assert_eq!(typed_draft("> ```").lines(), [LineKind::Quote]);
    let mut draft = Draft::plain("x");
    draft.apply_edit("```x", 3, None);
    assert!(draft.convert_typed(3).is_none());
    assert_eq!(draft.text(), "```x");
}

#[test]
fn a_language_goes_to_the_whole_code_block_at_the_cursor_only() {
    let mut draft = Draft::from_markdown("```\na\nb\n```\nx\n```\nc\n```");
    draft.set_code_language(0, Some("go".into()));
    assert_eq!(
        draft.lines(),
        [
            LineKind::Code(Some("go".into())),
            LineKind::Code(Some("go".into())),
            LineKind::Text,
            LineKind::Code(None),
        ]
    );
    assert_eq!(
        draft.code_block_at(draft.text().find('b').unwrap()),
        Some(0..2)
    );
    assert_eq!(draft.code_block_at(draft.text().len() - 1), Some(3..4));
    draft.set_code_language(draft.text().find('x').unwrap(), Some("c".into()));
    assert_eq!(draft.lines()[2], LineKind::Text);
    assert!(draft.to_html().starts_with("<pre class=\"language-go "));
}

#[test]
fn the_block_keeps_its_first_line_when_enter_leaves_it() {
    let mut draft = typed_draft("```");
    let cursor = draft.break_line(draft.text().len(), false).unwrap();
    let cursor = draft.break_line(cursor, false).unwrap();
    draft.break_line(cursor, false).unwrap();
    assert_eq!(draft.lines(), [LineKind::Code(None), LineKind::Text]);
}

#[test]
fn a_fence_above_a_block_of_its_language_joins_it_under_one_header() {
    let mut draft = Draft::from_markdown("x\n```python\nb\n```");
    let fenced = format!("```python{}", &draft.text()[1..]);
    draft.apply_edit(&fenced, "```python".len(), None);
    draft.break_line("```python".len(), false).unwrap();
    assert_eq!(draft.text().matches(CODE_HEADER_MARK).count(), 1);
    assert!(draft.to_html().contains("language-python"));
    let docker = Draft::from_lines(&[DraftLine {
        kind: LineKind::Code(Some("dockerFile".into())),
        number: None,
        content: "FROM x".into(),
        marks: Vec::new(),
    }]);
    assert!(
        docker
            .to_html()
            .starts_with("<pre class=\"language-dockerFile ")
    );
}

#[test]
fn markdown_inside_code_stays_literal() {
    let mut draft = typed_draft("```");
    assert_eq!(
        (draft.text(), draft.lines()),
        ("\u{FFF9}", &[LineKind::Code(None)][..])
    );
    typed(&mut draft, "a **b**");
    assert_eq!(draft.text(), "\u{FFF9}a **b**");
    assert!(draft.marks().is_empty());
}

#[test]
fn html_nests_overlapping_marks_and_escapes() {
    let mut draft = Draft::plain("a<b & c");
    draft.toggle(0..4, MarkKind::Bold);
    draft.toggle(2..7, MarkKind::Italic);
    assert_eq!(
        draft.to_html(),
        "<p><b>a&lt;<i>b </i></b><i>&amp; c</i></p>"
    );
}

fn long_url(length: usize) -> String {
    let head = "https://portal.example/#@contoso/blade/";
    format!("{head}{}", "a".repeat(length - head.len()))
}

#[test]
fn html_shortens_a_long_link_that_shows_its_own_url() {
    let url = long_url(140);
    let draft = Draft::from_markdown(&format!("see {url} now"));
    assert_eq!(
        draft.to_html(),
        format!(
            "<p>see <a href=\"{url}\" title=\"{url}\">{}…</a> now</p>",
            &url[..99]
        )
    );
    let www = format!("www.{}", &url["https://".len()..]);
    let draft = Draft::from_markdown(&www);
    assert_eq!(
        draft.to_html(),
        format!(
            "<p><a href=\"https://{www}\" title=\"https://{www}\">{}…</a></p>",
            &www[..99]
        )
    );
}

#[test]
fn html_keeps_short_links_and_labels_whole() {
    let exact = long_url(100);
    assert_eq!(
        Draft::from_markdown(&exact).to_html(),
        format!("<p><a href=\"{exact}\">{exact}</a></p>")
    );
    let label = "l".repeat(120);
    let url = long_url(140);
    assert_eq!(
        Draft::from_markdown(&format!("[{label}]({url})")).to_html(),
        format!("<p><a href=\"{url}\">{label}</a></p>")
    );
}

#[test]
fn html_shortening_moves_the_marks_after_the_link() {
    let url = long_url(130);
    let mut draft = Draft::from_markdown(&format!("{url} tail"));
    let length = draft.text().len();
    draft.toggle(90..length, MarkKind::Bold);
    draft.toggle(120..125, MarkKind::Italic);
    assert_eq!(
        draft.to_html(),
        format!(
            "<p><a href=\"{url}\" title=\"{url}\">{}<b>{}…</b></a><b> tail</b></p>",
            &url[..90],
            &url[90..99]
        )
    );
}

#[test]
fn html_covers_every_format() {
    let draft = Draft::from_markdown(
        "**b** *i* ~~s~~ `c` [l](https://x.test/?a=1&b=2)\n> q1\n> q2\n- a\n  - b\n1. x\n2. y\n```py\nprint(1)\n```",
    );
    let mut underlined = draft.clone();
    underlined.toggle(0..1, MarkKind::Underline);
    assert_eq!(
        underlined.to_html(),
        "<p><b><u>b</u></b> <i>i</i> <s>s</s> <code>c</code> <a href=\"https://x.test/?a=1&amp;b=2\">l</a></p><blockquote><p>q1</p><p>q2</p></blockquote><ul><li>a<ul><li>b</li></ul></li></ul><ol><li>x</li><li>y</li></ol><pre class=\"language-python skipProofing\" spellcheck=\"false\"><code>print(1)</code></pre>"
    );
}

#[test]
fn script_and_size_marks_export_teams_html() {
    let mut draft = Draft::plain("x2 H2O big tiny");
    draft.toggle(1..2, MarkKind::Superscript);
    draft.toggle(4..5, MarkKind::Subscript);
    draft.set_size(7..10, Some(SizeStep::Large));
    draft.set_size(11..15, Some(SizeStep::Small));
    assert_eq!(
        draft.to_html(),
        "<p>x<sup>2</sup> H<sub>2</sub>O <span style=\"font-size:x-large;\">big</span> <span style=\"font-size:xx-small;\">tiny</span></p>"
    );
}

#[test]
fn script_and_size_marks_round_trip_through_html() {
    let mut source = Draft::plain("x2 H2O big tiny");
    source.toggle(1..2, MarkKind::Superscript);
    source.toggle(4..5, MarkKind::Subscript);
    source.toggle(7..10, MarkKind::Bold);
    source.set_size(7..10, Some(SizeStep::Large));
    source.set_size(11..15, Some(SizeStep::Small));
    let back = Draft::from_spans(&html_to_spans(&source.to_html()));
    assert_eq!(back.text(), source.text());
    assert_eq!(back.marks(), source.marks());
}

#[test]
fn inherit_and_pixel_sizes_import_without_a_size_mark() {
    let spans = html_to_spans(
        "<span style=\"font-size:inherit;\">a</span><span style=\"font-size:14px\">b</span>",
    );
    assert!(Draft::from_spans(&spans).marks().is_empty());
}

#[test]
fn superscript_and_subscript_exclude_each_other() {
    let mut draft = Draft::plain("abcdef");
    draft.toggle(0..4, MarkKind::Superscript);
    draft.toggle(2..6, MarkKind::Subscript);
    assert_eq!(
        draft.marks(),
        [
            mark(0..2, MarkKind::Superscript),
            mark(2..6, MarkKind::Subscript)
        ]
    );
}

#[test]
fn typing_style_switches_between_script_marks() {
    let mut style = TypingStyle::default();
    style.toggle(MarkKind::Subscript, &[MarkKind::Superscript]);
    assert_eq!(
        style.apply(vec![MarkKind::Superscript]),
        vec![MarkKind::Subscript]
    );
}

#[test]
fn size_changes_on_a_partial_range_split_the_mark() {
    let mut draft = Draft::plain("abcdef");
    draft.set_size(0..6, Some(SizeStep::Large));
    draft.set_size(2..4, Some(SizeStep::Small));
    assert_eq!(
        draft.marks(),
        [
            mark(2..4, MarkKind::Size(SizeStep::Small)),
            mark(0..2, MarkKind::Size(SizeStep::Large)),
            mark(4..6, MarkKind::Size(SizeStep::Large)),
        ]
    );
    assert_eq!(draft.size_in(2..4), Some(SizeStep::Small));
    assert_eq!(draft.size_in(0..6), None);
    draft.set_size(0..6, None);
    assert!(draft.marks().is_empty());
}

#[test]
fn ordered_lists_keep_their_start() {
    let draft = Draft::from_markdown("3. c\n4. d");
    assert_eq!(draft.to_html(), "<ol start=\"3\"><li>c</li><li>d</li></ol>");
}

#[test]
fn spans_round_trip_through_html() {
    let source = Draft::from_markdown(
        "hi **bold _both_** `c` [l](https://x.test)\n> quoted\n- a\n  - b\n2. two\n3. three\n```rs\nlet x = 1;\n```\nend",
    );
    let back = Draft::from_spans(&html_to_spans(&source.to_html()));
    assert_eq!(back.text(), source.text());
    assert_eq!(back.lines(), source.lines());
    assert_eq!(back.marks(), source.marks());
}

#[test]
fn mentions_from_html_come_back_as_at_text() {
    let draft = Draft::from_spans(&html_to_spans("hi <at id=\"0\">Ada</at> <b>now</b>"));
    assert_eq!(draft.text(), "hi @Ada now");
    assert_eq!(draft.marks(), [mark(8..11, MarkKind::Bold)]);
}

#[test]
fn a_bot_mention_keeps_its_place_after_a_literal_with_the_same_name() {
    let spans = html_to_spans("<p>@Wiki literal <at id=\"0\">Wiki</at> real</p>");
    let bot = crate::MentionInfo {
        user_id: None,
        name: "Wiki".into(),
        id: Some(0),
        target_id: Some("bot-1".into()),
        group: false,
        group_kind: None,
        shared_contact: false,
    };
    let (draft, mentions) = Draft::from_spans_with_mentions(&spans, &[bot]);
    assert_eq!(draft.text(), "@Wiki literal @Wiki real");
    assert_eq!(mentions.len(), 1);
    assert!(matches!(
        &mentions[0].target,
        graph::MentionTarget::Bot { bot_id, app_id: None } if bot_id == "bot-1"
    ));
    assert_eq!(mentions[0].draft_range(&draft, 0), Some(14..19));
}

#[test]
fn pasted_markdown_is_detected() {
    assert!(has_markdown("see **this**"));
    assert!(has_markdown("- a\n- b"));
    assert!(has_markdown("```\nx\n```"));
    assert!(!has_markdown("plain text, 2*3=6 and snake_case"));
}

#[test]
fn underscores_inside_identifiers_stay_text() {
    let pasted = "MCP Server: AI__MCP__DEV.MCP.MCP__DATAPLATFORM\nCheck\tResult\n(SV__RISK_MVP) on DATAPLATFORM_DEV";
    assert!(!has_markdown(pasted));
    assert_eq!(Draft::from_markdown(pasted).text(), pasted);
    let draft = Draft::from_markdown("_snake_case name_ and _it_");
    assert_eq!(draft.text(), "snake_case name and it");
    assert_eq!(
        draft.marks(),
        [
            mark(0..15, MarkKind::Italic),
            mark(20..22, MarkKind::Italic)
        ]
    );
}

#[test]
fn slices_carry_formatting_into_another_draft() {
    let source = Draft::from_markdown("intro **bold**\n- one\n- two");
    let end = source.text().len();
    let fragment = source.slice(6..end);
    assert_eq!(fragment[0].kind, LineKind::Text);
    assert_eq!(fragment[1].kind, LineKind::Bullet(0));
    let mut target = Draft::plain("x ");
    let cursor = target.insert_lines(2..2, &fragment);
    assert_eq!(target.text(), "x bold\n• one\n• two");
    assert_eq!(cursor, target.text().len());
    assert_eq!(target.marks(), [mark(2..6, MarkKind::Bold)]);
    assert_eq!(
        target.lines()[1..],
        [LineKind::Bullet(0), LineKind::Bullet(0)]
    );
}

#[test]
fn markdown_pasted_on_its_own_line_converts_from_the_first_line() {
    let raw = "- a\n- b";
    let mut draft = Draft::plain("");
    draft.apply_edit(raw, raw.len(), None);
    let lines = Draft::from_markdown(raw).slice(0..usize::MAX);
    let cursor = draft.insert_lines(0..raw.len(), &lines);
    assert_eq!(draft.text(), "• a\n• b");
    assert_eq!(cursor, draft.text().len());
    let mut inline = Draft::plain("x ");
    inline.apply_edit("x **b**", 7, None);
    let lines = Draft::from_markdown("**b**").slice(0..usize::MAX);
    inline.insert_lines(2..7, &lines);
    assert_eq!(inline.text(), "x b");
    assert_eq!(inline.marks(), [mark(2..3, MarkKind::Bold)]);
}

#[test]
fn a_paste_inside_a_line_puts_the_cursor_after_the_pasted_text() {
    let lines = Draft::from_markdown("**big**").slice(0..usize::MAX);
    let mut plain = Draft::plain("hello world");
    assert_eq!(plain.insert_lines(6..6, &lines), 9);
    assert_eq!(plain.text(), "hello bigworld");
    let mut item = Draft::from_markdown("- item one");
    let before_one = bullet_marker(0).len() + "item ".len();
    assert_eq!(
        item.insert_lines(before_one..before_one, &lines),
        before_one + 3
    );
}

#[test]
fn a_selection_ending_at_the_next_line_start_leaves_that_line_alone() {
    let mut draft = Draft::plain("first\nsecond");
    assert_eq!(
        draft.line_state(0..6, &LineKind::Bullet(0)),
        FormatState::Off
    );
    draft.toggle_lines(0..6, LineKind::Bullet(0));
    assert_eq!(draft.lines(), [LineKind::Bullet(0), LineKind::Text]);
    let end_of_first = draft.line_ranges()[1].start;
    assert_eq!(
        draft.line_state(0..end_of_first, &LineKind::Bullet(0)),
        FormatState::On
    );
    assert!(draft.indent(0..end_of_first, false));
    assert_eq!(draft.lines()[1], LineKind::Text);
}

#[test]
fn an_indented_number_starts_a_list_of_its_own() {
    let mut draft = Draft::from_markdown("1. a\n2. b\n3. c\n4. d");
    let ranges = draft.line_ranges();
    assert!(draft.indent(ranges[1].start..ranges[2].end, false));
    assert_eq!(draft.text(), "1. a\n1. b\n2. c\n2. d");
    assert!(!draft.to_html().contains("start="));
}

#[test]
fn deleting_several_lines_at_once_leaves_a_plain_paragraph() {
    for markdown in ["# a\nb", "```\na\nb\n```", "1. a\n2. b", "> a\n> b"] {
        let mut draft = Draft::from_markdown(markdown);
        draft.apply_edit("", 0, None);
        assert_eq!(draft.text(), "", "{markdown}");
        assert_eq!(draft.lines(), [LineKind::Text], "{markdown}");
    }
    let mut heading = Draft::from_markdown("# a");
    heading.apply_edit("", 0, None);
    assert_eq!(heading.lines(), [LineKind::Heading(1)]);
}

#[test]
fn links_only_take_http_https_and_mailto() {
    assert_eq!(link_url("example.com"), Some("https://example.com".into()));
    assert_eq!(link_url("mailto:a@b.test"), Some("mailto:a@b.test".into()));
    assert_eq!(link_url("javascript:alert(1)"), None);
    assert_eq!(link_url("data:text/html,x"), None);
    let typed = typed_draft("[x](javascript:alert)");
    assert!(typed.marks().is_empty());
    let pasted = Draft::from_markdown("[x](javascript:alert) [y](example.com)");
    assert_eq!(
        pasted.marks(),
        [mark(22..23, MarkKind::Link("https://example.com".into()))]
    );
    let mut set = Draft::plain("go");
    set.set_link(0..2, "javascript:alert(1)");
    assert!(set.marks().is_empty());
    let spans = Draft::from_spans(&html_to_spans("<a href=\"javascript:x\">bad</a>"));
    assert!(spans.marks().is_empty());
}

#[test]
fn code_lines_hold_only_their_content() {
    let mut draft = Draft::from_markdown("```\nlet a = 1;\n\u{2003}b\n```");
    assert_eq!(draft.text(), "\u{FFF9}let a = 1;\n\u{2003}b");
    assert_eq!(
        draft.to_html(),
        "<pre class=\"language-plaintext skipProofing\" spellcheck=\"false\"><code>let a = 1;<br>\u{2003}b</code></pre>"
    );
    assert_eq!(draft.backspace_at_start(draft.line_ranges()[1].start), None);
    assert_eq!(draft.backspace_at_start(0), Some(0));
    assert_eq!(draft.lines()[0], LineKind::Text);
}

#[test]
fn in_code_covers_code_lines_and_the_inside_of_inline_code() {
    let draft = Draft::from_markdown("a `cd` e\n```\nx\n```");
    assert!(!draft.in_code(2));
    assert!(draft.in_code(3));
    assert!(!draft.in_code(4));
    assert!(draft.in_code(draft.text().len()));
}

#[test]
fn code_indentation_is_kept_on_paste_split_and_send() {
    let mut draft = Draft::plain("```py");
    let cursor = draft.break_line(draft.text().len(), false).unwrap();
    let pasted = "def f():\n    return 1";
    let mut next = draft.text().to_owned();
    next.insert_str(cursor, pasted);
    draft.apply_edit(&next, cursor + pasted.len(), None);
    assert_eq!(
        draft.to_html(),
        "<pre class=\"language-python skipProofing\" spellcheck=\"false\"><code>def f():<br>    return 1</code></pre>"
    );
    let mut split = Draft::from_markdown("```\n   a    b\n```");
    let after_a = "\u{FFF9}   a".len();
    split.break_line(after_a, false).unwrap();
    assert_eq!(
        split.to_html(),
        "<pre class=\"language-plaintext skipProofing\" spellcheck=\"false\"><code>   a<br>    b</code></pre>"
    );
}

#[test]
fn delete_at_a_line_end_joins_the_next_item_without_its_bullet() {
    let mut draft = Draft::from_markdown("- a\n- b");
    let end_of_first = draft.line_ranges()[0].end;
    assert_eq!(draft.delete_forward(end_of_first), Some(end_of_first));
    assert_eq!(draft.text(), "• ab");
    assert_eq!(draft.delete_forward(0), Some(bullet_marker(0).len()));
    assert_eq!(draft.text(), "• b");
    assert_eq!(Draft::plain("a\nb").delete_forward(1), None);
}

#[test]
fn host_and_port_links_are_schemeless() {
    assert_eq!(
        link_url("localhost:3000"),
        Some("https://localhost:3000".into())
    );
    assert_eq!(
        link_url("example.com:8080/x"),
        Some("https://example.com:8080/x".into())
    );
    assert_eq!(link_url("javascript:alert(1)"), None);
    assert_eq!(link_url("tel:0123456"), None);
}

#[test]
fn a_quote_stays_a_quote_when_split_or_joined() {
    let mut draft = Draft::from_markdown("> a\n> b");
    let second = draft.line_ranges()[1].start;
    assert_eq!(draft.break_line(second, true), Some(second + 1));
    assert_eq!(
        draft.lines(),
        [LineKind::Quote, LineKind::Quote, LineKind::Quote]
    );
    let mut joined = Draft::from_markdown("> a\n> b");
    let second = joined.line_ranges()[1].start;
    assert_eq!(joined.backspace_at_start(second), Some(second - 1));
    assert_eq!(
        (joined.text(), joined.lines()),
        ("ab", &[LineKind::Quote][..])
    );
    assert_eq!(joined.backspace_at_start(0), Some(0));
    assert_eq!(joined.lines(), [LineKind::Text]);
}

#[test]
fn journal_merges_edits_into_ranges_of_the_old_text() {
    let mut draft = Draft::plain("a **b** c");
    draft.splice(5..7, "", &[]);
    draft.splice(2..4, "", &[]);
    draft.splice(0..0, "X", &[]);
    let edits = draft.take_edits();
    assert_eq!(
        edits,
        [
            (0..0, "X".to_owned()),
            (2..4, String::new()),
            (5..7, String::new())
        ]
    );
    assert_eq!(
        reverse_edits(&edits, "a **b** c")[1],
        (3..3, "**".to_owned())
    );
    let mut touching = Draft::plain("abc");
    touching.splice(1..2, "XY", &[]);
    touching.splice(3..3, "Z", &[]);
    assert_eq!(touching.take_edits(), [(1..2, "XYZ".to_owned())]);
}

#[test]
fn trimming_drops_blank_lines_and_outer_spaces() {
    let mut draft = Draft::plain("\n  hi **x**  \n\n");
    draft.toggle(6..11, MarkKind::Bold);
    let trimmed = draft.trimmed();
    assert_eq!(trimmed.text(), "hi **x**");
    assert_eq!(trimmed.marks(), [mark(3..8, MarkKind::Bold)]);
}

#[test]
fn toolbar_line_toggles_apply_to_every_selected_line() {
    let mut draft = Draft::plain("a\nb");
    draft.toggle_lines(0..3, LineKind::Numbered(0));
    assert_eq!(draft.text(), "1. a\n2. b");
    assert_eq!(
        draft.line_state(0..4, &LineKind::Numbered(0)),
        FormatState::On
    );
    draft.toggle_lines(0..9, LineKind::Bullet(0));
    assert_eq!(draft.text(), "• a\n• b");
    let end = draft.text().len();
    draft.toggle_lines(0..end, LineKind::Bullet(0));
    assert_eq!(draft.text(), "a\nb");
}

#[test]
fn links_are_set_replaced_and_removed() {
    let mut draft = Draft::plain("go here");
    draft.set_link(3..7, "https://a.test");
    assert_eq!(draft.link_in(4..4), Some("https://a.test".into()));
    draft.set_link(3..7, "");
    assert!(draft.marks().is_empty());
    let end = draft.insert_link(7, " https://b.test", "https://b.test");
    assert_eq!(end, draft.text().len());
}

#[test]
fn a_cursor_between_two_links_is_in_the_second() {
    let mut draft = Draft::plain("ab");
    draft.set_link(0..1, "https://a.test");
    draft.set_link(1..2, "https://b.test");
    assert_eq!(draft.link_around(&(1..1)), Some((1..2, "https://b.test")));
}

#[test]
fn text_put_before_a_link_text_takes_the_formats_of_the_link() {
    let mut draft = Draft::plain("see docs");
    draft.toggle(4..8, MarkKind::Bold);
    draft.replace_link(4..8, "the docs", "https://a.test");
    assert_eq!(draft.text(), "see the docs");
    assert_eq!(draft.state(4..12, &MarkKind::Bold), FormatState::On);
    assert_eq!(draft.state(0..4, &MarkKind::Bold), FormatState::Off);
}

#[test]
fn a_link_is_found_around_a_selection_and_gets_another_text() {
    let mut draft = Draft::plain("go here now");
    draft.set_link(3..7, "https://a.test");
    draft.toggle(0..7, MarkKind::Bold);
    assert_eq!(draft.link_around(&(2..2)), None);
    for inside in [3..3, 7..7, 4..6, 3..7] {
        assert_eq!(draft.link_around(&inside), Some((3..7, "https://a.test")));
    }
    assert_eq!(draft.link_around(&(4..8)), None);

    assert_eq!(
        draft.replace_link(3..7, "to the docs", "https://b.test"),
        14
    );
    assert_eq!(draft.text(), "go to the docs now");
    assert_eq!(
        draft.link_around(&(13..13)),
        Some((3..14, "https://b.test"))
    );
    assert_eq!(draft.state(0..14, &MarkKind::Bold), FormatState::On);
    assert!(!draft.take_edits().is_empty());

    draft.toggle(3..9, MarkKind::Bold);
    draft.replace_link(3..14, "to the notes", "https://b.test");
    assert_eq!(draft.state(3..9, &MarkKind::Bold), FormatState::Off);
    assert_eq!(draft.state(10..15, &MarkKind::Bold), FormatState::On);

    draft.replace_link(3..15, "home", "");
    assert_eq!(draft.text(), "go home now");
    assert_eq!(draft.link_around(&(4..4)), None);
}

#[test]
fn pasted_marks_outside_their_line_or_inside_a_character_are_fitted_to_the_text() {
    let mark = |start, end| Mark {
        range: start..end,
        kind: MarkKind::Bold,
    };
    let lines = [
        DraftLine {
            marks: vec![mark(1, 3)],
            ..DraftLine::text("éé")
        },
        DraftLine {
            marks: vec![mark(usize::MAX - 1, usize::MAX), mark(1, 99)],
            ..DraftLine::text("ab")
        },
    ];
    let mut draft = Draft::plain("x");
    draft.paste_lines(1..1, &lines);
    assert_eq!(draft.text(), "xéé\nab");
    assert_eq!(draft.to_html(), "<p>x<b>éé</b></p><p>a<b>b</b></p>");
    assert_eq!(Draft::from_lines(&lines).plain_text(), "éé\nab");
}

#[test]
fn a_pasted_table_with_broken_cell_formats_or_ragged_rows_is_fitted() {
    let lines: Vec<DraftLine> = serde_json::from_str(
        r#"[{"kind":{"Table":{"rows":[["é","b"],["c"]],"marks":[[[{"range":{"start":1,"end":2},"kind":"Bold"}],[{"range":{"start":5,"end":1},"kind":"Italic"}]]],"header_rows":9}},"number":null,"content":"\uFFFB","marks":[]}]"#,
    )
    .unwrap();
    let draft = Draft::from_lines(&lines);
    let table = draft
        .lines()
        .iter()
        .find_map(|kind| match kind {
            LineKind::Table(table) => Some(table),
            _ => None,
        })
        .expect("table line");
    assert_eq!(table.rows, [["é", "b"], ["c", ""]]);
    assert_eq!(table.header_rows(), 2);
    assert_eq!(
        table.cell_marks(crate::table::Cell::new(0, 0))[0].range,
        0..2
    );
    assert!(table.cell_marks(crate::table::Cell::new(0, 1)).is_empty());
    assert!(draft.to_html().contains("<b>é</b>"));
}

#[test]
fn an_empty_or_reversed_mark_range_stays_empty_instead_of_growing_to_a_character() {
    assert_eq!(range_within("é", &(1..1)), None);
    assert_eq!(range_within("😀", &(2..1)), None);
    assert_eq!(range_within("é", &(1..2)), Some(0..2));
}

#[test]
fn a_pasted_table_too_large_to_fill_becomes_text_lines_with_every_cell() {
    let mut long_row: Vec<String> = (0..100_000).map(|cell| cell.to_string()).collect();
    long_row[1] = "bold".into();
    let table = serde_json::json!({
        "rows": [long_row, ["z"]],
        "marks": [[[], [{"range": {"start": 0, "end": 4}, "kind": "Bold"}]]],
    });
    let line = serde_json::json!({
        "kind": {"Table": table},
        "number": null,
        "content": "\u{FFFB}",
        "marks": [],
    });
    let lines: Vec<DraftLine> = serde_json::from_value(serde_json::json!([line])).unwrap();
    let mut draft = Draft::plain("");
    draft.paste_lines(0..0, &lines);
    assert!(!draft.lines().iter().any(LineKind::is_table));
    let rows: Vec<&str> = draft.text().split('\n').collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1], "z");
    assert_eq!(rows[0].split('\t').count(), 100_000);
    assert!(rows[0].starts_with("0\tbold\t2\t"));
    assert!(rows[0].ends_with("\t99999"));
    // The text stays; the formats of a table this large do not.
    assert!(draft.marks().is_empty());

    // Inside a line the text joins the rows like any text paste, with no empty line for a table.
    let mut inside = Draft::plain("abcd");
    inside.paste_lines(2..2, &lines);
    assert!(inside.text().starts_with("ab0\t"));
    assert!(inside.text().ends_with("\nzcd"));
}

#[test]
fn text_around_a_pasted_table_marker_stays_on_lines_of_its_own() {
    let lines: Vec<DraftLine> = serde_json::from_value(serde_json::json!([{
        "kind": {"Table": {"rows": [["a", "b"]]}},
        "number": null,
        "content": "before\u{FFFB}after",
        "marks": [
            {"range": {"start": 0, "end": 6}, "kind": "Bold"},
            {"range": {"start": 9, "end": 14}, "kind": "Italic"},
        ],
    }]))
    .unwrap();
    let draft = Draft::from_lines(&lines);
    let texts: Vec<&str> = draft.text().split('\n').collect();
    assert_eq!(texts.first(), Some(&"before"));
    assert_eq!(texts.last(), Some(&"after"));
    assert!(draft.lines().iter().any(LineKind::is_table));
    let html = draft.to_html();
    assert!(html.contains("<b>before</b>"), "{html}");
    assert!(html.contains("<i>after</i>"), "{html}");
}

#[test]
fn pasting_a_line_with_many_formats_normalizes_them_once() {
    let mut line = DraftLine::text("");
    for cell in 0..50_000 {
        if cell > 0 {
            line.content.push(' ');
        }
        let offset = line.content.len();
        line.content.push('x');
        line.marks.push(Mark {
            range: offset..offset + 1,
            kind: MarkKind::Bold,
        });
    }
    let started = std::time::Instant::now();
    let mut draft = Draft::plain("");
    draft.paste_lines(0..0, &[line]);
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    assert_eq!(draft.marks().len(), 50_000);
}

fn table_line_json(rows: serde_json::Value, marks: serde_json::Value) -> Vec<DraftLine> {
    serde_json::from_value(serde_json::json!([{
        "kind": {"Table": {"rows": rows, "marks": marks}},
        "number": null,
        "content": "\u{FFFB}",
        "marks": [],
    }]))
    .unwrap()
}

#[test]
fn a_tall_pasted_table_too_large_to_fill_pastes_its_rows_in_linear_time() {
    let mut rows = vec![serde_json::json!(["a", "b"])];
    rows.extend((0..50_000).map(|row| serde_json::json!([row.to_string()])));
    let lines = table_line_json(serde_json::json!(rows), serde_json::json!([]));
    let started = std::time::Instant::now();
    let mut draft = Draft::plain("");
    draft.paste_lines(0..0, &lines);
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    assert_eq!(draft.lines().len(), 50_001);
    assert!(draft.text().starts_with("a\tb\n0\n1\n"));
}

#[test]
fn oversized_table_text_keeps_markers_apart_and_custom_emoji_by_name() {
    let mut long_row: Vec<String> = (0..100_000).map(|cell| cell.to_string()).collect();
    long_row[1] = "a\u{FFF9}b".into();
    long_row[2] = "\u{FFF7}".into();
    let emoji = serde_json::json!([{"range": {"start": 0, "end": 3}, "kind": {"CustomEmoji": "team-party;demo-party"}}]);
    let lines = table_line_json(
        serde_json::json!([long_row, ["z"]]),
        serde_json::json!([[[], [], emoji]]),
    );
    let mut draft = Draft::plain("");
    draft.paste_lines(0..0, &lines);
    assert!(
        draft.text().starts_with("0\ta b\t:team-party:\t3\t"),
        "{}",
        &draft.text()[..40]
    );
}

#[test]
fn a_copied_selection_that_ends_where_a_table_starts_pastes_no_table() {
    let mut source = Draft::from_lines(&[DraftLine::text("ab")]);
    let end = source.text().len();
    source.insert_table(end, crate::table::Table::new(2, 2));
    let table_index = source
        .lines()
        .iter()
        .position(LineKind::is_table)
        .expect("table line");
    let table_start = source.line_ranges()[table_index].start;
    let copied = source.slice(0..table_start);
    assert!(copied.iter().any(|line| line.kind.is_table()));
    let mut draft = Draft::plain("");
    draft.paste_lines(0..0, &copied);
    assert!(!draft.lines().iter().any(LineKind::is_table));
    assert!(draft.text().starts_with("ab"));
}

#[test]
fn custom_emoji_marks_that_miss_their_placeholder_or_repeat_are_dropped() {
    let emoji = |start, end| Mark {
        range: start..end,
        kind: MarkKind::CustomEmoji("team-party;demo-party".into()),
    };
    let line = DraftLine {
        marks: vec![emoji(0, 13), emoji(0, 13), emoji(10, 13), emoji(10, 13)],
        ..DraftLine::text("abcdefghij\u{FFF7}")
    };
    let draft = Draft::from_lines(&[line]);
    assert_eq!(draft.marks().len(), 1);
    assert_eq!(draft.plain_text(), "abcdefghij:team-party:");
}

#[test]
fn oversized_table_cells_with_emoji_and_many_newlines_paste_quickly_and_without_markers() {
    let mut long_row: Vec<String> = (0..100_000).map(|cell| cell.to_string()).collect();
    long_row[1] = format!("\u{FFF7}{}x", "\n".repeat(50_000));
    long_row[2] = "a\u{FFFC}b\u{FFF8}c\u{FFF7}d".into();
    let emoji = serde_json::json!([
        {"range": {"start": 0, "end": 3}, "kind": {"CustomEmoji": "team-party;demo-party"}},
        {"range": {"start": 0, "end": 3}, "kind": {"CustomEmoji": "team-party;demo-party"}},
    ]);
    // An emoji whose name holds a newline, in a cell that also holds an object mark.
    let named = serde_json::json!([
        {"range": {"start": 9, "end": 12}, "kind": {"CustomEmoji": "team\nparty;demo-party"}},
    ]);
    let lines = table_line_json(
        serde_json::json!([long_row, ["z"]]),
        serde_json::json!([[[], emoji, named]]),
    );
    let started = std::time::Instant::now();
    let mut draft = Draft::plain("");
    draft.paste_lines(0..0, &lines);
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    let first = draft.text().split('\n').next().unwrap();
    let shown: String = first
        .chars()
        .take(20)
        .chain(first.chars().skip(50_000).take(30))
        .collect();
    assert!(
        first.starts_with(&format!(
            "0\t:team-party:{}x\ta b c:team party:d\t3",
            " ".repeat(50_000)
        )),
        "{shown:?}"
    );
}

fn pasted_html(html: &str) -> String {
    Draft::from_pasted_html(html)
        .unwrap_or_else(|| panic!("no rich paste for {html}"))
        .draft()
        .to_html()
}

/// A work item link copied from a tracker page: the title's span carries the page's colours.
/// Teams drops them; the cases match what its compose box kept for the same paste.
#[test]
fn a_pasted_page_background_is_not_a_highlight() {
    let link = "<a href=\"https://dev.azure.com/contoso/Demo/_workitems/edit/123\">\
                User Story 123</a>";
    for style in [
        "background-color: rgb(248, 248, 248)",
        "background: #ffffff",
        "color: #e6e6e6; background-color: #1f1f1f",
        "color: #93a1a1; background-color: #002b36",
        "color: white; background: rgba(0, 0, 0, 0)",
        "color: white; background: transparent",
        "background-color: rgba(255, 255, 0, 0)",
        "color: #808080",
        "background: gray; mso-highlight: gray",
    ] {
        assert_eq!(
            pasted_html(&format!(
                "{link}<span style=\"{style}\">: Example title</span>"
            )),
            format!("<p>{link}: Example title</p>"),
            "{style}"
        );
    }
}

/// An inner colour that Teams keeps wins over the outer one; one it drops leaves the outer.
#[test]
fn a_pasted_inner_colour_wins_over_the_outer_one() {
    let link = "<a href=\"https://example.com\">link</a> ";
    assert_eq!(
        pasted_html(&format!(
            "{link}<span style=\"color:#FDC030\">a<span style=\"color:#ff0000\">b</span>\
             <span style=\"color:#000000\">c</span></span>"
        )),
        "<p><a href=\"https://example.com\">link</a> <span style=\"color:#FDC030;\">a</span>\
         <span style=\"color:#CD5937;\">b</span><span style=\"color:#FDC030;\">c</span></p>"
    );
}

#[test]
fn pasted_table_cells_snap_their_colours_too() {
    let html = pasted_html(
        "<table><tr><td><span style=\"background-color:#f8f8f8\">a</span></td>\
         <td><span style=\"background-color:#ffff00\">b</span></td></tr></table>",
    );
    assert!(!html.contains("#F8F8F8"), "{html}");
    assert!(!html.contains("#FFFF00"), "{html}");
    assert!(
        html.contains("<span style=\"background-color:#E5F18F;\">b</span>"),
        "{html}"
    );
}

/// Parses `text` and pastes it below a line, as the composer does. Each shape took from
/// several seconds to over a minute in a debug build before parsing and pasting were made
/// linear; they now take milliseconds.
fn pasted_markdown_in_linear_time(text: &str) -> Draft {
    let started = std::time::Instant::now();
    let draft = Draft::from_markdown(text);
    let mut pasted = Draft::plain("above\n");
    pasted.take_edits();
    pasted.paste_lines(6..6, &draft.slice(0..usize::MAX));
    let elapsed = started.elapsed();
    let shown: String = text.chars().take(20).collect();
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "{elapsed:?} for {shown:?}"
    );
    // The markers of the pasted lines are part of the one edit that inserts them.
    let edits = pasted.take_edits();
    assert!(
        edits.len() == 1 && edits[0].0 == (6..6) && edits[0].1 == draft.text(),
        "{shown:?}"
    );
    assert!(pasted.text()[6..] == *draft.text(), "{shown:?}");
    draft
}

#[test]
fn long_runs_of_markdown_punctuation_paste_in_linear_time_and_stay_text() {
    for text in [
        "[a](".repeat(16_000),
        ">".repeat(64_000),
        "*".repeat(64_000),
        "`".repeat(64_000),
        "\\".repeat(64_000),
        "~".repeat(64_000),
        "[".repeat(64_000),
        "](".repeat(32_000),
        "_a ".repeat(64_000),
        "#".repeat(64_000),
        "(www.a:".repeat(10_000) + "b",
        "(www.a\u{FFF7}".repeat(8_000),
        format!("{}](note:{})", "[".repeat(32_000), "x".repeat(32_000)),
    ] {
        let draft = pasted_markdown_in_linear_time(&text);
        let shown: String = text.chars().take(20).collect();
        assert!(draft.text() == text, "{shown:?}");
        assert_eq!(draft.lines(), [LineKind::Text]);
        assert!(draft.marks().is_empty(), "{shown:?}");
    }
}

#[test]
fn a_link_or_url_after_a_long_run_keeps_its_format() {
    // The label runs from the first `[` to the `]`, as it always did.
    let openers = "[".repeat(256_000);
    let draft = pasted_markdown_in_linear_time(&format!("{openers}a](https://x.y) _b_"));
    assert!(draft.text() == format!("{}a b", &openers[1..]));
    let end = openers.len();
    assert_eq!(
        draft.marks(),
        [
            mark(0..end, MarkKind::Link("https://x.y".into())),
            mark(end + 1..end + 2, MarkKind::Italic),
        ]
    );
    let closers = ")".repeat(64_000);
    let draft = pasted_markdown_in_linear_time(&format!("(https://x.y/a(b){closers}"));
    assert_eq!(
        draft.marks(),
        [mark(1..17, MarkKind::Link("https://x.y/a(b)".into()))]
    );
    // After a run of refused URLs: a URL scheme, a port, and a colon at the end of the word.
    let refused = "(www.a:".repeat(10_000) + "b";
    for (url, link) in [
        ("www.b:c", None),
        ("www.b:80", Some("https://www.b:80")),
        ("www.b:.", Some("https://www.b")),
    ] {
        let draft = pasted_markdown_in_linear_time(&format!("{refused} {url}"));
        let start = refused.len() + 1;
        let expected: Vec<Mark> = link
            .map(|link| mark(start..start + link.len() - 8, MarkKind::Link(link.into())))
            .into_iter()
            .collect();
        assert_eq!(draft.marks(), expected, "{url}");
    }
}

#[test]
fn pasted_colours_snap_to_the_teams_palettes() {
    let link = "<a href=\"https://example.com\">link</a> ";
    for (style, sent) in [
        ("background-color:#FDD472", "background-color:#FDD472;"),
        ("background-color:#ffff00", "background-color:#E5F18F;"),
        (
            "background:silver;mso-highlight:silver",
            "background-color:#C7D4E8;",
        ),
        ("color:#ff0000", "color:#CD5937;"),
        ("color:#B6424C", "color:#B6424C;"),
    ] {
        assert_eq!(
            pasted_html(&format!("{link}<span style=\"{style}\">x</span>")),
            format!(
                "<p><a href=\"https://example.com\">link</a> <span style=\"{sent}\">x</span></p>"
            ),
            "{style}"
        );
    }
    assert_eq!(
        pasted_html(&format!(
            "{link}<span style=\"background-color:#ffff00\">a \
             <span style=\"background-color:#ffffff\">b</span></span>"
        )),
        "<p><a href=\"https://example.com\">link</a> \
         <span style=\"background-color:#E5F18F;\">a b</span></p>"
    );
    // Neighbours that snap to one colour become one span; a bare `<mark>` is plain text.
    assert_eq!(
        pasted_html(&format!(
            "{link}<span style=\"background:#ffff00\">a</span>\
             <span style=\"background:#fefe00\">b</span><mark>c</mark>"
        )),
        "<p><a href=\"https://example.com\">link</a> \
         <span style=\"background-color:#E5F18F;\">ab</span>c</p>"
    );
}

#[test]
fn many_list_quote_and_code_lines_paste_in_linear_time() {
    let count = 24_000;
    let numbered: String = (1..=count).map(|number| format!("{number}. a\n")).collect();
    let draft = pasted_markdown_in_linear_time(numbered.trim_end());
    assert_eq!(draft.lines(), vec![LineKind::Numbered(0); count]);
    assert!(draft.text().ends_with(&format!("\n{count}. a")));
    let draft = pasted_markdown_in_linear_time("- **a**\n".repeat(count).trim_end());
    assert_eq!(draft.lines(), vec![LineKind::Bullet(0); count]);
    assert_eq!(draft.marks().len(), count);
    assert!(
        draft
            .text()
            .starts_with(&format!("{}a\n", bullet_marker(0)))
    );
    let draft = pasted_markdown_in_linear_time("> a\n".repeat(count).trim_end());
    assert_eq!(draft.lines(), vec![LineKind::Quote; count]);
    let draft = pasted_markdown_in_linear_time(&format!("```\n{}```", "a\n".repeat(count)));
    assert_eq!(draft.lines(), vec![LineKind::Code(None); count]);
    assert!(
        draft
            .text()
            .starts_with(&format!("{CODE_HEADER_MARK}a\na\n"))
    );
}

/// A paste below the first item of a numbered list renumbers every item after it. One splice
/// per item made this quadratic: 34 s for 20,000 items in a debug build.
#[test]
fn pasting_near_the_top_of_a_long_numbered_list_renumbers_it_in_linear_time() {
    let count = 20_000;
    let list: String = (1..=count)
        .map(|number| format!("{number}. item\n"))
        .collect();
    let mut draft = Draft::from_markdown(list.trim_end());
    draft.take_edits();
    let before = draft.text().to_owned();
    let at = draft.line_ranges()[0].end;
    let pasted = Draft::from_markdown("1. new\n2. new").slice(0..usize::MAX);
    let started = std::time::Instant::now();
    let cursor = draft.paste_lines(at..at, &pasted);
    let elapsed = started.elapsed();
    assert!(elapsed < std::time::Duration::from_secs(5), "{elapsed:?}");
    let expected: String = std::iter::once("1. itemnew\n2. new\n".to_owned())
        .chain((3..=count + 1).map(|number| format!("{number}. item\n")))
        .collect();
    assert!(draft.text() == expected.trim_end());
    assert_eq!(cursor, "1. itemnew\n2. new".len());
    // One undo edit for the paste, and one for each item below it.
    let edits = draft.take_edits();
    assert_eq!(edits.len(), count);
    assert_eq!(edits[0], (7..7, "new\n2. new".to_owned()));
    assert!(
        reverse_edits(&edits, &before).iter().rev().fold(
            draft.text().to_owned(),
            |mut text, (range, original)| {
                text.replace_range(range.clone(), original);
                text
            }
        ) == before
    );
}

/// A small seeded generator, so a failure repeats.
struct Random(u64);

impl Random {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound.max(1) as u64) as usize
    }
}

#[test]
fn splicing_many_markers_at_once_matches_one_splice_each() {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let pieces = ["a", "b", "1. ", "12. ", " ", "\n"];
    let kinds = [
        MarkKind::Bold,
        MarkKind::Italic,
        MarkKind::Link("https://x.y".into()),
    ];
    for _ in 0..20_000 {
        let text: String = (0..random.below(30))
            .map(|_| pieces[random.below(pieces.len())])
            .collect();
        let mut draft = Draft::plain(&text);
        let length = draft.text.len();
        draft.marks = (0..random.below(5))
            .map(|_| {
                let start = random.below(length + 1);
                mark(
                    start..start + random.below(length + 1 - start),
                    kinds[random.below(kinds.len())].clone(),
                )
            })
            .collect();
        draft.normalize_marks();
        // Earlier edits in the journal, which the new ones can touch.
        for _ in 0..random.below(3) {
            let length = draft.text.len();
            let start = random.below(length + 1);
            let end = start + random.below((length - start).min(3) + 1);
            draft.splice(start..end, pieces[random.below(pieces.len())], &[]);
        }
        let text = draft.text.clone();
        // Ranges in order with text between them, each inside a line.
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        let mut at = 0;
        while at <= text.len() && edits.len() < 6 {
            let start = at + random.below(4);
            if start > text.len() {
                break;
            }
            let rest = text[start..].find('\n').unwrap_or(text.len() - start);
            let end = start + random.below(rest.min(4) + 1);
            let replacement = ["", "1. ", "10. ", "x", &text[start..end]][random.below(5)];
            edits.push((start..end, replacement.to_owned()));
            at = end + 1 + random.below(3);
        }
        let cursor = random.below(text.len() + 1);
        let mut batched = draft.clone();
        let batched_cursor = batched.splice_each(&edits, cursor);
        let mut one_by_one = draft.clone();
        let mut one_by_one_cursor = cursor;
        let mut delta = 0isize;
        for (range, replacement) in &edits {
            let shifted =
                (range.start as isize + delta) as usize..(range.end as isize + delta) as usize;
            one_by_one_cursor = one_by_one.replace_marker(shifted, replacement, one_by_one_cursor);
            delta += replacement.len() as isize - range.len() as isize;
        }
        let case = format!("{text:?} {:?} {edits:?} {cursor}", draft.marks);
        assert_eq!(batched.text, one_by_one.text, "{case}");
        assert_eq!(batched.marks, one_by_one.marks, "{case}");
        assert_eq!(batched_cursor, one_by_one_cursor, "{case}");
        assert_eq!(batched.take_edits(), one_by_one.take_edits(), "{case}");
    }
}

#[test]
fn enter_near_the_top_of_a_list_renumbers_the_rest_with_their_formats_and_one_undo_step() {
    let list: String = (1..=12)
        .map(|number| format!("{number}. **item**\n"))
        .collect();
    let mut draft = Draft::from_markdown(list.trim_end());
    draft.take_edits();
    let before = draft.text().to_owned();
    // Enter inside the first item: every item below goes up one, and 9 becomes 10, a marker
    // one byte longer.
    let cursor = draft.break_line(5, false).unwrap();
    let expected: String = std::iter::once("1. it\n2. em\n".to_owned())
        .chain((3..=13).map(|number| format!("{number}. item\n")))
        .collect();
    assert_eq!(draft.text(), expected.trim_end());
    assert_eq!(cursor, "1. it\n2. ".len());
    // Each item's text stays bold, and no marker is.
    let bold: Vec<Mark> = draft
        .line_ranges()
        .iter()
        .enumerate()
        .map(|(index, line)| mark(draft.content_range(index).start..line.end, MarkKind::Bold))
        .collect();
    assert_eq!(draft.marks(), bold);
    let edits = draft.take_edits();
    assert_eq!(edits[0], (5..5, "\n2. ".to_owned()));
    assert_eq!(edits[8], (64..67, "10. ".to_owned()));
    assert_eq!(edits.len(), 12);
    let undone = reverse_edits(&edits, &before).iter().rev().fold(
        draft.text().to_owned(),
        |mut text, (range, original)| {
            text.replace_range(range.clone(), original);
            text
        },
    );
    assert_eq!(undone, before);
}

/// One splice per selected line made this quadratic: 65 s for 20,000 lines in a debug build.
#[test]
fn indenting_or_restyling_a_long_selected_list_takes_linear_time() {
    let count = 20_000;
    let list: String = (1..=count).map(|number| format!("{number}. a\n")).collect();
    let mut draft = Draft::from_markdown(list.trim_end());
    let started = std::time::Instant::now();
    let all = 0..draft.text().len();
    assert!(draft.indent(all, false));
    let all = 0..draft.text().len();
    draft.toggle_lines(all, LineKind::Bullet(0));
    let all = 0..draft.text().len();
    draft.toggle_lines(all, LineKind::Numbered(0));
    let elapsed = started.elapsed();
    assert!(elapsed < std::time::Duration::from_secs(5), "{elapsed:?}");
    assert_eq!(draft.lines(), vec![LineKind::Numbered(1); count]);
    assert!(draft.text().starts_with("1. a\n2. a\n3. a\n"));
    assert!(draft.text().ends_with(&format!("\n{count}. a")));
}

fn sent(html: &str) -> Draft {
    Draft::from_spans(&crate::html_to_spans(html))
}

#[test]
fn converting_a_sent_message_again_changes_nothing() {
    for html in [
        "<b>a <i>b</i></b> c",
        "<code>**x**</code> <a href=\"https://example.com/a_b_c\">a *b* c</a>",
        "<a href=\"https://example.com/a_b_c\">https://example.com/a_b_c</a> x",
        "<ul><li>one<ul><li><b>two</b></li></ul></li></ul>end",
        "<ol start=\"3\"><li>three</li><li>four</li></ol>",
        "<h2>T</h2>text<blockquote>q <s>r</s></blockquote>",
        "<pre class=\"language-rust\"><code># a<br>```<br>- b</code></pre>",
        "<table><tr><td><b>1</b></td><td>**2**</td></tr></table>",
        "é <b>ü😀</b> ñ",
        "<code>x</code> <b>b <code>y</code> c</b> <code>z</code>",
    ] {
        let draft = sent(html);
        assert_eq!(draft.clone().into_markdown().to_html(), draft.to_html());
    }
}

#[test]
fn new_markdown_joins_the_formatting_around_it() {
    let mut draft = sent("<b>big</b> x");
    let edited = "big _new_ [l](https://example.com) x";
    draft.apply_edit(edited, edited.len() - 2, None);
    let html = draft.into_markdown().to_html();
    assert!(html.starts_with("<p><b>big"), "{html}");
    assert!(html.contains("<i>new</i>"), "{html}");
    assert!(html.contains("<a href=\"https://example.com\">"), "{html}");
    assert!(!html.contains('_') && !html.contains('['), "{html}");
}

#[test]
fn a_format_around_hidden_parts_keeps_its_place() {
    let mut draft = Draft::plain("é **a code b** z");
    let code = draft.text().find("code").unwrap();
    draft.toggle(code..code + 4, MarkKind::Code);
    let end = draft.text().len();
    draft.toggle(end - 1..end, MarkKind::Strike);
    assert_eq!(
        draft.into_markdown().to_html(),
        "<p>é <b>a <code>code</code> b</b> <s>z</s></p>"
    );
}

#[test]
fn hidden_parts_shorter_than_their_placeholder_keep_the_rest_in_place() {
    let mut draft = Draft::plain("x **b** y *é* z");
    draft.toggle(0..1, MarkKind::Code);
    let at = draft.text().find('y').unwrap();
    draft.toggle(at..at + 1, MarkKind::Code);
    let end = draft.text().len();
    draft.toggle(end - 1..end, MarkKind::Strike);
    assert_eq!(
        draft.into_markdown().to_html(),
        "<p><code>x</code> <b>b</b> <code>y</code> <i>é</i> <s>z</s></p>"
    );
}

#[test]
fn a_link_made_while_typing_does_not_hide_a_markdown_link() {
    let mut draft = Draft::plain("[site](https://example.com) x");
    assert!(draft.autolink_typed("[site](https://example.com) ".len()));
    assert_eq!(
        draft.into_markdown().to_html(),
        "<p><a href=\"https://example.com\">site</a> x</p>"
    );
}

#[test]
fn only_a_closed_fence_becomes_a_code_block() {
    let open = Draft::plain("a\n```\n**b**").into_markdown();
    assert_eq!(open.to_html(), "<p>a</p><p>```</p><p><b>b</b></p>");
    let closed = Draft::plain("```rust\nx\n```\nb\n```\nc").into_markdown();
    assert_eq!(closed.plain_text(), "x\nb\n```\nc");
    assert!(matches!(closed.lines()[0], LineKind::Code(_)));
    let nothing = Draft::plain("```\n```").into_markdown();
    assert_eq!(nothing.text(), "```\n```");
}

#[test]
fn a_typed_fence_closes_only_the_end_of_a_block() {
    let block = |code: &str| sent(&format!("<pre><code>{code}</code></pre>"));
    let mut draft = block("a<br>```");
    let end = draft.text().len();
    let cursor = draft.close_typed_fence(end).unwrap();
    assert_eq!(cursor, draft.text().len());
    assert_eq!(draft.lines().last(), Some(&LineKind::Text));
    assert_eq!(draft.plain_text(), "a\n");
    for code in ["```", "a```", "a<br>````"] {
        let mut draft = block(code);
        let end = draft.text().len();
        assert_eq!(draft.close_typed_fence(end), None, "{code}");
    }
    let mut middle = block("a<br>```<br>b");
    let at = middle.text().find("```").unwrap() + 3;
    assert_eq!(middle.close_typed_fence(at), None);
}

#[test]
fn an_image_stays_out_of_markdown_tables_and_code_blocks() {
    for text in ["| a |\n|---|\n| \u{FFFC} |", "```\n\u{FFFC}\n```"] {
        let draft = Draft::plain(text).into_markdown();
        assert_eq!(draft.text(), text);
    }
}

#[test]
fn a_mention_keeps_its_place_next_to_new_formatting() {
    let convert = |text: &str| {
        let at = text.rfind("@Ada").unwrap();
        let mention = (crate::MentionInput::user("u1", "Ada"), at..at + 4);
        Draft::plain(text)
            .markdown_with_mentions(&[mention], Some(0..text.len()))
            .map(|(draft, inputs)| crate::apply_mentions(&draft.to_html(), &inputs).0)
    };
    let at = "<at id=\"0\">Ada</at>";
    assert_eq!(
        convert("**x** @Ada").unwrap(),
        format!("<p><b>x</b> {at}</p>")
    );
    assert_eq!(convert("**@Ada**").unwrap(), format!("<p><b>{at}</b></p>"));
    assert_eq!(
        convert("`@Ada` and @Ada").unwrap(),
        format!("<p><code>@Ada</code> and {at}</p>")
    );
    assert_eq!(
        convert("- a\n- @Ada").unwrap(),
        format!("<ul><li>a</li><li>{at}</li></ul>")
    );
    // Code cannot hold a mention: the message goes out as it was typed.
    assert_eq!(convert("**x** `@Ada`"), None);
    // A block that cannot hold one stays text.
    assert_eq!(
        convert("```\n@Ada\n```").unwrap(),
        format!("<p>```</p><p>{at}</p><p>```</p>")
    );
}

#[test]
fn an_image_behind_a_url_stays_out_of_the_link() {
    let html = Draft::plain("**a** https://example.com/x\u{FFFC} b")
        .into_markdown()
        .to_html();
    assert!(html.starts_with("<p><b>a</b> "), "{html}");
    assert_eq!(html.matches('\u{FFFC}').count(), 1, "{html}");
}

/// The lines of `html` as paragraphs, blocks as they are.
fn paragraphs(html: &str) -> String {
    if html.starts_with("<p>") || html.starts_with("<ul>") {
        return html.to_owned();
    }
    html.split("<br>")
        .map(|line| format!("<p>{line}</p>"))
        .collect()
}

/// `before` as it was sent, with its text edited to `after`.
fn resent(before: &str, after: &str) -> String {
    let mut draft = sent(before);
    let old = draft.text().to_owned();
    draft.apply_edit(after, after.len(), None);
    let typed = (old != after).then(|| {
        let (start, _, end) = changed_span(&old, after);
        start..end
    });
    let (draft, _) = draft.markdown_with_mentions(&[], typed).unwrap();
    draft.to_html()
}

#[test]
fn an_edit_leaves_literal_markers_it_did_not_touch() {
    for (before, after, html) in [
        ("**a** b", "**a** b", "**a** b"),
        ("**a** b", "**a** b _c_", "**a** b <i>c</i>"),
        (
            "<b>x **a** y</b>",
            "x **a** y _c_",
            "<b>x **a** y <i>c</i></b>",
        ),
        ("<b>x y</b>", "x _c_ y", "<b>x <i>c</i> y</b>"),
        ("`a` b", "`a` b `c`", "`a` b <code>c</code>"),
        ("**a b**", "**a _c_ b**", "**a <i>c</i> b**"),
        (
            "- a<br># b",
            "- a\n# b\n- c",
            "<p>- a</p><p># b</p><ul><li>c</li></ul>",
        ),
        ("```<br>a<br>```", "```\na\n```\nb", "```<br>a<br>```<br>b"),
        ("| a |<br>|---|", "| a |\n|---|\nb", "| a |<br>|---|<br>b"),
    ] {
        assert_eq!(
            resent(before, after),
            paragraphs(html),
            "{before} -> {after}"
        );
    }
}

#[test]
fn an_edit_can_complete_markdown_that_was_sent_broken() {
    for (before, after, html) in [
        ("**a* b", "**a** b", "<b>a</b> b"),
        ("a** b", "**a** b", "<b>a</b> b"),
        (
            "[a](https://b.c",
            "[a](https://b.c)",
            "<a href=\"https://b.c\">a</a>",
        ),
        ("** a**", "**a**", "<b>a</b>"),
        ("a", "- a", "<ul><li>a</li></ul>"),
    ] {
        assert_eq!(
            resent(before, after),
            paragraphs(html),
            "{before} -> {after}"
        );
    }
    assert!(resent("```<br>a", "```\na\n```").contains("<code>a</code>"));
}

#[test]
fn an_oversized_markdown_table_stays_text() {
    let cells = "|a".repeat(4_000);
    let text = format!(
        "{cells}|\n{}|\n{}",
        "|---".repeat(4_000),
        "|b|\n".repeat(4_000)
    );
    for draft in [
        Draft::plain(&text).into_markdown(),
        Draft::from_markdown(&text),
    ] {
        assert!(!draft.lines().iter().any(LineKind::is_table));
        assert!(draft.text().ends_with("|b|\n"));
    }
}

#[test]
fn a_sent_message_has_its_pictures_between_its_lines() {
    let html = concat!(
        "<p>above \u{FFFC}<at id=\"0\">Ann</at></p>",
        "<p><img src=\"https://pictures.example/a\" alt=\"1 > 0\"></p>",
        "<p>below</p>",
        "<p><img src=\"https://pictures.example/other\"></p>",
    );
    let record = store::MessageRecord {
        body_html: html.into(),
        ..Default::default()
    };
    let (picture, element) = crate::stored::edit_preserved(&record).pictures().remove(0);
    assert!(element.contains("alt=\"1 &gt; 0\""), "{element}");
    assert!(element.starts_with("<img ") && element.ends_with("\">"));
    let spans = crate::message_spans(&record);
    let (draft, _, placed) = Draft::from_sent_spans(&spans, &[], &[picture.url]);
    assert_eq!(draft.text(), "above @Ann\n\u{FFFC}\nbelow");
    assert_eq!(placed, ["https://pictures.example/a"]);
}

#[test]
fn a_picture_that_is_also_in_a_table_gets_no_place() {
    let picture = "<img src=\"https://pictures.example/a\">";
    let record = store::MessageRecord {
        body_html: format!(
            "<p>text</p><p>{picture}</p><table><tr><td>cell{picture}</td></tr></table>"
        ),
        ..Default::default()
    };
    let urls: Vec<String> = (crate::stored::edit_preserved(&record)
        .pictures()
        .into_iter())
    .map(|(picture, _)| picture.url)
    .collect();
    assert_eq!(urls.len(), 2);
    let (_, _, placed) = Draft::from_sent_spans(&crate::message_spans(&record), &[], &urls);
    assert!(placed.is_empty());
}
