//! People, chats and channels as things to pick, open and manage: profile card, switcher, new chat, menus and their dialogs.

pub mod views;

use app_agents_state::agent_api;
use app_base::{avatar_image, format, fuzzy, runtime};
use app_ui_kit::theme;
use app_widgets::i18n;
use state::{
    app_state, backend, call, channel_menu, chat_actions, chat_members, data, demo, notice, people,
    presence_follow, profile_model, sidebar_model, team_admin,
};
