//! Edits that Teams has not taken. They hold what the user wrote, so they outlive the view that
//! sent them, until they are sent or cancelled.

use crate::app_state::{AppState, selection_for_or_store};
use crate::outgoing::Outgoing;

struct FailedEdit {
    /// Names the request that is under way with it, or the one box it is open in.
    number: u64,
    sending: bool,
    conversation_id: String,
    thread_root: Option<String>,
    message_id: String,
    scheduled: bool,
    outgoing: Outgoing,
}

#[derive(Default)]
pub struct FailedEdits {
    edits: Vec<FailedEdit>,
    last_number: u64,
}

impl FailedEdits {
    /// Keeps an edit in place of an earlier one of the same message, and returns its number.
    pub fn keep(
        &mut self,
        conversation_id: &str,
        thread_root: Option<String>,
        outgoing: Outgoing,
        sending: bool,
    ) -> Option<u64> {
        let edit = outgoing.edit.as_ref()?;
        let (message_id, scheduled) = (edit.message_id.clone(), edit.scheduled.is_some());
        self.edits.retain(|edit| {
            edit.conversation_id != conversation_id || edit.message_id != message_id
        });
        self.last_number += 1;
        self.edits.push(FailedEdit {
            number: self.last_number,
            sending,
            conversation_id: conversation_id.to_owned(),
            thread_root,
            message_id,
            scheduled,
            outgoing,
        });
        Some(self.last_number)
    }

    /// The edit was sent or given up, or it waits from now on.
    pub fn settle(&mut self, number: u64, waits: bool) {
        self.edits.retain(|edit| waits || edit.number != number);
        if let Some(edit) = self.edits.iter_mut().find(|edit| edit.number == number) {
            edit.sending = false;
        }
    }

    /// False once the edit was sent or given up, or is open in another box.
    pub fn is_current(&self, number: u64) -> bool {
        self.edits.iter().any(|edit| edit.number == number)
    }

    pub fn change(&mut self, number: u64, outgoing: Outgoing) {
        if let Some(edit) = self.edits.iter_mut().find(|edit| edit.number == number) {
            edit.outgoing = outgoing;
        }
    }

    pub fn scheduled(&self, draft_id: &str) -> Option<&Outgoing> {
        (self.edits.iter())
            .find(|edit| edit.scheduled && !edit.sending && edit.message_id == draft_id)
            .map(|edit| &edit.outgoing)
    }

    /// Whether an edit refers to the file, which must stay in Teams then.
    pub fn holds_file(&self, item_id: &str) -> bool {
        (self.edits.iter())
            .flat_map(|edit| &edit.outgoing.files)
            .filter_map(|file| file.uploaded.as_ref())
            .any(|file| file.item_id == item_id)
    }

    pub(crate) fn rekey(&mut self, old_id: &str, new_id: &str) {
        for edit in &mut self.edits {
            if edit.conversation_id == old_id {
                edit.conversation_id = new_id.to_owned();
            }
        }
    }
}

impl AppState {
    /// Whether a restart would lose a text that the user can still get back to.
    pub fn holds_failed_text(&self) -> bool {
        self.failed_edits.edits.iter().any(|edit| {
            self.waits(edit)
                && selection_for_or_store(&self.sidebar, &self.store, &edit.conversation_id)
                    .is_some()
        })
    }

    /// The edit of `message_id`, or the last one of a sent message written in this place, for the
    /// box that asks. A box that had it before no longer changes it.
    pub fn take_up_failed_edit(
        &mut self,
        conversation_id: &str,
        thread_root: Option<&str>,
        message_id: Option<&str>,
    ) -> Option<(u64, Outgoing)> {
        let index = self.failed_edits.edits.iter().rposition(|edit| {
            edit.conversation_id == conversation_id
                && match message_id {
                    Some(id) => edit.message_id == id,
                    None => !edit.scheduled && edit.thread_root.as_deref() == thread_root,
                }
                && self.waits(edit)
        })?;
        let failed = &mut self.failed_edits;
        failed.last_number += 1;
        let edit = &mut failed.edits[index];
        edit.number = failed.last_number;
        Some((edit.number, edit.outgoing.clone()))
    }

    /// An edit ends with its message. One of a sent message without any content cannot be sent.
    fn waits(&self, edit: &FailedEdit) -> bool {
        let id = &edit.message_id;
        if edit.sending {
            return false;
        }
        if edit.scheduled {
            return self.scheduled.iter().any(|draft| draft.id == *id);
        }
        let stored = (self.store).messages_by_id(&edit.conversation_id, std::slice::from_ref(id));
        let deleted = stored.is_ok_and(|found| found.get(id).is_some_and(|found| found.deleted));
        let outgoing = &edit.outgoing;
        let keeps_files = (outgoing.edit.as_ref()).is_some_and(|edit| edit.kept.keeps_files());
        !deleted && (keeps_files || !outgoing.draft.is_blank() || outgoing.has_attachments())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::Mode;
    use crate::outgoing::EditPreview;

    fn edit(text: &str) -> Outgoing {
        let mut outgoing = Outgoing::from_markdown(text);
        outgoing.edit = Some(EditPreview {
            message_id: "m1".into(),
            excerpt: String::new(),
            scheduled: None,
            post: false,
            kept: Default::default(),
        });
        outgoing
    }

    fn state() -> AppState {
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        AppState::new(store, Mode::default())
    }

    fn take_up(state: &mut AppState, chat: &str, root: Option<&str>) -> Option<(u64, String)> {
        let (number, outgoing) = state.take_up_failed_edit(chat, root, None)?;
        Some((number, outgoing.text()))
    }

    #[test]
    fn only_the_last_edit_of_a_message_comes_back() {
        for newer_fails_first in [false, true] {
            let mut state = state();
            let first = (state.failed_edits).keep("chat", None, edit("first"), true);
            let second = (state.failed_edits).keep("chat", None, edit("second"), true);
            let mut answers = [first.unwrap(), second.unwrap()];
            if newer_fails_first {
                answers.reverse();
            }
            for number in answers {
                state.failed_edits.settle(number, true);
            }
            let (_, text) = take_up(&mut state, "chat", None).unwrap();
            assert_eq!(text, "second");
        }
    }

    #[test]
    fn an_edit_comes_back_in_its_own_place_to_one_box_also_under_a_new_chat_id() {
        let mut state = state();
        let root = Some("root".to_owned());
        let sent = (state.failed_edits).keep("old", root, edit("words"), true);
        state.failed_edits.rekey("old", "new");
        state.failed_edits.settle(sent.unwrap(), true);
        assert_eq!(take_up(&mut state, "old", Some("root")), None);
        assert_eq!(take_up(&mut state, "new", None), None);
        let (first_box, _) = take_up(&mut state, "new", Some("root")).unwrap();
        take_up(&mut state, "new", Some("root")).unwrap();
        state.failed_edits.change(first_box, edit("stale"));
        state.failed_edits.settle(first_box, false);
        let (_, text) = take_up(&mut state, "new", Some("root")).unwrap();
        assert_eq!(text, "words");
    }

    #[test]
    fn an_edit_without_text_waits_only_when_the_message_keeps_a_file() {
        for keeps_file in [false, true] {
            let (mut state, mut edit) = (state(), edit(""));
            edit.edit.as_mut().unwrap().kept.files = keeps_file;
            (state.failed_edits).keep("chat", None, edit, false);
            assert_eq!(take_up(&mut state, "chat", None).is_some(), keeps_file);
        }
    }
}
