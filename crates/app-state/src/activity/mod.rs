mod actions;
pub mod feed;
pub mod server;
pub mod service;

pub use feed::{Actor, Entry, Filter, Kind};
pub use service::ActivityCenter;

use crate::notify::Preview;

const IMAGE_LABEL: &str = "Image";

pub(crate) fn preview_label(preview: &Preview) -> String {
    preview.text().unwrap_or(IMAGE_LABEL).to_owned()
}
