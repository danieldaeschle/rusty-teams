//! People, chats and channels as things to pick, open and manage: profile card, switcher, new chat, menus and their dialogs.

pub mod views;

use app_agents_state::agent_api;
use app_base::{format, fuzzy, runtime};
use app_ui_kit::theme;
use app_widgets::{active_locale, i18n};
use state::{
    app_state, backend, call, channel_menu, chat_actions, contacts, data, demo, external_browser,
    notice, organization, out_of_office, people, presence_follow, profile_model, sidebar_model,
    team_admin,
};
