//! Asking the owner of a recording for access to it.

use app_ui_kit::spoken::read_text;
use chatsvc::{Occurrence, Recap};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::v_flex;
use gpui_kit::*;

use super::ConversationView;
use super::recap::MeetingKey;
use crate::i18n::{tr, tr_with};
use crate::notice::short_error;
use crate::recap::RecordingAccess;
use crate::runtime;
use crate::theme;

const DIALOG_WIDTH: f32 = 440.;
/// Teams: `maxLength` of the message.
const MESSAGE_LIMIT: usize = 500;
const MIN_ROWS: usize = 3;
const MAX_ROWS: usize = 8;

impl ConversationView {
    pub(super) fn open_access_request(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(occurrence), Some(meeting)) = (self.selected_occurrence(), self.shown_meeting())
        else {
            return;
        };
        let owner = self.owner_name(&occurrence, cx);
        let message = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(MIN_ROWS, MAX_ROWS)
                .placeholder(tr("recap.request_access_message"))
        });
        let view = cx.weak_entity();
        window.open_dialog(cx, move |dialog: Dialog, _, _| {
            let (view, message) = (view.clone(), message.clone());
            let asked = (meeting.clone(), occurrence.clone());
            let cancel = Button::new("recap-access-cancel")
                .label(tr("common.cancel"))
                .on_click(|_, window, cx| window.close_dialog(cx));
            let written = message.clone();
            let send = Button::new("recap-access-send")
                .label(tr("recap.send_request"))
                .primary()
                .on_click(move |_, window, cx| {
                    let text = message_text(&written.read(cx).value());
                    let asked = asked.clone();
                    view.update(cx, |this, cx| this.request_access(asked, text, cx))
                        .ok();
                    window.close_dialog(cx);
                });
            let help = owner.as_ref().map(|owner| {
                let help = tr_with("recap.access_help", &[("name", owner)]);
                read_text("recap-access-help", help)
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
            });
            dialog
                .title(tr("recap.request_access"))
                .w(px(DIALOG_WIDTH))
                .child(
                    v_flex()
                        .gap(px(12.))
                        .children(help)
                        .child(Textarea::new(&message)),
                )
                .footer(DialogFooter::new().child(cancel).child(send))
        });
    }

    fn owner_name(&self, occurrence: &Occurrence, cx: &App) -> Option<String> {
        let owner = occurrence.organizer_id.as_deref()?;
        let chat = self
            .app
            .read(cx)
            .store
            .chat(&self.conversation_id()?)
            .ok()??;
        chat.members
            .into_iter()
            .find(|member| member.user_id.as_deref() == Some(owner))
            .map(|member| member.display_name)
    }

    fn request_access(
        &mut self,
        (meeting, occurrence): (MeetingKey, Occurrence),
        text: String,
        cx: &mut Context<Self>,
    ) {
        let state = self.app.read(cx);
        if state.mode.demo {
            return self.finish_access_request(&meeting, cx);
        }
        let Some(engine) = state.engine.clone() else {
            return;
        };
        let receiver = runtime::spawn(async move {
            Recap::new(engine.remote().session())
                .request_access(&occurrence, &text)
                .await
        });
        cx.spawn(async move |this, cx| {
            let failure = match receiver.await {
                Ok(Ok(())) => None,
                Ok(Err(error)) => Some(short_error(&error)),
                Err(error) => Some(short_error(&error)),
            };
            this.update(cx, |this, cx| match failure {
                Some(reason) => {
                    let reason = [("reason", reason.as_str())];
                    this.notice = Some(tr_with("recap.request_not_sent", &reason));
                    cx.notify();
                }
                None => this.finish_access_request(&meeting, cx),
            })
            .ok();
        })
        .detach();
    }

    /// The page can show another meeting by now, or have loaded the recording after all.
    fn finish_access_request(&mut self, meeting: &MeetingKey, cx: &mut Context<Self>) {
        let waits_for_access = self.recap.details.ready().is_none();
        if waits_for_access && self.shows_meeting(meeting) {
            self.recap.access = RecordingAccess::Requested;
            cx.notify();
        }
    }
}

/// What the owner reads: Teams sends its own sentence when nothing was written.
fn message_text(written: &str) -> String {
    let written = written.trim();
    if written.is_empty() {
        return tr("recap.request_access_message");
    }
    written.chars().take(MESSAGE_LIMIT).collect()
}

#[cfg(test)]
mod tests {
    use super::{MESSAGE_LIMIT, message_text};

    #[test]
    fn an_empty_access_request_carries_the_sentence_of_teams() {
        let _locale = app_base::ui_locale::locale_test_lock();
        assert_eq!(message_text("  \n"), "I'd like access, please");
        assert_eq!(
            message_text(" Hi\nThe minutes, please "),
            "Hi\nThe minutes, please"
        );
        assert_eq!(message_text(&"a".repeat(600)).len(), MESSAGE_LIMIT);
    }
}
