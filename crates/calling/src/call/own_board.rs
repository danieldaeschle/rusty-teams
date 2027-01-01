use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::setup::DriveState;
use super::teardown::RemoteCall;
use super::*;
use crate::signaling::{
    MeetingTarget, board_state_body, content_share_links_body, end_content_share_body,
    share_content_body,
};
use crate::trouter_events::find_key;
use crate::whiteboard::{self, BoardAddress, ContentShare};

/// `addModalityTimeoutSec` in the web client.
const START_TIMEOUT: Duration = Duration::from_secs(40);
const CONTROLLER: &str = "contentSharingController";
const UPDATE_STATE: &str = "updateSessionState";
const NOTIFICATION_LINKS: &str = "notificationLinks";

enum Message {
    /// The answer to our request: Teams takes it at once and says later whether it worked.
    Started(Value),
    Refused(Value),
    Ended(Value),
    /// The roster does not name us as its presenter any more.
    Unlisted,
    Address(BoardAddress),
    MovedTo(CallbackLinks),
    Stop,
}

/// The board that we share. It ends when this goes away or when Teams ends it.
pub(super) struct OwnBoard {
    messages: UnboundedSender<Message>,
    correlation_id: String,
    listed: bool,
}

impl OwnBoard {
    fn tell(&self, message: Message) -> bool {
        self.messages.send(message).is_ok()
    }

    /// Somebody else who presents can end our session, and then only the roster may say so.
    fn follow(&mut self, listed: bool) {
        if self.listed && !listed {
            self.tell(Message::Unlisted);
        }
        self.listed = listed;
    }
}

pub(super) fn is_shared(s: &DriveState) -> bool {
    (s.own_board.as_ref()).is_some_and(|board| !board.messages.is_closed())
}

pub(super) fn start(
    s: &mut DriveState,
    session: Session,
    title: String,
    control: &mut CallControl,
) {
    let Some(target) = s.meeting_target.clone() else {
        control.send(CallUpdate::Notice(WHITEBOARDS_MEETINGS_ONLY_NOTICE.into()));
        return;
    };
    if is_shared(s) {
        return;
    }
    let (messages, inbox) = unbounded_channel();
    let correlation_id = uuid::Uuid::new_v4().to_string();
    s.own_board = Some(OwnBoard {
        messages,
        correlation_id: correlation_id.clone(),
        listed: false,
    });
    let share = Share {
        session,
        remote: s.remote.clone(),
        callbacks: s.links.clone(),
        target,
        correlation_id,
        updates: control.updates(),
        links: Value::Null,
        sequence: 0,
    };
    tokio::spawn(share.run(title, inbox));
}

pub(super) fn stop(s: &mut DriveState) {
    if let Some(board) = s.own_board.take() {
        board.tell(Message::Stop);
    }
}

pub(super) fn follow_roster(s: &mut DriveState) {
    if let Some(board) = &mut s.own_board {
        let me = &s.participant.participant_id;
        board.follow(s.roster.presents_content(me, &board.correlation_id));
    }
}

pub(super) fn change_address(s: &DriveState, address: BoardAddress) {
    tell(s, Message::Address(address));
}

pub(super) fn on_started(s: &DriveState, body: Value) {
    tell(s, Message::Started(body));
}

pub(super) fn on_refused(s: &DriveState, body: Value) {
    tell(s, Message::Refused(body));
}

pub(super) fn on_ended(s: &DriveState, body: &Value) {
    tell(s, Message::Ended(body.clone()));
}

/// Our callback address may have changed.
pub(super) fn move_to(s: &DriveState, links: CallbackLinks) {
    tell(s, Message::MovedTo(links));
}

fn tell(s: &DriveState, message: Message) {
    if let Some(board) = &s.own_board {
        board.tell(message);
    }
}

struct Share {
    session: Session,
    remote: RemoteCall,
    callbacks: CallbackLinks,
    target: MeetingTarget,
    correlation_id: String,
    updates: UnboundedSender<CallUpdate>,
    /// Where Teams takes changes of the session, once it has started.
    links: Value,
    sequence: u32,
}

impl Share {
    async fn run(mut self, title: String, mut inbox: UnboundedReceiver<Message>) {
        if !self.start(&title, &mut inbox).await {
            return;
        }
        while let Some(message) = inbox.recv().await {
            match message {
                Message::Address(address) => self.pass_on(address).await,
                Message::MovedTo(links) => self.move_to(links).await,
                Message::Ended(body) if self.is_about_us(&body) => {
                    self.tell_shared(None);
                    return;
                }
                Message::Unlisted => {
                    self.tell_shared(None);
                    return;
                }
                Message::Stop => break,
                _ => {}
            }
        }
        // Before the request: by its answer another share can be on.
        self.tell_shared(None);
        self.end().await;
    }

