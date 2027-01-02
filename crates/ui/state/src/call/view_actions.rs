use std::time::{Duration, Instant};

use calling::{CallCommand, VideoKey};
use gpui_kit::*;

use super::actions::CallChatTarget;
use super::bubbles::{BUBBLE_SHOWN, ChatBubble, push_bubble};
use super::caption_style::{CaptionColor, CaptionHeight, CaptionPosition, CaptionSize};
use super::fullscreen::{FullscreenState, HINT_SHOWN};
use super::side_panel::SIDE_PANEL_WIDTH;
use super::view_settings::{CallLayout, ViewSettings};
use super::{drawn_scale, gallery_page, measured_stage, stage_gallery_cells, video_wants};
use crate::app_state::{AppEvent, AppState};

const CHROME_TOUCH_THROTTLE: Duration = Duration::from_millis(250);
const DEMO_BUBBLE_START: Duration = Duration::from_secs(8);
const DEMO_BUBBLE_EVERY: Duration = Duration::from_secs(7);
const DEMO_BUBBLES: [(&str, &str); 4] = [
    ("Jonas Ortega", "Slides are in the channel now"),
    (
        "Priya Nair",
        "Can you share the release notes with us before we start the demo?",
    ),
    ("Lea Schneider", "Looks good to me, thanks"),
    ("Tobias Klein", "I will join the retro in five minutes"),
];
const TIMER_SLACK: Duration = Duration::from_millis(30);

impl AppState {
    fn change_call_view(&mut self, change: impl FnOnce(&mut ViewSettings), cx: &mut Context<Self>) {
        change(&mut self.call_view);
        self.call_view.hide_me = false;
        self.call_view.save(&self.store);
        if let Some(call) = self.call.as_mut() {
            let hide_me = call.model.view.hide_me;
            call.model.view = self.call_view;
            call.model.view.hide_me = hide_me;
            call.model.refresh_layout(Instant::now());
        }
        self.sync_video_wants();
        cx.notify();
    }

    pub fn set_call_share_as_list(&mut self, as_list: bool, cx: &mut Context<Self>) {
        self.change_call_view(|view| view.share_as_list = as_list, cx);
    }

    pub fn set_call_share_preview_small(&mut self, small: bool, cx: &mut Context<Self>) {
        self.change_call_view(|view| view.share_preview_small = small, cx);
    }

    pub fn set_call_layout(&mut self, layout: CallLayout, cx: &mut Context<Self>) {
        if layout == CallLayout::Together {
            self.start_together_mode(cx);
            return;
        }
        self.leave_together_mode(cx);
        self.change_call_view(|view| view.choose(layout), cx);
    }

    /// Teams: a click on a person during a share brings the people to the center, a click on the
    /// content brings it back.
    pub fn set_call_content_aside(&mut self, aside: bool, cx: &mut Context<Self>) {
        let Some(call) = self.call.as_mut() else {
            return;
        };
        call.model.set_content_aside(aside);
        call.model.refresh_layout(Instant::now());
        self.sync_video_wants();
        cx.notify();
    }

    pub fn turn_call_gallery_page(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(call) = self.call.as_mut() else {
            return;
        };
        let pages = gallery_page(&call.model).pages;
        let page = call.model.gallery_page.min(pages - 1);
        call.model.gallery_page = if forward {
            (page + 1).min(pages - 1)
        } else {
            page.saturating_sub(1)
        };
        self.sync_video_wants();
        cx.notify();
    }

    pub fn toggle_call_hide_no_video(&mut self, cx: &mut Context<Self>) {
        self.change_call_view(|view| view.hide_no_video = !view.hide_no_video, cx);
    }

    pub fn toggle_call_gallery_on_top(&mut self, cx: &mut Context<Self>) {
        self.change_call_view(|view| view.gallery_on_top = !view.gallery_on_top, cx);
    }

    pub fn set_call_caption_size(&mut self, size: CaptionSize, cx: &mut Context<Self>) {
        self.change_call_view(|view| view.caption_size = size, cx);
    }

    pub fn set_call_caption_position(&mut self, position: CaptionPosition, cx: &mut Context<Self>) {
        self.change_call_view(|view| view.caption_position = position, cx);
    }

    pub fn set_call_caption_height(&mut self, height: CaptionHeight, cx: &mut Context<Self>) {
        self.change_call_view(|view| view.caption_height = height, cx);
    }

