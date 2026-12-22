//! Calendar views, the event dialog and meeting proposals.

pub mod views;

use app_agents_state::agent_api;
use app_base::{format, theme};
use app_calendar_state::{CalendarState, calendar, settings, week};
use app_widgets::{i18n, window_corners};
use state::{app_state, call, settings_section};
