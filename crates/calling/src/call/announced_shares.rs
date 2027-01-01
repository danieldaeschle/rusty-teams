use serde_json::{Value, json};

use super::setup::DriveState;
use super::*;
use crate::roster::AnnouncedShare;
use crate::signaling::{content_share_links_body, join_content_share_body};
use crate::trouter_events::find_key;
use crate::whiteboard::{ContentShare, content_share, is_deck, update_content_share};

/// Content somebody else presents.
struct Session {
    correlation_id: String,
    deck: bool,
    /// Who presents according to the roster. An update can name somebody newer.
    listed_presenter: String,
    content: ContentShare,
    /// The newest update. Older ones can arrive after it.
    sequence: Option<i64>,
    /// Where to tell Teams that our callback address changed. Known once we have joined.
    notification_links: Option<String>,
}

/// Follows the content the roster says is presented. The one that started last is shown.
#[derive(Default)]
pub(super) struct AnnouncedShares {
    sessions: Vec<Session>,
    /// Ended by Teams while the roster still lists it.
    ended: Vec<String>,
}

#[derive(Default)]
struct RosterChange {
    started: Vec<AnnouncedShare>,
    gone: Vec<String>,
    shown_gone: bool,
    handed_over: bool,
}

impl AnnouncedShares {
    fn follow(&mut self, listed: Vec<AnnouncedShare>) -> RosterChange {
        let mut change = RosterChange::default();
        let is_listed = |id: &String| listed.iter().any(|share| &share.correlation_id == id);
        self.ended.retain(is_listed);
        change.shown_gone = self
            .sessions
            .last()
            .is_some_and(|session| !is_listed(&session.correlation_id));
        self.sessions.retain(|session| {
            let stays = is_listed(&session.correlation_id);
            if !stays {
                change.gone.push(session.content.session_id.clone());
            }
            stays
        });
        for share in listed {
            if self.ended.contains(&share.correlation_id) {
                continue;
            }
            if let Some(index) = self.position(&share.correlation_id) {
                let session = &mut self.sessions[index];
                if session.listed_presenter != share.presenter {
                    session.listed_presenter = share.presenter.clone();
                    session.content.presenter = Some(share.presenter);
                    change.handed_over |= self.is_shown(index);
                }
            } else if let Some(content) = content_share(&share.update()) {
                self.sessions.push(Session {
                    correlation_id: share.correlation_id.clone(),
                    deck: is_deck(&share.identifier),
                    listed_presenter: share.presenter.clone(),
                    content,
                    sequence: None,
                    notification_links: None,
                });
                change.started.push(share);
            }
        }
        change
    }

    fn position(&self, correlation_id: &str) -> Option<usize> {
        self.sessions
            .iter()
            .position(|session| session.correlation_id == correlation_id)
    }

    /// The session a callback is about. Teams web ignores callbacks for sessions it does not know.
    fn named_in(&self, body: &Value) -> Option<usize> {
        let text = |key| find_key(body, key).and_then(Value::as_str);
        match text("contentSharingCorrelationId") {
            Some(id) => self.position(id),
            None => {
                let id = text("sessionId")?;
                self.sessions
                    .iter()
                    .position(|session| session.content.session_id == id)
            }
        }
    }

    fn is_shown(&self, index: usize) -> bool {
        index + 1 == self.sessions.len()
    }

    /// Whether the update changes what is shown.
    fn update(&mut self, body: &Value) -> bool {
        let Some(index) = self.named_in(body) else {
            return false;
        };
        let session = &mut self.sessions[index];
        if let Some(sequence) = find_key(body, "sequenceNumber").and_then(Value::as_i64) {
            if session.sequence.is_some_and(|newest| sequence <= newest) {
                return false;
            }
            session.sequence = Some(sequence);
        }
        update_content_share(&mut session.content, session.deck, body);
        self.is_shown(index)
    }

    /// The session that ended and whether it was shown.
    fn end(&mut self, body: &Value) -> Option<(String, bool)> {
        let index = self.named_in(body)?;
        let was_shown = self.is_shown(index);
        let session = self.sessions.remove(index);
        self.ended.push(session.correlation_id);
        Some((session.content.session_id, was_shown))
    }

    fn shown(&self) -> Option<&ContentShare> {
        self.sessions.last().map(|session| &session.content)
    }
}

/// The answer to joining the content with this correlation ID.
pub(super) struct JoinedShare {
    correlation_id: String,
    links: CallbackLinks,
    answer: Result<Value>,
}

