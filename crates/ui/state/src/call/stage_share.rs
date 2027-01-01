//! An app beside the meeting that shows itself to everybody, such as a video that they watch
//! together.

use app_base::task_dialog::sdk::{HostContext, StageCall, StageRefusal, StageWish};
use app_base::ui_locale::tr;
use calling::{CallCommand, ContentShare, StageApp};
use gpui_kit::{Context, Task};
use serde_json::{Value, json};
use teams_core::{ChatApp, MeetingApp};
use tokio::sync::oneshot;

use crate::app_state::AppState;

/// An app on its way to the stage, and the page that waits for it.
pub(super) struct ToStage {
    call_id: u64,
    app: StageApp,
    page: oneshot::Sender<bool>,
}

impl AppState {
    /// Gives what the page is told, for a share once it is on the stage.
    pub fn answer_stage_call(
        &mut self,
        page: &HostContext,
        call: StageCall,
        cx: &mut Context<Self>,
    ) -> Task<Value> {
        let app_id = &page.app_id;
        let answer = match &call.wish {
            StageWish::CanShare => {
                let can_share = self.stage_app(app_id).is_some();
                call.answer(json!({ "doesAppHaveSharePermission": can_share }))
            }
            StageWish::IsShared => {
                let is_shared = self.is_app_shared(app_id);
                let is_own = is_shared && self.shares_app(app_id);
                call.answer(json!({"isAppSharing": is_shared, "isShareInitiator": is_own}))
            }
            StageWish::Stop if self.shares_app(app_id) => {
                self.send_call_command(CallCommand::StopBoard);
                call.answer(true.into())
            }
            StageWish::Stop => call.refuse(StageRefusal::Failed),
            StageWish::Share { url } => match self.share_from_page(app_id, url, cx) {
                Err(why) => call.refuse(why),
                Ok(None) => call.answer(true.into()),
                Ok(Some(shared)) => {
                    return cx.background_executor().spawn(async move {
                        match shared.await {
                            Ok(true) => call.answer(true.into()),
                            _ => call.refuse(StageRefusal::Failed),
                        }
                    });
                }
            },
        };
        Task::ready(answer)
    }

    /// `None` when the page is on the stage already.
    fn share_from_page(
        &mut self,
        app_id: &str,
        url: &str,
        cx: &mut Context<Self>,
    ) -> Result<Option<oneshot::Receiver<bool>>, StageRefusal> {
        let app = self.stage_app(app_id).cloned();
        let app = app.ok_or(StageRefusal::NotForTheStage)?;
        let call = self.call.as_ref().ok_or(StageRefusal::Failed)?;
        let call_id = call.id;
        if !call.model.can_share_app() {
            self.raise_notice(tr("calls.notice.may_not_share"), None, cx);
            return Err(StageRefusal::NotAllowedInMeeting);
        }
        let on_the_way = self.meeting_apps.to_stage.as_ref();
        if on_the_way.is_some_and(|other| other.call_id == call_id) {
            return Err(StageRefusal::TooManyAtOnce);
        }
        if !is_page_of(&app.app, url) {
            self.raise_notice(tr("calls.notice.app_address_refused"), None, cx);
            return Err(StageRefusal::WrongAddress);
        }
        let app = StageApp {
            app_id: app.app.app_id.clone(),
            name: app.name.clone(),
            url: url.to_owned(),
        };
        if self.is_on_stage(&app) {
            return Ok(None);
        }
        let (page, shared) = oneshot::channel();
        self.meeting_apps.to_stage = Some(ToStage {
            call_id,
            app: app.clone(),
            page,
        });
        self.send_call_command(CallCommand::ShareApp(app));
        Ok(Some(shared))
    }

    /// The app as the meeting has it, when one of its pages is made for the stage.
    fn stage_app(&self, app_id: &str) -> Option<&MeetingApp> {
        let apps = &self.meeting_apps;
        let open = apps.open.iter().map(|open| &open.app);
        open.chain(&apps.found)
            .find(|app| app.goes_on_stage && app.app.app_id.eq_ignore_ascii_case(app_id))
    }

    fn is_app_shared(&self, app_id: &str) -> bool {
        let share = self
            .call
            .as_ref()
            .and_then(|call| call.model.shared_board());
        share.is_some_and(|share| is_share_of(share, app_id))
    }

    fn shares_app(&self, app_id: &str) -> bool {
        let call = self.call.as_ref();
        let own = call.and_then(|call| call.model.own_board.as_ref());
        own.is_some_and(|share| is_share_of(share, app_id))
    }

    pub(super) fn app_got_on_stage(&mut self, call_id: u64, share: &ContentShare) {
        let is_it = |app: &StageApp| {
            share.app_id.as_ref() == Some(&app.app_id) && share.url.as_ref() == Some(&app.url)
        };
        self.tell_sharing_page(call_id, is_it, true);
    }

    pub(super) fn app_not_shared(&mut self, call_id: u64, failed: &StageApp) {
        self.tell_sharing_page(call_id, |app| app == failed, false);
    }

    fn tell_sharing_page(
        &mut self,
        call_id: u64,
        is_it: impl Fn(&StageApp) -> bool,
        is_shared: bool,
    ) {
        let is_it = |waiting: &mut ToStage| waiting.call_id == call_id && is_it(&waiting.app);
        if let Some(waiting) = self.meeting_apps.to_stage.take_if(is_it) {
            let _ = waiting.page.send(is_shared);
        }
    }
}

fn is_share_of(share: &ContentShare, app_id: &str) -> bool {
    (share.app_id.as_ref()).is_some_and(|shared| shared.eq_ignore_ascii_case(app_id))
}

/// Everybody's client opens the address, so it has to be one of the app's own.
fn is_page_of(app: &ChatApp, url: &str) -> bool {
    chatsvc::cards::task_url_allowed(&app.valid_domains, url)
}
