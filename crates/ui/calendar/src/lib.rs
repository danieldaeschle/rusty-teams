//! Calendar views, the event dialog and meeting proposals.

pub mod views;

use app_agents_state::agent_api;
use app_base::format;
use app_calendar_state::{
    CalendarState, calendar, event_change, events, people_calendars, settings, week,
};
use app_ui_kit::{theme, window_corners};
use app_widgets::i18n;
use state::{app_state, call, external_browser, settings_section};
