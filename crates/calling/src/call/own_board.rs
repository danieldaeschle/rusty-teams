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
use crate::whiteboard::{self, BoardAddress, ContentShare, StageApp};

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

/// What everybody in the meeting gets on the stage.
pub(super) enum OnStage {
    Board { title: String },
    App(StageApp),
}

impl OnStage {
    fn failed_notice(&self) -> &'static str {
        match self {
            OnStage::Board { .. } => WHITEBOARD_OPEN_FAILED_NOTICE,
            OnStage::App(_) => APP_SHARE_FAILED_NOTICE,
        }
    }

    fn meetings_only_notice(&self) -> &'static str {
        match self {
            OnStage::Board { .. } => WHITEBOARDS_MEETINGS_ONLY_NOTICE,
            OnStage::App(_) => APP_SHARE_FAILED_NOTICE,
        }
    }
}

/// The board or app that we share. It ends when this goes away or when Teams ends it.
pub(super) struct OwnBoard {
    /// `None` is a whiteboard.
    app: Option<StageApp>,
    /// What this one replaces. It still needs Teams' answers to end itself.
    before: Option<Box<OwnBoard>>,
    messages: UnboundedSender<Message>,
    correlation_id: String,
    listed: bool,
}

impl OwnBoard {
    fn tell(&self, message: Message) -> bool {
        self.messages.send(message).is_ok()
    }

    fn answer(&self, message: fn(Value) -> Message, body: &Value) {
        self.tell(message(body.clone()));
        if let Some(before) = &self.before {
            before.answer(message, body);
        }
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
    what: OnStage,
    control: &mut CallControl,
) {
    let Some(target) = s.meeting_target.clone() else {
        control.send(CallUpdate::Notice(what.meetings_only_notice().into()));
        if let OnStage::App(app) = what {
            control.send(CallUpdate::AppNotShared(app));
        }
        return;
    };
    let app = match &what {
        OnStage::App(app) => Some(app.clone()),
        OnStage::Board { .. } => None,
    };
    let before = s.own_board.take_if(|board| board.app != app);
    if is_shared(s) {
        return;
    }
    let (messages, inbox) = unbounded_channel();
    let correlation_id = uuid::Uuid::new_v4().to_string();
    let replaced = before.as_ref().map(|board| board.messages.clone());
    s.own_board = Some(OwnBoard {
        app,
        before: before.map(Box::new),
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
    tokio::spawn(async move {
        if let Some(replaced) = replaced {
            let _ = replaced.send(Message::Stop);
            // Its end would otherwise clear what we share next.
            replaced.closed().await;
        }
        share.run(what, inbox).await;
    });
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
    answer(s, Message::Started, &body);
}

pub(super) fn on_refused(s: &DriveState, body: Value) {
    answer(s, Message::Refused, &body);
}

pub(super) fn on_ended(s: &DriveState, body: &Value) {
    answer(s, Message::Ended, body);
}

/// Our callback address may have changed.
pub(super) fn move_to(s: &DriveState, links: CallbackLinks) {
    tell(s, Message::MovedTo(links));
}

fn answer(s: &DriveState, message: fn(Value) -> Message, body: &Value) {
    if let Some(board) = &s.own_board {
        board.answer(message, body);
    }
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
    async fn run(mut self, what: OnStage, mut inbox: UnboundedReceiver<Message>) {
        let Some(shared) = self.content(&what).await else {
            self.failed(&what);
            return;
        };
        if !self.start(shared, &what, &mut inbox).await {
            if let OnStage::App(app) = what {
                let _ = self.updates.send(CallUpdate::AppNotShared(app));
            }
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

    /// What is on the stage, with the words that tell Teams about it.
    async fn content(&self, what: &OnStage) -> Option<(ContentShare, String)> {
        let mut share = ContentShare {
            session_id: String::new(),
            presenter: Some(self.remote.participant.mri.clone()),
            subject: String::new(),
            url: None,
            whiteboard: false,
            app_id: None,
            pass_through: None,
        };
        let identifier = match what {
            OnStage::Board { title } => {
                let board = whiteboard::fetch_board(&self.session, &self.target, title);
                let board = board.await.ok()?;
                let me = &self.remote.participant.mri;
                let user_id = me.rsplit(':').next().unwrap_or(me);
                let address =
                    whiteboard::started_address(&board.url, &self.target, user_id).ok()?;
                let identifier =
                    whiteboard::sharing_identifier(&address, &board.share_url, &self.target);
                share.url = Some(address);
                share.whiteboard = true;
                identifier
            }
            OnStage::App(app) => {
                share.subject = app.name.clone();
                share.url = Some(app.url.clone());
                share.app_id = Some(app.app_id.clone());
                whiteboard::app_identifier(app, &self.target)
            }
        };
        Some((share, identifier))
    }

    /// Whether it is shared now.
    async fn start(
        &mut self,
        (mut share, identifier): (ContentShare, String),
        what: &OnStage,
        inbox: &mut UnboundedReceiver<Message>,
    ) -> bool {
        let body = share_content_body(&self.remote.participant, &identifier, &self.callbacks);
        let asked = (self.remote.signaling)
            .share_content(&self.remote.conversation, &self.correlation_id, body)
            .await;
        if asked.is_err() {
            return self.failed(what);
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
            return !stopped && self.failed(what);
        };
        self.links = find_key(&body, "contentSharing")
            .map(|started| started["links"].clone())
            .unwrap_or_default();
        if stopped {
            self.end().await;
            return false;
        }
        let session_id = find_key(&body, "sessionId").and_then(Value::as_str);
        session_id
            .unwrap_or(&self.correlation_id)
            .clone_into(&mut share.session_id);
        self.tell_shared(Some(share));
        true
    }

    fn failed(&self, what: &OnStage) -> bool {
        let notice = what.failed_notice().into();
        let _ = self.updates.send(CallUpdate::Notice(notice));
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
            app: None,
            before: None,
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

    #[test]
    fn a_share_that_is_replaced_while_it_starts_still_gets_its_answer() {
        let board = |before| {
            let (messages, inbox) = unbounded_channel();
            let board = OwnBoard {
                app: None,
                before,
                messages,
                correlation_id: String::new(),
                listed: false,
            };
            (board, inbox)
        };
        let (first, mut first_inbox) = board(None);
        let (second, mut second_inbox) = board(Some(Box::new(first)));
        second.answer(Message::Started, &Value::Null);
        second.tell(Message::Stop);
        assert!(matches!(first_inbox.try_recv(), Ok(Message::Started(_))));
        assert!(first_inbox.try_recv().is_err());
        assert!(matches!(second_inbox.try_recv(), Ok(Message::Started(_))));
    }
}
