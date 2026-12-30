//! Local agents: their runs, the MCP server with its proposals, and the activity feed that
//! counts those proposals.

pub mod activity_center;
pub mod agent_api;
pub mod agents;

use app_base::{format, inline_image, runtime, ui_locale};
use app_ui_kit::render;
use state::{
    activity, app_state, backend, data, demo, notice, notify, people, rows, scheduled_rows,
};
