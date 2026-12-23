//! People, chats and channels as things to pick, open and manage: profile card, switcher, new chat, menus and their dialogs.

mod recent_searches;
mod top_people;
pub mod views;

use app_agents_state::agent_api;
use app_base::{format, fuzzy, runtime};
use app_ui_kit::theme;
use app_widgets::i18n;
use state::{
    app_state, backend, call, channel_menu, chat_actions, data, demo, notice, out_of_office,
    people, presence_follow, profile_model, sidebar_model, team_admin,
};
