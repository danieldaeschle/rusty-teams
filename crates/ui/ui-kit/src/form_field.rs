//! The fields of a form with the label drawn above them, which a screen reader reads too.

use gpui_kit::component::date_picker::DatePicker;
use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::component::time_field::TimeField;
use gpui_kit::component::v_flex;
use gpui_kit::{Div, IntoElement, ParentElement as _, SharedString, Styled as _, div, px};

use crate::settings_rows::named_part;
use crate::theme;

const LABEL_SIZE: f32 = 12.;
const LABEL_GAP: f32 = 4.;

/// A control that can take the label above it as its name.
pub trait FormField: IntoElement {
    fn named(self, name: SharedString) -> Self;
}

impl FormField for Input {
    fn named(self, name: SharedString) -> Self {
        self.aria_label(name)
    }
}

impl FormField for Textarea {
    fn named(self, name: SharedString) -> Self {
        self.aria_label(name)
    }
}

impl FormField for DatePicker {
    fn named(self, name: SharedString) -> Self {
        self.accessibility_label(name)
    }
}

impl FormField for TimeField {
    fn named(self, name: SharedString) -> Self {
        self.accessibility_label(name)
    }
}

/// One field under its label.
pub fn labeled(label: &str, field: impl FormField) -> Div {
    under_label(label, field.named(label.to_owned().into()))
}

/// Several controls under one label, read as a group of that name.
pub fn labeled_group(label: &str, controls: impl IntoElement) -> Div {
    under_label(label, named_part(label.to_owned(), controls))
}

/// Something that has a name of its own, or none to read, under a label that is only drawn.
pub fn under_label(label: &str, content: impl IntoElement) -> Div {
    v_flex()
        .gap(px(LABEL_GAP))
        .child(
            div()
                .text_size(px(LABEL_SIZE))
                .text_color(theme::text_muted())
                .child(label.to_owned()),
        )
        .child(content)
}
