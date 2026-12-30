//! What the lists that open while typing tell a screen reader. The focus stays in the text, so the
//! row that Enter picks is announced.
use gpui_kit::*;

use crate::spoken::announcement;

pub struct SuggestionList {
    pub name: String,
    pub count: usize,
    pub highlighted: Option<usize>,
    /// The row that Enter picks, or what the list says without one. Empty: nothing to say.
    pub spoken: String,
}

pub trait Suggestions: StatefulInteractiveElement + ParentElement + Sized {
    fn suggestion_list(self, list: SuggestionList) -> Self {
        self.role(Role::ListBox)
            .aria_label(list.name)
            .aria_size_of_set(list.count)
            .children(
                (!list.spoken.is_empty()).then(|| row_announcement(list.highlighted, list.spoken)),
            )
    }

    /// `index` counts from 0: the platform adapters add 1.
    fn suggestion_row(self, label: String, index: usize, highlighted: bool) -> Self {
        self.role(Role::ListBoxOption)
            .aria_label(label)
            .aria_selected(highlighted)
            .aria_position_in_set(index)
    }
}

impl<E: StatefulInteractiveElement + ParentElement> Suggestions for E {}

/// Another row is another element, so two rows with the same text are both said.
fn row_announcement(row: Option<usize>, text: String) -> impl IntoElement {
    announcement(("suggestion-spoken", row.map_or(0, |row| row + 1)), text)
}