    pub fn set_call_caption_text_color(&mut self, color: CaptionColor, cx: &mut Context<Self>) {
        self.change_call_view(
            |view| view.caption_colors = view.caption_colors.with_text(color),
            cx,
        );
    }

    pub fn set_call_caption_background(&mut self, color: CaptionColor, cx: &mut Context<Self>) {
        self.change_call_view(
            |view| view.caption_colors = view.caption_colors.with_background(color),
            cx,
        );
    }

    /// Sets the width of the call side panels while the user drags their
    /// edge. [`AppState::save_call_side_panel_width`] stores it once the
    /// drag ends.
    pub fn set_call_side_panel_width(&mut self, width: f32, cx: &mut Context<Self>) {
        let width = width.round().max(SIDE_PANEL_WIDTH) as u32;
        if self.call_view.side_panel_width == width {
            return;
        }
        self.call_view.side_panel_width = width;
        self.call_side_panel_unsaved = true;
        if let Some(call) = self.call.as_mut() {
            call.model.view.side_panel_width = width;
        }
        cx.notify();
    }

    /// Stores a dragged side panel width for the next call. Does nothing
    /// when no drag changed it.
    pub fn save_call_side_panel_width(&mut self) {
        if std::mem::take(&mut self.call_side_panel_unsaved) {
            self.call_view.save(&self.store);
        }
    }

    pub fn toggle_call_chat_bubbles(&mut self, cx: &mut Context<Self>) {
        self.change_call_view(|view| view.chat_bubbles = !view.chat_bubbles, cx);
    }

    pub fn toggle_call_hide_timer(&mut self, cx: &mut Context<Self>) {
        self.change_call_view(|view| view.hide_timer = !view.hide_timer, cx);
    }

    pub fn set_call_hide_me(&mut self, hidden: bool, cx: &mut Context<Self>) {
        if let Some(call) = self.call.as_mut() {
            call.model.view.hide_me = hidden;
            call.model.refresh_layout(Instant::now());
            self.sync_video_wants();
            cx.notify();
        }
    }

    pub fn tick_call_layout(&mut self, cx: &mut Context<Self>) -> bool {
        let changed = self.call.as_mut().is_some_and(|call| {
            let cells = stage_gallery_cells(measured_stage(call));
            let resized = std::mem::replace(&mut call.model.gallery_cells, cells) != cells;
            call.model.refresh_layout(Instant::now()) || resized
        });
        self.sync_video_wants();
        if changed {
            cx.notify();
        }
        changed
    }

    pub(super) fn sync_video_wants(&mut self) {
        let prejoin_open = self.prejoin.is_some();
        let Some(call) = self.call.as_mut() else {
            return;
        };
        let content_hides_self = call.model.has_content()
            && !call.model.content_is_aside()
            && call.model.effective_layout() == CallLayout::Content;
        // Keep local self-view publishing when a second pre-join screen or mini-window may read
        // it; skip conversion, mirroring, and upload when hidden on the main call stage.
        let on_the_stage = call.model.focus().is_some_and(|focus| focus.own);
        let wants_self_view = !call.viewing
            || prejoin_open
            || on_the_stage
            || (!call.model.view.hide_me && !content_hides_self);
        call.video.set_self_view_enabled(wants_self_view);
        let wants = video_wants(
            &call.model,
            measured_stage(call),
            drawn_scale(call, Instant::now()),
            &call.sent_wants,
            |mri| call.pictures.size(&VideoKey::Person(mri.to_owned())),
        );
        if wants != call.sent_wants {
            let _ = call
                .commands
                .send(CallCommand::SetVideoWants(wants.clone()));
            call.sent_wants = wants;
        }
    }

    pub fn toggle_call_fullscreen(&mut self, cx: &mut Context<Self>) {
        let Some(call) = self.call.as_mut().filter(|call| call.viewing) else {
            return;
        };
        call.fullscreen = match call.fullscreen {
            Some(_) => None,
            None => Some(FullscreenState::new(Instant::now())),
        };
        self.watch_fullscreen_chrome(cx);
        cx.emit(AppEvent::Call);
        cx.notify();
    }

    pub fn escape_call_fullscreen(&mut self, cx: &mut Context<Self>) {
        if self.stage_fullscreen() {
            self.leave_stage_fullscreen(cx);
            return;
        }
        let Some(call) = self.call.as_mut().filter(|call| call.fullscreen.is_some()) else {
            return;
        };
        call.fullscreen = None;
        cx.emit(AppEvent::Call);
        cx.notify();
    }

