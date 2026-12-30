use teams_core::{
    Cell, Draft, DraftLine, FormatState, LineKind, Mark, MarkKind, RULE_MARK, TABLE_MARK, Table,
    TableEdit, TypingStyle, data_url_image, html_to_spans,
};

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

fn typed_draft(text: &str) -> Draft {
    let mut draft = Draft::default();
    typed(&mut draft, text);
    draft
}

fn enter(draft: &mut Draft, cursor: usize, shift: bool) -> Option<usize> {
    let result = draft.break_line(cursor, shift);
    draft.take_edits();
    result
}

fn table_of(rows: &[&[&str]]) -> Table {
    Table::from_rows(
        rows.iter()
            .map(|row| row.iter().map(|cell| (*cell).to_owned()).collect())
            .collect(),
    )
}

#[test]
fn enter_in_a_quote_adds_a_quote_line_and_enter_on_the_empty_one_leaves() {
    let mut draft = typed_draft(">abc");
    let cursor = enter(&mut draft, 3, false).unwrap();
    assert_eq!(draft.text(), "abc\n");
    assert_eq!(draft.lines(), [LineKind::Quote, LineKind::Quote]);
    let cursor = enter(&mut draft, cursor, false).unwrap();
    assert_eq!(draft.lines(), [LineKind::Quote, LineKind::Text]);
    assert_eq!(cursor, 4);
    assert_eq!(enter(&mut draft, cursor, false), None);
    assert_eq!(draft.to_html(), "<blockquote><p>abc</p></blockquote>");
}

#[test]
fn enter_on_an_empty_quote_line_in_the_middle_splits_the_quote() {
    let mut draft = Draft::from_markdown("> a\n> \n> b");
    enter(&mut draft, 2, false).unwrap();
    assert_eq!(
        draft.lines(),
        [LineKind::Quote, LineKind::Text, LineKind::Quote]
    );
}

#[test]
fn shift_enter_keeps_breaking_inside_the_quote() {
    let mut draft = typed_draft(">a");
    let cursor = enter(&mut draft, 1, true).unwrap();
    let cursor = enter(&mut draft, cursor, true).unwrap();
    assert_eq!(cursor, 3);
    assert_eq!(
        draft.lines(),
        [LineKind::Quote, LineKind::Quote, LineKind::Quote]
    );
}

#[test]
fn backspace_at_the_start_of_a_quote_leaves_it_or_joins_the_line_above() {
    let mut empty = typed_draft(">");
    assert_eq!(empty.backspace_at_start(0), Some(0));
    assert_eq!(empty.lines(), [LineKind::Text]);

    let mut joined = Draft::from_markdown("x\n> abc");
    assert_eq!(joined.backspace_at_start(2), Some(1));
    assert_eq!(joined.text(), "xabc");
    assert_eq!(joined.lines(), [LineKind::Text]);

    let mut inner = Draft::from_markdown("> a\n> b");
    assert_eq!(inner.backspace_at_start(2), Some(1));
    assert_eq!(inner.text(), "ab");
    assert_eq!(inner.lines(), [LineKind::Quote]);
}

#[test]
fn down_at_the_end_of_a_closing_quote_opens_a_text_line_below() {
    let mut draft = typed_draft(">abc");
    assert_eq!(draft.leave_quote_at_end(1), None);
    assert_eq!(draft.leave_quote_at_end(3), Some(4));
    assert_eq!(draft.lines(), [LineKind::Quote, LineKind::Text]);
    assert_eq!(Draft::plain("x").leave_quote_at_end(1), None);
}

#[test]
fn down_on_the_last_line_of_a_trailing_code_block_opens_a_text_line_below() {
    let rust_code = LineKind::Code(Some("rust".into()));
    let mut draft = Draft::from_lines(&[
        draft_line(rust_code.clone(), "let a = 1;"),
        draft_line(rust_code.clone(), "let b = 2;"),
    ]);
    // Cursor on an earlier line stays inside the code block.
    assert_eq!(draft.leave_code_block_at_end(3), None);
    // Cursor in the middle of the last line opens a text line below and moves there.
    let end = draft.text().len();
    let mid = end - 3;
    assert_eq!(draft.leave_code_block_at_end(mid), Some(end + 1));
    assert_eq!(
        draft.lines(),
        [rust_code.clone(), rust_code.clone(), LineKind::Text]
    );
    assert_eq!(draft.text(), "\u{fff9}let a = 1;\nlet b = 2;\n");

    // Once a text line follows the code block, Down does not append another.
    assert_eq!(draft.leave_code_block_at_end(end), None);
    assert_eq!(Draft::plain("x").leave_code_block_at_end(1), None);

    // Cursor at the end of a single-line code block also opens a text line below.
    let mut single = Draft::from_lines(&[draft_line(LineKind::Code(None), "abc")]);
    let single_end = single.text().len();
    assert_eq!(
        single.leave_code_block_at_end(single_end),
        Some(single_end + 1)
    );
    assert_eq!(single.lines(), [LineKind::Code(None), LineKind::Text]);
}

#[test]
fn teams_shortcuts_make_headings_bold_italic_and_code() {
    let heading = typed_draft("## Plan");
    assert_eq!(heading.text(), "Plan");
    assert_eq!(heading.lines(), [LineKind::Heading(2)]);
    assert_eq!(heading.to_html(), "<h2>Plan</h2>");
    assert_eq!(typed_draft("#### deep").lines(), [LineKind::Heading(3)]);
    assert_eq!(typed_draft("#nope").lines(), [LineKind::Text]);

    let inline = typed_draft("*b* _i_ `c`");
    assert_eq!(inline.text(), "b i c");
    assert_eq!(
        inline.marks(),
        [
            Mark {
                range: 0..1,
                kind: MarkKind::Bold
            },
            Mark {
                range: 2..3,
                kind: MarkKind::Italic
            },
            Mark {
                range: 4..5,
                kind: MarkKind::Code
            },
        ]
    );
}

#[test]
fn enter_in_a_heading_is_left_to_send_and_backspace_makes_it_text() {
    let mut draft = typed_draft("# a");
    assert_eq!(enter(&mut draft, 1, false), None);
    assert_eq!(draft.backspace_at_start(0), Some(0));
    assert_eq!(draft.lines(), [LineKind::Text]);
}

#[test]
fn an_inserted_table_takes_an_empty_line_and_gets_a_line_after_it() {
    let mut draft = Draft::default();
    let index = draft.insert_table(0, Table::new(2, 3));
    assert_eq!(index, 0);
    assert_eq!(draft.text(), format!("{TABLE_MARK}\n"));
    assert!(draft.lines()[0].is_table());
    assert_eq!(draft.lines()[1], LineKind::Text);

    let mut below = Draft::plain("hello");
    assert_eq!(below.insert_table(2, Table::new(1, 1)), 1);
    assert_eq!(below.text(), format!("hello\n{TABLE_MARK}\n"));
}

#[test]
fn a_table_is_sent_as_teams_html_between_the_text() {
    let mut draft = Draft::plain("before");
    let index = draft.insert_table(6, Table::new(1, 2));
    draft.set_table(index, table_of(&[&["a", "b"]]));
    let end = draft.text().len();
    let mut text = draft.text().to_owned();
    text.push_str("after");
    draft.apply_edit(&text, end + 5, None);
    assert_eq!(
        draft.trimmed().to_html(),
        "<p>before</p><figure class=\"table\"><table class=\"copy-paste-table\"><tbody><tr><td>a</td><td>b</td></tr></tbody></table></figure><p>after</p>"
    );
    assert_eq!(draft.plain_text(), "before\na\tb\nafter");
    assert!(
        !Draft::from_lines(&[DraftLine {
            kind: LineKind::Table(Table::new(1, 1)),
            number: None,
            content: TABLE_MARK.to_string(),
            marks: Vec::new(),
        }])
        .plain_text()
        .contains(TABLE_MARK)
    );
}

#[test]
fn text_typed_next_to_a_table_moves_to_its_own_line() {
    let mut draft = Draft::default();
    draft.insert_table(0, Table::new(1, 1));
    let mark = TABLE_MARK.len_utf8();
    let mut text = draft.text().to_owned();
    text.insert(mark, 'x');
    let cursor = draft.apply_edit(&text, mark + 1, None);
    assert_eq!(draft.text(), format!("{TABLE_MARK}\nx\n"));
    assert_eq!(cursor, mark + 2);
    assert!(draft.lines()[0].is_table());
    assert_eq!(draft.lines()[1], LineKind::Text);

    let mut text = draft.text().to_owned();
    text.insert(0, 'y');
    let cursor = draft.apply_edit(&text, 1, None);
    assert_eq!(draft.text(), format!("y\n{TABLE_MARK}\nx\n"));
    assert_eq!(cursor, 1);
    assert!(draft.lines()[1].is_table());
}

#[test]
fn deleting_the_mark_drops_the_table() {
    let mut draft = Draft::plain("a");
    draft.insert_table(1, Table::new(1, 1));
    draft.apply_edit("a\n\n", 2, None);
    assert!(draft.lines().iter().all(|kind| !kind.is_table()));
}

#[test]
fn delete_before_a_table_and_backspace_after_it_find_the_table() {
    let mut draft = Draft::plain("a");
    let index = draft.insert_table(1, Table::new(1, 1));
    assert_eq!(draft.table_after(1), Some(index));
    assert_eq!(draft.delete_forward(1), Some(1));
    assert!(draft.lines()[index].is_table());
    let after = draft.text().len();
    assert_eq!(draft.table_before(after), Some(index));
    assert_eq!(draft.table_before(0), None);
}

#[test]
fn delete_in_an_empty_item_keeps_the_table_below() {
    let mut draft = Draft::from_markdown("- a");
    let emptied = draft.text().replace('a', "");
    draft.apply_edit(&emptied, emptied.len(), None);
    assert_eq!(draft.lines(), [LineKind::Bullet(0)]);
    let index = draft.insert_table(emptied.len(), Table::new(1, 1));
    let text = draft.text().to_owned();
    for cursor in [0, emptied.len()] {
        assert_eq!(draft.delete_forward(cursor), Some(emptied.len()));
        assert_eq!(draft.text(), text);
        assert!(draft.lines()[index].is_table());
    }
}

