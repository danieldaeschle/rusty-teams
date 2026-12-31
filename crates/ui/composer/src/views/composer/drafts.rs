use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::component::input::InputContent;
use gpui_kit::*;
use store::{AttachmentImage, DraftRecord, Store};
use teams_core::Draft;

use super::super::attachment_tray::AttachmentTray;
use super::schedule::{ScheduledContent, scheduled_content};
use super::{Composer, Outgoing};
use crate::app_state::selection_for_or_store;
use crate::local_previews::{draft_preview, load_local_previews};
use crate::stored_outgoing::{decode, encode, encode_payload, inline_images};

const DRAFT_SAVE_DELAY: Duration = Duration::from_millis(500);

pub(super) type ImageFingerprint = (String, Vec<(String, usize, Option<u32>, Option<u32>)>);

fn fingerprint(conversation_id: &str, images: &[AttachmentImage]) -> ImageFingerprint {
    let images = images
        .iter()
        .map(|image| {
            (
                image.name.clone(),
                image.bytes.len(),
                image.width,
                image.height,
            )
        })
        .collect();
    (conversation_id.to_owned(), images)
}

/// The payload and the ids of the pictures, or `None` for an empty composer.
pub(super) type DraftContent = Option<(String, Vec<u64>)>;

/// A link card arrives or is closed without a save, so it says nothing about a newer draft.
fn content_without_card(draft: Option<Outgoing>) -> DraftContent {
    let draft = Outgoing {
        link_preview: None,
        ..draft?
    };
    let pictures = inline_images(&draft).map(|inline| inline.image.id());
    Some((encode_payload(&draft)?, pictures.collect()))
}

const THREAD_MARK: &str = ";messageid=";

/// Each thread of a channel has a draft of its own.
pub(super) fn stored_draft_key(conversation_id: &str, thread_root: Option<&str>) -> String {
    match thread_root {
        Some(root) => format!("{conversation_id}{THREAD_MARK}{root}"),
        None => conversation_id.to_owned(),
    }
}

enum DraftWrite {
    Text(DraftRecord),
    Full(DraftRecord),
    Delete(String),
}

impl DraftWrite {
    fn saved_at(&self) -> Option<i64> {
        match self {
            DraftWrite::Text(record) | DraftWrite::Full(record) => {
                Some(record.updated_at.timestamp_millis())
            }
            DraftWrite::Delete(_) => None,
        }
    }

    fn apply(&self, store: &Store) -> bool {
        match self {
            Self::Text(record) => store.save_draft_text(record).is_ok(),
            Self::Full(record) => store.save_draft(record).is_ok(),
            Self::Delete(conversation_id) => store.delete_draft(conversation_id).is_ok(),
        }
    }
}

/// A write is skipped once a newer one has landed, so a late background save never
/// revives a sent draft or overwrites a newer one.
#[derive(Default)]
pub(super) struct DraftWrites {
    issued: u64,
    landed: Arc<Mutex<u64>>,
}

impl DraftWrites {
    fn next(&mut self) -> u64 {
        self.issued += 1;
        self.issued
    }

    fn apply(
        landed: &Mutex<u64>,
        sequence: u64,
        write: &DraftWrite,
        store: &Store,
    ) -> Option<bool> {
        let mut landed = landed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *landed >= sequence {
            return None;
        }
        *landed = sequence;
        Some(write.apply(store))
    }

    fn latest(landed: &Mutex<u64>, sequence: u64) -> bool {
        *landed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            == sequence
    }
}

