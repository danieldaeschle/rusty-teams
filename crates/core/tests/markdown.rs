use serde::Deserialize;
use teams_core::{card_markdown_to_html, markdown_to_html};

#[derive(Deserialize)]
struct Golden {
    input: String,
    expected: String,
}

#[test]
fn matches_the_teams_chat_html() {
    let goldens: Vec<Golden> =
        serde_json::from_str(include_str!("fixtures/markdown_golden.json")).unwrap();
    assert!(goldens.len() > 15);
    for golden in goldens {
        assert_eq!(
            markdown_to_html(&golden.input),
            golden.expected,
            "input: {:?}",
            golden.input
        );
    }
}

#[test]
fn list_lines_become_a_list() {
    assert_eq!(
        markdown_to_html("- one\n- **two**"),
        "<ul><li>one</li><li><b>two</b></li></ul>"
    );
}

#[test]
fn list_between_text_has_no_stray_breaks() {
    assert_eq!(
        markdown_to_html("intro\n- a\n- b\noutro"),
        "intro<ul><li>a</li><li>b</li></ul>outro"
    );
}

#[test]
fn separate_lists_stay_separate() {
    assert_eq!(
        markdown_to_html("- a\ntext\n- b"),
        "<ul><li>a</li></ul>text<ul><li>b</li></ul>"
    );
}

#[test]
fn list_marker_needs_a_space_and_line_start() {
    assert_eq!(markdown_to_html("-a\nx - y"), "-a<br>x - y");
}

#[test]
fn list_items_escape_html() {
    assert_eq!(markdown_to_html("- <b>"), "<ul><li>&lt;b&gt;</li></ul>");
}

#[test]
fn list_lines_inside_a_fence_stay_code() {
    assert_eq!(markdown_to_html("```\n- a\n```"), "<pre>- a</pre>");
}

#[test]
fn a_fence_that_nothing_closes_runs_to_the_end() {
    assert_eq!(
        card_markdown_to_html("log:\n```\n  *a*\n\n- b\n"),
        "log:<br><pre>  *a*\n\n- b</pre>"
    );
    assert_eq!(
        card_markdown_to_html("```\na\n```\nb\n```py\nc"),
        "<pre>a</pre><br>b<br><pre>c</pre>"
    );
    assert_eq!(markdown_to_html("see ``` here\nnow"), "see ``` here<br>now");
}

#[test]
fn card_markdown_adds_italic_and_mentions_to_the_message_dialect() {
    assert_eq!(
        card_markdown_to_html("_soft_ and *slanted* and **bold**"),
        "<i>soft</i> and <i>slanted</i> and <b>bold</b>"
    );
    assert_eq!(
        card_markdown_to_html("hi <at>Ada & Co</at> <x>"),
        "hi <at>Ada &amp; Co</at> &lt;x&gt;"
    );
    assert_eq!(
        markdown_to_html("_soft_ <at>Ada</at>"),
        "_soft_ &lt;at&gt;Ada&lt;/at&gt;"
    );
}

#[test]
fn card_markdown_keeps_snake_case_and_urls() {
    assert_eq!(
        card_markdown_to_html("my_var_name https://a.example/_x_/ [l](https://a.example/_y_)"),
        "my_var_name https://a.example/_x_/ <a href=\"https://a.example/_y_\">l</a>"
    );
}

#[test]
fn markdown_links_keep_balanced_parentheses_in_the_destination() {
    let url = "https://example.com/Product_Support_(2nd_level)/Ticket/912";
    let markdown = format!("See [{url}]({url}).");
    let expected = format!(r#"See <a href="{url}">{url}</a>."#);
    assert_eq!(markdown_to_html(&markdown), expected);
    assert_eq!(card_markdown_to_html(&markdown), expected);

    assert_eq!(
        card_markdown_to_html("[docs](https://example.com/a_(b(c))/_path_/?x=1&y=2) and _more_"),
        r#"<a href="https://example.com/a_(b(c))/_path_/?x=1&amp;y=2">docs</a> and <i>more</i>"#
    );
    let incomplete = "[docs](https://example.com/a_(b)/next";
    assert_eq!(markdown_to_html(incomplete), incomplete);
}

#[test]
fn adjacent_links_are_found_after_brackets_inside_a_destination() {
    let markdown = "[one](https://one.example/[x)[two](https://two.example)";
    let expected =
        r#"<a href="https://one.example/[x">one</a><a href="https://two.example">two</a>"#;
    assert_eq!(markdown_to_html(markdown), expected);
    assert_eq!(card_markdown_to_html(markdown), expected);
}

#[test]
fn repeated_incomplete_destinations_stay_literal() {
    let unfinished = "[link](https://example.com/a_(b)".repeat(4_000);
    assert_eq!(markdown_to_html(&unfinished), unfinished);
    assert_eq!(card_markdown_to_html(&unfinished), unfinished);
}
