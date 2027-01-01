use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use gpui_kit::{AppContext as _, Context};
use serde_json::json;
use store::{DraftRecord, DraftSync, Store};
use teams_core::{
    ComposeContent, ComposeDraft, Draft, DraftList, MentionInput, ScheduledDraft, compose_content,
    compose_draft_record,
};

use crate::app_state::{AppEvent, AppState};
use crate::backend::Engine;
use crate::local_previews::draft_preview;
use crate::outgoing::Outgoing;
use crate::rows::message_draft_with_mentions;
use crate::stored_outgoing::{decode, encode};
use app_base::diagnostics::SessionDiagnostics;

const CHANGE_DELAY: Duration = Duration::from_secs(2);
const RETRY_DELAY: Duration = Duration::from_secs(120);
const CREATED_LOOKUPS: u32 = 3;
const CREATED_LOOKUP_DELAY: Duration = Duration::from_millis(1500);
/// Chats, meetings and channels; the notes chat (`48:notes`) takes no server drafts.
const SYNCED_PREFIX: &str = "19:";

struct Local {
    payload: String,
    outgoing: Option<Outgoing>,
}

impl Local {
    fn content(&self) -> Option<ComposeContent> {
        content_of(self.outgoing.as_ref()?)
    }
}

/// `None` when the draft holds more than Teams can take.
fn content_of(outgoing: &Outgoing) -> Option<ComposeContent> {
    if !outgoing.images.is_empty()
        || !outgoing.files.is_empty()
        || !outgoing.replies.is_empty()
        || outgoing.subject.is_some()
        || outgoing.banner.is_some()
        || outgoing.limit_replies
        || !outgoing.cross_post_channels.is_empty()
        || !outgoing.cards.is_empty()
    {
        return None;
    }
    compose_content(&outgoing.html(), &outgoing.mentions, outgoing.importance)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Remote {
    /// `readable`: the local draft can hold all of it.
    Live {
        changed: bool,
        same_as_local: bool,
        readable: bool,
    },
    Gone,
    /// Not in the list, which reaches back only some weeks.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Nothing,
    /// Both sides have the same: note it.
    Note,
    Take,
    RemoveLocal,
    Forget,
    Create,
    Update,
    DeleteRemote,
}

struct Sides {
    has_local: bool,
    /// Teams can hold all of the local draft.
    sendable: bool,
    local_changed: bool,
    synced: bool,
    /// Created here, and the list does not show it yet.
    pending: bool,
}

/// Both sides changed to different texts: neither is overwritten until one of them is gone.
fn step(sides: &Sides, remote: Remote) -> Step {
    let write = |step| if sides.sendable { step } else { Step::Nothing };
    match remote {
        Remote::Live {
            same_as_local: true,
            ..
        } => Step::Note,
        Remote::Live {
            changed, readable, ..
        } => match (sides.local_changed, changed) {
            (false, false) => Step::Note,
            (true, true) if sides.has_local => Step::Nothing,
            (_, true) if readable => Step::Take,
            (_, true) => Step::Nothing,
            (true, false) if sides.has_local => write(Step::Update),
            (true, false) => Step::DeleteRemote,
        },
        Remote::Gone if sides.synced && !sides.local_changed => Step::RemoveLocal,
        Remote::Gone if sides.has_local => write(Step::Create),
        Remote::Gone => Step::Forget,
        Remote::Unknown if !sides.local_changed || sides.pending => Step::Nothing,
        Remote::Unknown if sides.has_local => write(Step::Create),
        Remote::Unknown => Step::DeleteRemote,
    }
}

/// A draft of nothing but Markdown text and its mentions.
pub fn text_draft(
    conversation_id: &str,
    markdown: &str,
    mentions: Vec<MentionInput>,
) -> Option<DraftRecord> {
    let outgoing = Outgoing {
        banner: None,
        draft: Draft::from_markdown(markdown),
        subject: None,
        mentions,
        replies: Vec::new(),
        edit: None,
        images: Vec::new(),
        files: Vec::new(),
        link_preview: None,
        importance: Default::default(),
        share_in_main: false,
        limit_replies: false,
        cross_post_channels: Vec::new(),
        cards: Vec::new(),
    };
    Some(DraftRecord {
        conversation_id: conversation_id.to_owned(),
        preview: draft_preview(&outgoing),
        payload: encode(&outgoing)?.payload,
        images: Vec::new(),
        updated_at: Utc::now(),
    })
}

/// The text of a stored draft, and whether it holds more than text.
pub fn draft_text(record: &DraftRecord) -> Option<(String, bool)> {
    let outgoing = decode(&record.payload, &record.images)?;
    let has_more = !outgoing.images.is_empty()
        || !outgoing.files.is_empty()
        || !outgoing.replies.is_empty()
        || outgoing.subject.is_some()
        || outgoing.banner.is_some()
        || outgoing.limit_replies
        || !outgoing.cross_post_channels.is_empty()
        || !outgoing.cards.is_empty();
    Some((outgoing.text(), has_more))
}

fn outgoing_of(draft: &ComposeDraft) -> Option<Outgoing> {
    let record = compose_draft_record(draft)?;
    let (draft, mentions) = message_draft_with_mentions(&record);
    Some(Outgoing {
        banner: None,
        draft: draft.trimmed(),
        subject: None,
        mentions,
        replies: Vec::new(),
        edit: None,
        images: Vec::new(),
        files: Vec::new(),
        link_preview: None,
        importance: record.importance,
        share_in_main: false,
        limit_replies: false,
        cross_post_channels: Vec::new(),
        cards: Vec::new(),
    })
}

/// The draft as Teams gives it back: its HTML keeps no double spaces or spaces at a line's end.
fn read_back(outgoing: &Outgoing) -> Option<Outgoing> {
    let content = content_of(outgoing)?;
    let arrived = Utc::now().to_rfc3339();
    outgoing_of(&ComposeDraft {
        id: String::new(),
        client_message_id: String::new(),
        inner_thread_id: SYNCED_PREFIX.to_owned(),
        version: 0,
        message: Some(json!({
            "id": "0",
            "messagetype": "RichText/Html",
            "content": content.html,
            "originalarrivaltime": arrived,
            "properties": content.properties,
        })),
    })
}

/// Two people can have the same name.
fn mentioned(outgoing: &Outgoing) -> impl Iterator<Item = &teams_core::MentionTarget> {
    outgoing.mentions.iter().map(|mention| &mention.target)
}

/// Whether Teams holds the text of the local draft.
fn same_text(local: &Outgoing, taken: &Outgoing) -> bool {
    equal(local, taken) || read_back(local).is_some_and(|local| equal(&local, taken))
}

fn equal(left: &Outgoing, right: &Outgoing) -> bool {
    left.draft.clone().trimmed().to_html() == right.draft.clone().trimmed().to_html()
        && mentioned(left).eq(mentioned(right))
        && left.importance == right.importance
        && right.images.is_empty() == left.images.is_empty()
        && right.replies.is_empty() == left.replies.is_empty()
        && right.subject == left.subject
        && right.banner == left.banner
        && right.limit_replies == left.limit_replies
        && right.cross_post_channels == left.cross_post_channels
        && right.cards == left.cards
}

fn is_draft_of(sync: &DraftSync, draft: &ComposeDraft) -> bool {
    if sync.draft_id.is_empty() {
        sync.client_message_id == draft.client_message_id
    } else {
        sync.draft_id == draft.id
    }
}

fn remote_draft<'a>(
    conversation_id: &str,
    sync: Option<&DraftSync>,
    drafts: &'a [ComposeDraft],
) -> Option<&'a ComposeDraft> {
    let live = drafts
        .iter()
        .filter(|draft| draft.message.is_some() && draft.inner_thread_id == conversation_id)
        .max_by_key(|draft| draft.version);
    live.or_else(|| {
        drafts
            .iter()
            .find(|draft| sync.is_some_and(|sync| is_draft_of(sync, draft)))
    })
}

