//! The whiteboard or app that somebody shares in the call, as a page for the call window.

use std::future::Future;
use std::sync::Arc;

use crate::account_context::TeamsContext;
use app_base::task_dialog::sdk::{self, HostContext, HostPage};
use calling::whiteboard::{
    BoardAddress, BoardViewer, board_page, browser_page, fetch_board, store_board,
};
use calling::{CallCommand, MeetingTarget};
use gpui_kit::Context;
use serde_json::Value;
use session::Session;
use store::ChatRecord;
use teams_core::AppTab;
use url::Url;

use crate::app_page::{HostedPage, Opened, Place, page_of};
use crate::app_state::AppState;
use crate::backend::Engine;
use crate::call::join::meeting_target;
use crate::task_dialog::fetch_identity;

const BOARD_TAB: &str = "whiteboard";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedBoard {
    pub session_id: String,
    pub url: String,
    pub pass_through: Option<String>,
    /// `None` is a whiteboard.
    app_id: Option<String>,
    /// We share it: our page makes the board's file and tells where it is.
    pub is_own: bool,
    pub thread_id: String,
    /// `None` is the own tenant.
    meeting_tenant_id: Option<String>,
}

#[derive(Clone)]
pub struct BoardPage {
    pub html: String,
    pub context: HostContext,
}

impl SharedBoard {
    pub fn is_app(&self) -> bool {
        self.app_id.is_some()
    }
}

impl AppState {
    /// `None` also where no web page can be shown in the window: there the board opens in the
    /// browser.
    pub fn shared_board(&self) -> Option<SharedBoard> {
        self.web_pages.as_ref()?;
        let call = self.call.as_ref()?;
        let share = call.model.shared_board()?;
        let url = share.url.as_deref()?;
        // The page of an app is checked against the app when it opens.
        if share.app_id.is_none() && !sdk::is_whiteboard_page(url)
            || share.app_id.is_some() && !self.hosts_app_pages()
        {
            return None;
        }
        let meeting = call.meeting_target.as_ref();
        let thread_id = meeting.map(|meeting| meeting.thread_id.as_str());
        Some(SharedBoard {
            session_id: share.session_id.clone(),
            url: url.to_owned(),
            pass_through: share.pass_through.clone(),
            app_id: share.app_id.clone(),
            is_own: call.model.shows_own_board(),
            thread_id: thread_id.or_else(|| call.chat_thread())?.to_owned(),
            meeting_tenant_id: meeting.map(|meeting| meeting.tenant_id.clone()),
        })
    }
}

impl AppState {
    pub fn can_share_board(&self) -> bool {
        self.web_pages.is_some()
            && (self.call.as_ref()).is_some_and(|call| call.model.can_open_whiteboard())
    }

    pub fn share_call_board(&mut self, cx: &mut Context<Self>) {
        self.set_call_share_menu(false, cx);
        let Some(call) = self.call.as_ref().filter(|_| self.can_share_board()) else {
            return;
        };
        let title = call.model.title.clone();
        self.send_call_command(CallCommand::ShareBoard { title });
    }

    pub fn change_board_address(&mut self, url: String, pass_through: Option<String>) {
        let address = BoardAddress { url, pass_through };
        self.send_call_command(CallCommand::BoardAddress(address));
    }
}

/// The board of a meeting chat, for its Whiteboard tab.
#[derive(Clone)]
pub struct ChatBoard {
    pub board: SharedBoard,
    target: MeetingTarget,
    session: Arc<Session>,
}

impl ChatBoard {
    pub fn browser_url(&self) -> String {
        browser_page(&self.board.url)
    }

    /// The page made the file of the board. The next one who opens it has to get the same one.
    pub async fn keep_address(self, url: String) {
        let _ = store_board(&self.session, &self.target, &url).await;
    }
}

impl AppState {
    /// Every meeting chat has the tab, as in Teams.
    pub fn can_show_board_tab(&self, chat_id: &str) -> bool {
        self.mode.context != TeamsContext::Personal
            && (self.sidebar.chats.iter())
                .any(|chat| chat.id == chat_id && chat.kind.eq_ignore_ascii_case("meeting"))
    }

