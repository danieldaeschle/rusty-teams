use serde_json::json;
use store::MessageRecord;
use teams_core::{Align, FontSize, Span, card_content_text, html_to_spans, message_spans};

fn text(value: &str) -> Span {
    Span::Text(value.to_owned())
}

#[test]
fn css_keywords_and_important_ignore_case() {
    assert_eq!(
        html_to_spans(
            "<b style='font-weight:Normal!important'>plain</b>\
            <span style='font-weight:Bold; font-style:Italic !IMPORTANT'>both</span>\
            <span style='text-decoration:Underline LINE-THROUGH!important'>two</span>"
        ),
        vec![
            text("plain"),
            Span::Bold(vec![Span::Italic(vec![text("both")])]),
            Span::Underline(vec![Span::Strike(vec![text("two")])]),
        ]
    );
}

#[test]
fn paragraphs_and_links_keep_inline_styles() {
    assert_eq!(
        html_to_spans(
            "<p style='font-size:x-large!important;color:#abc'>\
            <a style='font-weight:bold !Important' href='https://example.com'>label</a><br></p>"
        ),
        vec![Span::Sized(
            FontSize::Large,
            vec![Span::Colored {
                color: Some(0xaabbcc),
                background: None,
                children: vec![Span::Link {
                    url: "https://example.com".into(),
                    children: vec![Span::Bold(vec![text("label")])],
                }],
            }]
        )]
    );
}

#[test]
fn plain_paragraph() {
    assert_eq!(
        html_to_spans("<p>Hello world</p>"),
        vec![text("Hello world")]
    );
}

#[test]
fn paragraphs_are_separated_by_one_break() {
    assert_eq!(
        html_to_spans("<p>one</p>\n<p>two</p><p>three</p>"),
        vec![
            text("one"),
            Span::LineBreak,
            text("two"),
            Span::LineBreak,
            text("three")
        ]
    );
}

#[test]
fn inline_formatting_nests() {
    assert_eq!(
        html_to_spans("<p>a <b>bold <i>both</i></b> <em>it</em> <strong>s</strong></p>"),
        vec![
            text("a "),
            Span::Bold(vec![text("bold "), Span::Italic(vec![text("both")])]),
            text(" "),
            Span::Italic(vec![text("it")]),
            text(" "),
            Span::Bold(vec![text("s")]),
        ]
    );
}

