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
        // It may end in the middle of a character.
        let line = String::from_utf8_lossy(line);
        match line.trim_end_matches(char::REPLACEMENT_CHARACTER) {
            "" => Vec::new(),
            line => self.feed(line),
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
}