    pub fn find_chat_board(
        &self,
        chat_id: &str,
    ) -> impl Future<Output = Option<ChatBoard>> + Send + use<> {
        let access = self.engine.clone().zip(self.live_session.clone());
        let chat = self.sidebar.chats.iter().find(|chat| chat.id == chat_id);
        let title = chat.map(ChatRecord::display_title).unwrap_or_default();
        let chat_id = chat_id.to_owned();
        async move {
            let (engine, session) = access?;
            let meeting = engine.meeting_join(&chat_id).await.ok()??;
            let target = meeting_target(&meeting.target?);
            let url = fetch_board(&session, &target, &title).await.ok()?.url;
            Some(ChatBoard {
                board: SharedBoard {
                    session_id: chat_id.clone(),
                    url,
                    pass_through: None,
                    app_id: None,
                    is_own: true,
                    thread_id: chat_id,
                    meeting_tenant_id: Some(target.tenant_id.clone()),
                },
                target,
                session,
            })
        }
    }
}

/// The page of an app that the meeting's chat or the user has, and only on the app's own domains:
/// whoever shares it chose the address, and the page may sign in to the app.
async fn app_on_stage(
    engine: Arc<Engine>,
    board: &SharedBoard,
    app_id: &str,
    meeting: Option<Value>,
) -> Option<BoardPage> {
    let app = engine.app_on_stage(&board.thread_id, app_id).await;
    let app = app
        .inspect_err(|error| log::warn!("app on the stage: {error}"))
        .ok()??;
    let page = AppTab {
        entity_id: String::new(),
        content_url: board.url.clone(),
        scopes: Vec::new(),
    };
    let opened = Opened {
        tab: &page,
        sub_entity_id: None,
        place: Place::Stage(&board.thread_id),
        meeting,
    };
    let HostedPage { html, context, .. } = page_of(engine, &app, opened).await?;
    Some(BoardPage { html, context })
}

/// `meeting` is what an app on the stage may learn about the meeting.
pub async fn shared_board_page(
    engine: Arc<Engine>,
    board: &SharedBoard,
    meeting: Option<Value>,
) -> Option<BoardPage> {
    if let Some(app_id) = &board.app_id {
        return app_on_stage(engine, board, app_id, meeting).await;
    }
    let identity = fetch_identity(Some(engine)).await;
    if identity.user_id.is_empty() || identity.tenant_id.is_empty() {
        return None;
    }
    let viewer = BoardViewer {
        starts_it: board.is_own,
        thread_id: board.thread_id.clone(),
        meeting_tenant_id: (board.meeting_tenant_id.clone())
            .unwrap_or_else(|| identity.tenant_id.clone()),
        user_id: identity.user_id.clone(),
        tenant_id: identity.tenant_id.clone(),
        culture: app_base::ui_locale::active_language(),
    };
    let address = board_page(&board.url, &viewer)?;
    let page_host = Url::parse(&address).ok()?.host_str()?.to_owned();
    let background = crate::theme::background_hex();
    let html = HostPage {
        task_url: &address,
        background,
        token_acquirer_script: &session::token_acquirer_script(),
    }
    .html();
    Some(BoardPage {
        html,
        context: HostContext {
            user_id: identity.user_id,
            user_display_name: identity.display_name,
            tenant_id: identity.tenant_id,
            conversation_id: board.thread_id.clone(),
            app_id: sdk::WHITEBOARD_APP_ID.to_owned(),
            session_id: uuid::Uuid::new_v4().to_string(),
            dark: crate::theme::custom::is_dark(background),
            web_application_resource: None,
            page_host: Some(page_host),
            tab: Some(BOARD_TAB.to_owned()),
            sub_entity_id: None,
            in_meeting: false,
            on_stage: false,
            meeting: Default::default(),
            live_share: false,
            may_go_on_stage: false,
            sets_up_tab: false,
        },
    })
}
