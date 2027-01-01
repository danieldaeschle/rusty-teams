pub mod blocks;
pub mod elements;
mod flow_text;
pub mod hooks;
pub mod link_menu;
mod link_tooltip;
#[cfg(all(test, target_os = "linux"))]
mod mark_tests;
mod rich_copy;
#[cfg(test)]
mod rtl_input_tests;
#[cfg(test)]
mod rtl_tests;
mod selectable;
mod spoken_blocks;
mod spoken_links;
pub(crate) mod syntax;

pub use blocks::{
    Block, TableCell, layout_blocks, layout_card_blocks, layout_message_blocks,
    mark_mentions_of_me, strip_image_placeholders, table_images,
};
pub use elements::{
    CODE_BLOCK_TAG, CODE_BODY_TAG, CODE_LINE_TAG, CODE_LINES_TAG, CODE_ROW_HEIGHT,
    TABLE_BEFORE_TAG, TABLE_MORE_TAG, TABLE_SCROLL_TAG, TABLE_TAG, TableLayout, highlight_styles,
    measure_table, render_blocks, render_blocks_in_full, render_blocks_with_images,
    render_code_row, render_table, render_table_with_layout, table_preferred_width,
};
pub use selectable::{SelectableRichText, paint_inline_image};
pub(crate) use selectable::{paint_inline_frames, round_length};
pub use spoken_blocks::blocks_words;
pub use spoken_links::{has_links, hidden_addresses};
