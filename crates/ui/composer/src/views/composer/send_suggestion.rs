//! "Send a message when their work hours start": a time for the message, offered above the box.

use app_ui_kit::spoken::SpokenControl as _;
use chrono::{DateTime, Local, Utc};
use gpui_kit::component::h_flex;
use gpui_kit::*;

use super::Composer;
use crate::format::{WeekdayWidth, clock_label, weekday_name};
use crate::i18n::tr_with;
use crate::theme;

/// Teams web: `suggestedScheduleMessageDeliveryConfigs.minMessageDraftCharCount`.
const MIN_MESSAGE_CHARS: usize = 17;
const BUTTON_HEIGHT: f32 = 28.;
pub const SEND_SUGGESTION_TAG: &str = "composer/send-suggestion";

fn has_min_message_chars(outgoing: &crate::outgoing::Outgoing) -> bool {
    outgoing.draft.text().chars().count() >= MIN_MESSAGE_CHARS
}

/// The time that the button shows, and what takes the button away when it is reached.
#[derive(Default)]
pub(super) struct DrawnSuggestion {
    at: Option<DateTime<Local>>,
    _until: Option<Task<()>>,
}

impl Composer {
    /// The answer of Teams can arrive after the last key press.
    pub(super) fn follow_send_suggestion(&self, cx: &mut Context<Self>) {
        if self.suggested_send_time(cx) != self.drawn_suggestion.at {
            cx.notify();
        }
    }

    fn accept_send_suggestion(
        &mut self,
        at: DateTime<Local>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.suggested_send_time(cx) == Some(at) {
            self.schedule_at(at, window, cx);
        } else {
            cx.notify();
        }
    }

    fn keep_drawn_suggestion(&mut self, at: Option<DateTime<Local>>, cx: &mut Context<Self>) {
        if self.drawn_suggestion.at == at {
            return;
        }
        let until = at.map(|at| {
            let wait = (at - Local::now()).to_std().unwrap_or_default();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                this.update(cx, |_, cx| cx.notify()).ok();
            })
        });
        self.drawn_suggestion = DrawnSuggestion { at, _until: until };
    }

    pub(super) fn ask_send_suggestion(&self, cx: &mut Context<Self>) {
        let Some(chat_id) = self.conversation_id.clone().filter(|_| !self.is_empty(cx)) else {
            return;
        };
        let app = self.app.clone();
        cx.defer(move |cx| app.update(cx, |state, cx| state.ask_send_suggestion(&chat_id, cx)));
    }

    pub(super) fn suggested_send_time(&self, cx: &App) -> Option<DateTime<Local>> {
        let chat_id = self.conversation_id.as_deref()?;
        let at = self
            .app
            .read(cx)
            .suggested_send_time(chat_id, Utc::now())?
            .with_timezone(&Local);
        if self.scheduling.is_some()
            || self.importance != store::MessageImportance::Normal
            || self.schedule_blocker(cx).is_some()
        {
            return None;
        }
        let outgoing = self.compose(cx);
        let long_enough = has_min_message_chars(&outgoing);
        (long_enough || !outgoing.files.is_empty()).then_some(at)
    }

    /// The message goes out at another time than the suggested one.
    pub(super) fn put_suggestion_away(
        &self,
        suggested: Option<DateTime<Local>>,
        cx: &mut Context<Self>,
    ) {
        let (Some(until), Some(chat_id)) = (suggested, self.conversation_id.clone()) else {
            return;
        };
        self.app.update(cx, |state, cx| {
            state.quiet_send_suggestion(&chat_id, until.with_timezone(&Utc), cx)
        });
    }

    pub(super) fn render_send_suggestion(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        let suggested = self.suggested_send_time(cx);
        self.keep_drawn_suggestion(suggested, cx);
        let at = suggested?;
        let day = weekday_name(chrono::Datelike::weekday(&at), WeekdayWidth::Full);
        let label = tr_with(
            "composer.schedule.suggestion",
            &[("day", &day), ("time", &clock_label(&at))],
        );
        Some(
            h_flex().w_full().justify_end().mb(px(8.)).child(
                div()
                    .id("composer-send-suggestion")
                    .button_named(label.clone())
                    .debug_selector(|| SEND_SUGGESTION_TAG.into())
                    .min_h(px(BUTTON_HEIGHT))
                    .max_w_full()
                    .px(px(12.))
                    .py(px(4.))
                    .rounded(px(8.))
                    .bg(theme::surface_raised())
                    .text_size(theme::text_small())
                    .text_color(theme::accent_text())
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::popup_hover()))
                    .on_press(cx.listener(move |this, _, window, cx| {
                        this.accept_send_suggestion(at, window, cx);
                    }))
                    .child(label),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{MIN_MESSAGE_CHARS, has_min_message_chars};
    use crate::outgoing::Outgoing;

    #[test]
    fn suggestion_threshold_counts_draft_characters_not_html() {
        let outgoing = |text: &str| Outgoing::from_markdown(text);
        let ten = outgoing("1234567890");
        assert_eq!(ten.text(), "1234567890");
        assert_eq!(ten.html(), "<p>1234567890</p>");
        assert_eq!(ten.html().chars().count(), MIN_MESSAGE_CHARS);
        assert!(!has_min_message_chars(&ten));
        assert!(!has_min_message_chars(&outgoing("1234567890123456")));
        assert!(has_min_message_chars(&outgoing("12345678901234567")));

        let mut draft = teams_core::Draft::plain("1234567890123456");
        draft.toggle(0..draft.text().len(), teams_core::MarkKind::Bold);
        let formatted = Outgoing {
            draft,
            ..Outgoing::from_markdown("")
        };
        assert!(formatted.html().contains("<b>"));
        assert!(!has_min_message_chars(&formatted));
    }
}
