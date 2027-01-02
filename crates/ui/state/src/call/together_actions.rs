use std::time::Duration;

use app_base::ui_locale::{tr, tr_with};
use calling::CallCommand;
use calling::signaling::Callee;
use calling::together::{Seats, TOGETHER_BOT_MRI, TogetherNews};
use gpui_kit::*;

use super::model::CallModel;
use super::together::{Scene, Together};
use crate::app_state::AppState;

/// Teams gives the bot this long to join.
const BOT_TIMEOUT: Duration = Duration::from_secs(45);

impl AppState {
    pub fn start_together_mode(&mut self, cx: &mut Context<Self>) {
        let Some(call) = (self.call.as_mut()).filter(|call| call.model.can_use_together()) else {
            return;
        };
        let call_id = call.id;
        let on_its_way = call.model.together.shown || call.model.together.bot_here;
        call.model.together.shown = true;
        if !on_its_way {
            call.model.together.tries += 1;
        }
        let this_try = call.model.together.tries;
        if call.model.together.bot_here && !call.model.together.has_panorama {
            call.model.set_content_aside(true);
        }
        self.sync_video_wants();
        cx.notify();
        if on_its_way {
            return;
        }
        self.send_call_command(CallCommand::Invite {
            callees: vec![Callee {
                mri: TOGETHER_BOT_MRI.to_owned(),
                display_name: String::new(),
            }],
            group_thread: None,
            room_code: None,
        });
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(BOT_TIMEOUT).await;
            this.update(cx, |state, cx| {
                let Some(call) = state.call.as_mut().filter(|call| {
                    let together = &call.model.together;
                    call.id == call_id && together.tries == this_try && together.shown
                }) else {
                    return;
                };
                if !call.model.together.bot_here {
                    state.together_mode_failed(cx);
                } else if !call.model.together.has_panorama && call.model.has_content() {
                    call.model.set_content_aside(true);
                    state.sync_video_wants();
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn together_mode_failed(&mut self, cx: &mut Context<Self>) {
        if self.leave_together_mode(cx) {
            self.raise_notice(tr("calls.together.unavailable"), None, cx);
        }
    }

    /// Only this window goes back to the people. The bot leaves by itself when nobody looks.
    pub fn leave_together_mode(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(call) = (self.call.as_mut()).filter(|call| call.model.together.shown) else {
            return false;
        };
        call.model.together.shown = false;
        self.sync_video_wants();
        cx.notify();
        true
    }

    pub fn choose_together_scene(&mut self, scene: &Scene) {
        if (self.call.as_ref()).is_some_and(|call| call.model.can_choose_scene()) {
            self.send_call_command(CallCommand::ChooseTogetherScene(scene.url()));
        }
    }

    pub fn set_together_for_all(&mut self, on: bool) {
        if (self.call.as_ref()).is_some_and(|call| call.model.can_apply_together_for_all()) {
            self.send_call_command(CallCommand::TogetherForAll(on));
        }
    }

    pub(super) fn tell_together_scene(&mut self, news: TogetherNews, cx: &mut Context<Self>) {
        let Some(call) = self.call.as_mut() else {
            return;
        };
        let text = match news {
            TogetherNews::SceneRefused => tr("calls.together.scene_failed"),
            TogetherNews::Scene { id, by } => {
                call.model.together.scene = Some(id);
                match by.filter(|_| call.model.together.shown) {
                    None => {
                        cx.notify();
                        return;
                    }
                    Some(by) if Some(&by) == call.model.own_mri.as_ref() => {
                        tr("calls.together.scene_changed")
                    }
                    Some(by) => match name_of(&call.model, &by) {
                        Some(name) => {
                            tr_with("calls.together.scene_changed_by", &[("name", &name)])
                        }
                        None => return,
                    },
                }
            }
        };
        self.raise_notice(text, None, cx);
    }

    pub(super) fn seat_together(&mut self, seats: Seats, cx: &mut Context<Self>) {
        if let Some(call) = self.call.as_mut()
            && call.model.together.seats != seats
        {
            call.model.together.seats = seats;
            cx.notify();
        }
    }

    pub(super) fn tell_together_changes(&mut self, before: &Together, cx: &mut Context<Self>) {
        let Some(model) = self.call.as_ref().map(|call| &call.model) else {
            return;
        };
        let now = &model.together;
        let text = match (&before.for_all, &now.for_all) {
            (None, Some(by)) if Some(by) == model.own_mri.as_ref() => {
                tr("calls.together.applied_for_all")
            }
            (None, Some(by)) => match name_of(model, by) {
                Some(name) => tr_with("calls.together.applied_by", &[("name", &name)]),
                None => tr("calls.together.applied_for_all"),
            },
            _ if before.shown && !now.shown => tr("calls.together.stopped"),
            _ => return,
        };
        self.raise_notice(text, None, cx);
    }
}

fn name_of(model: &CallModel, mri: &str) -> Option<String> {
    let tile = model.tiles.iter().find(|tile| tile.mri == mri)?;
    (!tile.name.is_empty()).then(|| tile.name.clone())
}