/// Teams announces content only in the roster. Its updates go to those who join it.
pub(super) fn follow(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
) {
    let listed = s.roster.announced_shares(&s.participant.participant_id);
    let change = s.announced_shares.follow(listed);
    if change.started.is_empty() && change.gone.is_empty() && !change.handed_over {
        return;
    }
    timeline.record(
        "shared content",
        format!(
            "{} started, {} ended in the roster",
            change.started.len(),
            change.gone.len()
        ),
    );
    for session_id in &change.gone {
        s.share_takeover
            .on_content_share_ended(&json!({"sessionId": session_id}));
    }
    let taken_over = !change.started.is_empty() || change.handed_over;
    if taken_over || change.shown_gone {
        show(s, options, live, control, timeline, taken_over);
    }
    for share in change.started {
        join(s, share);
    }
}

fn join(s: &DriveState, share: AnnouncedShare) {
    let remote = s.remote.clone();
    let links = s.links.clone();
    let joined = s.joined_shares_tx.clone();
    tokio::spawn(async move {
        let body = join_content_share_body(&remote.participant, &links);
        let answer = remote
            .signaling
            .post_json_body("POST contentSharing join", &share.controller, body)
            .await;
        let _ = joined.send(JoinedShare {
            correlation_id: share.correlation_id,
            links,
            answer,
        });
    });
}

pub(super) fn on_joined(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
    joined: JoinedShare,
) {
    let answer = match joined.answer {
        Ok(answer) => answer,
        // The roster said enough to show the content. Only its updates are missing.
        Err(error) => {
            timeline.record("joining shared content failed", error.to_string());
            return;
        }
    };
    let Some(index) = s.announced_shares.position(&joined.correlation_id) else {
        return;
    };
    let session = &mut s.announced_shares.sessions[index];
    session.notification_links = answer["links"]["notificationLinks"]
        .as_str()
        .map(str::to_owned);
    // An update that overtook the answer is newer.
    if session.sequence.is_none() {
        update_content_share(&mut session.content, session.deck, &answer);
        if s.announced_shares.is_shown(index) {
            show(s, options, live, control, timeline, true);
        }
    }
    if joined.links != s.links {
        refresh_links(s);
    }
}

/// Our callback address may have changed.
pub(super) fn move_to(s: &mut DriveState, links: CallbackLinks) {
    if links != s.links {
        s.links = links;
        refresh_links(s);
    }
}

fn refresh_links(s: &DriveState) {
    for session in &s.announced_shares.sessions {
        let Some(url) = session.notification_links.clone() else {
            continue;
        };
        let remote = s.remote.clone();
        let body = content_share_links_body(&remote.participant, &s.links);
        tokio::spawn(async move {
            let label = "POST contentSharing notificationLinks";
            let _ = remote.signaling.post_json(label, &url, body).await;
        });
    }
}

pub(super) fn on_update(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
    body: &Value,
) {
    if s.announced_shares.update(body) {
        show(s, options, live, control, timeline, true);
    }
}

pub(super) fn on_end(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
    body: &Value,
) {
    let Some((session_id, was_shown)) = s.announced_shares.end(body) else {
        return;
    };
    s.share_takeover
        .on_content_share_ended(&json!({"sessionId": session_id}));
    if was_shown {
        show(s, options, live, control, timeline, false);
    }
}

