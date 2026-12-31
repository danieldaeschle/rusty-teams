//! What a screen reader hears of a formatted text: the numbers of its lists and the cells of its
//! tables too.

use app_base::ui_locale::tr_with;

use super::blocks::Block;
use crate::spoken::joined;

pub fn blocks_words(blocks: &[Block]) -> String {
    lines(blocks.iter().map(block_words), "\n")
}

fn block_words(block: &Block) -> String {
    match block {
        Block::Paragraph(inline) | Block::Heading { inline, .. } => inline.spoken_text(),
        Block::Code { code, .. } | Block::CodeLine { code } => code.clone(),
        Block::Quote(children) | Block::Indent { children, .. } => blocks_words(children),
        Block::Reply { children, .. } => quoted_message(children),
        Block::List {
            ordered,
            start,
            items,
        } => {
            let items = items.iter().zip(*start..).map(|(item, number)| {
                let words = blocks_words(item);
                if *ordered {
                    format!("{number}. {words}")
                } else {
                    words
                }
            });
            lines(items, "\n")
        }
        Block::Table { rows, .. } => {
            let rows = rows
                .iter()
                .map(|row| lines(row.iter().map(|cell| cell.inline.spoken_text()), ", "));
            lines(rows, "\n")
        }
        Block::Rule | Block::Image { .. } => String::new(),
    }
}

/// Teams puts the author of the quoted message in bold on its first line.
fn quoted_message(children: &[Block]) -> String {
    let words = blocks_words(children);
    if !starts_bold(children) {
        return words;
    }
    let (author, message) = words.split_once('\n').unwrap_or((&words, ""));
    let intro = tr_with("composer.render.replying_to", &[("name", author)]);
    joined([intro, message.to_owned()])
}

fn starts_bold(blocks: &[Block]) -> bool {
    let Some(Block::Paragraph(first_line)) = blocks.first() else {
        return false;
    };
    let name = first_line.segments.first();
    name.is_some_and(|segment| segment.style.bold)
}

fn lines(lines: impl Iterator<Item = String>, between: &str) -> String {
    let lines: Vec<String> = lines
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect();
    lines.join(between)
}