#[test]
fn leaving_a_table_lands_beside_it_and_adds_a_line_when_needed() {
    let mut draft = Draft::default();
    draft.insert_table(0, Table::new(1, 1));
    assert_eq!(draft.line_beside_table(0, false), 0);
    assert_eq!(draft.lines()[0], LineKind::Text);
    assert!(draft.lines()[1].is_table());
    let below = draft.line_beside_table(1, true);
    assert_eq!(draft.line_at(below), 2);
}

#[test]
fn removing_a_table_keeps_the_lines_around_it() {
    let mut draft = Draft::from_markdown("> a");
    let index = draft.insert_table(3, Table::new(1, 1));
    let end = draft.text().len();
    let mut text = draft.text().to_owned();
    text.push('z');
    draft.apply_edit(&text, end + 1, None);
    let cursor = draft.remove_table(index);
    assert_eq!(draft.text(), "a\nz");
    assert_eq!(draft.lines(), [LineKind::Quote, LineKind::Text]);
    assert_eq!(cursor, 2);
}

#[test]
fn quote_and_list_buttons_leave_a_table_alone() {
    let mut draft = Draft::plain("a");
    let index = draft.insert_table(1, Table::new(1, 1));
    let end = draft.text().len();
    draft.toggle_lines(0..end, LineKind::Quote);
    assert!(draft.lines()[index].is_table());
}

#[test]
fn a_copied_table_pastes_into_the_middle_of_a_line() {
    let mut source = Draft::default();
    let index = source.insert_table(0, table_of(&[&["1", "2"]]));
    let copied = source.slice(0..TABLE_MARK.len_utf8());
    let mut draft = Draft::plain("abcd");
    draft.insert_lines(2..2, &copied);
    assert_eq!(draft.text(), format!("ab\n{TABLE_MARK}\ncd"));
    assert_eq!(draft.table(1), source.table(index));
}

#[test]
fn pasted_markdown_becomes_headings_lists_quotes_code_and_tables() {
    let markdown = "# Title\n\nSome **bold**, *it*, ~~gone~~, `code` and [docs](https://x.de)\n\n\
                    1. one\n   1. nested\n2. two\n- dot\n  - inner\n\n> quoted\n\n```rust\nfn x() {}\n```\n\n\
                    | A | B |\n|---|---|\n| **1** | 2 |\n";
    let draft = Draft::from_markdown(markdown);
    let kinds: Vec<LineKind> = draft
        .lines()
        .iter()
        .filter(|kind| **kind != LineKind::Text)
        .cloned()
        .collect();
    assert_eq!(
        kinds,
        [
            LineKind::Heading(1),
            LineKind::Numbered(0),
            LineKind::Numbered(1),
            LineKind::Numbered(0),
            LineKind::Bullet(0),
            LineKind::Bullet(1),
            LineKind::Quote,
            LineKind::Code(Some("rust".into())),
            LineKind::Table(
                Table::from_rich_rows(vec![
                    vec![("A".into(), vec![]), ("B".into(), vec![])],
                    vec![
                        (
                            "1".into(),
                            vec![Mark {
                                range: 0..1,
                                kind: MarkKind::Bold,
                            }]
                        ),
                        ("2".into(), vec![])
                    ],
                ])
                .with_header_rows(1)
            ),
        ]
    );
    let html = draft.trimmed().to_html();
    assert!(html.starts_with("<h1>Title</h1>"), "{html}");
    assert!(html.contains("<b>bold</b>, <i>it</i>, <s>gone</s>, <code>code</code>"));
    assert!(html.contains("<a href=\"https://x.de\">docs</a>"));
    assert!(html.contains("<blockquote><p>quoted</p></blockquote>"));
    assert!(html.contains("<pre class=\"language-rust skipProofing\" spellcheck=\"false\"><code>fn x() {}</code></pre>"));
    assert!(
        html.ends_with("<td><b>1</b></td><td>2</td></tr></tbody></table></figure>"),
        "{html}"
    );
}

#[test]
fn text_with_pipes_but_no_delimiter_row_stays_text() {
    assert!(!teams_core::has_markdown("a | b\nc | d"));
    assert!(teams_core::has_markdown("| a | b |\n| - | - |"));
    assert!(teams_core::has_markdown("## Heading"));
}

#[test]
fn pasted_html_tables_keep_inline_formats_in_their_cells() {
    let html = "<table><thead><tr><th>Check</th><th>Note</th></tr></thead><tbody><tr>\
                <td>Agent</td><td>Run <code>AI__MCP</code> <strong>now</strong></td>\
                </tr></tbody></table>";
    let pasted = Draft::from_pasted_html(html).unwrap();
    let draft = pasted.draft();
    let table = draft.table(0).unwrap();
    let cell = teams_core::Cell::new(1, 1);
    assert_eq!(table.cell(cell), Some("Run AI__MCP now"));
    assert_eq!(
        table.to_html(),
        "<figure class=\"table\"><table class=\"copy-paste-table\"><thead>\
         <tr><th>Check</th><th>Note</th></tr></thead><tbody>\
         <tr><td>Agent</td><td>Run <code>AI__MCP</code> <b>now</b></td></tr>\
         </tbody></table></figure>"
    );
}

#[test]
fn deleting_the_header_row_leaves_a_body_only_table() {
    let html = "<table><tr><th>A</th></tr><tr><td>1</td></tr><tr><td>2</td></tr></table>";
    let mut table = Draft::from_pasted_html(html)
        .unwrap()
        .draft()
        .table(0)
        .unwrap()
        .clone();
    assert!(table.has_header());
    table.apply(
        teams_core::TableEdit::DeleteRow,
        teams_core::Cell::new(1, 0),
    );
    assert!(table.has_header());
    table.apply(
        teams_core::TableEdit::DeleteRow,
        teams_core::Cell::new(0, 0),
    );
    assert!(!table.has_header());
    assert!(!table.to_html().contains("<th>"));
}

#[test]
fn pasted_html_images_get_their_place_in_the_draft() {
    let html = "<p>see <img src=\"https://example.com/a.png\"> <b>here</b></p>\
                <p><img src=\"data:image/png;base64,AAAA\"></p><p>end</p>";
    let pasted = Draft::from_pasted_html(html).unwrap();
    assert_eq!(pasted.images.len(), 2);
    let mut draft = Draft::plain("xy");
    let (cursor, images) = draft.insert_pasted(1..1, &pasted);
    assert_eq!(draft.text(), "xsee  here\n\nendy");
    assert_eq!(cursor, draft.text().len() - 1);
    assert_eq!(
        images,
        [
            (5, "https://example.com/a.png".to_owned()),
            (11, "data:image/png;base64,AAAA".to_owned()),
        ]
    );
    assert_eq!(draft.marks()[0].range, 6..10);
}

#[test]
fn pasted_html_with_only_an_image_is_still_a_rich_paste() {
    let pasted = Draft::from_pasted_html("<img src=\"https://example.com/a.png\">").unwrap();
    assert_eq!(pasted.images, ["https://example.com/a.png"]);
}

#[test]
fn a_paste_leaves_the_draft_text_around_it_alone() {
    let mut draft = Draft::plain("a \u{FFF8} b ");
    let end = draft.text().len();
    let pasted =
        Draft::from_pasted_html("<p>&#65528;one <img src=\"https://example.com/1.png\"> two</p>")
            .unwrap();
    let (_, images) = draft.insert_pasted(end..end, &pasted);
    assert_eq!(draft.text(), "a \u{FFF8} b one  two");
    assert_eq!(
        images,
        [(
            "a \u{FFF8} b one ".len(),
            "https://example.com/1.png".to_owned()
        )]
    );
}

#[test]
fn pasted_images_that_cannot_be_sent_are_left_out() {
    let html = "<p><img src=\"/static/icon.png\"><img src=\"blob:https://x/1\">\
                <img src=\"data:image/svg+xml;base64,AAAA\">\
                <img src=\"DATA:IMAGE/PNG;BASE64,AAAA\"></p>";
    let pasted = Draft::from_pasted_html(html).unwrap();
    assert_eq!(pasted.images, ["DATA:IMAGE/PNG;BASE64,AAAA"]);
}

#[test]
fn a_data_url_image_decodes_in_any_valid_form() {
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let bytes = data_url_image(&format!("data:image/png;base64,{png}")).unwrap();
    for src in [
        format!("data:image/png;base64,{}\r\n{}", &png[..40], &png[40..]),
        format!("data:image/png;charset=utf-8;base64,{png}"),
        format!("DATA:IMAGE/PNG;BASE64,{png}"),
        format!("data:image/png;base64,{}", png.trim_end_matches('=')),
    ] {
        assert_eq!(data_url_image(&src).as_ref(), Some(&bytes), "{src}");
    }
    assert!(data_url_image(&format!("data:text/plain;base64,{png}")).is_none());
    assert!(data_url_image("data:image/png,raw").is_none());
}

#[test]
fn pasted_html_keeps_a_link_the_plain_text_lacks() {
    let url = "https://dev.azure.com/org/project/_git/repo/pullrequest/2469";
    let html = format!("<a href=\"{url}\">Pull Request 2469</a><span>: Fix regex</span>");
    let pasted = Draft::from_pasted_html(&html).unwrap();
    let draft = pasted.draft();
    assert_eq!(draft.text(), "Pull Request 2469: Fix regex");
    assert_eq!(
        draft.marks(),
        [Mark {
            range: 0..17,
            kind: MarkKind::Link(url.to_owned())
        }]
    );
}

#[test]
fn pasted_html_keeps_every_empty_paragraph() {
    let html = "<ul><li>a</li></ul><p>&nbsp;</p><p>&nbsp;</p><p>b</p>\
                <p>&nbsp;</p><p>&nbsp;</p><p>&nbsp;</p><p>c</p>";
    let pasted = Draft::from_pasted_html(html).unwrap();
    let draft = pasted.draft();
    assert_eq!(draft.text(), "• a\n\n\nb\n\n\n\nc");
}

