//! Loop components as Graph exports them to HTML.

use std::sync::LazyLock;

use regex::Regex;

use crate::spans::{Span, html_to_spans};

static STYLES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\sstyle="[^"]*""#).expect("a fixed pattern"));

/// What the component says. Its styles are for a white page of their own (dark text, grey table
/// heads), so they are left out.
pub fn loop_component_spans(html: &str) -> Vec<Span> {
    html_to_spans(&STYLES.replace_all(html, ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    // The shape of a real export, with made-up text.
    const EXPORT: &str = r##"<html><meta name="Generator" content="x"><body><div style="margin: 25px 80px; color: #242424;"><div lang="en-US" dir="ltr"><h1 style="margin-top: 24px;" id="a"><span>Agenda</span></h1><ul style="margin-top: 0px;"><li style="list-style-type: none"><input type="checkbox" disabled="true"><label><span>Book a room</span></label></input></li></ul><div data-docparser-context="paragraph"><span></span><table style="border-collapse: collapse;" dir="ltr"><thead><tr><td style="background-color: #F5F5F5;"><div><span>Task</span></div></td><td style="background-color: #F5F5F5;"><div><span>Who</span></div></td></tr></thead><tbody><tr><td><div><span>Update the runbook</span></div></td><td><div><a href="mailto:priya@example.com" style="color: #242424;">Priya Nair</a></div></td></tr></tbody></table></div></div></div></body></html>"##;

    #[test]
    fn an_export_keeps_its_structure_and_loses_its_colours() {
        let spans = loop_component_spans(EXPORT);
        let shown = format!("{spans:?}");
        assert!(!shown.contains("Colored"), "{shown}");
        assert!(
            matches!(spans.first(), Some(Span::Heading { .. })),
            "{shown}"
        );
        assert!(
            shown.contains("\u{2610} ") && shown.contains("Book a room"),
            "{shown}"
        );
        let table = spans
            .iter()
            .find_map(|span| match span {
                Span::Table { rows, .. } => Some(rows),
                _ => None,
            })
            .expect("the table");
        assert_eq!((table.len(), table[0].len()), (2, 2));
        assert!(format!("{table:?}").contains("Priya Nair"));
    }
}