fn local_drafts(store: &Store) -> store::Result<Vec<DraftRecord>> {
    let mut drafts = Vec::new();
    for conversation_id in store.draft_previews()?.into_keys() {
        if conversation_id.starts_with(SYNCED_PREFIX) {
            drafts.extend(store.draft(&conversation_id)?);
        }
    }
    Ok(drafts)
}

/// Whether a local draft differs from what Teams was last known to have.
fn has_local_changes(store: &Store) -> store::Result<bool> {
    let mut syncs = store.draft_syncs()?;
    for record in local_drafts(store)? {
        let synced = syncs.remove(&record.conversation_id);
        if synced.and_then(|sync| sync.payload).as_deref() != Some(record.payload.as_str()) {
            return Ok(true);
        }
    }
    Ok(syncs.values().any(|sync| sync.payload.is_some()))
}

/// The three calls the sync makes, so tests can stand in for Teams.
pub(crate) trait DraftServer {
    async fn list(&self) -> teams_core::Result<DraftList>;
    async fn save(
        &self,
        conversation_id: &str,
        content: &ComposeContent,
        client_message_id: &str,
        draft_id: Option<&str>,
    ) -> teams_core::Result<()>;
    async fn delete(&self, draft_id: &str) -> teams_core::Result<()>;
}

impl DraftServer for Engine {
    async fn list(&self) -> teams_core::Result<DraftList> {
        self.draft_list().await
    }

    async fn save(
        &self,
        conversation_id: &str,
        content: &ComposeContent,
        client_message_id: &str,
        draft_id: Option<&str>,
    ) -> teams_core::Result<()> {
        self.save_compose_draft(conversation_id, content, client_message_id, draft_id)
            .await
    }

    async fn delete(&self, draft_id: &str) -> teams_core::Result<()> {
        self.delete_compose_draft(draft_id).await
    }
}

pub(crate) struct SyncedDrafts {
    pub scheduled: Vec<ScheduledDraft>,
    /// A local draft was replaced or removed.
    pub replaced: bool,
    /// One of them could not be synced.
    pub failed: bool,
}

fn note(log: &SessionDiagnostics, what: &str) {
    log.record(format!("drafts: one {what}"));
}

