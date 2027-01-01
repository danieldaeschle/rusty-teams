//! The email address of a channel, from the channel menu.

use app_base::ui_locale::tr;
use gpui_kit::*;
use teams_core::{ChannelEmail, ChannelEmailProblem, ChannelEmailSenders};

use crate::app_state::AppState;

/// Why the address cannot be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelEmailFailure {
    Offline,
    Refused(ChannelEmailProblem),
}

impl ChannelEmailFailure {
    /// Title and text of the message.
    pub fn message(self) -> (String, String) {
        let (title, text) = match self {
            ChannelEmailFailure::Offline => ("failed", "offline"),
            ChannelEmailFailure::Refused(problem) => match problem {
                ChannelEmailProblem::NotReady => ("not_ready", "try_later"),
                ChannelEmailProblem::Forbidden => ("forbidden", "forbidden_help"),
                ChannelEmailProblem::AskEducator => ("ask_educator_title", "ask_educator"),
                ChannelEmailProblem::Unknown => ("failed", "try_later"),
            },
        };
        let of = |key: &str| tr(&format!("channel_email.{key}"));
        (of(title), of(text))
    }
}

/// As mail programs take a name with an address: "General - Platform <abc@teams.ms>".
pub fn named_address(channel: &str, team: &str, address: &str) -> String {
    let name =
        format!("{channel} - {team}").replace(['@', ';', ',', '"', '<', '>', '/', '(', ')'], "_");
    format!("{name} <{address}>")
}

impl AppState {
    pub fn channel_has_email(&self, channel_id: &str) -> bool {
        let locked = self.channel_access(channel_id).post_lock;
        let archived = matches!(
            locked,
            Some(store::ChannelLock::TeamArchived | store::ChannelLock::ChannelArchived)
        );
        !self.mode.read_only
            && (self.mode.demo || self.engine.is_some() && self.allow_channel_email)
            && !archived
            && self
                .team_of_channel(channel_id)
                .is_some_and(|team| team.mailbox)
    }

    pub fn can_change_channel_email(&self, channel_id: &str) -> bool {
        self.team_of_channel(channel_id)
            .is_some_and(|team| team.change_email)
    }

    fn team_of_channel(&self, channel_id: &str) -> Option<teams_core::TeamAbout> {
        teams_core::teams_about(&self.store).remove(&self.channel_team_id(channel_id)?)
    }

    pub fn load_channel_email(
        &self,
        channel_id: &str,
        cx: &App,
    ) -> Task<Result<ChannelEmail, ChannelEmailFailure>> {
        if self.mode.demo {
            return Task::ready(Ok(crate::demo::channel_email()));
        }
        let Some(engine) = self.engine.clone() else {
            return Task::ready(Err(ChannelEmailFailure::Offline));
        };
        let (channel_id, may_create) = (channel_id.to_owned(), !self.student);
        let log = self.diagnostics.clone();
        let read =
            crate::runtime::spawn(
                async move { engine.channel_email(&channel_id, may_create).await },
            );
        cx.background_spawn(async move {
            match read.await {
                Ok(Ok(answer)) => answer.map_err(ChannelEmailFailure::Refused),
                Ok(Err(error)) => {
                    log.record(format!("channel email: {error}"));
                    Err(match error.is_offline() {
                        true => ChannelEmailFailure::Offline,
                        false => ChannelEmailFailure::Refused(ChannelEmailProblem::Unknown),
                    })
                }
                Err(_) => Err(ChannelEmailFailure::Refused(ChannelEmailProblem::Unknown)),
            }
        })
    }

    pub fn copy_channel_email(&mut self, address: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(address));
        self.raise_notice(tr("channel_email.copied"), None, cx);
    }

    pub fn set_channel_email_senders(
        &mut self,
        channel_id: &str,
        senders: ChannelEmailSenders,
        domains: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(Some(engine)) = self.chat_action_engine(cx) else {
            return;
        };
        let channel_id = channel_id.to_owned();
        self.run_channel_action(
            tr("state.team.change_failed"),
            async move {
                engine
                    .set_channel_email_senders(&channel_id, senders, &domains)
                    .await
            },
            |_, _| {},
            None,
            cx,
        );
    }

    pub fn remove_channel_email(&mut self, channel_id: &str, cx: &mut Context<Self>) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let removed = tr("channel_email.removed");
        let Some(engine) = engine else {
            self.raise_notice(removed, None, cx);
            return;
        };
        let channel_id = channel_id.to_owned();
        self.run_channel_action(
            tr("state.team.change_failed"),
            async move { engine.remove_channel_email(&channel_id).await },
            |_, _| {},
            Some(removed),
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::named_address;

    #[test]
    fn the_name_of_an_address_keeps_no_character_that_ends_it() {
        assert_eq!(
            named_address("Q&A (new)", "R/D, \"Labs\"", "abc@emea.teams.ms"),
            "Q&A _new_ - R_D_ _Labs_ <abc@emea.teams.ms>"
        );
    }
}
