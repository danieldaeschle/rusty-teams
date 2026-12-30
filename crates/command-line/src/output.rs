use std::io::Write as _;

use chrono::{DateTime, Local};
use serde_json::{Value, json};

use crate::failure::Failure;

const INCOMPLETE: &str = "newer messages can be missing, Teams did not answer: list again";

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    /// For people. It can change at any time.
    Text,
    /// One object, a list as {"items": [...], "next_cursor": ...}.
    Json,
    /// One object per line, written as it arrives.
    Jsonl,
}

/// The line of one item in `text`.
pub type Line = fn(&Value) -> String;

pub struct Printer {
    format: Format,
    held: Vec<Value>,
}

impl Printer {
    pub fn new(format: Format) -> Self {
        Printer {
            format,
            held: Vec::new(),
        }
    }

    pub fn items(&mut self, items: Vec<Value>, line: Line) -> Result<(), Failure> {
        let mut output = std::io::stdout().lock();
        match self.format {
            Format::Json => self.held.extend(items),
            Format::Jsonl => {
                for item in items {
                    writeln!(output, "{item}")?;
                }
            }
            Format::Text => {
                for item in items {
                    writeln!(output, "{}", line(&item))?;
                }
            }
        }
        output.flush()?;
        Ok(())
    }

    /// Ends a list. In `text` and `jsonl` the place to go on from is a hint beside the data.
    pub fn end(&mut self, next_cursor: Option<String>) -> Result<(), Failure> {
        match self.format {
            Format::Json => {
                let items = std::mem::take(&mut self.held);
                let mut list = json!({"items": items, "next_cursor": next_cursor});
                if crate::offline::answered() {
                    list["offline"] = json!(true);
                }
                if crate::client::incomplete() {
                    list["incomplete"] = json!(true);
                }
                writeln!(std::io::stdout(), "{list}")?;
            }
            Format::Text | Format::Jsonl => {
                if let Some(cursor) = next_cursor {
                    eprintln!("more with --cursor {cursor}, or everything with --all");
                }
                if crate::client::incomplete() {
                    eprintln!("{INCOMPLETE}");
                }
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    /// Ends a list that failed on the way. Other formats have written their items already.
    pub fn end_early(&mut self, next_cursor: Option<String>) -> Result<(), Failure> {
        if self.format == Format::Json && !self.held.is_empty() {
            return self.end(next_cursor);
        }
        if crate::client::incomplete() {
            eprintln!("{INCOMPLETE}");
        }
        Ok(())
    }

    pub fn single(&mut self, item: &Value, text: impl Fn(&Value) -> String) -> Result<(), Failure> {
        let shown = match self.format {
            Format::Text => text(item),
            Format::Json | Format::Jsonl => item.to_string(),
        };
        writeln!(std::io::stdout(), "{shown}")?;
        Ok(())
    }
}

/// A text of Teams must not move the cursor or colour the terminal, and stays on its line.
pub fn plain(text: &str) -> String {
    text.chars()
        .map(|character| match character {
            '\n' | '\t' => ' ',
            character => character,
        })
        .filter(|character| !character.is_control())
        .collect()
}

pub fn text_of(item: &Value, field: &str) -> String {
    match &item[field] {
        Value::Null => String::new(),
        Value::String(text) => plain(text),
        other => other.to_string(),
    }
}

/// A moment as the clock on the wall shows it.
pub fn moment(item: &Value, field: &str) -> String {
    item[field]
        .as_str()
        .and_then(|time| DateTime::parse_from_rfc3339(time).ok())
        .map_or_else(
            || format!("{:16}", "-"),
            |time| {
                time.with_timezone(&Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            },
        )
}

/// `name: value` for everything that has a value, one per line.
pub fn fields(item: &Value) -> String {
    let Some(fields) = item.as_object() else {
        return item.to_string();
    };
    fields
        .iter()
        .filter(|(_, value)| !value.is_null())
        .map(|(name, _)| format!("{name}: {}", text_of(item, name)))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{fields, plain};

    #[test]
    fn text_from_a_message_cannot_steer_the_terminal() {
        assert_eq!(plain("a\u{1b}[31mred\nnext\u{7}"), "a[31mred next");
    }

    #[test]
    fn fields_without_a_value_are_left_out() {
        let shown = fields(&json!({"id": "19:x", "team": null, "unread": true}));
        assert_eq!(shown, "id: 19:x\nunread: true");
    }
}
