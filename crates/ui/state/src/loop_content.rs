//! The content of Loop components in messages, read-only. Graph turns the component into HTML.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::Context;
use teams_core::{FileCard, FileKind, loop_component_spans};

use crate::app_state::{AppEvent, AppState};
use crate::data::Directory;
use crate::render::{Block, layout_message_blocks};
use crate::runtime;

/// People edit a component after it was sent, so a shown one is read again now and then.
const READ_AGAIN: Duration = Duration::from_secs(2 * 60);
const RETRY_AFTER: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
pub struct LoopContents(HashMap<String, LoopEntry>);

struct LoopEntry {
    ask_again: Instant,
    blocks: Option<Rc<Vec<Block>>>,
}

impl LoopContents {
    pub fn get(&self, url: &str) -> Option<Rc<Vec<Block>>> {
        self.0.get(url)?.blocks.clone()
    }

    fn wants(&self, url: &str, now: Instant) -> bool {
        self.0.get(url).is_none_or(|entry| now >= entry.ask_again)
    }

    fn asked(&mut self, url: &str, now: Instant) {
        let entry = self.0.entry(url.to_owned()).or_insert(LoopEntry {
            ask_again: now,
            blocks: None,
        });
        entry.ask_again = now + RETRY_AFTER;
    }

    /// Whether what is shown changed. A failed read keeps what was there.
    fn arrived(&mut self, url: &str, html: &str, now: Instant) -> bool {
        let blocks = layout_message_blocks(&loop_component_spans(html));
        let Some(entry) = self.0.get_mut(url) else {
            return false;
        };
        entry.ask_again = now + READ_AGAIN;
        let blocks = (!blocks.is_empty()).then(|| Rc::new(blocks));
        if entry.blocks == blocks {
            return false;
        }
        entry.blocks = blocks;
        true
    }
}

impl Directory {
    /// The Loop components among `files` whose content has to be read.
    pub fn loops_to_read<'a>(
        &'a self,
        files: &'a [FileCard],
    ) -> impl Iterator<Item = &'a FileCard> + 'a {
        let now = Instant::now();
        files.iter().filter(move |file| {
            file.kind == FileKind::Loop && self.loops.wants(&file.open_url, now)
        })
    }
}

impl AppState {
    pub fn read_loops(&mut self, urls: Vec<String>, cx: &mut Context<Self>) {
        let now = Instant::now();
        for url in urls {
            if !self.directory.loops.wants(&url, now) {
                continue;
            }
            self.directory.loops.asked(&url, now);
            if self.mode.demo {
                self.loop_arrived(&url, crate::demo::LOOP_HTML, cx);
                continue;
            }
            let Some(engine) = self.engine.clone() else {
                continue;
            };
            let asked = url.clone();
            let log = self.diagnostics.clone();
            let reading = runtime::spawn(async move { engine.file_as_html(&asked).await });
            cx.spawn(async move |this, cx| {
                match reading.await {
                    Ok(Ok(html)) => {
                        this.update(cx, |state, cx| state.loop_arrived(&url, &html, cx))
                            .ok();
                    }
                    // Without access the card stays a link, as before.
                    Ok(Err(error)) => {
                        let error = error.to_string();
                        // The rest is the address of the file.
                        let reason = error.split(" (http").next().unwrap_or_default();
                        log.record_debug(format!("loop component not read: {reason}"));
                    }
                    Err(_) => {}
                }
            })
            .detach();
        }
    }

    pub fn loop_arrived(&mut self, url: &str, html: &str, cx: &mut Context<Self>) {
        if self.directory.loops.arrived(url, html, Instant::now()) {
            cx.emit(AppEvent::Images(vec![url.to_owned()]));
            self.changed(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_component_is_read_again_later_and_a_failure_keeps_what_was_there() {
        let mut loops = LoopContents::default();
        let start = Instant::now();
        let url = "https://example.com/plan.loop";
        assert!(loops.wants(url, start));
        loops.asked(url, start);
        assert!(!loops.wants(url, start + READ_AGAIN));

        assert!(loops.arrived(url, "<p>Plan</p>", start));
        assert!(!loops.arrived(url, "<p>Plan</p>", start));
        assert!(!loops.wants(url, start));
        let later = start + READ_AGAIN;
        assert!(loops.wants(url, later));

        loops.asked(url, later);
        assert!(!loops.wants(url, later + READ_AGAIN));
        assert!(loops.get(url).is_some());
        assert!(loops.arrived(url, "<p>New plan</p>", later));
    }

    #[test]
    fn an_empty_component_shows_nothing() {
        let mut loops = LoopContents::default();
        let now = Instant::now();
        loops.asked("a", now);
        assert!(!loops.arrived("a", "<html><body></body></html>", now));
        assert!(loops.get("a").is_none());
        assert!(!loops.arrived("never asked", "<p>x</p>", now));
    }
}
