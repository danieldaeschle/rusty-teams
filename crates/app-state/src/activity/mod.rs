mod actions;
pub mod feed;
pub mod server;

pub use feed::{Actor, Entry, Filter, Kind};

use crate::notify::Preview;

const IMAGE_LABEL: &str = "Image";

pub fn preview_label(preview: &Preview) -> String {
    preview.text().unwrap_or(IMAGE_LABEL).to_owned()
}