#[test]
fn cell_formats_follow_typing_and_column_edits() {
    let mut table = table_of(&[&["ab", "x"]]);
    let cell = teams_core::Cell::new(0, 0);
    let mut draft = table.cell_draft(cell);
    draft.toggle(0..2, MarkKind::Bold);
    table.set_cell_draft(cell, &draft);
    table.set_cell(cell, "zab");
    table.apply(teams_core::TableEdit::InsertColumnLeft, cell);
    assert_eq!(
        table.cell_marks(teams_core::Cell::new(0, 1)),
        [Mark {
            range: 1..3,
            kind: MarkKind::Bold
        }]
    );
    assert!(table.cell_marks(teams_core::Cell::new(0, 0)).is_empty());
    table.set_cell(teams_core::Cell::new(0, 1), "z");
    assert_eq!(table, table_of(&[&["", "z", "x"]]));
}

#[test]
fn received_tables_and_headings_edit_as_tables_and_headings() {
    let spans = html_to_spans(
        "<h2>Notes</h2><table><tbody><tr><td><p>a</p></td><td>b<br>c</td></tr></tbody></table><p>end</p>",
    );
    let draft = Draft::from_spans(&spans);
    assert_eq!(draft.lines()[0], LineKind::Heading(2));
    assert_eq!(
        draft.lines()[1],
        LineKind::Table(table_of(&[&["a", "b\nc"]]))
    );
    assert_eq!(draft.lines()[2], LineKind::Text);
}

#[test]
fn pasting_markdown_with_a_table_leaves_the_cursor_after_the_paste() {
    let markdown = "## Plan\n- dot\n> quoted\n\n| Area | Owner |\n|---|---|\n| Sync | Priya |\nend";
    let lines = Draft::from_markdown(markdown).slice(0..usize::MAX);
    let mut draft = Draft::default();
    let cursor = draft.insert_lines(0..0, &lines);
    assert_eq!(cursor, draft.text().len(), "{:?}", draft.text());
}

#[test]
fn a_sent_table_edits_back_into_the_same_table() {
    let table = table_of(&[&["a", "x\ny"], &["", "b"]]);
    let draft = Draft::from_spans(&html_to_spans(&table.to_html()));
    let LineKind::Table(received) = &draft.lines()[0] else {
        panic!("{:?}", draft.lines());
    };
    assert_eq!(received.rows[0], ["a", "x\ny"]);
    assert!(received.rows[1][0].trim().is_empty());
    assert_eq!(received.to_html(), table.to_html());
}

#[test]
fn a_table_as_chatsvc_stores_it_reads_back_into_the_sent_table() {
    let table = table_of(&[&["a", "b"], &["1", "2"], &["line one\nline two", ""]]);
    let stored = "<table>\n<tbody>\n<tr>\n<td>a</td>\n<td>b</td>\n</tr>\n<tr>\n<td>1</td>\n<td>2</td>\n</tr>\n<tr>\n<td>\n<p>line one</p>\n<p>line two</p>\n</td>\n<td>&nbsp;</td>\n</tr>\n</tbody>\n</table>";
    let draft = Draft::from_spans(&html_to_spans(stored));
    let LineKind::Table(received) = &draft.lines()[0] else {
        panic!("{:?}", draft.lines());
    };
    assert_eq!(received.rows[..2], table.rows[..2]);
    assert_eq!(received.rows[2][0], "line one\nline two");
    assert!(received.rows[2][1].trim().is_empty());
    assert_eq!(received.to_html(), table.to_html());
}

#[test]
fn font_colour_and_highlight_send_teams_spans() {
    let mut draft = Draft::plain("red and marked");
    draft.set_color(0..3, Some(0xB6424C));
    draft.set_highlight(8..14, Some(0xFDD472));
    assert_eq!(
        draft.to_html(),
        "<p><span style=\"color:#B6424C;\">red</span> and <span style=\"background-color:#FDD472;\">marked</span></p>"
    );
    draft.set_color(1..3, Some(0x1E53A3));
    assert_eq!(draft.color_in(0..1, &MarkKind::Color(0)), Some(0xB6424C));
    assert_eq!(draft.color_in(1..3, &MarkKind::Color(0)), Some(0x1E53A3));
    draft.set_color(0..3, None);
    assert_eq!(draft.color_in(0..3, &MarkKind::Color(0)), None);
}

#[test]
fn received_colours_come_back_as_marks() {
    let html = "<p><span style=\"color:#B6424C;\">a</span> \
                <span style=\"background-color: rgb(253, 212, 114)\">b</span></p>";
    let draft = Draft::from_spans(&html_to_spans(html));
    assert_eq!(draft.text(), "a b");
    assert!(draft.marks().contains(&Mark {
        range: 0..1,
        kind: MarkKind::Color(0xB6424C)
    }));
    assert!(draft.marks().contains(&Mark {
        range: 2..3,
        kind: MarkKind::Highlight(0xFDD472)
    }));
}

#[test]
fn typing_style_picks_and_drops_a_colour() {
    let mut typing = TypingStyle::default();
    typing.set_color(Some(0x2B9B62), &[MarkKind::Color(0xB6424C), MarkKind::Bold]);
    assert_eq!(
        typing.apply(vec![MarkKind::Color(0xB6424C), MarkKind::Bold]),
        [MarkKind::Bold, MarkKind::Color(0x2B9B62)]
    );
    typing.clear(&[MarkKind::Bold, MarkKind::Link("https://x.de".into())]);
    assert_eq!(
        typing.apply(vec![MarkKind::Bold, MarkKind::Link("https://x.de".into())]),
        [MarkKind::Link("https://x.de".into())]
    );
}

#[test]
fn clear_formatting_keeps_links_and_drops_the_indent() {
    let mut draft = Draft::from_markdown("**bold** [l](https://x.de)");
    draft.set_highlight(0..4, Some(0xDF9299));
    draft.indent_blocks(0..0, false);
    let length = draft.text().len();
    draft.clear_formatting(0..length);
    assert_eq!(draft.lines(), [LineKind::Text]);
    assert_eq!(
        draft.marks(),
        [Mark {
            range: 5..6,
            kind: MarkKind::Link("https://x.de".into())
        }]
    );
}

#[test]
fn indent_moves_paragraphs_by_teams_block_steps_and_nests_lists() {
    let mut draft = Draft::plain("a\nb");
    draft.indent_blocks(0..0, false);
    draft.indent_blocks(0..0, false);
    draft.indent_blocks(2..3, false);
    assert_eq!(draft.lines(), [LineKind::Indent(2), LineKind::Indent(1)]);
    assert_eq!(
        draft.to_html(),
        "<p style=\"margin-left:80px;\">a</p><p style=\"margin-left:40px;\">b</p>"
    );
    assert!(draft.can_outdent(0..0));
    draft.indent_blocks(0..3, true);
    assert_eq!(draft.lines(), [LineKind::Indent(1), LineKind::Text]);
    assert!(!draft.can_outdent(2..3));
    let mut list = Draft::from_markdown("- x");
    list.indent_blocks(0..0, false);
    assert_eq!(list.lines(), [LineKind::Bullet(1)]);
}

#[test]
fn shift_enter_keeps_the_indent_and_enter_is_left_to_send() {
    let mut draft = Draft::plain("a");
    draft.indent_blocks(0..0, false);
    assert_eq!(enter(&mut draft, 1, false), None);
    assert_eq!(enter(&mut draft, 1, true), Some(2));
    assert_eq!(draft.lines(), [LineKind::Indent(1), LineKind::Indent(1)]);
    assert_eq!(enter(&mut draft, 0, true), Some(1));
    assert_eq!(draft.text(), "\na\n");
    assert_eq!(draft.lines(), vec![LineKind::Indent(1); 3]);
    assert_eq!(
        draft.trimmed().to_html(),
        Draft::from_spans(&html_to_spans("<p style=\"margin-left:40px\">a</p>")).to_html()
    );
}

#[test]
fn received_margins_become_indent_levels() {
    let draft = Draft::from_spans(&html_to_spans(
        "<p style=\"margin-left:80px\">deep</p><p>flat</p><p style=\"margin-left: 40px;\">one</p>",
    ));
    assert_eq!(
        draft.lines(),
        [LineKind::Indent(2), LineKind::Text, LineKind::Indent(1)]
    );
    assert_eq!(draft.text(), "deep\nflat\none");
}

#[test]
fn a_rule_is_its_own_line_sent_as_hr() {
    let mut draft = Draft::plain("a");
    let cursor = draft.insert_rule(1);
    draft.take_edits();
    assert_eq!(draft.text(), format!("a\n{RULE_MARK}\n"));
    assert_eq!(cursor, draft.text().len());
    assert_eq!(
        draft.lines(),
        [LineKind::Text, LineKind::Rule, LineKind::Text]
    );
    assert_eq!(draft.trimmed().to_html(), "<p>a</p><hr>");
    assert_eq!(draft.plain_text(), "a\n\n");
    assert_eq!(draft.backspace_at_start(cursor), Some(2));
    assert_eq!(draft.text(), "a\n");
    assert_eq!(draft.lines(), [LineKind::Text, LineKind::Text]);
}

#[test]
fn text_typed_onto_a_rule_line_moves_off_it() {
    let mut draft = Draft::default();
    draft.insert_rule(0);
    let mut next = draft.text().to_owned();
    next.insert(0, 'x');
    draft.apply_edit(&next, 1, None);
    assert_eq!(draft.text(), format!("x\n{RULE_MARK}\n"));
    assert_eq!(draft.lines()[1], LineKind::Rule);
}

#[test]
fn received_rules_come_back_as_rule_lines() {
    let draft = Draft::from_spans(&html_to_spans("<p>a</p><hr><p>b</p>"));
    assert_eq!(
        draft.lines(),
        [LineKind::Text, LineKind::Rule, LineKind::Text]
    );
    assert_eq!(draft.to_html(), "<p>a</p><hr><p>b</p>");
}

#[test]
fn paragraph_style_sets_and_clears_headings() {
    let mut draft = Draft::plain("title\nbody");
    draft.set_heading(0..0, Some(2));
    assert_eq!(draft.heading_at(0), Some(2));
    assert_eq!(draft.to_html(), "<h2>title</h2><p>body</p>");
    draft.set_heading(0..8, Some(1));
    assert_eq!(draft.lines(), [LineKind::Heading(1), LineKind::Heading(1)]);
    draft.set_heading(0..0, None);
    assert_eq!(draft.lines(), [LineKind::Text, LineKind::Heading(1)]);
}