    pub fn call_fullscreen(&self) -> bool {
        self.call
            .as_ref()
            .is_some_and(|call| call.viewing && call.fullscreen.is_some())
    }

    pub fn touch_call_chrome(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let Some(fullscreen) = self.call.as_mut().and_then(|call| call.fullscreen.as_mut()) else {
            return;
        };
        let was_visible = fullscreen.chrome_visible(now);
        if was_visible
            && now.saturating_duration_since(fullscreen.active_at) < CHROME_TOUCH_THROTTLE
        {
            return;
        }
        fullscreen.active_at = now;
        if !was_visible {
            self.watch_fullscreen_chrome(cx);
            cx.notify();
        }
    }

    pub fn set_call_chrome_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.hold_call_chrome(|fullscreen| &mut fullscreen.hovered, hovered, cx);
    }

    pub fn set_call_chrome_has_keyboard(&mut self, has_keyboard: bool, cx: &mut Context<Self>) {
        self.hold_call_chrome(|fullscreen| &mut fullscreen.has_keyboard, has_keyboard, cx);
    }

    fn hold_call_chrome(
        &mut self,
        reason: impl Fn(&mut FullscreenState) -> &mut bool,
        holds: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(fullscreen) = self.call.as_mut().and_then(|call| call.fullscreen.as_mut()) else {
            return;
        };
        if std::mem::replace(reason(fullscreen), holds) == holds {
            return;
        }
        fullscreen.active_at = Instant::now();
        self.watch_fullscreen_chrome(cx);
        cx.notify();
    }

    fn watch_fullscreen_chrome(&mut self, cx: &mut Context<Self>) {
        let Some(call) = self.call.as_mut() else {
            return;
        };
        let call_id = call.id;
        let Some(fullscreen) = call
            .fullscreen
            .as_mut()
            .filter(|fullscreen| !fullscreen.timer_running)
        else {
            return;
        };
        fullscreen.timer_running = true;
        cx.spawn(async move |this, cx| {
            while let Ok(Some(wait)) =
                this.update(cx, |state, cx| state.fullscreen_tick(call_id, cx))
            {
                cx.background_executor().timer(wait).await;
            }
        })
        .detach();
    }

    fn fullscreen_tick(&mut self, call_id: u64, cx: &mut Context<Self>) -> Option<Duration> {
        cx.notify();
        let now = Instant::now();
        let fullscreen = self
            .call
            .as_mut()
            .filter(|call| call.id == call_id)
            .and_then(|call| call.fullscreen.as_mut())?;
        let hint_left =
            HINT_SHOWN.saturating_sub(now.saturating_duration_since(fullscreen.entered));
        let next = [
            fullscreen.next_change(now),
            (!hint_left.is_zero()).then_some(hint_left),
        ]
        .into_iter()
        .flatten()
        .min();
        if next.is_none() {
            fullscreen.timer_running = false;
        }
        next.map(|wait| wait + TIMER_SLACK)
    }

    pub fn note_call_chat_message(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        sender_id: Option<String>,
        sender_name: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(call) = self
            .call
            .as_mut()
            .filter(|call| !call.chat_open && call.model.view.chat_bubbles)
        else {
            return;
        };
        let Some(target) = CallChatTarget::resolve(call, &self.sidebar) else {
            return;
        };
        if target.conversation_id != conversation_id
            || target.thread_root.is_some_and(|root| {
                !self
                    .store
                    .message_in_thread(conversation_id, root, message_id)
                    .unwrap_or(false)
            })
        {
            return;
        }
        push_bubble(
            &mut call.bubbles,
            ChatBubble {
                id: message_id.to_owned(),
                sender_id,
                name: sender_name.to_owned(),
                text: text.to_owned(),
                at: Instant::now(),
            },
        );
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(BUBBLE_SHOWN + TIMER_SLACK)
                .await;
            this.update(cx, |_, cx| cx.notify()).ok();
        })
        .detach();
        cx.notify();
    }

    pub fn set_call_share_menu(&mut self, open: bool, cx: &mut Context<Self>) {
        let Some(call) = self.call.as_mut() else {
            return;
        };
        let opened = open && !call.share_menu_open;
        let closed = !open && call.share_menu_open;
        call.share_menu_open = open;
        // The menu's thumbnails are taken while it is open (`refresh_share_sources`).
        if opened {
            self.refresh_share_sources();
        }
        // A plain listing ends the previews that are still being taken.
        if closed {
            self.send_call_command(CallCommand::ListShareSources);
        }
        cx.notify();
    }

    /// Opens or closes the page that shares a whiteboard or a document with the camera. The own
    /// video ends first, as in Teams: most cameras only work for one thing at a time.
    pub fn set_call_share_camera(&mut self, open: bool, cx: &mut Context<Self>) {
        self.set_call_share_menu(false, cx);
        let Some(call) = self.call.as_mut() else {
            return;
        };
        call.share_camera_open = open;
        if open && call.model.camera_on {
            self.send_call_command(CallCommand::SetCamera(false));
        }
        cx.notify();
    }

    pub fn set_call_lobby_list(&mut self, open: bool, cx: &mut Context<Self>) {
        if let Some(call) = self.call.as_mut() {
            call.lobby_list_open = open;
            cx.notify();
        }
    }

    pub fn go_to_share_bar(&mut self, _: &mut Context<Self>) {
        self.focus_share_bar =
            (self.call.as_ref()).is_some_and(|call| call.model.local_share_source.is_some());
    }

    pub fn toggle_call_share(&mut self, cx: &mut Context<Self>) {
        let Some(call) = self.call.as_ref() else {
            return;
        };
        if call.model.is_presenting() {
            self.stop_call_share(cx);
            return;
        }
        if call.model.can_share() {
            self.show_call(true, cx);
            self.set_call_share_menu(true, cx);
        }
    }

    pub fn open_call_lobby_list(&mut self, cx: &mut Context<Self>) {
        let waiting = self
            .call
            .as_ref()
            .is_some_and(|call| call.model.can_admit() && !call.model.lobby_guests().is_empty());
        if !waiting {
            return;
        }
        self.show_call(true, cx);
        // The list hangs on the notice. While that is muted, the people show who waits.
        match self.call.as_ref() {
            Some(call) if call.model.lobby_mute.is_muted() => {
                if !call.people_open {
                    self.toggle_call_people(cx);
                }
            }
            _ => self.set_call_lobby_list(true, cx),
        }
    }

    pub(super) fn queue_demo_bubbles(&mut self, thread: &str, cx: &mut Context<Self>) {
        let thread = thread.to_owned();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEMO_BUBBLE_START).await;
            for (index, (name, text)) in DEMO_BUBBLES.iter().enumerate() {
                let sent = this.update(cx, |state, cx| {
                    state.note_call_chat_message(
                        &thread,
                        &format!("demo-bubble-{index}"),
                        Some(format!("demo-guest-{index}")),
                        name,
                        text,
                        cx,
                    )
                });
                if sent.is_err() {
                    return;
                }
                cx.background_executor().timer(DEMO_BUBBLE_EVERY).await;
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod share_menu_tests {
    use std::sync::Arc;

    use calling::{CallCommand, call_channel};
    use gpui_kit::{AppContext as _, TestAppContext};
    use store::Store;

    use crate::app_state::{AppState, Mode};
    use crate::call::{ActiveCall, CallModel};

    #[gpui_kit::test]
    fn share_thumbnails_are_taken_when_the_share_menu_opens(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let (handle, mut control) = call_channel();
        cx.update(|cx| {
            app.update(cx, |state, _| {
                state.call = Some(ActiveCall::new(
                    7,
                    CallModel::meeting("Standup", true),
                    handle.commands,
                    None,
                    handle.video,
                ));
            })
        });
        let set_menu = |open, cx: &mut TestAppContext| {
            cx.update(|cx| app.update(cx, |state, cx| state.set_call_share_menu(open, cx)));
        };

        set_menu(true, cx);
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::RefreshShareSources)
        );
        // Opening an open menu again takes no new captures, closing it ends those that run.
        set_menu(true, cx);
        assert_eq!(control.try_recv_command(), None);
        set_menu(false, cx);
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::ListShareSources)
        );

        // With nothing listed, the poll only lists; once a source is known it stops.
        cx.update(|cx| app.read(cx).list_share_sources_while_empty());
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::ListShareSources)
        );
        cx.update(|cx| {
            app.update(cx, |state, _| {
                let call = state.call.as_mut().unwrap();
                call.model.share_sources = vec![calling::ShareSource {
                    id: 1,
                    kind: calling::ShareKind::Screen,
                    title: String::new(),
                    camera: None,
                }];
            })
        });
        cx.update(|cx| app.read(cx).list_share_sources_while_empty());
        assert_eq!(control.try_recv_command(), None);
    }
}