/// `taken_over`: somebody did something with the shown content. Otherwise it only comes back
/// because newer content ended, which must not stop our own share.
fn show(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
    taken_over: bool,
) {
    let content = s.announced_shares.shown().cloned();
    let conference_share_live = s.layout == Layout::Conference && s.local_video.share_live();
    if s.share_takeover.on_content_share_update(
        content.as_ref(),
        &s.own_mri,
        taken_over && conference_share_live,
        taken_over && (s.local_hold || s.hold_asked()),
    ) {
        commands::stop_mixer_share(
            s,
            options,
            live,
            control,
            timeline,
            ShareEnd::Takeover(ShareStolenReason::RemoteContentShare),
        );
    }
    let content = content.filter(ContentShare::is_supported);
    if s.content_share != content {
        s.content_share = content.clone();
        control.send(CallUpdate::Whiteboard(content));
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;

    use super::*;
    use crate::roster::Roster;

    fn listed(shares: &[(&str, &str)]) -> Vec<AnnouncedShare> {
        listed_as("ppt", shares)
    }

    fn listed_as(kind: &str, shares: &[(&str, &str)]) -> Vec<AnnouncedShare> {
        roster_with(kind, shares).announced_shares("mine")
    }

    fn roster_with(kind: &str, shares: &[(&str, &str)]) -> Roster {
        let mut roster = Roster::default();
        for (version, (presenter, id)) in (1u64..).zip(shares) {
            let identifier = base64::engine::general_purpose::STANDARD.encode(
                json!({"type": kind, "name": id, "webUrl": "https://example.com"}).to_string(),
            );
            let endpoint = json!({
                "participantId": id,
                "call": {},
                "contentSharing": {"sessionInformation": {
                    "role": "presenter",
                    "contentSharingCorrelationId": id,
                    "contentSharingSessionId": format!("session-{id}"),
                    "identifier": identifier,
                }},
            });
            roster.apply(&json!({"type": "Delta", "sequenceNumber": version, "participants": {
                (*presenter): {"version": version, "state": "active", "endpoints": {"ep": endpoint}},
            }}));
        }
        assert_eq!(roster.members().len(), shares.len());
        roster
    }

    fn shown(shares: &AnnouncedShares) -> &str {
        shares.shown().map_or("nothing", |share| &share.subject)
    }

    #[test]
    fn the_roster_says_what_this_device_presents() {
        let roster = roster_with("whiteboard", &[("me", "mine"), ("ana", "a")]);
        assert!(roster.presents_content("mine", "MINE"));
        assert!(!roster.presents_content("mine", "a"), "by somebody else");
    }

    #[test]
    fn the_newest_content_shows_and_the_older_comes_back_after_it() {
        let mut shares = AnnouncedShares::default();
        assert_eq!(shares.follow(listed(&[("ana", "a")])).started.len(), 1);
        assert_eq!(shown(&shares), "a");
        assert!(shares.follow(listed(&[("ana", "a")])).started.is_empty());
        let both = [("ana", "a"), ("bo", "b")];
        assert_eq!(shares.follow(listed(&both)).started.len(), 1);
        assert_eq!(shown(&shares), "b");
        let change = shares.follow(listed(&[("ana", "a")]));
        assert_eq!(change.gone, ["session-b"]);
        assert!(change.shown_gone);
        assert!(change.started.is_empty(), "it is joined already");
        assert_eq!(shown(&shares), "a");
        assert_eq!(shares.follow(listed(&[])).gone, ["session-a"]);
        assert_eq!(shown(&shares), "nothing");
    }

    #[test]
    fn a_callback_for_other_content_leaves_the_shown_one_alone() {
        let mut shares = AnnouncedShares::default();
        let both = [("ana", "a"), ("bo", "b")];
        shares.follow(listed(&both));
        let older = json!({"contentSharingCorrelationId": "a", "subject": "a2"});
        assert!(!shares.update(&older));
        assert_eq!(shown(&shares), "b");
        // Teams names the session at the end of a share, but nothing to match is no match.
        assert!(shares.end(&Value::Null).is_none());
        assert!(shares.end(&older).is_some());
        assert_eq!(shown(&shares), "b");
        assert!(!shares.update(&older), "it does not come back");
        assert!(shares.follow(listed(&both)).started.is_empty());
        assert!(shares.end(&json!({"sessionId": "session-b"})).is_some());
        assert_eq!(shown(&shares), "nothing");
        shares.follow(listed(&[]));
        assert_eq!(shares.follow(listed(&both)).started.len(), 2);
    }

    #[test]
    fn an_update_that_arrives_late_is_dropped() {
        let mut shares = AnnouncedShares::default();
        shares.follow(listed(&[("ana", "a")]));
        let update = |sequence: i64| {
            json!({
                "contentSharingCorrelationId": "a",
                "sequenceNumber": sequence,
                "subject": format!("version {sequence}"),
            })
        };
        assert!(shares.update(&update(3)));
        assert!(!shares.update(&update(2)));
        assert_eq!(shown(&shares), "version 3");
    }

    #[test]
    fn another_presenter_of_the_same_content_does_not_start_it_again() {
        let mut shares = AnnouncedShares::default();
        shares.follow(listed(&[("ana", "a")]));
        let change = shares.follow(listed(&[("bo", "a")]));
        assert!(change.handed_over && change.started.is_empty() && change.gone.is_empty());
        assert_eq!(shares.shown().unwrap().presenter.as_deref(), Some("bo"));
        // Cem took control and the roster does not know it yet.
        let update = json!({"contentSharingCorrelationId": "a", "presenter": {"id": "cem"}});
        assert!(shares.update(&update));
        assert!(!shares.follow(listed(&[("bo", "a")])).handed_over);
        assert_eq!(shares.shown().unwrap().presenter.as_deref(), Some("cem"));
    }

    #[test]
    fn drawing_on_a_shared_screen_and_content_of_this_device_are_not_shown() {
        let mut shares = AnnouncedShares::default();
        shares.follow(listed_as("annotation", &[("ana", "a")]));
        assert_eq!(shown(&shares), "nothing");
        assert!(listed(&[("me", "mine")]).is_empty());
    }
}
