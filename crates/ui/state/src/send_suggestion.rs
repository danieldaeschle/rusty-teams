//! When the other person of a chat starts to work, to offer that time for a message.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use gpui_kit::Context;
use teams_core::{SendSuggestion, SendSuggestionAnswer};

use crate::app_state::AppState;
use crate::runtime;

const HOURS_KEPT: Duration = Duration::from_secs(24 * 3600);
const RETRY_AFTER: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
pub struct SendSuggestions {
    no_licence: bool,
    chats: HashMap<String, Asked>,
}

struct Asked {
    at: Instant,
    /// `None` until Teams answered.
    answer: Option<Option<SendSuggestion>>,
}

impl Asked {
    fn is_fresh(&self) -> bool {
        let kept = if self.answer.is_some() {
            HOURS_KEPT
        } else {
            RETRY_AFTER
        };
        self.at.elapsed() < kept
    }
}

impl SendSuggestions {
    pub fn keep(&mut self, chat_id: &str, answer: SendSuggestionAnswer) {
        let suggestion = match answer {
            SendSuggestionAnswer::NoLicence => {
                self.no_licence = true;
                None
            }
            SendSuggestionAnswer::NoHours => None,
            SendSuggestionAnswer::Known(suggestion) => Some(suggestion),
        };
        let asked = Asked {
            at: Instant::now(),
            answer: Some(suggestion),
        };
        self.chats.insert(chat_id.to_owned(), asked);
    }

    fn needs(&self, chat_id: &str) -> bool {
        !self.no_licence && !self.chats.get(chat_id).is_some_and(Asked::is_fresh)
    }

    fn known_mut(&mut self, chat_id: &str) -> Option<&mut SendSuggestion> {
        self.chats.get_mut(chat_id)?.answer.as_mut()?.as_mut()
    }
}

impl AppState {
    /// The start of the other person's working hours, while they do not work.
    pub fn suggested_send_time(&self, chat_id: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        if !self.account_chat_settings().send_suggestions {
            return None;
        }
        let known = self.send_suggestions.chats.get(chat_id)?;
        known.answer.as_ref()?.as_ref()?.time(now)
    }

    pub fn ask_send_suggestion(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        if !self.send_suggestions.needs(chat_id) || !self.account_chat_settings().send_suggestions {
            return;
        }
        let Some(partner) = self.one_on_one_partner(chat_id) else {
            return;
        };
        if self.mode.demo {
            if let Some(suggestion) = crate::demo::send_suggestion() {
                let answer = SendSuggestionAnswer::Known(suggestion);
                self.send_suggestions.keep(chat_id, answer);
                cx.notify();
            }
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let asked = Asked {
            at: Instant::now(),
            answer: None,
        };
        self.send_suggestions
            .chats
            .insert(chat_id.to_owned(), asked);
        let chat_id = chat_id.to_owned();
        let chat = chat_id.clone();
        let read =
            runtime::spawn(async move { engine.send_suggestion(&chat, &partner.user_id).await });
        cx.spawn(async move |this, cx| {
            let Ok(answer) = read.await else {
                return;
            };
            this.update(cx, |state, cx| match answer {
                Ok(answer) => {
                    state.send_suggestions.keep(&chat_id, answer);
                    cx.notify();
                }
                Err(error) => state
                    .diagnostics
                    .record_debug(format!("no suggested send time: {error}")),
            })
            .ok();
        })
        .detach();
    }

    /// The user chose another time: as in Teams nothing is suggested until the suggested one.
    pub fn quiet_send_suggestion(
        &mut self,
        chat_id: &str,
        until: DateTime<Utc>,
        cx: &mut Context<Self>,
    ) {
        if let Some(suggestion) = self.send_suggestions.known_mut(chat_id) {
            suggestion.quiet_until = Some(until);
            cx.notify();
        }
        let Some(engine) = self.engine.clone().filter(|_| !self.mode.read_only) else {
            return;
        };
        let chat_id = chat_id.to_owned();
        let write =
            runtime::spawn(async move { engine.quiet_send_suggestion(&chat_id, until).await });
        cx.spawn(async move |this, cx| {
            if let Ok(Err(error)) = write.await {
                this.update(cx, |state, _| {
                    state
                        .diagnostics
                        .record_debug(format!("suggested send time not put away: {error}"))
                })
                .ok();
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{Asked, HOURS_KEPT, SendSuggestions};
    use teams_core::SendSuggestionAnswer::{NoHours, NoLicence};

    #[test]
    fn a_chat_is_asked_once_and_nobody_without_a_licence() {
        let mut suggestions = SendSuggestions::default();
        assert!(suggestions.needs("a"));
        suggestions.keep("a", NoHours);
        assert!(!suggestions.needs("a"));
        assert!(suggestions.needs("b"));
        suggestions.keep("a", NoLicence);
        assert!(!suggestions.needs("b"));
    }

    #[test]
    fn an_unanswered_question_is_asked_again_before_known_hours_are() {
        let Some(at) = std::time::Instant::now().checked_sub(HOURS_KEPT / 2) else {
            return;
        };
        assert!(
            Asked {
                at,
                answer: Some(None)
            }
            .is_fresh()
        );
        assert!(!Asked { at, answer: None }.is_fresh());
    }
}