#[test]
fn mention_uses_the_visible_name() {
    assert_eq!(
        html_to_spans(r#"<p><at id="0">Ada Example</at> please look</p>"#),
        vec![
            Span::Mention {
                name: "Ada Example".to_owned(),
                id: Some("0".to_owned())
            },
            text(" please look")
        ]
    );
}

#[test]
fn link_keeps_url_and_label() {
    assert_eq!(
        html_to_spans(r#"<a href="https://example.test/x?a=1&amp;b=2">docs</a>"#),
        vec![Span::Link {
            url: "https://example.test/x?a=1&b=2".to_owned(),
            children: vec![text("docs")],
        }]
    );
}

#[test]
fn anchor_without_href_is_plain_text() {
    assert_eq!(html_to_spans("<a>nothing</a>"), vec![text("nothing")]);
}

#[test]
fn inline_code_and_entities() {
    assert_eq!(
        html_to_spans("<p>run <code>a &lt; b</code> &amp; done</p>"),
        vec![
            text("run "),
            Span::Code("a < b".to_owned()),
            text(" & done")
        ]
    );
}

#[test]
fn codeblock_with_language_class() {
    assert_eq!(
        html_to_spans("<p>x</p><pre class=\"language-rust\">fn main() {\n    1 &lt; 2\n}\n</pre>"),
        vec![
            text("x"),
            Span::LineBreak,
            Span::CodeBlock {
                language: Some("rust".to_owned()),
                code: "fn main() {\n    1 < 2\n}".to_owned(),
            },
        ]
    );
}

#[test]
fn teams_codeblock_wrapper() {
    assert_eq!(
        html_to_spans(r#"<codeblock class="language-js"><pre>let a = 1;</pre></codeblock>"#),
        vec![Span::CodeBlock {
            language: Some("js".to_owned()),
            code: "let a = 1;".to_owned(),
        }]
    );
}

#[test]
fn pre_without_language() {
    assert_eq!(
        html_to_spans("<pre>a\n  b</pre>"),
        vec![Span::CodeBlock {
            language: None,
            code: "a\n  b".to_owned()
        }]
    );
}

#[test]
fn language_is_found_on_inner_code_element() {
    assert_eq!(
        html_to_spans(r#"<pre><code class="language-python">print(1)</code></pre>"#),
        vec![Span::CodeBlock {
            language: Some("python".to_owned()),
            code: "print(1)".to_owned(),
        }]
    );
}

#[test]
fn hosted_content_image() {
    let url = "https://graph.microsoft.com/v1.0/chats/19:x@thread.v2/messages/1/hostedContents/aGVsbG8/$value";
    assert_eq!(
        html_to_spans(&format!(
            r#"<p>look</p><p><img src="{url}" width="300" itemtype="http://schema.skype.com/AMSImage"></p>"#
        )),
        vec![
            text("look"),
            Span::LineBreak,
            Span::Image {
                hosted_content_url: url.to_owned()
            }
        ]
    );
}

#[test]
fn emoji_element_and_emoji_image_become_text() {
    assert_eq!(
        html_to_spans(
            r#"<p>hi <emoji id="smile" alt="😄" title="Smile"></emoji> and <img itemtype="http://schema.skype.com/Emoji" alt="👍" src="https://statics.example.test/e.png"></p>"#
        ),
        vec![text("hi 😄 and 👍")]
    );
}

#[test]
fn reply_quote() {
    let html = r#"<blockquote itemscope="" itemtype="http://schema.skype.com/Reply" itemid="170"><strong itemprop="mri">Bob Sample</strong><span itemprop="time">12:01</span><p itemprop="preview">original text</p></blockquote><p>my answer</p>"#;
    assert_eq!(
        html_to_spans(html),
        vec![
            Span::Quote {
                message_id: Some("170".into()),
                children: vec![
                    Span::Bold(vec![text("Bob Sample")]),
                    text("12:01"),
                    Span::LineBreak,
                    text("original text"),
                ]
            },
            Span::LineBreak,
            text("my answer"),
        ]
    );
}

#[test]
fn list_items() {
    assert_eq!(
        html_to_spans("<ul>\n<li>one</li>\n<li>two <b>b</b></li>\n</ul>"),
        vec![Span::List {
            ordered: false,
            start: 1,
            items: vec![
                vec![text("one")],
                vec![text("two "), Span::Bold(vec![text("b")])],
            ],
        }]
    );
}

#[test]
fn ordered_list_keeps_start_and_nesting() {
    assert_eq!(
        html_to_spans(r#"<ol start="9"><li>a<ul><li>b</li></ul></li><li>c</li></ol>"#),
        vec![Span::List {
            ordered: true,
            start: 9,
            items: vec![
                vec![
                    text("a"),
                    Span::LineBreak,
                    Span::List {
                        ordered: false,
                        start: 1,
                        items: vec![vec![text("b")]],
                    },
                ],
                vec![text("c")],
            ],
        }]
    );
}

#[test]
fn list_nested_directly_in_list_joins_the_previous_item() {
    let spans = html_to_spans("<ul><li>a</li><ul><li>b</li></ul></ul>");
    let [Span::List { items, .. }] = &spans[..] else {
        panic!("one list expected")
    };
    assert_eq!(items.len(), 1);
    assert!(matches!(items[0].last(), Some(Span::List { .. })));
}

#[test]
fn headings_keep_their_level_up_to_three() {
    assert_eq!(
        html_to_spans("<h2>Title</h2><h5>Small</h5>"),
        vec![
            Span::Heading {
                level: 2,
                children: vec![text("Title")]
            },
            Span::LineBreak,
            Span::Heading {
                level: 3,
                children: vec![text("Small")]
            },
        ]
    );
}

#[test]
fn strike_underline_and_rule() {
    assert_eq!(
        html_to_spans("<p><s>old</s> <u>new</u></p><hr>"),
        vec![
            Span::Strike(vec![text("old")]),
            text(" "),
            Span::Underline(vec![text("new")]),
            Span::LineBreak,
            Span::Rule,
        ]
    );
}

#[test]
fn table_rows_and_header() {
    assert_eq!(
        html_to_spans(
            "<table><thead><tr><th>Area</th><th>Owner</th></tr></thead><tbody><tr><td>Sync</td><td>Priya</td></tr></tbody></table>"
        ),
        vec![Span::Table {
            header_rows: 1,
            aligns: vec![],
            rows: vec![
                vec![vec![text("Area")], vec![text("Owner")]],
                vec![vec![text("Sync")], vec![text("Priya")]],
            ],
        }]
    );
}

#[test]
fn table_column_alignment_comes_from_the_first_row() {
    let spans = html_to_spans(
        r#"<table><thead><tr><th>a</th><th align="center">b</th><th style="text-align: right">c</th></tr></thead></table>"#,
    );
    let [Span::Table { aligns, .. }] = &spans[..] else {
        panic!("one table: {spans:?}");
    };
    assert_eq!(aligns, &[Align::Left, Align::Center, Align::Right]);
}

#[test]
fn a_task_checkbox_is_a_ballot_box() {
    assert_eq!(
        html_to_spans(
            r#"<ul><li><input type="checkbox" disabled="" checked="" /> done</li><li><input type="checkbox" disabled="" /> todo</li></ul>"#
        ),
        vec![Span::List {
            ordered: false,
            start: 1,
            items: vec![vec![text("\u{2611} done")], vec![text("\u{2610} todo")]],
        }]
    );
}

#[test]
fn table_without_header_cells_has_no_header() {
    let spans = html_to_spans("<table><tr><td>a</td></tr></table>");
    assert!(matches!(&spans[..], [Span::Table { header_rows: 0, .. }]));
}

#[test]
fn plain_blockquote_is_not_a_reply() {
    assert_eq!(
        html_to_spans("<blockquote>wise words</blockquote>"),
        vec![Span::BlockQuote(vec![text("wise words")])]
    );
}

#[test]
fn span_colors_are_parsed() {
    assert_eq!(
        html_to_spans(
            r#"<span style="color: #F00; background-color: rgb(255, 255, 0)">x</span><span>y</span><mark>z</mark>"#
        ),
        vec![
            Span::Colored {
                color: Some(0xff0000),
                background: Some(0xffff00),
                children: vec![text("x")],
            },
            text("y"),
            Span::Colored {
                color: None,
                background: Some(0xffff00),
                children: vec![text("z")],
            },
        ]
    );
}

#[test]
fn line_breaks() {
    assert_eq!(
        html_to_spans("<p>a<br>b</p>"),
        vec![text("a"), Span::LineBreak, text("b")]
    );
}

#[test]
fn attachment_markers_and_scripts_are_dropped() {
    assert_eq!(
        html_to_spans(r#"<p>file</p><attachment id="abc"></attachment><script>alert(1)</script>"#),
        vec![text("file")]
    );
}

#[test]
fn empty_and_system_bodies_yield_nothing() {
    assert!(html_to_spans("").is_empty());
    assert!(html_to_spans("<systemEventMessage/>").is_empty());
}

#[test]
fn whitespace_collapses() {
    assert_eq!(
        html_to_spans("<div>\n  a \n\t b  </div>"),
        vec![text("a b")]
    );
}

#[test]
fn card_text_lists_texts_and_facts_in_document_order() {
    let card = json!({
        "type": "AdaptiveCard",
        "body": [
            {"type": "TextBlock", "text": "Deploy finished"},
            {"type": "FactSet", "facts": [{"title": "Env", "value": "prod"}]},
            {"type": "TextBlock", "text": "   "}
        ]
    });
    assert_eq!(
        card_content_text(&card.to_string()).unwrap(),
        "Deploy finished\nEnv: prod"
    );
}

fn record_with(body_html: &str, attachments_json: &str) -> MessageRecord {
    MessageRecord {
        subject: None,
        conversation_id: "c".to_owned(),
        message_id: "m".to_owned(),
        reply_to_id: None,
        sender_id: None,
        sender_name: None,
        sender_application_id: None,
        links_json: "[]".to_owned(),
        created_at: chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
        edited_at: None,
        deleted: false,
        body_html: body_html.to_owned(),
        attachments_json: attachments_json.to_owned(),
        reactions_json: "[]".to_owned(),
        mentions_json: "[]".to_owned(),
        call_event_json: None,
        importance: Default::default(),
    }
}

#[test]
fn message_spans_leave_cards_to_the_card_renderer() {
    let card = json!({"body": [{"type": "TextBlock", "text": "Line one"}]}).to_string();
    let attachments = json!([
        {"content_type": "application/vnd.microsoft.card.adaptive", "name": null, "url": null, "text": "Line one", "content": card}
    ])
    .to_string();
    assert_eq!(
        message_spans(&record_with("<p>body</p>", &attachments)),
        vec![text("body")]
    );
    assert!(message_spans(&record_with("", &attachments)).is_empty());
}

#[test]
fn card_text_matches_the_golden_output() {
    #[derive(serde::Deserialize)]
    struct Golden {
        content: String,
        expected: Option<String>,
    }
    let goldens: Vec<Golden> =
        serde_json::from_str(include_str!("fixtures/card_golden.json")).unwrap();
    for golden in goldens {
        assert_eq!(
            teams_core::card_content_text(&golden.content),
            golden.expected,
            "{}",
            golden.content
        );
    }
}

#[test]
fn superscript_and_subscript() {
    assert_eq!(
        html_to_spans("<p>x<sup>2</sup> H<sub>2</sub>O</p>"),
        vec![
            text("x"),
            Span::Superscript(vec![text("2")]),
            text(" H"),
            Span::Subscript(vec![text("2")]),
            text("O"),
        ]
    );
}

#[test]
fn font_sizes_map_to_small_large_and_pixels() {
    let sized =
        |value: &str| html_to_spans(&format!("<span style=\"font-size:{value};\">t</span>"));
    assert_eq!(
        sized("xx-small"),
        vec![Span::Sized(FontSize::Small, vec![text("t")])]
    );
    assert_eq!(
        sized("x-large"),
        vec![Span::Sized(FontSize::Large, vec![text("t")])]
    );
    for (value, pixels) in [
        ("x-small", 10),
        ("small", 13),
        ("large", 18),
        ("xx-large", 32),
    ] {
        assert_eq!(
            sized(value),
            vec![Span::Sized(FontSize::Pixels(pixels), vec![text("t")])]
        );
    }
    assert_eq!(
        sized("12px"),
        vec![Span::Sized(FontSize::Pixels(12), vec![text("t")])]
    );
    assert_eq!(
        sized("0"),
        vec![Span::Sized(FontSize::Hidden, vec![text("t")])]
    );
    assert_eq!(
        sized("0px"),
        vec![Span::Sized(FontSize::Hidden, vec![text("t")])]
    );
    for value in ["inherit", "medium"] {
        assert_eq!(sized(value), vec![text("t")]);
    }
}

#[test]
fn sized_text_nests_with_bold_and_color() {
    assert_eq!(
        html_to_spans("<span style=\"font-size:x-large;color:#ff0000\"><b>big</b></span>"),
        vec![Span::Sized(
            FontSize::Large,
            vec![Span::Colored {
                color: Some(0xff0000),
                background: None,
                children: vec![Span::Bold(vec![text("big")])],
            }]
        )]
    );
}

#[test]
fn margin_left_paragraphs_become_indent_levels() {
    assert_eq!(
        html_to_spans(
            "<p style=\"margin-left:40px;\">a</p><div style=\"margin-left: 120px\">b</div>"
        ),
        vec![
            Span::Indent {
                level: 1,
                children: vec![text("a")],
            },
            Span::LineBreak,
            Span::Indent {
                level: 3,
                children: vec![text("b")],
            },
        ]
    );
    assert_eq!(
        html_to_spans("<p style=\"margin-left:10px\">a</p>"),
        vec![text("a")]
    );
}

#[test]
fn teams_code_blocks_keep_their_line_breaks() {
    assert_eq!(
        html_to_spans(
            "<pre class=\"language-plaintext skipProofing\" spellcheck=\"false\"><code>a<br>&nbsp; b</code></pre>"
        ),
        vec![Span::CodeBlock {
            language: None,
            code: "a\n\u{a0} b".to_owned(),
        }]
    );
}

#[test]
fn org_emoji_keep_their_image_and_name() {
    let source = "https://graph.microsoft.com/v1.0/chats/19:a@thread.v2/messages/1/hostedContents/aWQ9/$value";
    assert_eq!(
        html_to_spans(&format!(
            "<p>hi <customemoji id=\"MC13\" alt=\"crying_cat\" source=\"{source}\"></customemoji></p>"
        )),
        vec![
            text("hi "),
            Span::CustomEmoji {
                name: "crying_cat".to_owned(),
                url: source.to_owned(),
            },
        ]
    );
    assert_eq!(
        html_to_spans("<p><customemoji alt=\"crying_cat\"></customemoji></p>"),
        vec![text(":crying_cat:")]
    );
}

#[test]
fn the_teams_code_block_marker_adds_no_empty_line() {
    let spans = html_to_spans(
        "<p>before</p><p itemtype=\"http://schema.skype.com/CodeBlockEditor\" id=\"x_codeBlockEditor-1\">&nbsp;</p><pre class=\"language-py\" itemid=\"codeBlockEditor-1\"><code>x</code></pre>",
    );
    assert_eq!(
        spans,
        [
            Span::Text("before".into()),
            Span::LineBreak,
            Span::CodeBlock {
                language: Some("py".into()),
                code: "x".into()
            }
        ]
    );
}

#[test]
fn teams_auto_selected_code_keeps_its_language() {
    let spans = html_to_spans(
        "<pre class=\"language-python language-was-auto-selected\"><code><span class=\"hljs-keyword\">def</span> f</code></pre>",
    );
    assert!(
        matches!(&spans[..], [Span::CodeBlock { language: Some(language), .. }] if language == "python"),
        "{spans:?}"
    );
}