    /// Whether the board is shared now.
    async fn start(&mut self, title: &str, inbox: &mut UnboundedReceiver<Message>) -> bool {
        let Ok(board) = whiteboard::fetch_board(&self.session, &self.target, title).await else {
            return self.failed();
        };
        let me = &self.remote.participant.mri;
        let user_id = me.rsplit(':').next().unwrap_or(me);
        let Ok(address) = whiteboard::started_address(&board.url, &self.target, user_id) else {
            return self.failed();
        };
        let identifier = whiteboard::sharing_identifier(&address, &board.share_url, &self.target);
        let body = share_content_body(&self.remote.participant, &identifier, &self.callbacks);
        let asked = (self.remote.signaling)
            .share_content(&self.remote.conversation, &self.correlation_id, body)
            .await;
        if asked.is_err() {
            return self.failed();
        }
        let mut stopped = false;
        let answer = tokio::time::timeout(START_TIMEOUT, async {
            loop {
                match inbox.recv().await? {
                    Message::Started(body) if self.is_about_us(&body) => return Some(body),
                    Message::Refused(body) if self.is_about_us(&body) => return None,
                    Message::MovedTo(links) => self.callbacks = links,
                    Message::Stop => stopped = true,
                    _ => {}
                }
            }
        });
        let Some(body) = answer.await.ok().flatten() else {
            return !stopped && self.failed();
        };
        self.links = find_key(&body, "contentSharing")
            .map(|started| started["links"].clone())
            .unwrap_or_default();
        if stopped {
            self.end().await;
            return false;
        }
        let session_id = find_key(&body, "sessionId").and_then(Value::as_str);
        self.tell_shared(Some(ContentShare {
            session_id: session_id.unwrap_or(&self.correlation_id).to_owned(),
            presenter: Some(self.remote.participant.mri.clone()),
            subject: String::new(),
            url: Some(address),
            whiteboard: true,
            pass_through: None,
        }));
        true
    }

    fn failed(&self) -> bool {
        let _ = self
            .updates
            .send(CallUpdate::Notice(WHITEBOARD_OPEN_FAILED_NOTICE.into()));
        false
    }

    fn tell_shared(&self, share: Option<ContentShare>) {
        let _ = self.updates.send(CallUpdate::OwnBoard(share));
    }

    fn is_about_us(&self, body: &Value) -> bool {
        find_key(body, "contentSharingCorrelationId")
            .and_then(Value::as_str)
            .is_some_and(|id| id.eq_ignore_ascii_case(&self.correlation_id))
    }

    fn link(&self, name: &str) -> Option<&str> {
        self.links[name].as_str()
    }

    /// Everybody else waits for the address of the file. Teams keeps it for the next time too.
    async fn pass_on(&mut self, address: BoardAddress) {
        self.sequence += 1;
        let body = board_state_body(&self.remote.participant, self.sequence, &address);
        if let Some(url) = self.link(UPDATE_STATE) {
            let label = "POST contentSharing sessionState";
            let _ = self.remote.signaling.post_json(label, url, body).await;
        }
        let _ = whiteboard::store_board(&self.session, &self.target, &address.url).await;
    }

    async fn move_to(&mut self, links: CallbackLinks) {
        self.callbacks = links;
        if let Some(url) = self.link(NOTIFICATION_LINKS) {
            let body = content_share_links_body(&self.remote.participant, &self.callbacks);
            let label = "POST contentSharing notificationLinks";
            let _ = self.remote.signaling.post_json(label, url, body).await;
        }
    }

    async fn end(&self) {
        if let Some(url) = self.link(CONTROLLER) {
            let body = end_content_share_body(&self.remote.participant);
            let _ = self.remote.signaling.delete_json(url, body).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_board_ends_when_the_roster_drops_it_but_not_before_it_was_listed() {
        let (messages, mut inbox) = unbounded_channel();
        let mut board = OwnBoard {
            messages,
            correlation_id: "ours".into(),
            listed: false,
        };
        board.follow(false);
        board.follow(true);
        board.follow(true);
        assert!(inbox.try_recv().is_err());
        board.follow(false);
        assert!(matches!(inbox.try_recv(), Ok(Message::Unlisted)));
        board.follow(false);
        assert!(inbox.try_recv().is_err(), "it is told once");
    }
}