impl Composer {
    pub fn schedule_draft_save(&mut self, cx: &mut Context<Self>) {
        self.draft_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DRAFT_SAVE_DELAY).await;
            let Ok(Some((write, fingerprint, content, store, landed, sequence))) =
                this.update(cx, |composer, cx| {
                    let (write, fingerprint) = composer.pending_draft_write(cx)?;
                    composer.synced_draft = None;
                    let saved_at = write.saved_at();
                    Some((
                        write,
                        fingerprint,
                        (content_without_card(composer.storable_draft(cx)), saved_at),
                        composer.app.read(cx).store.clone(),
                        composer.draft_writes.landed.clone(),
                        composer.draft_writes.next(),
                    ))
                })
            else {
                return;
            };
            let check = landed.clone();
            let result = cx
                .background_spawn(async move {
                    let saved = DraftWrites::apply(&landed, sequence, &write, &store)?;
                    Some((saved, load_local_previews(&store)))
                })
                .await;
            let Some((saved, previews)) = result else {
                return;
            };
            this.update(cx, |composer, cx| {
                if composer.draft_writes.issued == sequence {
                    composer.saved_images = fingerprint.filter(|_| saved);
                }
                if saved && composer.draft_writes.issued == sequence {
                    composer.draft_save = None;
                    let (content, saved_at) = content;
                    composer.synced_draft = Some(content);
                    composer.synced_at = saved_at;
                }
                if DraftWrites::latest(&check, sequence) {
                    composer
                        .app
                        .update(cx, |state, cx| state.set_local_previews(previews, cx));
                }
            })
            .ok();
        }));
    }

    /// The draft that what is attached belongs to, also while a message is edited.
    pub(super) fn place(&self) -> Option<String> {
        let id = self.conversation_id.as_deref();
        let id = id.filter(|id| !id.is_empty() && !self.inline)?;
        Some(stored_draft_key(id, self.draft_thread.as_deref()))
    }

    /// What is attached stays behind with the draft, except in a chat that was deleted. When the
    /// new message moves on to other recipients (`carry`), only what waited in the chat before
    /// stays.
    pub(super) fn leave_place(&mut self, carry: bool, cx: &App) {
        self.leave_voice();
        self.end_edit_tray(false, cx);
        let Some(place) = self.place().filter(|place| self.is_known(place, cx)) else {
            return;
        };
        if carry {
            self.tray.put_away_again(place);
        } else {
            self.tray.put_away(place);
        }
    }

    pub(super) fn is_known(&self, place: &str, cx: &App) -> bool {
        let id = place.split(THREAD_MARK).next().unwrap_or(place);
        let state = self.app.read(cx);
        id == teams_core::NOTES_CHAT_ID
            || selection_for_or_store(&state.sidebar, &state.store, id).is_some()
    }

    /// Whether files wait in a chat that is not open here, or behind an edit.
    pub fn has_files_elsewhere(&self, cx: &App) -> bool {
        let behind_edit = self.tray_before_edit.as_ref();
        behind_edit.is_some_and(AttachmentTray::has_chips)
            || (behind_edit.unwrap_or(&self.tray).places()).any(|place| self.is_known(place, cx))
    }

    fn draft_key(&self) -> Option<String> {
        let id = self
            .conversation_id
            .as_deref()
            .filter(|conversation_id| !conversation_id.is_empty())
            .filter(|_| self.editing.is_none() && !self.inline)
            .filter(|id| self.preserve_stored_draft.as_deref() != Some(*id))?;
        Some(stored_draft_key(id, self.draft_thread.as_deref()))
    }

    fn storable_draft(&self, cx: &App) -> Option<Outgoing> {
        let mut outgoing = self.compose(cx);
        outgoing.files.clear();
        (!outgoing.draft.is_blank()
            || !outgoing.images.is_empty()
            || !outgoing.cards.is_empty()
            || outgoing.subject.is_some()
            || outgoing.banner.is_some())
        .then_some(outgoing)
    }

    pub fn has_live_content(&self, cx: &App) -> bool {
        self.storable_draft(cx).is_some() || self.has_attachments(cx)
    }

    fn stored_draft(&self, cx: &App) -> Option<Outgoing> {
        let record = self.app.read(cx).store.draft(&self.draft_key()?).ok()??;
        decode(&record.payload, &record.images)
    }

    /// Whether the draft stored under `key` still is this scheduled message. A stored draft has
    /// no files, so they do not count. A post with a subject or a banner cannot be scheduled, so
    /// one of them was added since.
    pub(super) fn stored_draft_is(
        &self,
        key: &str,
        (html, quotes, _): &ScheduledContent,
        cx: &App,
    ) -> bool {
        let stored = self.app.read(cx).store.draft(key).ok().flatten();
        stored
            .and_then(|record| decode(&record.payload, &record.images))
            .is_some_and(|outgoing| {
                let (stored_html, stored_quotes, _) = scheduled_content(&outgoing);
                stored_html == *html
                    && stored_quotes == *quotes
                    && outgoing.subject.is_none()
                    && outgoing.banner.is_none()
            })
    }

    /// Another view of the chat stored a newer draft, and nothing was changed here since.
    fn holds_older_draft(&self, cx: &App) -> bool {
        // Reading the stored pictures again takes long, so first ask whether anyone saved since.
        let saved_at = self
            .draft_key()
            .and_then(|key| self.app.read(cx).store.draft_saved_at(&key).ok().flatten());
        if saved_at == self.synced_at {
            return false;
        }
        let own = content_without_card(self.storable_draft(cx));
        self.synced_draft.as_ref() == Some(&own)
            && own != content_without_card(self.stored_draft(cx))
    }

    fn pending_draft_write(&mut self, cx: &App) -> Option<(DraftWrite, Option<ImageFingerprint>)> {
        let conversation_id = self.draft_key()?;
        if self.holds_older_draft(cx) {
            self.draft_save = None;
            return None;
        }
        let store = &self.app.read(cx).store;
        let saved_at = store.draft_saved_at(&conversation_id).ok().flatten();
        if saved_at.is_some() && saved_at != self.synced_at {
            let _ = store.note_draft_conflict(&conversation_id);
        }
        let stored = self
            .storable_draft(cx)
            .and_then(|outgoing| Some((draft_preview(&outgoing), encode(&outgoing)?)));
        let Some((preview, stored)) = stored else {
            return Some((DraftWrite::Delete(conversation_id), None));
        };
        let current = fingerprint(&conversation_id, &stored.images);
        let unchanged = self.saved_images.as_ref() == Some(&current);
        let record = DraftRecord {
            conversation_id,
            payload: stored.payload,
            preview,
            images: stored.images,
            updated_at: chrono::Utc::now(),
        };
        let write = if unchanged {
            DraftWrite::Text(record)
        } else {
            DraftWrite::Full(record)
        };
        Some((write, Some(current)))
    }

    fn write_draft_now(&mut self, write: DraftWrite, cx: &mut Context<Self>) -> bool {
        let store = self.app.read(cx).store.clone();
        let sequence = self.draft_writes.next();
        let saved = DraftWrites::apply(&self.draft_writes.landed, sequence, &write, &store)
            .unwrap_or(false);
        self.app
            .update(cx, |state, cx| state.refresh_local_previews(cx));
        saved
    }

    pub fn save_draft_now(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((write, fingerprint)) = self.pending_draft_write(cx) else {
            return true;
        };
        let saved_at = write.saved_at();
        let saved = self.write_draft_now(write, cx);
        self.saved_images = fingerprint.filter(|_| saved);
        if saved {
            self.draft_save = None;
            self.synced_draft = Some(content_without_card(self.storable_draft(cx)));
            self.synced_at = saved_at;
        }
        saved
    }

    /// Saves what was typed since the last save. An unchanged draft keeps its time: a newer one
    /// would look like a change to the other views of the chat and to the sync with Teams.
    pub fn save_typed_draft(&mut self, cx: &mut Context<Self>) {
        if self.has_unsaved_draft() || self.composed_text.is_some() {
            self.save_draft_now(cx);
        }
    }

    /// Whether the stored draft holds all of the text now. An unchanged one is not written again.
    pub fn store_all_text(&mut self, cx: &mut Context<Self>) -> bool {
        let unchanged = !self.has_unsaved_draft()
            && self.composed_text.is_none()
            && self.synced_draft == Some(content_without_card(self.storable_draft(cx)));
        unchanged || self.save_draft_now(cx)
    }

    pub(super) fn clear_stored_draft(&mut self, cx: &mut Context<Self>) {
        self.draft_save = None;
        self.saved_images = None;
        self.synced_draft = None;
        self.loaded_draft = None;
        let Some(conversation_id) = self.draft_key() else {
            return;
        };
        if self.write_draft_now(DraftWrite::Delete(conversation_id), cx) {
            self.synced_draft = Some(None);
            self.synced_at = None;
        }
    }

    /// A new chat landed in one that has a saved draft: text typed since the send must not
    /// replace that draft when the composer moves there.
    pub fn keep_target_draft(&mut self, conversation_id: &str) {
        self.kept_target_draft = Some(conversation_id.to_owned());
    }

    pub fn rekey_conversation(
        &mut self,
        old_id: &str,
        new_id: &str,
        kept_target_draft: bool,
        cx: &mut Context<Self>,
    ) {
        if self.scheduling_for.as_deref() == Some(old_id) {
            self.scheduling_for = Some(new_id.to_owned());
        }
        if old_id != new_id {
            self.move_waiting_voice(old_id, new_id);
            self.draft_tray().move_put_away(old_id, new_id.to_owned());
            if self.is_in(new_id, None) {
                self.draft_tray().take_back(new_id);
            }
        }
        if old_id == new_id || self.conversation_id.as_deref() != Some(old_id) {
            return;
        }
        let had_pending_save = self.draft_save.take().is_some();
        self.saved_images = None;
        self.synced_draft = None;
        let has_storable_draft = self.storable_draft(cx).is_some();
        self.write_draft_now(DraftWrite::Delete(old_id.to_owned()), cx);
        if kept_target_draft {
            if has_storable_draft
                || self.has_attachments(cx)
                || self.keeps_voice()
                || self.editing.is_some()
            {
                self.conversation_id = Some(new_id.to_owned());
                self.preserve_stored_draft = Some(new_id.to_owned());
            }
            return;
        }
        self.preserve_stored_draft = None;
        if has_storable_draft
            || self.has_attachments(cx)
            || self.keeps_voice()
            || self.editing.is_some()
            || had_pending_save
        {
            self.conversation_id = Some(new_id.to_owned());
            self.draft_tray().take_back(new_id);
            if has_storable_draft || had_pending_save {
                self.save_draft_now(cx);
            }
        }
    }

    /// Returns whether a debounced draft save is still pending or failed to land.
    pub fn has_unsaved_draft(&self) -> bool {
        self.draft_save.is_some()
    }

    /// Whether there is something that the stored draft leaves out, such as a file or an edit.
    pub fn has_unstored_content(&self, cx: &App) -> bool {
        self.draft_key().is_some() && self.has_unsaved_draft() || self.has_content_without_draft(cx)
    }

    /// Whether there is something that no stored draft can hold, also after the next save.
    pub fn has_content_without_draft(&self, cx: &App) -> bool {
        if self.draft_key().is_none() {
            return !self.is_empty(cx);
        }
        self.tray.has_chips()
    }

    /// Shows the draft that another view stored, unless something was changed here since.
    pub fn take_newer_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.holds_older_draft(cx) {
            self.reload_stored_draft(window, cx);
        }
    }

    /// Reloads the stored draft for the current conversation if an external writer changed it.
    pub fn reload_stored_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A stored draft has no files: loading it would take the attached ones away.
        if self.draft_save.is_some() || self.composed_text.is_some() || self.tray.has_chips() {
            return;
        }
        if self.draft_key().is_none() {
            return;
        }
        let stored = content_without_card(self.stored_draft(cx));
        if stored != content_without_card(self.storable_draft(cx)) {
            self.load_stored_draft(window, cx);
        }
    }

    /// Incorporates a failed notification reply saved to `draft_key` so a pending composer save
    /// cannot overwrite it.
    pub fn absorb_unsent_reply(
        &mut self,
        draft_key: &str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.draft_key().as_deref() != Some(draft_key) {
            return;
        }
        if self.draft_save.is_none() && self.composed_text.is_none() && !self.tray.has_chips() {
            self.reload_stored_draft(window, cx);
            return;
        }
        self.on_change(window, cx);
        let end = self.draft.text().len();
        let addition = if end == 0 {
            text.to_owned()
        } else {
            format!("\n{text}")
        };
        self.replace_text(end..end, &addition, end, window, cx);
        self.save_draft_now(cx);
        cx.notify();
    }

    /// New chat now writes to `conversation_id`, or to a chat that does not exist yet when it is
    /// empty. What the user wrote goes along; the unchanged draft of a chat stays there.
    pub fn follow_recipients(&mut self, conversation_id: &str, cx: &App) {
        let goes_along = self.has_live_content(cx) && !self.shows_unchanged_draft(cx);
        self.carry_images_into = goes_along.then(|| conversation_id.to_owned());
        if goes_along {
            self.loaded_draft = None;
        }
    }

    fn shows_unchanged_draft(&self, cx: &App) -> bool {
        self.loaded_draft.is_some()
            && self.loaded_draft == content_without_card(self.storable_draft(cx))
    }

    pub(super) fn load_stored_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.preserve_stored_draft = None;
        self.saved_images = None;
        let store = &self.app.read(cx).store;
        // Before the draft: one saved in between then counts as newer.
        self.synced_at = self
            .draft_key()
            .and_then(|key| store.draft_saved_at(&key).ok().flatten());
        match self.stored_draft(cx) {
            Some(mut outgoing) => {
                if let (Some(channel), Some(root)) = (&self.conversation_id, &self.draft_thread) {
                    outgoing.replies.retain(|reply| {
                        store
                            .message_in_thread(channel, root, &reply.message_id)
                            .unwrap_or(false)
                    });
                }
                self.restore(&outgoing, window, cx);
                self.set_post_subject(outgoing.subject.as_deref().unwrap_or_default(), window, cx);
                self.synced_draft = Some(content_without_card(Some(outgoing)));
                self.loaded_draft = content_without_card(self.storable_draft(cx));
                self.ask_send_suggestion(cx);
                // A restored text is no change of the input.
                if self.mentions_team_or_channel(cx) {
                    self.load_audience(cx);
                }
            }
            None => {
                self.mention_inputs.clear();
                self.link.reset();
                self.replies.clear();
                self.reset_delivery();
                self.set_post_subject("", window, cx);
                self.close_announcement(window, cx);
                self.load_draft(Draft::default(), InputContent::new(""), window, cx);
                self.synced_draft = Some(None);
                self.loaded_draft = None;
            }
        }
        self.draft_save = None;
    }
}

#[cfg(test)]
mod tests {
    use store::{DraftRecord, Store};

    use super::{DraftWrite, DraftWrites};

    fn record(text: &str) -> DraftRecord {
        DraftRecord {
            conversation_id: "chat".to_owned(),
            payload: "{}".to_owned(),
            preview: text.to_owned(),
            images: Vec::new(),
            updated_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn a_late_background_save_does_not_revive_a_deleted_draft() {
        let store = Store::open_in_memory().unwrap();
        let mut writes = DraftWrites::default();
        let background = writes.next();
        let delete = writes.next();
        let deleted = DraftWrite::Delete("chat".to_owned());
        assert_eq!(
            DraftWrites::apply(&writes.landed, delete, &deleted, &store),
            Some(true)
        );
        let late = DraftWrite::Full(record("typing"));
        assert_eq!(
            DraftWrites::apply(&writes.landed, background, &late, &store),
            None
        );
        assert!(store.draft("chat").unwrap().is_none());
    }
}
