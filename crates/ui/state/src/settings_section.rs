use gpui_kit::Context;

use crate::app_state::{AppEvent, AppState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSection {
    General,
    Accounts,
    Privacy,
    Notifications,
    Appearance,
    Files,
    Chats,
    Calls,
    Calendar,
    CalendarAccounts,
    Devices,
    Agents,
    Mcp,
    Help,
    About,
}

impl AppState {
    pub fn open_settings(&mut self, section: SettingsSection, cx: &mut Context<Self>) {
        cx.emit(AppEvent::Settings(section));
    }
}