#[test]
fn code_blocks_send_the_teams_pre_code_shape_and_read_back_line_breaks() {
    let draft = Draft::from_lines(&[
        DraftLine {
            kind: LineKind::Code(None),
            number: None,
            content: "a < b".into(),
            marks: Vec::new(),
        },
        DraftLine {
            kind: LineKind::Code(None),
            number: None,
            content: "  c".into(),
            marks: Vec::new(),
        },
    ]);
    let html = draft.to_html();
    assert_eq!(
        html,
        "<pre class=\"language-plaintext skipProofing\" spellcheck=\"false\"><code>a &lt; b<br>  c</code></pre>"
    );
    let back = Draft::from_spans(&html_to_spans(&html));
    assert_eq!(back.lines(), [LineKind::Code(None), LineKind::Code(None)]);
    assert_eq!(back.text(), "\u{FFF9}a < b\n  c");
}

#[test]
fn a_paste_that_ends_in_a_table_leaves_the_caret_below_it() {
    let html =
        "<p>Results</p><table><tr><td>a</td><td>b</td></tr><tr><td>c</td><td>d</td></tr></table>";
    let lines = Draft::from_pasted_html(html)
        .unwrap()
        .draft()
        .slice(0..usize::MAX);

    let mut at_end = Draft::plain("Hi ");
    let cursor = at_end.paste_lines(3..3, &lines);
    assert_eq!(at_end.table_at(cursor), None);
    assert_eq!(at_end.line_at(cursor), at_end.lines().len() - 1);

    let mut in_text = Draft::plain("Hi there");
    let cursor = in_text.paste_lines(3..3, &lines);
    assert_eq!(in_text.table_at(cursor), None);
    let tail = in_text.line_ranges()[in_text.line_at(cursor)].clone();
    assert_eq!(&in_text.text()[tail], "there");
}

#[test]
fn a_google_docs_paste_is_not_all_bold() {
    let html = "<meta charset=\"utf-8\"><b style=\"font-weight:normal;\" id=\"docs-internal-guid-1234\"><p dir=\"ltr\"><span style=\"font-size:11pt;font-weight:400;\">Plain words and </span><a href=\"https://example.com\"><span style=\"font-size:11pt;font-weight:400;\">a link</span></a></p></b>";
    let pasted = Draft::from_pasted_html(html).unwrap();
    assert_eq!(
        pasted.draft().to_html(),
        "<p>Plain words and <a href=\"https://example.com\">a link</a></p>"
    );
}

#[test]
fn a_br_filled_paragraph_pastes_as_one_empty_line() {
    for html in [
        "<p><b>a</b></p><p><br></p><p>b</p>",
        "<div><b>a</b></div><div><br></div><div>b</div>",
    ] {
        let pasted = Draft::from_pasted_html(html).unwrap();
        assert_eq!(pasted.draft().text(), "a\n\nb", "{html}");
    }
}

#[test]
fn a_trailing_br_in_a_paragraph_adds_no_empty_line() {
    let pasted = Draft::from_pasted_html("<p><b>a</b><br></p><p>b</p>").unwrap();
    assert_eq!(pasted.draft().text(), "a\nb");
}

#[test]
fn a_br_after_a_quote_code_block_or_table_is_an_empty_line() {
    let table = "<table><tr><td>t</td></tr></table>";
    for (block, first) in [
        ("<blockquote><b>q</b></blockquote>", "q"),
        ("<pre><code>c</code></pre>", "\u{fff9}c"),
        (table, "\u{fffb}"),
    ] {
        let spaced = Draft::from_pasted_html(&format!("{block}<br>b"))
            .unwrap()
            .draft()
            .clone();
        assert_eq!(spaced.text(), format!("{first}\n\nb"), "{block}");
        let next = Draft::from_pasted_html(&format!("{block}<p>b</p>"))
            .unwrap()
            .draft()
            .clone();
        assert_eq!(next.text(), format!("{first}\nb"), "{block}");
    }
}

#[test]
fn pasted_paragraph_and_link_styles_end_with_their_elements() {
    let draft = pasted(
        "<p style='font-weight:Bold !IMPORTANT;margin-bottom:12px !Important'>\
        title<br></p><p><a href='https://example.com' style='font-style:Italic;\
        text-decoration:Underline!important'>link</a> plain</p>",
    );
    assert_eq!(draft.text(), "title\n\nlink plain");
    assert_eq!(
        draft.to_html(),
        "<p><b>title</b></p><p>&nbsp;</p><p><a href=\"https://example.com\"><i><u>link</u></i></a> plain</p>"
    );
}

#[test]
fn browser_paste_keeps_blank_lines_without_copying_the_page_theme() {
    let draft = pasted(
        "<p style='font-style:italic;color:#123;background:#fff'>a<br><br></p>\
        <p><a href='https://example.com' style='color:#00f;text-decoration:underline'>b</a></p>",
    );
    assert_eq!(
        draft.to_html(),
        "<p><i>a</i></p><p>&nbsp;</p><p><a href=\"https://example.com\"><u>b</u></a></p>"
    );
}

#[test]
fn word_paragraphs_in_table_cells_keep_their_markers() {
    let item = "<p style='mso-list:l0 level1 lfo1'><span style='mso-list:Ignore'>· </span>A</p>";
    let draft = pasted(&format!(
        "<table><tr><th>{item}</th></tr><tr><td>{item}</td></tr>\
        <tr><td><ul><li>{item}</li></ul></td></tr></table>"
    ));
    assert_eq!(draft.plain_text(), "· A\n· A\n· A");
}

#[test]
fn word_paragraphs_in_native_lists_use_only_the_native_marker() {
    let draft = pasted(
        "<ol><li><p style='mso-list:l0 level1 lfo1'>\
        <span style='mso-list:Ignore'>1.<span>&nbsp; </span></span><b>Parent</b></p>\
        <p><span style='mso-list:Ignore'>Detail</span></p>\
        <ul><li><p class=MsoListParagraph><span style='mso-list:Ignore'>•&nbsp;</span>\
        Child</p></li></ul></li></ol>",
    );
    assert_eq!(
        draft.to_html(),
        "<ol><li><b>Parent</b><br>Detail<ul><li>Child</li></ul></li></ol>"
    );
}

#[test]
fn word_list_paragraphs_paste_as_nested_lists_without_marker_text() {
    let draft = pasted(
        "<p class=MsoListParagraphCxSpFirst style='mso-list:l0 level1 lfo1;margin-bottom:8pt'>\
        <!--[if !supportLists]--><span><span style='mso-list:Ignore'>3.<span>&nbsp; </span></span></span>\
        <!--[endif]--><b>Parent</b></p>\n\
        <p style='mso-list:l0 level2 lfo1;margin-left:80px'>\
        <span style='font-family:Symbol;mso-list:Ignore'>&middot;&nbsp;</span>Child<br>Detail</p>\
        <p class=MsoListParagraphCxSpLast style='mso-list:l0 level1 lfo1'>\
        <span style='mso-list:Ignore'>4.&nbsp;</span>Next</p><p>End</p>",
    );
    assert_eq!(draft.text(), "3. Parent\n◦ Child\nDetail\n4. Next\nEnd");
    assert_eq!(
        draft.to_html(),
        "<ol start=\"3\"><li><b>Parent</b><ul><li>Child<br>Detail</li></ul></li><li>Next</li></ol><p>End</p>"
    );
}

#[test]
fn word_list_class_with_a_marker_does_not_capture_ordinary_paragraphs() {
    let draft = pasted(
        "<p class=MsoListParagraph><span style='mso-list:Ignore'>•&nbsp;</span>One</p>\
        <p class=MsoListParagraphCxSpLast><span style='mso-list:Ignore'>•&nbsp;</span>Two</p>\
        <p style='mso-list:none'>1. Text</p><p>• Text</p>",
    );
    assert_eq!(
        draft.to_html(),
        "<ul><li>One</li><li>Two</li></ul><p>1. Text</p><p>• Text</p>"
    );
}

#[test]
fn styled_spans_keep_their_formats_like_in_teams() {
    let html = "<b style=\"font-weight:normal;\" id=\"docs-internal-guid-1\"><span style=\"font-weight:700\">bold</span> <span style=\"font-style:italic\">it</span> <span style=\"text-decoration:underline\">u</span> <span style=\"text-decoration:line-through\">s</span> <span style=\"font-weight:400\">plain</span></b>";
    let draft = Draft::from_pasted_html(html).unwrap().draft().clone();
    assert_eq!(
        draft.to_html(),
        "<p><b>bold</b> <i>it</i> <u>u</u> <s>s</s> plain</p>"
    );
}

#[test]
fn every_pasted_header_row_stays_a_header_row() {
    let html = "<table><thead><tr><th>A</th></tr><tr><th>B</th></tr></thead><tbody><tr><td>c</td></tr></tbody></table>";
    let draft = Draft::from_pasted_html(html).unwrap().draft().clone();
    assert_eq!(draft.table(0).unwrap().header_rows(), 2);
}

#[test]
fn a_row_inserted_above_the_header_row_is_a_header_row() {
    let html = "<table><thead><tr><th>Check</th></tr></thead><tbody><tr><td>Sync</td></tr></tbody></table>";
    let mut table = Draft::from_pasted_html(html)
        .unwrap()
        .draft()
        .table(0)
        .unwrap()
        .clone();
    table.apply(TableEdit::InsertRowAbove, teams_core::Cell::new(0, 0));
    assert_eq!(table.header_rows(), 2);
    assert!(
        table
            .to_html()
            .contains("<th>Check</th></tr></thead><tbody><tr><td>Sync</td>")
    );
    table.apply(TableEdit::InsertRowBelow, teams_core::Cell::new(1, 0));
    assert_eq!(table.header_rows(), 2);
    table.apply(TableEdit::DeleteRow, teams_core::Cell::new(0, 0));
    assert_eq!(table.header_rows(), 1);
}

