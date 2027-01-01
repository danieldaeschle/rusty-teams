use calling::{CallCommand, RoomsRequest};
use gpui_kit::*;

use crate::app_state::{AppEvent, AppState};

impl AppState {
    /// The organizer and the presenters they chose manage the rooms, and only from the main
    /// meeting.
    pub fn can_manage_breakout_rooms(&self) -> bool {
        self.call.as_ref().is_some_and(|call| {
            call.model.may_manage_rooms() && call.model.is_live() && call.model.breakout.is_none()
        })
    }

    pub fn open_breakout_rooms(&mut self, panel: AnyView, cx: &mut Context<Self>) {
        if !self.can_manage_breakout_rooms() {
            return;
        }
        if let Some(call) = self.call.as_mut() {
            call.chat_open = false;
            call.people_open = false;
            call.transcript_open = false;
            call.meeting_info_open = false;
        }
        self.transcript_panel = None;
        self.breakout_panel = Some(panel);
        self.meeting_apps.open = None;
        self.request_breakout_rooms(RoomsRequest::Load, cx);
        cx.emit(AppEvent::Call);
    }

    pub fn close_breakout_rooms(&mut self, cx: &mut Context<Self>) {
        self.breakout_panel = None;
        self.meeting_apps.open = None;
        cx.emit(AppEvent::Call);
        cx.notify();
    }

    /// Takes the rooms over. They are read again when the service says that we control them.
    pub fn control_breakout_rooms(&mut self, cx: &mut Context<Self>) {
        if !self.can_manage_breakout_rooms() {
            return;
        }
        self.send_call_command(CallCommand::ManageBreakoutRooms);
        cx.notify();
    }

    pub fn request_breakout_rooms(&mut self, request: RoomsRequest, cx: &mut Context<Self>) {
        if !self.can_manage_breakout_rooms() {
            return;
        }
        let Some(call) = self.call.as_mut() else {
            return;
        };
        if request != RoomsRequest::Load && !call.model.controls_rooms() {
            return;
        }
        if call.model.breakout_board.start(&request) {
            self.send_call_command(CallCommand::BreakoutRooms(request));
        }
        cx.notify();
    }
}
