mod claude;
mod copilot;
mod text;

use std::time::Duration;

use crate::profile::OutputFormat;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunEvent {
    Step(String),
    Text(String),
    Final(String),
    SessionId(String),
    Failed(String),
    ApiRetry {
        message: String,
        retry_in: Option<Duration>,
    },
}

#[derive(Debug)]
pub struct OutputParser {
    format: OutputFormat,
    last_text: Option<String>,
    all_output: String,
    text_whole: bool,
}

impl OutputParser {
    pub fn new(format: OutputFormat) -> Self {
        Self {
            format,
            last_text: None,
            all_output: String::new(),
            text_whole: false,
        }
    }

    /// For the chat panel: plain output is the answer as it is written, so its lines are
    /// [`RunEvent::Text`] in full. Elsewhere they are steps, cut to a status line.
    pub(crate) fn with_whole_text(mut self) -> Self {
        self.text_whole = true;
        self
    }

    /// The start of a line whose end will not be read any more: only plain output means something
    /// without it.
    pub(crate) fn feed_unfinished(&mut self, line: &[u8]) -> Vec<RunEvent> {
        if !self.text_whole || self.format != OutputFormat::Text {
            return Vec::new();
        }
        // It may end in the middle of a character, which is at most four bytes long.
        let cut = (line.len().saturating_sub(3)..line.len()).find(|start| {
            std::str::from_utf8(&line[*start..])
                .is_err_and(|error| error.valid_up_to() == 0 && error.error_len().is_none())
        });
        match &line[..cut.unwrap_or(line.len())] {
            [] => Vec::new(),
            line => self.feed(&String::from_utf8_lossy(line)),
        }
    }

    pub fn feed(&mut self, line: &str) -> Vec<RunEvent> {
        match self.format {
            OutputFormat::ClaudeStreamJson => claude::parse_line(line),
            OutputFormat::CopilotJsonl => copilot::parse_line(line, &mut self.last_text),
            OutputFormat::Acp => Vec::new(),
            OutputFormat::Text => text::parse_line(line, &mut self.all_output, self.text_whole),
        }
    }

    pub fn finish(&mut self) -> Vec<RunEvent> {
        match self.format {
            OutputFormat::Text => text::finish(&self.all_output),
            OutputFormat::ClaudeStreamJson | OutputFormat::CopilotJsonl | OutputFormat::Acp => {
                Vec::new()
            }
        }
    }
}

pub fn parse_line(format: OutputFormat, line: &str) -> Vec<RunEvent> {
    OutputParser::new(format).feed(line)
}

pub(crate) fn truncate(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((byte_index, _)) => format!("{}...", &text[..byte_index]),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_respects_char_boundaries() {
        assert_eq!(truncate("abc", 3), "abc");
        assert_eq!(truncate("abcd", 3), "abc...");
        assert_eq!(truncate("äöüß", 2), "äö...");
    }

    #[test]
    fn only_the_half_of_a_character_at_the_end_of_a_cut_line_goes() {
        let kept = |line: &[u8]| {
            let mut parser = OutputParser::new(OutputFormat::Text).with_whole_text();
            match parser.feed_unfinished(line).as_slice() {
                [] => String::new(),
                [RunEvent::Text(text)] => text.trim_end().to_owned(),
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(kept("value\u{fffd}".as_bytes()), "value\u{fffd}");
        for character in ["ä", "€", "🙂"] {
            let whole = format!("value{character}");
            assert_eq!(kept(whole.as_bytes()), whole);
            for missing in 1..character.len() {
                let cut = &whole.as_bytes()[..whole.len() - missing];
                assert_eq!(kept(cut), "value", "{character} without {missing}");
            }
        }
        assert_eq!(kept(b"\xf0\x9f"), "");
        // A byte that belongs to no character is shown as one that is not valid.
        assert_eq!(kept(b"value\xff"), "value\u{fffd}");
    }
}