/// One conversation's drafts brought in step. Answers whether the local draft was replaced.
async fn sync_one(
    server: &impl DraftServer,
    store: &Store,
    conversation_id: &str,
    drafts: &[ComposeDraft],
    write: bool,
    log: &SessionDiagnostics,
) -> teams_core::Result<bool> {
    let sync = store.draft_syncs()?.remove(conversation_id);
    let local = store.draft(conversation_id)?.map(|record| Local {
        outgoing: decode(&record.payload, &record.images),
        payload: record.payload,
    });
    let found = remote_draft(conversation_id, sync.as_ref(), drafts);
    let taken = found.and_then(outgoing_of);
    let payload = local.as_ref().map(|local| local.payload.clone());
    let synced_payload = sync.as_ref().and_then(|sync| sync.payload.clone());
    let local_changed = payload != synced_payload;
    let remote = match found {
        None => Remote::Unknown,
        Some(draft) if draft.message.is_none() => Remote::Gone,
        Some(draft) => {
            let same = |outgoing: Option<&Outgoing>| {
                outgoing
                    .zip(taken.as_ref())
                    .is_some_and(|(outgoing, taken)| same_text(outgoing, taken))
            };
            let known = sync.as_ref().filter(|sync| is_draft_of(sync, draft));
            let synced = known
                .and_then(|sync| sync.payload.as_deref())
                .and_then(|payload| decode(payload, &[]));
            let changed = known.is_none_or(|sync| match sync.version {
                Some(version) => version < draft.version,
                None => sync.payload.is_some(),
            }) && !same(synced.as_ref());
            // An edit made only here always goes to Teams, also one of blank lines only.
            let only_here = local_changed && !changed;
            let outgoing = local.as_ref().and_then(|local| local.outgoing.as_ref());
            Remote::Live {
                changed,
                same_as_local: !only_here && same(outgoing),
                readable: taken.is_some(),
            }
        }
    };
    let content = local.as_ref().and_then(Local::content);
    let next = step(
        &Sides {
            has_local: local.is_some(),
            sendable: content.is_some(),
            local_changed,
            synced: sync.is_some(),
            pending: sync.as_ref().is_some_and(|sync| sync.draft_id.is_empty()),
        },
        remote,
    );
    let state = |draft: &ComposeDraft, version, payload| DraftSync {
        conversation_id: conversation_id.to_owned(),
        draft_id: draft.id.clone(),
        client_message_id: draft.client_message_id.clone(),
        version,
        payload,
    };
    match (next, found) {
        (Step::Note, Some(draft)) => {
            let noted = state(draft, Some(draft.version), payload);
            if sync.as_ref() != Some(&noted) {
                store.save_draft_sync(&noted)?;
            }
        }
        (Step::Take, Some(draft)) => {
            let Some(outgoing) = taken else {
                return Ok(false);
            };
            let Some(stored) = encode(&outgoing) else {
                return Ok(false);
            };
            let record = DraftRecord {
                conversation_id: conversation_id.to_owned(),
                preview: draft_preview(&outgoing),
                payload: stored.payload,
                images: Vec::new(),
                updated_at: Utc::now(),
            };
            if store.replace_draft(conversation_id, payload.as_deref(), Some(&record))? {
                store.save_draft_sync(&state(draft, Some(draft.version), Some(record.payload)))?;
                note(log, "taken from Teams");
                return Ok(true);
            }
        }
        (Step::RemoveLocal, _) => {
            let removed = store.replace_draft(conversation_id, payload.as_deref(), None)?;
            if removed {
                store.delete_draft_sync(conversation_id)?;
                note(log, "removed here");
            }
            return Ok(removed && payload.is_some());
        }
        (Step::Forget, _) => store.delete_draft_sync(conversation_id)?,
        (Step::Update, Some(draft)) if write => {
            if let Some(content) = &content {
                server
                    .save(
                        conversation_id,
                        content,
                        &draft.client_message_id,
                        Some(&draft.id),
                    )
                    .await?;
                // The version before this write: an older list is no news, and a later edit in
                // Teams still is.
                store.save_draft_sync(&state(draft, Some(draft.version), payload))?;
                note(log, "changed in Teams");
            }
        }
        (Step::DeleteRemote, _) if write => {
            if let Some(mut sync) = sync {
                if let Some(draft) = found {
                    sync.draft_id = draft.id.clone();
                    sync.version = Some(draft.version);
                }
                if sync.draft_id.is_empty() {
                    return Ok(false);
                }
                if let Err(error) = server.delete(&sync.draft_id).await {
                    if found.is_none() && error.is_not_found() {
                        // Too old for the list, and gone on the server as well.
                        store.delete_draft_sync(conversation_id)?;
                    }
                    return Err(error);
                }
                // Kept until the list shows the deletion: an older list must not bring it back.
                sync.payload = None;
                store.save_draft_sync(&sync)?;
                note(log, "removed in Teams");
            }
        }
        (Step::Create, _) if write => {
            if let Some(content) = &content {
                create(server, store, conversation_id, content, payload, log).await?;
            }
        }
        _ => {}
    }
    Ok(false)
}

async fn create(
    server: &impl DraftServer,
    store: &Store,
    conversation_id: &str,
    content: &ComposeContent,
    payload: Option<String>,
    log: &SessionDiagnostics,
) -> teams_core::Result<()> {
    let mut sync = DraftSync {
        conversation_id: conversation_id.to_owned(),
        draft_id: String::new(),
        client_message_id: chatsvc::new_client_message_id(),
        version: None,
        payload,
    };
    server
        .save(conversation_id, content, &sync.client_message_id, None)
        .await?;
    store.save_draft_sync(&sync)?;
    note(log, "created in Teams");
    // The POST answers without the draft id.
    for attempt in 0..CREATED_LOOKUPS {
        if attempt > 0 {
            tokio::time::sleep(CREATED_LOOKUP_DELAY).await;
        }
        let listed = server.list().await?.compose;
        if let Some(draft) = listed.iter().find(|draft| is_draft_of(&sync, draft)) {
            sync.draft_id = draft.id.clone();
            store.save_draft_sync(&sync)?;
            break;
        }
    }
    Ok(())
}

