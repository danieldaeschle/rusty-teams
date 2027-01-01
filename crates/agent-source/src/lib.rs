//! What agents read from Teams and change in it, without a window: [`AppSource`] answers the MCP
//! server and the `teams` command from the store and the sync engine. What it needs from the app
//! comes through [`AppParts`].

pub mod image_scale;
mod parts;
mod source;

pub use parts::AppParts;
pub use source::{AppSource, Engine};
