pub mod errors;

use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::Duration;

use gpui_kit::*;

use crate::app_state::AppState;

const NOTICE_DURATION: Duration = Duration::from_secs(6);
const MAX_REASON_CHARS: usize = 140;
/// A whole error can be a page of HTML from a proxy.
const MAX_COPIED_CHARS: usize = 4000;
const KEPT_ERRORS: usize = 16;

/// Short texts of the last errors with the whole ones. Through the app an error goes as its short
/// text, often inside a sentence, so the whole one is found again by it.
static LAST_ERRORS: Mutex<VecDeque<(String, String)>> = Mutex::new(VecDeque::new());

fn keep_error(short: &str, whole: &str) {
    if short.trim().is_empty() {
        return;
    }
    let mut errors = LAST_ERRORS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    errors.retain(|(known, _)| known != short);
    errors.push_front((
        short.to_owned(),
        whole.chars().take(MAX_COPIED_CHARS).collect(),
    ));
    errors.truncate(KEPT_ERRORS);
}

/// What "Copy" on a failed notice puts on the clipboard: the notice and the whole error. `None` for
/// a notice that reports no error.
pub fn error_details(notice: &str) -> Option<String> {
    let errors = LAST_ERRORS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let (_, whole) = errors
        .iter()
        .filter(|(short, _)| notice.contains(short.as_str()))
        .max_by_key(|(short, _)| short.len())?;
    Some(if notice.contains(whole.as_str()) {
        notice.to_owned()
    } else {
        format!("{notice}\n{whole}")
    })
}

type NoticeCallback = Rc<dyn Fn(&mut AppState, &mut Context<AppState>)>;

#[derive(Clone)]
pub struct NoticeAction {
    pub label: String,
    pub run: NoticeCallback,
}

impl NoticeAction {
    pub fn new(label: &str, run: impl Fn(&mut AppState, &mut Context<AppState>) + 'static) -> Self {
        NoticeAction {
            label: label.to_owned(),
            run: Rc::new(run),
        }
    }
}

#[derive(Clone)]
pub struct Notice {
    pub id: u64,
    pub text: String,
    pub action: Option<NoticeAction>,
    /// Comes back after a short notice that took its place.
    lasting: bool,
}

/// The error text for a toast or a status line: typed errors of the crates without i18n are
/// described in the UI language, anything else uses its `Display` text.
pub fn short_error<E: std::fmt::Display + 'static>(error: &E) -> String {
    let whole = error.to_string();
    let short: String = errors::describe_known(error)
        .unwrap_or_else(|| whole.clone())
        .chars()
        .take(MAX_REASON_CHARS)
        .collect();
    keep_error(&short, &whole);
    short
}

pub fn truncated(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let kept: String = text.chars().take(limit).collect();
    format!("{}...", kept.trim_end())
}

impl AppState {
    pub fn raise_notice(
        &mut self,
        text: String,
        action: Option<NoticeAction>,
        cx: &mut Context<Self>,
    ) {
        if let Some(lasting) = self.notice.take_if(|notice| notice.lasting) {
            self.waiting_notice = Some(lasting);
        }
        self.show_notice(NOTICE_DURATION, false, text, action, cx);
    }

    /// For a notice whose action exists nowhere else: the user needs time to see it, and other
    /// notices only cover it. A new one takes the place of the last.
    pub fn raise_lasting_notice(
        &mut self,
        duration: Duration,
        text: String,
        action: NoticeAction,
        cx: &mut Context<Self>,
    ) {
        self.waiting_notice = None;
        self.show_notice(duration, true, text, Some(action), cx);
    }

    fn show_notice(
        &mut self,
        duration: Duration,
        lasting: bool,
        text: String,
        action: Option<NoticeAction>,
        cx: &mut Context<Self>,
    ) {
        self.notice_count += 1;
        let id = self.notice_count;
        self.notice = Some(Notice {
            id,
            text,
            action,
            lasting,
        });
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            this.update(cx, |state, cx| {
                state.waiting_notice.take_if(|notice| notice.id == id);
                if state.notice.as_ref().is_some_and(|notice| notice.id == id) {
                    state.dismiss_notice(cx);
                }
            })
            .ok();
        })
        .detach();
        cx.emit(crate::app_state::AppEvent::Status);
        cx.notify();
    }

    pub fn dismiss_notice(&mut self, cx: &mut Context<Self>) {
        if self.notice.take().is_some() {
            self.notice = self.waiting_notice.take();
            cx.emit(crate::app_state::AppEvent::Status);
            cx.notify();
        }
    }

    pub fn run_notice_action(&mut self, cx: &mut Context<Self>) {
        let Some(notice) = self.notice.take() else {
            return;
        };
        self.notice = self.waiting_notice.take();
        cx.emit(crate::app_state::AppEvent::Status);
        cx.notify();
        if let Some(action) = notice.action {
            (action.run)(self, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use gpui_kit::{AppContext as _, TestAppContext};

    use super::{NOTICE_DURATION, NoticeAction, error_details, short_error, truncated};
    use crate::app_state::{AppState, Mode};

    #[gpui_kit::test]
    fn a_lasting_notice_comes_back_after_a_short_one(cx: &mut TestAppContext) {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let shown = |cx: &mut TestAppContext| {
            app.read_with(cx, |state, _| {
                state.notice.as_ref().map(|notice| notice.text.clone())
            })
        };
        let raise = |cx: &mut TestAppContext| {
            app.update(cx, |state, cx| {
                let action = NoticeAction::new("Open", |_, _| {});
                state.raise_lasting_notice(Duration::from_secs(60), "draft".into(), action, cx);
            })
        };
        raise(cx);
        app.update(cx, |state, cx| {
            state.raise_notice("copied".into(), None, cx);
            state.raise_notice("copied again".into(), None, cx);
        });
        assert_eq!(shown(cx).as_deref(), Some("copied again"));
        cx.executor().advance_clock(NOTICE_DURATION);
        cx.run_until_parked();
        assert_eq!(shown(cx).as_deref(), Some("draft"));

        app.update(cx, |state, cx| state.dismiss_notice(cx));
        assert_eq!(shown(cx), None);

        raise(cx);
        cx.executor().advance_clock(Duration::from_secs(58));
        app.update(cx, |state, cx| state.raise_notice("late".into(), None, cx));
        cx.executor().advance_clock(NOTICE_DURATION);
        cx.run_until_parked();
        assert_eq!(shown(cx), None, "its time ran out behind the other one");
    }

    #[test]
    fn short_titles_pass_through() {
        assert_eq!(truncated("Planning", 40), "Planning");
    }

    #[test]
    fn long_titles_are_cut_at_the_limit() {
        let title = "x".repeat(60);
        assert_eq!(truncated(&title, 40), format!("{}...", "x".repeat(40)));
    }

    #[test]
    fn the_whole_error_is_found_again_by_the_sentence_it_is_in() {
        let whole = format!("HTTP 404 for conversation 17: {}", "z".repeat(300));
        let notice = format!("Could not refresh: {}", short_error(&whole));
        assert!(!notice.contains(&whole));
        let copied = error_details(&notice).unwrap();
        assert!(copied.starts_with(&notice) && copied.ends_with(&whole));

        let short = short_error(&"HTTP 412 for conversation 18".to_owned());
        let notice = format!("Could not send: {short}");
        assert_eq!(error_details(&notice), Some(notice));
        assert_eq!(error_details("Link copied"), None);
    }

    #[test]
    fn errors_are_capped() {
        assert_eq!(short_error(&"y".repeat(500)).chars().count(), 140);
    }
}
