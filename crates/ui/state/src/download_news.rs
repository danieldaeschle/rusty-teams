//! What a screen reader says about downloads: the first one that starts, one that is tried again,
//! and how they ended once none is running.

use std::path::{Path, PathBuf};

use app_base::downloads::DownloadKey;
use app_base::ui_locale::{tr, tr_with};
use app_ui_kit::spoken::{counted, joined};

#[derive(Default)]
pub struct DownloadNews {
    /// The same words are only said again under another number.
    pub number: u64,
    pub words: String,
    /// The downloads since none was running.
    run: Vec<Download>,
}

struct Download {
    key: DownloadKey,
    name: String,
    end: Option<Result<(), String>>,
}

impl DownloadNews {
    pub(crate) fn begin(&mut self, key: &DownloadKey, name: &str) {
        let is_retry = self.run.iter().any(|download| &download.key == key);
        let is_first = !self.is_running();
        if is_first || is_retry {
            self.say(joined([name.to_owned(), tr("base.download.saving")]));
        }
        self.run
            .retain(|download| !is_first && &download.key != key);
        self.run.push(Download {
            key: key.clone(),
            name: name.to_owned(),
            end: None,
        });
    }

    pub(crate) fn finish(&mut self, key: &DownloadKey, outcome: &Result<PathBuf, String>) {
        let is_ending = |download: &&mut Download| &download.key == key && download.end.is_none();
        let Some(download) = self.run.iter_mut().find(is_ending) else {
            return;
        };
        if let Some(name) = outcome.as_deref().ok().and_then(Path::file_name) {
            download.name = name.to_string_lossy().into_owned();
        }
        download.end = Some(outcome.as_ref().map(|_| ()).map_err(String::clone));
        if !self.is_running() {
            self.say(how_they_ended(&self.run));
        }
    }

    /// Text that stays would be said again when the window comes back.
    pub(crate) fn forget(&mut self, number: u64) {
        if self.number == number {
            self.words.clear();
        }
    }

    fn is_running(&self) -> bool {
        self.run.iter().any(|download| download.end.is_none())
    }

    fn say(&mut self, words: String) {
        self.number += 1;
        self.words = words;
    }
}

fn how_they_ended(run: &[Download]) -> String {
    match run {
        [only] => joined([only.name.clone(), outcome_words(only)]),
        several => outcome_counts(several),
    }
}

fn outcome_words(download: &Download) -> String {
    match &download.end {
        Some(Err(reason)) => tr_with("downloads.failed", &[("reason", reason.as_str())]),
        _ => tr("shared_tab.saved"),
    }
}

fn outcome_counts(run: &[Download]) -> String {
    let has_failed = |download: &&Download| matches!(download.end, Some(Err(_)));
    let failed = run.iter().filter(has_failed).count();
    let told = |key: &str, count: usize| match count {
        0 => String::new(),
        count => counted(&tr(key), count),
    };
    joined([
        tr("downloads.title"),
        told("shared_tab.saved", run.len() - failed),
        told("agents.run.failed", failed),
    ])
}

#[cfg(test)]
mod tests {
    use app_base::ui_locale::locale_test_lock;

    use super::*;

    fn key(name: &str) -> DownloadKey {
        DownloadKey::new("chat", name, "")
    }

    fn end(news: &mut DownloadNews, name: &str, outcome: Result<(), &str>) {
        let saved = outcome.map(|()| PathBuf::from("/tmp").join(name));
        news.finish(&key(name), &saved.map_err(str::to_owned));
    }

    /// Starts all files, ends them in this order and tells what is said at the end.
    fn said_after(files: &[(&str, Result<(), &str>)]) -> String {
        let mut news = DownloadNews::default();
        for (name, _) in files {
            news.begin(&key(name), name);
        }
        for (name, outcome) in files {
            assert_eq!(news.words, format!("{}, Saving", files[0].0));
            assert_eq!(news.number, 1);
            end(&mut news, name, *outcome);
        }
        assert_eq!(news.number, 2);
        news.words
    }

    #[test]
    fn one_file_is_named_and_several_are_counted() {
        let _english = locale_test_lock();
        for (files, words) in [
            (&[("a.pdf", Ok(()))][..], "a.pdf, Saved"),
            (
                &[("a.pdf", Err("HTTP 500"))],
                "a.pdf, Save failed: HTTP 500",
            ),
            (
                &[("a.pdf", Ok(())), ("b.pdf", Ok(()))],
                "Downloads, Saved: 2",
            ),
            (
                &[("a.pdf", Ok(())), ("b.pdf", Err("x")), ("c.pdf", Ok(()))],
                "Downloads, Saved: 2, Failed: 1",
            ),
            (
                &[("a.pdf", Err("x")), ("b.pdf", Err("x"))],
                "Downloads, Failed: 2",
            ),
        ] {
            assert_eq!(said_after(files), words);
        }
    }

    /// The next download starts a new count, and an end nobody waits for says nothing.
    #[test]
    fn each_run_is_counted_alone() {
        let _english = locale_test_lock();
        let mut news = DownloadNews::default();
        for number in [2, 4] {
            news.begin(&key("a.pdf"), "a.pdf");
            end(&mut news, "a.pdf", Err("offline"));
            assert_eq!(news.words, "a.pdf, Save failed: offline");
            assert_eq!(news.number, number);
        }
        end(&mut news, "a.pdf", Ok(()));
        assert_eq!(news.number, 4);
    }

    /// A retry while another file runs is said, and counts once with how it ended last.
    #[test]
    fn a_retry_replaces_the_failure() {
        let _english = locale_test_lock();
        let mut news = DownloadNews::default();
        news.begin(&key("a.pdf"), "a.pdf");
        news.begin(&key("b.pdf"), "b.pdf");
        end(&mut news, "a.pdf", Err("offline"));
        news.forget(1);
        assert_eq!(news.words, "");
        news.begin(&key("a.pdf"), "a.pdf");
        assert_eq!((news.number, news.words.as_str()), (2, "a.pdf, Saving"));
        end(&mut news, "b.pdf", Ok(()));
        end(&mut news, "a.pdf", Ok(()));
        assert_eq!(news.words, "Downloads, Saved: 2");
        news.forget(0);
        assert_ne!(news.words, "", "newer words stay");
        news.forget(news.number);
        assert_eq!(news.words, "");
    }
}