pub(crate) async fn sync_drafts(
    server: &impl DraftServer,
    store: &Store,
    write: bool,
    log: &SessionDiagnostics,
) -> teams_core::Result<SyncedDrafts> {
    let listed = server.list().await?;
    let mut conversations: HashSet<String> = listed
        .compose
        .iter()
        .filter(|draft| draft.message.is_some())
        .map(|draft| draft.inner_thread_id.clone())
        .filter(|id| id.starts_with(SYNCED_PREFIX))
        .collect();
    conversations.extend(store.draft_syncs()?.into_keys());
    conversations.extend(
        local_drafts(store)?
            .into_iter()
            .map(|record| record.conversation_id),
    );
    let mut replaced = false;
    let mut failed = false;
    for conversation_id in conversations {
        match sync_one(server, store, &conversation_id, &listed.compose, write, log).await {
            Ok(changed) => replaced |= changed,
            Err(error) => {
                failed = true;
                note(log, &format!("not synced: {error}"));
            }
        }
    }
    Ok(SyncedDrafts {
        scheduled: listed.scheduled,
        replaced,
        failed,
    })
}

/// Two runs at once would create the same draft twice.
pub(crate) type DraftSyncLock = Arc<tokio::sync::Mutex<()>>;

impl AppState {
    /// Follows a local draft change to Teams once the typing pauses.
    pub(crate) fn sync_local_drafts(&mut self, cx: &mut Context<Self>) {
        if self.mode.demo || self.mode.read_only || self.engine.is_none() {
            return;
        }
        self.sync_drafts_soon(false, cx);
    }