#[test]
fn a_plain_table_saves_like_older_builds_read_it() {
    let table = table_of(&[&["a", "b"]]);
    assert_eq!(
        serde_json::to_string(&table).unwrap(),
        r#"{"rows":[["a","b"]]}"#
    );
    let old: Table = serde_json::from_str(r#"{"rows":[["a","b"]]}"#).unwrap();
    assert_eq!(old, table);
}

#[test]
fn a_table_pasted_at_the_start_of_a_heading_leaves_the_heading_below_it() {
    let mut draft = Draft::from_markdown("# Title");
    let pasted = Draft::from_pasted_html("<table><tr><td>A</td></tr></table>").unwrap();
    draft.paste_lines(0..0, &pasted.draft().slice(0..usize::MAX));
    assert_eq!(draft.lines().last(), Some(&LineKind::Heading(1)));
    assert!(draft.text().ends_with("Title"));
}

#[test]
fn the_caret_after_a_pasted_table_stays_off_the_next_table() {
    let mut draft = Draft::from_markdown("hi\n| Old |\n|---|\n| 1 |");
    let pasted = Draft::from_markdown("| New |\n|---|\n| 2 |");
    let cursor = draft.paste_lines(2..2, &pasted.slice(0..usize::MAX));
    assert_eq!(draft.table_at(cursor), None, "{:?}", draft.text());
}

#[test]
fn the_caret_after_a_pasted_table_stays_out_of_the_next_bullet() {
    let mut draft = Draft::from_markdown("hi\n- item");
    let pasted = Draft::from_markdown("| A |\n|---|\n| 1 |");
    let cursor = draft.paste_lines(2..2, &pasted.slice(0..usize::MAX));
    let line = draft.line_at(cursor);
    assert!(
        cursor >= draft.content_range(line).start,
        "{cursor} in {:?}",
        draft.text()
    );
    assert!(draft.lines().contains(&LineKind::Bullet(0)));
}

#[test]
fn a_table_of_header_rows_only_sends_no_empty_body() {
    let mut table =
        Table::from_rows(vec![vec!["H".into()], vec!["body".into()]]).with_header_rows(1);
    table.apply(TableEdit::DeleteRow, Cell::new(1, 0));
    let html = table.to_html();
    assert!(html.contains("<thead>"), "{html}");
    assert!(!html.contains("<tbody>"), "{html}");
}

#[test]
fn an_empty_google_docs_line_pastes_as_one_blank_line() {
    let html = "<b style=\"font-weight:normal;\" id=\"docs-internal-guid-1\"><p><span style=\"font-weight:700\">a</span></p><br /><p><span>b</span></p></b>";
    let pasted = Draft::from_pasted_html(html).unwrap();
    assert_eq!(pasted.draft().text(), "a\n\nb");
    let html = "<blockquote>q</blockquote><br><p>b</p>";
    assert_eq!(
        Draft::from_pasted_html(html).unwrap().draft().text(),
        "q\n\nb"
    );
    let html = "<p><b>x</b><br><p>b</p></p>";
    assert_eq!(
        Draft::from_pasted_html(html).unwrap().draft().text(),
        "x\nb"
    );
}

#[test]
fn pasted_pictures_that_cannot_be_fetched_take_no_attachment_slot() {
    let html = format!(
        r#"<p><img src="data:image/png,raw"><img src="https://"><img src="data:text/html;base64,PGI+"><img src=" https://example.com/a.png "><img src="data:image/png;base64,{}"></p>"#,
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
    );
    let pasted = Draft::from_pasted_html(&html).unwrap();
    assert_eq!(pasted.images.len(), 2, "{:?}", pasted.images);
    assert_eq!(pasted.images[0], "https://example.com/a.png");
}

fn pasted(html: &str) -> Draft {
    Draft::from_pasted_html(html)
        .unwrap_or_else(|| panic!("no rich paste for {html}"))
        .draft()
        .clone()
}

fn draft_line(kind: LineKind, content: &str) -> DraftLine {
    DraftLine {
        kind,
        number: None,
        content: content.into(),
        marks: Vec::new(),
    }
}

fn assert_round_trip(draft: &Draft) {
    let html = draft.to_html();
    for (source, back) in [
        ("message", Draft::from_spans(&html_to_spans(&html))),
        ("paste", pasted(&html)),
    ] {
        assert_eq!(
            (back.text(), back.lines()),
            (draft.text(), draft.lines()),
            "{source}: {html}"
        );
    }
}

const NUMBERED_CONTINUATION: LineKind = LineKind::ListContinuation {
    ordered: true,
    depth: 0,
    quoted: false,
};
const BULLET_CONTINUATION: LineKind = LineKind::ListContinuation {
    ordered: false,
    depth: 0,
    quoted: false,
};

fn quoted_bullet(depth: u8) -> LineKind {
    LineKind::QuotedList {
        ordered: false,
        depth,
    }
}

#[test]
fn a_br_inside_a_pasted_numbered_item_stays_in_that_item() {
    let html = "<ol><li><b><a href=\"https://example.com/a\">Step one</a>: Check</b><br>Alpha</li>\
                <li><b><a href=\"https://example.com/b\">Step two</a>: Check</b><br>Beta</li></ol>";
    let draft = pasted(html);
    assert_eq!(
        draft.text(),
        "1. Step one: Check\nAlpha\n2. Step two: Check\nBeta"
    );
    assert_eq!(
        draft.lines(),
        [
            LineKind::Numbered(0),
            NUMBERED_CONTINUATION,
            LineKind::Numbered(0),
            NUMBERED_CONTINUATION
        ]
    );
    let sent = draft.to_html();
    assert_eq!(sent.matches("<ol>").count(), 1, "{sent}");
    assert!(sent.contains("</b><br>Alpha</li><li>"), "{sent}");
    assert!(sent.ends_with("</b><br>Beta</li></ol>"), "{sent}");
    assert_round_trip(&draft);
}

#[test]
fn a_pasted_quote_keeps_its_spaced_intro_and_nested_list_inside() {
    let html = "<blockquote><p style=\"margin: 0px 0px 16px\">Intro</p>\
                <ul><li>Alpha<ul><li>Beta</li></ul></li></ul></blockquote>";
    let draft = pasted(html);
    assert_eq!(draft.text(), "Intro\n\n• Alpha\n◦ Beta");
    assert_eq!(
        draft.lines(),
        [
            LineKind::Quote,
            LineKind::Quote,
            quoted_bullet(0),
            quoted_bullet(1)
        ]
    );
    assert_eq!(
        draft.to_html(),
        "<blockquote><p>Intro</p><p>&nbsp;</p><ul><li>Alpha<ul><li>Beta</li></ul></li></ul></blockquote>"
    );
    assert_round_trip(&draft);
}

#[test]
fn a_quote_that_starts_with_a_list_has_no_empty_line_before_it() {
    let draft = pasted("<blockquote><ul><li><b>a</b></li></ul></blockquote><p>b</p>");
    assert_eq!(draft.text(), "• a\nb");
    assert_eq!(draft.lines(), [quoted_bullet(0), LineKind::Text]);
    assert_eq!(
        draft.to_html(),
        "<blockquote><ul><li><b>a</b></li></ul></blockquote><p>b</p>"
    );
}

#[test]
fn spaced_paragraphs_keep_a_blank_line_up_to_the_next_block() {
    let html = "<p style=\"margin: 0px 0px 16px\"><b>a</b></p><p style=\"margin: 0px 0px 16px\">b</p>\
                <ol><li>one</li></ol>";
    let draft = pasted(html);
    assert_eq!(draft.text(), "a\n\nb\n\n1. one");
    assert_eq!(
        draft.to_html(),
        "<p><b>a</b></p><p>&nbsp;</p><p>b</p><p>&nbsp;</p><ol><li>one</li></ol>"
    );
    assert_round_trip(&draft);
}

#[test]
fn only_a_bottom_margin_of_a_paragraph_followed_by_content_adds_a_blank_line() {
    for (source, html, text) in [
        (
            "google docs zero margin",
            "<p style=\"margin-top:0pt;margin-bottom:0pt\"><b>a</b></p><p style=\"margin-top:0pt;margin-bottom:0pt\">b</p>",
            "a\nb",
        ),
        ("plain teams paragraphs", "<p><b>a</b></p><p>b</p>", "a\nb"),
        (
            "sub-threshold margin",
            "<p style=\"margin-bottom:4px\"><b>a</b></p><p>b</p>",
            "a\nb",
        ),
        (
            "word 8pt margin",
            "<p class=\"MsoNormal\" style=\"margin-bottom:8pt\"><b>a</b></p>\n<p class=\"MsoNormal\" style=\"margin-bottom:10pt\">b</p>",
            "a\n\nb",
        ),
        (
            "em with !important",
            "<p style=\"margin-bottom: 1em !important\"><b>a</b></p><p>b</p>",
            "a\n\nb",
        ),
        (
            "margin-block shorthand",
            "<p style=\"margin: 0px; margin-block: 0px 16px\"><b>a</b></p><p>b</p>",
            "a\n\nb",
        ),
        (
            "later zero override",
            "<p style=\"margin: 0px 0px 16px; margin-bottom: 0\"><b>a</b></p><p>b</p>",
            "a\nb",
        ),
        (
            "later auto override",
            "<p style=\"margin: 0px 0px 16px; margin-bottom: auto\"><b>a</b></p><p>b</p>",
            "a\nb",
        ),
        (
            "later unknown unit override",
            "<p style=\"margin: 0px 0px 16px; margin-bottom: 0cm\"><b>a</b></p><p>b</p>",
            "a\nb",
        ),
        (
            "multibyte utf-8 style value",
            "<p class=\"MsoNormal\" style=\"margin-bottom: 微软雅黑; font-family: 微软雅黑\"><span style='font-family:\"ＭＳ 明朝\"'><b>テキスト</b></span></p><div style=\"font-family: 游ゴシック\">文字</div>",
            "テキスト\n文字",
        ),
        (
            "followed by empty nbsp paragraph",
            "<p style=\"margin-bottom:16px\"><b>a</b></p><p>&nbsp;</p><p>b</p>",
            "a\n\nb",
        ),
        (
            "followed by empty br paragraph",
            "<p style=\"margin-bottom:16px\"><b>a</b></p><p><br></p><p>b</p>",
            "a\n\nb",
        ),
        (
            "followed by br",
            "<p style=\"margin-bottom:16px\"><b>a</b></p><br><p>b</p>",
            "a\n\nb",
        ),
        (
            "trailing spaced paragraph",
            "<p style=\"margin: 0px; margin-block: 0px 16px\"><b>a</b></p>",
            "a",
        ),
        (
            "sole paragraph inside blockquote",
            "<blockquote><p style=\"margin-bottom:16px\"><b>q</b></p></blockquote><p>b</p>",
            "q\nb",
        ),
        (
            "list item margin",
            "<ul><li style=\"margin: 4px 0px\"><b>a</b></li><li style=\"margin: 4px 0px\">b</li></ul>",
            "• a\n• b",
        ),
    ] {
        assert_eq!(pasted(html).text(), text, "{source}: {html}");
    }
}

#[test]
fn received_paragraph_margins_add_no_blank_line() {
    let html = "<p style=\"margin: 0px 0px 16px\">a</p><p>b</p>";
    assert_eq!(Draft::from_spans(&html_to_spans(html)).text(), "a\nb");
}

#[test]
fn blank_lines_next_to_blocks_are_sent_as_empty_paragraphs() {
    let between = Draft::from_lines(&[
        draft_line(LineKind::Bullet(0), "a"),
        draft_line(LineKind::Text, ""),
        draft_line(LineKind::Numbered(0), "b"),
    ]);
    assert_eq!(
        between.to_html(),
        "<ul><li>a</li></ul><p>&nbsp;</p><ol><li>b</li></ol>"
    );
    assert_round_trip(&between);

    let after = Draft::from_lines(&[
        draft_line(LineKind::Quote, "q"),
        draft_line(LineKind::Text, ""),
        draft_line(LineKind::Text, "x"),
        draft_line(LineKind::Text, ""),
        draft_line(LineKind::Bullet(0), "y"),
    ]);
    assert_eq!(
        after.to_html(),
        "<blockquote><p>q</p></blockquote><p>&nbsp;</p><p>x</p><p>&nbsp;</p><ul><li>y</li></ul>"
    );
    assert_round_trip(&after);

    let inline = Draft::from_lines(&[
        draft_line(LineKind::Text, "a"),
        draft_line(LineKind::Text, ""),
        draft_line(LineKind::Text, "b"),
    ]);
    assert_eq!(inline.to_html(), "<p>a</p><p>&nbsp;</p><p>b</p>");
}

#[test]
fn shift_enter_in_an_item_breaks_inside_it_and_enter_starts_the_next_item() {
    let mut draft = typed_draft("1. one");
    let end = draft.text().len();
    let cursor = enter(&mut draft, end, true).unwrap();
    assert_eq!(draft.text(), "1. one\n");
    assert_eq!(cursor, draft.text().len());
    typed(&mut draft, "more");
    assert_eq!(
        draft.lines(),
        [LineKind::Numbered(0), NUMBERED_CONTINUATION]
    );
    assert_eq!(draft.to_html(), "<ol><li>one<br>more</li></ol>");

    let end = draft.text().len();
    let cursor = enter(&mut draft, end, true).unwrap();
    assert_eq!(draft.lines()[2], NUMBERED_CONTINUATION);
    enter(&mut draft, cursor, false).unwrap();
    assert_eq!(
        draft.text(),
        "1. one\nmore\n",
        "Enter on an empty continuation leaves"
    );
    assert_eq!(draft.lines()[2], LineKind::Text);

    let mut next = Draft::from_lines(&[
        draft_line(LineKind::Numbered(0), "one"),
        draft_line(NUMBERED_CONTINUATION, "more"),
        draft_line(LineKind::Numbered(0), "two"),
    ]);
    assert_eq!(next.text(), "1. one\nmore\n2. two");
    let end_of_more = next.line_ranges()[1].end;
    let cursor = enter(&mut next, end_of_more, false).unwrap();
    assert_eq!(next.text(), "1. one\nmore\n2. \n3. two");
    assert_eq!(cursor, next.line_ranges()[2].end);
}

#[test]
fn backspace_joins_a_continuation_and_lifts_a_quoted_item_into_the_quote() {
    let mut joined = Draft::from_lines(&[
        draft_line(LineKind::Bullet(0), "a"),
        draft_line(BULLET_CONTINUATION, "b"),
    ]);
    let start = joined.line_ranges()[1].start;
    assert_eq!(joined.backspace_at_start(start), Some(start - 1));
    assert_eq!(
        (joined.text(), joined.lines()),
        ("• ab", &[LineKind::Bullet(0)][..])
    );

    let mut lifted = Draft::from_lines(&[
        draft_line(LineKind::Quote, "q"),
        draft_line(quoted_bullet(0), "a"),
    ]);
    let after_marker = lifted.content_range(1).start;
    lifted.backspace_at_start(after_marker).unwrap();
    assert_eq!(lifted.text(), "q\na");
    assert_eq!(lifted.lines(), [LineKind::Quote, LineKind::Quote]);
    assert_eq!(
        lifted.to_html(),
        "<blockquote><p>q</p><p>a</p></blockquote>"
    );

    let mut orphaned = Draft::from_lines(&[
        draft_line(LineKind::Text, "p"),
        draft_line(LineKind::Bullet(0), "a"),
        draft_line(BULLET_CONTINUATION, "b"),
    ]);
    let start = orphaned.line_ranges()[1].start;
    orphaned.backspace_at_start(start).unwrap();
    assert_eq!(orphaned.text(), "pa\nb");
    assert_eq!(orphaned.lines(), [LineKind::Text, LineKind::Text]);
}

#[test]
fn enter_in_a_quoted_list_continues_it_and_an_empty_item_returns_to_the_quote() {
    let mut draft = Draft::from_lines(&[draft_line(quoted_bullet(0), "a")]);
    let end = draft.text().len();
    let cursor = enter(&mut draft, end, false).unwrap();
    assert_eq!(draft.text(), "• a\n• ");
    assert_eq!(draft.lines(), [quoted_bullet(0), quoted_bullet(0)]);
    enter(&mut draft, cursor, false).unwrap();
    assert_eq!(draft.lines(), [quoted_bullet(0), LineKind::Quote]);

    let mut ending = Draft::from_lines(&[draft_line(quoted_bullet(0), "a")]);
    let end = ending.text().len();
    assert_eq!(ending.leave_quote_at_end(end), Some(end + 1));
    assert_eq!(ending.lines(), [quoted_bullet(0), LineKind::Text]);
}

#[test]
fn quoted_numbers_count_inside_the_quote_and_skip_continuations() {
    let numbered = LineKind::QuotedList {
        ordered: true,
        depth: 0,
    };
    let draft = Draft::from_lines(&[
        draft_line(LineKind::Numbered(0), "out"),
        draft_line(numbered.clone(), "a"),
        draft_line(
            LineKind::ListContinuation {
                ordered: true,
                depth: 0,
                quoted: true,
            },
            "more",
        ),
        draft_line(numbered.clone(), "b"),
    ]);
    assert_eq!(draft.text(), "1. out\n1. a\nmore\n2. b");
    assert_eq!(
        draft.to_html(),
        "<ol><li>out</li></ol><blockquote><ol><li>a<br>more</li><li>b</li></ol></blockquote>"
    );
    assert_round_trip(&draft);
}

#[test]
fn tab_moves_an_item_with_its_continuation_and_shift_tab_lifts_a_quoted_item_to_the_quote() {
    let mut draft = Draft::from_lines(&[
        draft_line(LineKind::Bullet(0), "a"),
        draft_line(LineKind::Bullet(0), "b"),
        draft_line(BULLET_CONTINUATION, "c"),
    ]);
    let b = draft.content_range(1).start;
    assert!(draft.indent(b..b, false));
    assert_eq!(
        draft.lines(),
        [
            LineKind::Bullet(0),
            LineKind::Bullet(1),
            LineKind::ListContinuation {
                ordered: false,
                depth: 1,
                quoted: false
            }
        ]
    );
    assert_eq!(
        draft.to_html(),
        "<ul><li>a<ul><li>b<br>c</li></ul></li></ul>"
    );
    let c = draft.line_ranges()[2].end;
    assert!(draft.can_outdent(c..c));
    assert!(draft.indent(c..c, true));
    assert_eq!(draft.lines()[1], LineKind::Bullet(0));
    assert_eq!(draft.lines()[2], BULLET_CONTINUATION);

    let mut quoted = Draft::from_lines(&[draft_line(quoted_bullet(0), "a")]);
    assert!(quoted.indent(0..0, false));
    assert_eq!(quoted.lines(), [quoted_bullet(1)]);
    assert!(quoted.indent(0..0, true));
    assert!(quoted.indent(0..0, true));
    assert_eq!(
        (quoted.text(), quoted.lines()),
        ("a", &[LineKind::Quote][..])
    );
}

#[test]
fn quote_and_list_buttons_combine_on_the_same_lines() {
    let mut draft = Draft::from_lines(&[
        draft_line(LineKind::Numbered(0), "a"),
        draft_line(NUMBERED_CONTINUATION, "b"),
    ]);
    let all = 0..draft.text().len();
    draft.toggle_lines(all.clone(), LineKind::Quote);
    let quoted_numbered = LineKind::QuotedList {
        ordered: true,
        depth: 0,
    };
    let quoted_continuation = LineKind::ListContinuation {
        ordered: true,
        depth: 0,
        quoted: true,
    };
    assert_eq!(
        draft.lines(),
        [quoted_numbered.clone(), quoted_continuation.clone()]
    );
    let all = 0..draft.text().len();
    assert_eq!(
        draft.line_state(all.clone(), &LineKind::Quote),
        FormatState::On
    );
    assert_eq!(
        draft.line_state(all.clone(), &LineKind::Numbered(0)),
        FormatState::On
    );
    assert_eq!(
        draft.line_state(all.clone(), &LineKind::Bullet(0)),
        FormatState::Off
    );

    draft.toggle_lines(all.clone(), LineKind::Bullet(0));
    assert_eq!(
        draft.lines(),
        [
            quoted_bullet(0),
            LineKind::ListContinuation {
                ordered: false,
                depth: 0,
                quoted: true
            }
        ]
    );
    let all = 0..draft.text().len();
    draft.toggle_lines(all.clone(), LineKind::Bullet(0));
    assert_eq!(draft.lines(), [LineKind::Quote, LineKind::Quote]);
    assert_eq!(draft.text(), "a\nb");
    let all = 0..draft.text().len();
    draft.toggle_lines(all.clone(), LineKind::Numbered(0));
    assert_eq!(draft.lines(), [quoted_numbered.clone(), quoted_numbered]);
    let all = 0..draft.text().len();
    draft.toggle_lines(all, LineKind::Quote);
    assert_eq!(
        draft.lines(),
        [LineKind::Numbered(0), LineKind::Numbered(0)]
    );
    assert_eq!(draft.text(), "1. a\n2. b");

    let mut one_line = Draft::from_lines(&[
        draft_line(LineKind::Bullet(0), "a"),
        draft_line(BULLET_CONTINUATION, "b"),
    ]);
    let b = one_line.line_ranges()[1].end;
    one_line.toggle_lines(b..b, LineKind::Numbered(0));
    assert_eq!(
        one_line.lines(),
        [LineKind::Numbered(0), NUMBERED_CONTINUATION],
        "a list button acts on the whole item"
    );
}

#[test]
fn drafts_saved_before_quoted_lists_still_load() {
    let saved = r#"[{"kind":{"Bullet":1},"number":null,"content":"a","marks":[]},{"kind":"Quote","number":null,"content":"q","marks":[]},{"kind":{"Numbered":0},"number":3,"content":"n","marks":[]}]"#;
    let lines: Vec<DraftLine> = serde_json::from_str(saved).unwrap();
    assert_eq!(
        lines
            .iter()
            .map(|line| line.kind.clone())
            .collect::<Vec<_>>(),
        [LineKind::Bullet(1), LineKind::Quote, LineKind::Numbered(0)]
    );
    assert_eq!(serde_json::to_string(&lines).unwrap(), saved);
    let current = vec![
        draft_line(quoted_bullet(1), "a"),
        draft_line(NUMBERED_CONTINUATION, "b"),
    ];
    let json = serde_json::to_string(&current).unwrap();
    assert_eq!(
        serde_json::from_str::<Vec<DraftLine>>(&json).unwrap(),
        current
    );
}

#[test]
fn structured_paste_keeps_paragraph_gaps_numbered_continuations_and_quoted_lists() {
    let html = concat!(
        "<p style=\"margin: 0px 0px 16px; margin-block: 0px 16px;\">Intro with <code>tag</code>.</p>",
        "<ol style=\"padding-inline-start: 28px;\">",
        "<li style=\"margin: 4px 0px;\"><strong><a href=\"https://example.com/1\">Item 1</a> summary</strong><br>First detail line.</li>",
        "<li style=\"margin: 4px 0px;\"><strong><a href=\"https://example.com/2\">Item 2</a> summary</strong><br>Second detail line.</li>",
        "</ol>",
        "<p style=\"margin: 0px 0px 16px; margin-block: 0px 16px;\">First follow-up paragraph.</p>",
        "<p style=\"margin: 0px 0px 16px; margin-block: 0px 16px;\">Second follow-up paragraph.</p>",
        "<p style=\"margin: 0px 0px 16px; margin-block: 0px 16px;\"><strong>Draft A:</strong></p>",
        "<blockquote style=\"margin: 0px;\">",
        "<p style=\"margin: 0px 0px 16px\">Quote intro A.</p>",
        "<ul style=\"padding-inline-start: 24px\">",
        "<li><strong>Point:</strong> details<ul><li>Sub A</li><li>Sub B</li></ul></li>",
        "<li><strong>End:</strong> summary</li>",
        "</ul>",
        "</blockquote>",
        "<p style=\"margin: 0px 0px 16px; margin-block: 0px 16px;\"><strong>Draft B:</strong></p>",
        "<blockquote style=\"margin: 0px;\">",
        "<p style=\"margin: 0px 0px 16px\">Quote intro B.</p>",
        "<ul style=\"padding-inline-start: 24px\"><li>Only item</li></ul>",
        "</blockquote>",
        "<p style=\"margin: 0px; margin-block: 0px 16px;\">Closing line.</p>",
    );
    let draft = pasted(html);
    assert_eq!(
        draft.text(),
        concat!(
            "Intro with tag.\n\n",
            "1. Item 1 summary\n",
            "First detail line.\n",
            "2. Item 2 summary\n",
            "Second detail line.\n",
            "First follow-up paragraph.\n\n",
            "Second follow-up paragraph.\n\n",
            "Draft A:\n\n",
            "Quote intro A.\n\n",
            "• Point: details\n",
            "◦ Sub A\n",
            "◦ Sub B\n",
            "• End: summary\n",
            "Draft B:\n\n",
            "Quote intro B.\n\n",
            "• Only item\n",
            "Closing line."
        )
    );
    let sent = draft.to_html();
    assert_eq!(
        sent,
        concat!(
            "<p>Intro with <code>tag</code>.</p><p>&nbsp;</p>",
            "<ol>",
            "<li><a href=\"https://example.com/1\"><b>Item 1</b></a><b> summary</b><br>First detail line.</li>",
            "<li><a href=\"https://example.com/2\"><b>Item 2</b></a><b> summary</b><br>Second detail line.</li>",
            "</ol>",
            "<p>First follow-up paragraph.</p><p>&nbsp;</p>",
            "<p>Second follow-up paragraph.</p><p>&nbsp;</p>",
            "<p><b>Draft A:</b></p><p>&nbsp;</p>",
            "<blockquote><p>Quote intro A.</p><p>&nbsp;</p><ul><li><b>Point:</b> details<ul><li>Sub A</li><li>Sub B</li></ul></li><li><b>End:</b> summary</li></ul></blockquote>",
            "<p><b>Draft B:</b></p><p>&nbsp;</p>",
            "<blockquote><p>Quote intro B.</p><p>&nbsp;</p><ul><li>Only item</li></ul></blockquote>",
            "<p>Closing line.</p>"
        )
    );
    assert_round_trip(&draft);
}

#[test]
fn backspace_or_enter_outdent_keeps_continuations_attached_and_shift_enter_breaks_empty_item() {
    let mut draft = Draft::from_lines(&[
        draft_line(LineKind::Numbered(0), "a"),
        draft_line(LineKind::Numbered(1), "b"),
        draft_line(
            LineKind::ListContinuation {
                ordered: true,
                depth: 1,
                quoted: false,
            },
            "more",
        ),
        draft_line(LineKind::Numbered(0), "c"),
    ]);
    let after_marker = draft.content_range(1).start;
    draft.backspace_at_start(after_marker).unwrap();
    assert_eq!(draft.text(), "1. a\n2. b\nmore\n3. c");
    assert_eq!(
        draft.lines(),
        [
            LineKind::Numbered(0),
            LineKind::Numbered(0),
            NUMBERED_CONTINUATION,
            LineKind::Numbered(0),
        ]
    );

    let mut empty_item = Draft::from_lines(&[
        draft_line(LineKind::Numbered(0), "a"),
        draft_line(LineKind::Numbered(1), ""),
        draft_line(
            LineKind::ListContinuation {
                ordered: true,
                depth: 1,
                quoted: false,
            },
            "more",
        ),
        draft_line(LineKind::Numbered(0), "c"),
    ]);
    let at_empty = empty_item.content_range(1).start;
    enter(&mut empty_item, at_empty, false).unwrap();
    assert_eq!(empty_item.text(), "1. a\n2. \nmore\n3. c");
    assert_eq!(empty_item.lines()[2], NUMBERED_CONTINUATION);

    let mut shift_empty = typed_draft("1. ");
    let end = shift_empty.text().len();
    enter(&mut shift_empty, end, true).unwrap();
    assert_eq!(
        shift_empty.lines(),
        [LineKind::Numbered(0), NUMBERED_CONTINUATION]
    );
}

#[test]
fn indented_list_continuation_closes_nested_children_by_raw_depth() {
    let mut draft = pasted("<ul><li>parent<ul><li>child</li></ul>after</li></ul>");
    let end = draft.text().len();
    assert!(draft.indent(0..end, false));
    assert_eq!(
        draft.to_html(),
        "<ul><li>parent<ul><li>child</li></ul>after</li></ul>"
    );
}

/// What Windows hands over for cells copied from Excel: the part between `StartFragment` and
/// `EndFragment`, which leaves the `<table>` tag out.
const EXCEL_FRAGMENT: &str = "\r\n <col width=64 style='width:48pt'>\r\n \
    <col width=88 style='mso-width-source:userset;mso-width-alt:3128;width:66pt'>\r\n \
    <tr height=20 style='height:15.0pt'>\r\n  \
    <td height=20 class=xl65 width=64 style='height:15.0pt;width:48pt'>Item</td>\r\n  \
    <td class=xl65 width=88 style='border-left:none;width:66pt'>Price</td>\r\n </tr>\r\n \
    <tr height=20 style='height:15.0pt'>\r\n  \
    <td height=20 style='height:15.0pt'>Laptop</td>\r\n  \
    <td align=right x:num=\"1234.5\">1 234,50</td>\r\n </tr>\r\n";

fn only_table(html: &str) -> Table {
    let draft = pasted(html);
    let tables: Vec<_> = (0..draft.lines().len())
        .filter_map(|line| draft.table(line))
        .collect();
    assert_eq!((tables.len(), draft.lines().len()), (1, 1), "{html}");
    tables[0].clone()
}

#[test]
fn cells_copied_from_excel_on_windows_paste_as_a_table() {
    let table = only_table(EXCEL_FRAGMENT);
    assert_eq!(table.rows, [["Item", "Price"], ["Laptop", "1 234,50"]]);
    assert!(!table.has_header());
}

#[test]
fn a_table_fragment_pastes_like_the_whole_table_wherever_it_starts() {
    let starts = [
        "<col width=64><col width=64>",
        "<colgroup><col span=2></colgroup>",
        "<colgroup><col span=2></colgroup><tbody>",
        "<thead><tr><th>H1</th><th>H2</th></tr></thead><tbody>",
        "<tbody>",
        "",
    ];
    let rows = [
        "<tr><td>a</td><td>b</td><td>c</td></tr>",
        "<tr><td>a</td></tr><tr><td>b</td></tr><tr><td>c</td></tr>",
        "<tr><td></td><td>&nbsp;</td></tr><tr><td>x</td><td></td></tr>",
        "<tr><td>a|b</td><td>| c |</td></tr><tr><td>---</td><td>\\|</td></tr>",
        "<tr><td>one<br style='mso-data-placement:same-cell;'>\r\n    two</td><td>x</td></tr>",
        "<tr><td><b>bold</b> <i>it</i></td><td><a href=\"https://example.com/a\">link</a></td></tr>",
        "<tr><td align=right>1,5</td><td align=right>-0,25</td></tr>",
        "<tr><td dir=RTL>שלום עולם</td><td>مرحبا</td></tr><tr><td>日本語</td><td>é😀</td></tr>",
        "<tr><td colspan=2>merged</td></tr><tr><td>a</td><td>b</td></tr>",
        "<tr><td><table><tr><td>inner</td></tr></table></td><td>x</td></tr>",
    ];
    let leads = [
        "",
        "\r\n ",
        "<!--StartFragment-->",
        " <!-- <table> --> \n<!---->\t",
    ];
    for start in starts {
        for row in rows {
            let whole = only_table(&format!("<table>{start}{row}</table>"));
            for lead in leads {
                let fragment = format!("{lead}{start}{row}<!--EndFragment-->");
                assert_eq!(only_table(&fragment), whole, "{fragment}");
            }
        }
    }
}

#[test]
fn bare_cells_paste_as_one_row() {
    for (html, cells) in [
        ("<td>a</td>\r\n  <td></td><td>c</td>", vec!["a", "", "c"]),
        ("<TD>a</TD><TD>b</TD>", vec!["a", "b"]),
        ("<td\nwidth=64>a</td><td>b</td>", vec!["a", "b"]),
    ] {
        assert_eq!(only_table(html).rows, [cells], "{html}");
    }
    let rows = only_table("<td>a</td><td>b</td></tr><tr><td>c</td><td>d</td>").rows;
    assert_eq!(rows, [["a", "b"], ["c", "d"]]);
}

#[test]
fn merged_cells_leave_the_other_cells_in_their_columns() {
    for (html, rows) in [
        (
            "<tr><td colspan=2>Q1</td><td colspan=2>Q2</td></tr>\
             <tr><td>a</td><td>b</td><td>c</td><td>d</td></tr>",
            vec![vec!["Q1", "", "Q2", ""], vec!["a", "b", "c", "d"]],
        ),
        (
            "<tr><td rowspan=2>Team</td><td>a</td></tr><tr><td>b</td></tr>\
             <tr><td>c</td><td>d</td></tr>",
            vec![vec!["Team", "a"], vec!["", "b"], vec!["c", "d"]],
        ),
        (
            "<tr><td>a</td><td rowspan=3 colspan=2>x</td><td>b</td></tr>\
             <tr><td>c</td><td>d</td></tr><tr><td>e</td><td>f</td></tr>",
            vec![vec!["a", "x", "b"], vec!["c", "", "d"], vec!["e", "", "f"]],
        ),
        (
            "<tr><td rowspan=2>a</td><td>b</td><td rowspan=2>c</td><td>d</td></tr>\
             <tr><td>e</td><td>f</td></tr>",
            vec![vec!["a", "b", "c", "d"], vec!["", "e", "", "f"]],
        ),
        (
            "<tbody><tr><td rowspan=0>a</td><td>b</td></tr><tr><td>c</td></tr><tr><td>d</td></tr></tbody>\
             <tbody><tr><td>e</td><td>f</td></tr></tbody>",
            vec![vec!["a", "b"], vec!["", "c"], vec!["", "d"], vec!["e", "f"]],
        ),
        (
            "<tr><td colspan=0 rowspan=x>a</td><td>b</td></tr><tr><td>c</td><td>d</td></tr>",
            vec![vec!["a", "b"], vec!["c", "d"]],
        ),
        (
            // No cell starts in the covered columns.
            "<tr><td colspan=6>L</td><td colspan=6>R</td></tr><tr><td colspan=6>l</td><td>r</td></tr>",
            vec![vec!["L", "R"], vec!["l", "r"]],
        ),
        (
            "<thead><tr><th rowspan=9>H</th><th>I</th></tr></thead>\
             <tbody><tr><td>a</td><td>b</td></tr></tbody>",
            vec![vec!["H", "I"], vec!["a", "b"]],
        ),
        (
            "<tr><td colspan=2>a</td><td>b</td></tr><tr><td>c</td><td>d</td><td>e</td></tr>\
             <tr height=0 style='display:none'><td width=64></td><td width=64></td><td></td></tr>",
            vec![vec!["a", "", "b"], vec!["c", "d", "e"]],
        ),
        (
            // The blank hidden row still counts for the cell merged over it.
            "<tr><td rowspan=3>A</td><td>1</td></tr><tr style='display:none'><td></td></tr>\
             <tr><td>3</td></tr><tr><td>B</td><td>4</td></tr>",
            vec![vec!["A", "1"], vec!["", "3"], vec!["B", "4"]],
        ),
        (
            "<tr style='display:none'><td>hidden by the user</td></tr><tr><td>a</td></tr>",
            vec![vec!["hidden by the user"], vec!["a"]],
        ),
    ] {
        assert_eq!(only_table(html).rows, rows, "{html}");
        assert_eq!(only_table(&format!("<table>{html}</table>")).rows, rows);
    }
}

#[test]
fn huge_merged_cells_add_a_limited_number_of_cells() {
    let row = "<tr><td colspan=60000 rowspan=60000>a</td><td>b</td></tr>";
    let table = only_table(&row.repeat(50));
    assert_eq!(table.rows.len(), 50);
    assert_eq!(table.rows[0].len(), 3);
    let full = format!("<tr>{}</tr>", "<td>x</td>".repeat(300));
    let wide = format!("{full}{}", row.repeat(5));
    assert_eq!(only_table(&wide).rows[1].len(), 300);
    let hostile = format!("{full}{}", row.repeat(50));
    assert!(Draft::from_pasted_html(&hostile).is_none());
}

#[test]
fn a_cell_of_a_table_fragment_keeps_its_lines_and_formats() {
    let table = only_table(
        "<tr><td>one<br style='mso-data-placement:same-cell;'>\r\n    two</td>\
         <td><b>bold</b> <a href=\"https://example.com/a\">link</a></td></tr>",
    );
    assert_eq!(table.cell(Cell::new(0, 0)), Some("one\ntwo"));
    let html = table.to_html();
    assert!(html.contains("<b>bold</b>"), "{html}");
    assert!(html.contains("href=\"https://example.com/a\""), "{html}");
}

#[test]
fn more_cells_than_the_composer_can_show_stay_plain_text() {
    let fragment = |rows: usize| {
        let row = |row| format!("<tr><td><b>{row}</b></td><td>value {row}</td></tr>");
        format!(
            "<col width=64 span=2>{}",
            (0..rows).map(row).collect::<String>()
        )
    };
    let table = only_table(&fragment(1000));
    assert_eq!(table.rows.len(), 1000);
    assert_eq!(table.rows[999], ["999", "value 999"]);
    let whole = |rows| format!("<p>Prices</p><table>{}</table>", fragment(rows));
    assert!(Draft::from_pasted_html(&whole(1000)).is_some());
    for too_large in [fragment(1001), whole(1001)] {
        assert!(Draft::from_pasted_html(&too_large).is_none());
    }
}

#[test]
fn one_copied_cell_pastes_as_text() {
    for html in ["<tr><td>one</td></tr>", "<td height=20>one</td>"] {
        assert!(Draft::from_pasted_html(html).is_none(), "{html}");
    }
    for html in [
        "<col width=64><tr><td><b>one</b></td></tr>",
        "<td><a href=\"https://example.com/a\">one</a></td>",
    ] {
        let draft = pasted(html);
        assert_eq!(
            (draft.text(), draft.lines()),
            ("one", &[LineKind::Text][..])
        );
    }
}

#[test]
fn whole_tables_of_other_spreadsheets_still_paste_as_one_table() {
    for html in [
        "<meta charset='utf-8'><google-sheets-html-origin><style type=\"text/css\"><!--td {border: 1px solid #ccc;}--></style><table xmlns=\"http://www.w3.org/1999/xhtml\" data-sheets-root=\"1\"><colgroup><col width=\"100\"/><col width=\"100\"/></colgroup><tbody><tr><td>a</td><td>b</td></tr></tbody></table>",
        "<!DOCTYPE html><html><head><meta name=\"generator\" content=\"LibreOffice 25.2 (Linux)\"/></head><body><table cellspacing=\"0\" border=\"0\"><colgroup span=\"2\" width=\"85\"></colgroup><tr><td height=\"17\" align=\"left\">a</td><td>b</td></tr></table></body></html>",
        "<html xmlns:x=\"urn:schemas-microsoft-com:office:excel\"><body><table><!--StartFragment--><col width=64><tr><td>a</td><td>b</td></tr><!--EndFragment--></table></body></html>",
    ] {
        assert_eq!(only_table(html).rows, [["a", "b"]], "{html}");
    }
}

#[test]
fn html_that_does_not_start_inside_a_table_gets_no_table() {
    for (html, text) in [
        ("<b>bold</b> and <i>it</i>", "bold and it"),
        ("<b>&lt;td&gt;</b>", "<td>"),
        ("a <b>b</b><td>c</td>", "a bc"),
        ("<!-- <tr><td> --><b>x</b>", "x"),
        ("<td-card><b>x</b></td-card>", "x"),
        ("<column><b>x</b></column>", "x"),
        ("<track><b>x</b>", "x"),
    ] {
        let draft = pasted(html);
        assert_eq!(draft.text(), text, "{html}");
        assert_eq!(draft.lines(), [LineKind::Text], "{html}");
    }
    for html in ["", "  ", "<", "<!-- <tr>", "a\tb\nc\td", "<!---->"] {
        assert!(Draft::from_pasted_html(html).is_none(), "{html}");
    }
}