    /// `changed_in_teams`: ask Teams even when no local draft changed.
    pub(crate) fn sync_drafts_soon(&mut self, changed_in_teams: bool, cx: &mut Context<Self>) {
        self.drafts_changed_in_teams |= changed_in_teams;
        self.draft_sync_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHANGE_DELAY).await;
            let Ok((store, ask)) = this.update(cx, |state, _| {
                (
                    state.store.clone(),
                    std::mem::take(&mut state.drafts_changed_in_teams),
                )
            }) else {
                return;
            };
            let changed = ask
                || cx
                    .background_spawn(async move { has_local_changes(&store).unwrap_or(false) })
                    .await;
            if changed {
                this.update(cx, |state, cx| state.refresh_scheduled(cx))
                    .ok();
            }
        }));
    }

    /// After a failure nothing else might ask again: no draft changes and no chat is opened.
    pub(crate) fn retry_draft_sync(&mut self, cx: &mut Context<Self>) {
        if self.mode.read_only {
            return;
        }
        let store = self.store.clone();
        self.draft_sync_retry = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RETRY_DELAY).await;
            let waiting = cx
                .background_spawn(async move { has_local_changes(&store).unwrap_or(false) })
                .await;
            if waiting {
                this.update(cx, |state, cx| state.refresh_scheduled(cx))
                    .ok();
            }
        }));
    }

    pub(crate) fn drafts_synced(&mut self, synced: SyncedDrafts, cx: &mut Context<Self>) {
        self.draft_sync_retry = None;
        if synced.failed {
            self.retry_draft_sync(cx);
        }
        self.apply_scheduled(synced.scheduled, cx);
        if synced.replaced {
            self.stored_drafts_changed(cx);
        }
    }

    /// Something else than the compose box wrote a draft: shows it, and brings it to Teams.
    pub fn stored_drafts_changed(&mut self, cx: &mut Context<Self>) {
        self.refresh_local_previews(cx);
        cx.emit(AppEvent::StoredDrafts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHAT: &str = "19:chat@thread.v2";

    fn sides(has_local: bool, local_changed: bool, synced: bool) -> Sides {
        Sides {
            has_local,
            sendable: true,
            local_changed,
            synced,
            pending: false,
        }
    }

    fn live(changed: bool) -> Remote {
        Remote::Live {
            changed,
            same_as_local: false,
            readable: true,
        }
    }

    #[test]
    fn a_change_on_one_side_goes_to_the_other() {
        assert_eq!(step(&sides(false, false, false), live(true)), Step::Take);
        assert_eq!(step(&sides(true, false, true), live(true)), Step::Take);
        assert_eq!(step(&sides(true, true, true), live(false)), Step::Update);
        assert_eq!(
            step(&sides(true, true, false), Remote::Unknown),
            Step::Create
        );
        assert_eq!(
            step(&sides(false, true, true), live(false)),
            Step::DeleteRemote
        );
        assert_eq!(
            step(&sides(true, false, true), Remote::Gone),
            Step::RemoveLocal
        );
    }

    #[test]
    fn a_draft_of_text_reads_back_and_one_with_a_quote_says_so() {
        let mention = MentionInput::user("user-ada", "Ada Ek");
        let record = text_draft(CHAT, "**Hi** @Ada Ek", vec![mention]).unwrap();
        assert_eq!(draft_text(&record), Some(("Hi @Ada Ek".to_owned(), false)));
        let mut outgoing = decode(&record.payload, &[]).unwrap();
        assert!(outgoing.html().contains("<b>Hi</b>"), "{}", outgoing.html());
        assert_eq!(outgoing.mentions.len(), 1);
        outgoing.subject = Some("Release".to_owned());
        let payload = encode(&outgoing).unwrap().payload;
        let with_subject = DraftRecord { payload, ..record };
        assert!(draft_text(&with_subject).unwrap().1);
    }

    #[test]
    fn a_draft_with_an_app_card_stays_here() {
        let record = text_draft("19:a@thread.v2", "Hi", Vec::new()).unwrap();
        let text = decode(&record.payload, &[]).unwrap();
        let mut with_card = text.clone();
        with_card.cards.push(teams_core::OutgoingCard {
            id: "card".to_owned(),
            app_id: "app".to_owned(),
            app_name: "Task Board".to_owned(),
            app_icon: None,
            content_type: "application/vnd.microsoft.card.adaptive".to_owned(),
            content: "{}".to_owned(),
        });
        assert!(content_of(&text).is_some() && content_of(&with_card).is_none());
        assert!(!same_text(&with_card, &text));
        let payload = encode(&with_card).unwrap().payload;
        assert!(draft_text(&DraftRecord { payload, ..record }).unwrap().1);
    }

    #[test]
    fn no_text_is_lost_when_both_sides_changed() {
        assert_eq!(step(&sides(true, true, true), live(true)), Step::Nothing);
        assert_eq!(step(&sides(true, true, false), live(true)), Step::Nothing);
        assert_eq!(step(&sides(false, true, true), live(true)), Step::Take);
        assert_eq!(step(&sides(true, true, true), Remote::Gone), Step::Create);
    }

    #[test]
    fn a_draft_missing_in_the_list_keeps_the_local_one() {
        assert_eq!(
            step(&sides(true, false, true), Remote::Unknown),
            Step::Nothing
        );
        let pending = Sides {
            pending: true,
            ..sides(true, true, true)
        };
        assert_eq!(step(&pending, Remote::Unknown), Step::Nothing);
    }

    #[test]
    fn a_draft_with_more_than_text_is_left_alone() {
        let pictures = Remote::Live {
            changed: true,
            same_as_local: false,
            readable: false,
        };
        assert_eq!(step(&sides(false, false, false), pictures), Step::Nothing);
        let local = Sides {
            sendable: false,
            ..sides(true, true, true)
        };
        assert_eq!(step(&local, live(false)), Step::Nothing);
    }

    fn compose(id: &str, version: i64, html: Option<&str>) -> ComposeDraft {
        ComposeDraft {
            id: id.to_owned(),
            client_message_id: format!("client-{id}"),
            inner_thread_id: CHAT.to_owned(),
            version,
            message: html.map(|html| {
                json!({
                    "id": id, "messagetype": "RichText/Html", "content": html, "version": version,
                    "originalarrivaltime": "2026-12-24T01:00:00Z", "innerThreadId": CHAT,
                    "properties": {"mentions": "[{\"itemid\":0,\"mri\":\"8:orgid:bob\",\"mentionType\":\"person\",\"displayName\":\"Bo Sample\"}]"},
                })
            }),
        }
    }

    #[test]
    fn a_draft_keeps_its_format_and_mentions_on_the_way_back() {
        let html = "<p>Hello <span itemscope=\"\" itemtype=\"http://schema.skype.com/Mention\" itemid=\"0\">Bo Sample</span>, <strong>now</strong></p>";
        let outgoing = outgoing_of(&compose("1", 5, Some(html))).unwrap();
        assert_eq!(outgoing.mentions.len(), 1);
        let local = Local {
            payload: String::new(),
            outgoing: Some(outgoing.clone()),
        };
        let content = local.content().unwrap();
        assert!(content.html.contains("itemid=\"0\">Bo Sample</span>"));
        assert!(content.html.contains("<b>now</b>"), "{}", content.html);
        let mentions = content.properties["mentions"].as_str().unwrap();
        assert!(mentions.contains("8:orgid:bob"));
        let stored = encode(&outgoing).unwrap();
        assert!(same_text(&outgoing, &decode(&stored.payload, &[]).unwrap()));
    }

    #[test]
    fn a_picture_in_a_draft_is_not_read_as_text() {
        let html = "<p>see <img src=\"https://example.com/a.png\" itemtype=\"http://schema.skype.com/AMSImage\"></p>";
        assert!(outgoing_of(&compose("1", 5, Some(html))).is_none());
    }

    #[test]
    fn the_newest_live_draft_of_a_chat_counts() {
        let drafts = [
            compose("1", 5, None),
            compose("2", 6, Some("<p>a</p>")),
            compose("3", 7, Some("<p>b</p>")),
        ];
        let sync = DraftSync {
            conversation_id: CHAT.to_owned(),
            draft_id: "1".to_owned(),
            client_message_id: String::new(),
            version: Some(5),
            payload: None,
        };
        let found = |drafts| remote_draft(CHAT, Some(&sync), drafts).map(|draft| draft.id.as_str());
        assert_eq!(found(&drafts), Some("3"));
        assert_eq!(found(&drafts[..1]), Some("1"));
        assert!(remote_draft(CHAT, None, &drafts[..1]).is_none());
    }

    #[test]
    fn only_an_unchanged_local_draft_is_replaced() {
        let store = Store::open_in_memory().unwrap();
        let record = |payload: &str| DraftRecord {
            conversation_id: CHAT.to_owned(),
            payload: payload.to_owned(),
            preview: payload.to_owned(),
            images: Vec::new(),
            updated_at: Utc::now(),
        };
        store.save_draft(&record("typed since")).unwrap();
        assert!(!store.replace_draft(CHAT, Some("old"), None).unwrap());
        assert!(
            store
                .replace_draft(CHAT, Some("typed since"), Some(&record("teams")))
                .unwrap()
        );
        assert_eq!(store.draft(CHAT).unwrap().unwrap().payload, "teams");
        assert!(has_local_changes(&store).unwrap());
        store
            .save_draft_sync(&DraftSync {
                conversation_id: CHAT.to_owned(),
                draft_id: "1".to_owned(),
                client_message_id: "c".to_owned(),
                version: None,
                payload: Some("teams".to_owned()),
            })
            .unwrap();
        assert!(!has_local_changes(&store).unwrap());
        store.delete_draft(CHAT).unwrap();
        assert!(has_local_changes(&store).unwrap());
    }

    #[derive(Default)]
    struct FakeTeams {
        drafts: std::sync::Mutex<Vec<ComposeDraft>>,
        writes: std::sync::Mutex<u32>,
    }

    impl FakeTeams {
        fn put(&self, id: &str, client_message_id: &str, html: Option<&str>) {
            let mut drafts = self.drafts.lock().unwrap();
            let version = drafts.iter().map(|draft| draft.version).max().unwrap_or(0) + 1;
            drafts.retain(|draft| draft.id != id);
            let mut draft = compose(id, version, html);
            draft.client_message_id = client_message_id.to_owned();
            drafts.push(draft);
        }

        fn live(&self) -> Vec<ComposeDraft> {
            let drafts = self.drafts.lock().unwrap();
            let live = drafts.iter().filter(|draft| draft.message.is_some());
            live.cloned().collect()
        }

        fn texts(&self) -> Vec<String> {
            self.live()
                .iter()
                .map(|draft| outgoing_of(draft).unwrap().text().trim().to_owned())
                .collect()
        }

        fn writes(&self) -> u32 {
            *self.writes.lock().unwrap()
        }
    }

    impl DraftServer for FakeTeams {
        async fn list(&self) -> teams_core::Result<DraftList> {
            Ok(DraftList {
                scheduled: Vec::new(),
                compose: self.drafts.lock().unwrap().clone(),
            })
        }

        async fn save(
            &self,
            _: &str,
            content: &ComposeContent,
            client_message_id: &str,
            draft_id: Option<&str>,
        ) -> teams_core::Result<()> {
            *self.writes.lock().unwrap() += 1;
            let new_id = format!("new-{}", self.writes());
            let id = draft_id.unwrap_or(&new_id);
            self.put(id, client_message_id, Some(&content.html));
            let mut drafts = self.drafts.lock().unwrap();
            let saved = drafts.iter_mut().find(|draft| draft.id == id).unwrap();
            saved.message.as_mut().unwrap()["properties"] = content.properties.clone();
            Ok(())
        }

        async fn delete(&self, draft_id: &str) -> teams_core::Result<()> {
            *self.writes.lock().unwrap() += 1;
            self.put(draft_id, "", None);
            Ok(())
        }
    }

    fn type_here(store: &Store, text: &str) {
        let html = format!("<p>{text}</p>");
        let outgoing = outgoing_of(&compose("x", 1, Some(&html))).unwrap();
        store
            .save_draft(&DraftRecord {
                conversation_id: CHAT.to_owned(),
                payload: encode(&outgoing).unwrap().payload,
                preview: text.to_owned(),
                images: Vec::new(),
                updated_at: Utc::now(),
            })
            .unwrap();
    }

    fn here(store: &Store) -> Option<String> {
        store.draft(CHAT).unwrap().map(|record| record.preview)
    }

    #[tokio::test]
    async fn a_draft_typed_here_follows_to_teams_until_it_is_sent() {
        let (teams, store) = (FakeTeams::default(), Store::open_in_memory().unwrap());
        for text in ["one", "one two"] {
            type_here(&store, text);
            sync_drafts(&teams, &store, true, &Default::default())
                .await
                .unwrap();
            assert_eq!(teams.texts(), [text]);
        }
        for _ in 0..3 {
            let synced = sync_drafts(&teams, &store, true, &Default::default())
                .await
                .unwrap();
            assert!(!synced.replaced);
        }
        assert_eq!(teams.writes(), 2);
        store.delete_draft(CHAT).unwrap();
        for _ in 0..3 {
            sync_drafts(&teams, &store, true, &Default::default())
                .await
                .unwrap();
        }
        assert!(teams.texts().is_empty());
        assert_eq!(here(&store), None);
        assert_eq!(teams.writes(), 3);
        assert!(store.draft_syncs().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_edit_in_teams_right_after_a_write_from_here_is_kept() {
        let (teams, store) = (FakeTeams::default(), Store::open_in_memory().unwrap());
        for text in ["one", "one two"] {
            type_here(&store, text);
            sync_drafts(&teams, &store, true, &Default::default())
                .await
                .unwrap();
        }
        let id = teams.drafts.lock().unwrap()[0].id.clone();
        teams.put(&id, "c1", Some("<p>one two three</p>"));
        assert!(
            sync_drafts(&teams, &store, true, &Default::default())
                .await
                .unwrap()
                .replaced
        );
        assert_eq!(here(&store).as_deref(), Some("one two three"));
        assert_eq!(teams.writes(), 2);
    }

    #[tokio::test]
    async fn text_typed_while_a_draft_arrives_does_not_overwrite_teams() {
        let (teams, store) = (FakeTeams::default(), Store::open_in_memory().unwrap());
        teams.put("t1", "c1", Some("<p>from teams</p>"));
        sync_drafts(&teams, &store, true, &Default::default())
            .await
            .unwrap();
        store.note_draft_conflict(CHAT).unwrap();
        type_here(&store, "typed here");
        for _ in 0..2 {
            sync_drafts(&teams, &store, true, &Default::default())
                .await
                .unwrap();
        }
        assert_eq!(teams.texts(), ["from teams"]);
        assert_eq!(here(&store).as_deref(), Some("typed here"));
        assert_eq!(teams.writes(), 0);
    }

    #[test]
    fn a_mention_of_somebody_else_with_the_same_name_is_another_text() {
        let html = "<p><span itemscope=\"\" itemtype=\"http://schema.skype.com/Mention\" itemid=\"0\">Bo Sample</span></p>";
        let draft = compose("1", 5, Some(html));
        let mut other = draft.clone();
        let mentions = &mut other.message.as_mut().unwrap()["properties"]["mentions"];
        *mentions = json!(mentions.as_str().unwrap().replace("bob", "bella"));
        let (draft, other) = (outgoing_of(&draft).unwrap(), outgoing_of(&other).unwrap());
        assert!(same_text(&draft, &draft));
        assert!(!same_text(&draft, &other));
    }

    #[tokio::test]
    async fn a_draft_typed_in_teams_comes_here_until_it_is_sent_there() {
        let (teams, store) = (FakeTeams::default(), Store::open_in_memory().unwrap());
        for text in ["hello", "hello there"] {
            teams.put("t1", "c1", Some(&format!("<p>{text}</p>")));
            assert!(
                sync_drafts(&teams, &store, true, &Default::default())
                    .await
                    .unwrap()
                    .replaced
            );
            assert_eq!(here(&store).as_deref(), Some(text));
        }
        teams.put("t1", "c1", None);
        assert!(
            sync_drafts(&teams, &store, true, &Default::default())
                .await
                .unwrap()
                .replaced
        );
        assert_eq!(here(&store), None);
        assert_eq!(teams.writes(), 0);
    }

    #[tokio::test]
    async fn two_different_texts_both_stay_until_one_is_sent() {
        let (teams, store) = (FakeTeams::default(), Store::open_in_memory().unwrap());
        type_here(&store, "typed here");
        teams.put("t1", "c1", Some("<p>typed there</p>"));
        sync_drafts(&teams, &store, true, &Default::default())
            .await
            .unwrap();
        assert_eq!(here(&store).as_deref(), Some("typed here"));
        assert_eq!(teams.texts(), ["typed there"]);
        store.delete_draft(CHAT).unwrap();
        sync_drafts(&teams, &store, true, &Default::default())
            .await
            .unwrap();
        assert_eq!(here(&store).as_deref(), Some("typed there"));
        assert_eq!(teams.writes(), 0);
    }

    #[tokio::test]
    async fn a_draft_whose_id_was_not_known_yet_is_removed_by_its_id() {
        let (teams, store) = (FakeTeams::default(), Store::open_in_memory().unwrap());
        type_here(&store, "typed here");
        sync_drafts(&teams, &store, true, &Default::default())
            .await
            .unwrap();
        let mut sync = store.draft_syncs().unwrap().remove(CHAT).unwrap();
        sync.draft_id.clear();
        store.save_draft_sync(&sync).unwrap();
        store.delete_draft(CHAT).unwrap();
        sync_drafts(&teams, &store, true, &Default::default())
            .await
            .unwrap();
        assert!(teams.texts().is_empty());
        assert!(
            !teams
                .drafts
                .lock()
                .unwrap()
                .iter()
                .any(|draft| draft.id.is_empty())
        );
    }

    #[tokio::test]
    async fn read_only_mode_writes_nothing_to_teams() {
        let (teams, store) = (FakeTeams::default(), Store::open_in_memory().unwrap());
        type_here(&store, "typed here");
        sync_drafts(&teams, &store, false, &Default::default())
            .await
            .unwrap();
        assert_eq!(teams.writes(), 0);
    }

    fn plain(text: &str) -> Draft {
        let mut draft = Draft::default();
        draft.replace(0..0, text);
        draft
    }

    fn with_emoji() -> Draft {
        let mut draft = plain("well done !");
        draft.replace_with_custom_emoji(10..11, "team-party;0-demo-abc");
        draft
    }

    fn mentioning(mention: MentionInput) -> Outgoing {
        let mut outgoing = typed(plain("@Ops please look"));
        outgoing.mentions = vec![mention];
        outgoing
    }

    fn typed(draft: Draft) -> Outgoing {
        let mut outgoing = outgoing_of(&compose("x", 1, Some("<p>x</p>"))).unwrap();
        outgoing.draft = draft;
        outgoing
    }

    /// What the HTML of Teams gives back in another way than it was typed, and plain cases.
    fn typed_drafts() -> Vec<Outgoing> {
        let mut drafts: Vec<Outgoing> = [
            "one",
            "one  two",
            "  one",
            "one\ttwo",
            "one \ntwo",
            "one\n  two",
            "one\n\n\n\n\ntwo",
            "a < b && see https://example.com/a?b=c&d=e",
            "hi \u{1f600} there",
        ]
        .into_iter()
        .map(|text| typed(plain(text)))
        .collect();
        for text in [
            "intro \n- a\n- b\n  - c\n\nend",
            "x\n```rust\nfn a() {\n    b();\n}\n```\ny",
            "run `cargo  test` **now**  please",
            "> quoted  text\n\nanswer",
            "| a | b |\n|---|---|\n| 1 | 2 |",
            "see  [docs](https://example.com/a?b=c&d=e)",
        ] {
            drafts.push(typed(Draft::from_markdown(text)));
        }
        drafts.push(typed(with_emoji()));
        drafts.push(mentioning(MentionInput::bot("ops", Some("app-1"), "Ops")));
        drafts.push(mentioning(MentionInput::user("bob", "Ops")));
        drafts
    }

    fn save_here(store: &Store, outgoing: &Outgoing) -> String {
        let payload = encode(outgoing).unwrap().payload;
        store
            .save_draft(&DraftRecord {
                conversation_id: CHAT.to_owned(),
                payload: payload.clone(),
                preview: outgoing.text(),
                images: Vec::new(),
                updated_at: Utc::now(),
            })
            .unwrap();
        payload
    }

    #[tokio::test]
    async fn no_typed_draft_is_rewritten_or_comes_back_after_sending() {
        for outgoing in typed_drafts() {
            for syncs in 0..4 {
                let text = outgoing.text();
                let (teams, store) = (FakeTeams::default(), Store::open_in_memory().unwrap());
                for part in [typed(plain("first")), outgoing.clone()] {
                    let payload = save_here(&store, &part);
                    for _ in 0..syncs {
                        let synced = sync_drafts(&teams, &store, true, &Default::default())
                            .await
                            .unwrap();
                        assert!(!synced.replaced, "{text:?} rewritten");
                    }
                    let kept = store.draft(CHAT).unwrap().unwrap().payload;
                    assert_eq!(kept, payload, "{text:?} rewritten");
                    if syncs > 0 {
                        let taken = outgoing_of(&teams.live()[0]).unwrap();
                        let expected = read_back(&part).unwrap();
                        assert!(equal(&expected, &taken), "{text:?} not in Teams");
                    }
                }
                store.delete_draft(CHAT).unwrap();
                for _ in 0..2 {
                    sync_drafts(&teams, &store, true, &Default::default())
                        .await
                        .unwrap();
                }
                assert!(store.draft(CHAT).unwrap().is_none(), "{text:?} came back");
                assert!(teams.live().is_empty(), "{text:?} stayed in Teams");
                assert!(teams.writes() <= 3, "{text:?} written again");
            }
        }
    }

    #[test]
    fn the_typed_drafts_hold_mentions_and_a_link() {
        let html: Vec<String> = typed_drafts()
            .iter()
            .map(|outgoing| content_of(outgoing).unwrap().html)
            .collect();
        let holding = |part: &str| html.iter().filter(|html| html.contains(part)).count();
        assert_eq!(holding("schema.skype.com/Mention"), 2);
        assert_eq!(holding(">docs</a>"), 1);
    }

    #[tokio::test]
    async fn an_edit_of_blank_lines_reaches_teams_once() {
        let (teams, store) = (FakeTeams::default(), Store::open_in_memory().unwrap());
        for (text, writes) in [("a\n\nb", 1), ("a\n\n\n\nb", 2), ("a\n\nb", 3)] {
            let payload = save_here(&store, &typed(plain(text)));
            for _ in 0..3 {
                sync_drafts(&teams, &store, true, &Default::default())
                    .await
                    .unwrap();
                assert_eq!(teams.writes(), writes, "{text:?}");
            }
            assert_eq!(store.draft(CHAT).unwrap().unwrap().payload, payload);
        }
    }

    #[tokio::test]
    async fn a_reply_subject_or_banner_added_after_a_sync_is_not_lost() {
        let mut reply = typed(plain("one  two"));
        reply.replies = vec![crate::outgoing::ReplyPreview {
            message_id: "1".into(),
            author: "Bo Sample".into(),
            excerpt: "hello".into(),
        }];
        let mut post = typed(plain("one  two"));
        post.subject = Some("News".into());
        let mut announcement = typed(plain("one  two"));
        announcement.banner = Some(teams_core::AnnouncementBanner {
            title: "Ship it".into(),
            background: teams_core::BannerBackground::Color("rose".into()),
        });
        for more in [reply, post, announcement] {
            for in_teams in [None, Some("<p>changed</p>")] {
                let (teams, store) = (FakeTeams::default(), Store::open_in_memory().unwrap());
                save_here(&store, &typed(plain("one  two")));
                sync_drafts(&teams, &store, true, &Default::default())
                    .await
                    .unwrap();
                let payload = save_here(&store, &more);
                sync_drafts(&teams, &store, true, &Default::default())
                    .await
                    .unwrap();
                let id = teams.live()[0].id.clone();
                teams.put(&id, "c1", in_teams);
                sync_drafts(&teams, &store, true, &Default::default())
                    .await
                    .unwrap();
                assert_eq!(store.draft(CHAT).unwrap().unwrap().payload, payload);
            }
        }
    }

    #[test]
    fn only_an_emoji_that_can_be_sent_again_is_read() {
        let emoji = |id: &str| {
            let html = format!(
                "<p>hi <img alt=\"x\" itemid=\"{id}\" itemtype=\"http://schema.skype.com/CustomEmoji\" src=\"https://example.com/x\"></p>"
            );
            outgoing_of(&compose("1", 5, Some(&html)))
        };
        let sent = emoji("team-party;0-demo-abc").unwrap();
        assert_eq!(sent.draft.custom_emojis().count(), 1);
        for id in ["oreo", "yes-tone2", ""] {
            assert!(emoji(id).is_none(), "{id}");
        }
    }

    #[tokio::test]
    async fn an_edit_in_teams_still_replaces_a_draft_with_double_spaces() {
        let (teams, store) = (FakeTeams::default(), Store::open_in_memory().unwrap());
        save_here(&store, &typed(plain("one  two")));
        sync_drafts(&teams, &store, true, &Default::default())
            .await
            .unwrap();
        let id = teams.live()[0].id.clone();
        teams.put(&id, "c1", Some("<p>one two three</p>"));
        assert!(
            sync_drafts(&teams, &store, true, &Default::default())
                .await
                .unwrap()
                .replaced
        );
        assert_eq!(here(&store).as_deref(), Some("one two three"));
    }
}
