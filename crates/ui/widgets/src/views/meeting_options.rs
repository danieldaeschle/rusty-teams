//! The meeting options, in the call window and in the calendar.

use std::rc::Rc;

use calling::MeetingOptions;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    switch::Switch,
    v_flex,
};
use gpui_kit::*;

use crate::call::OptionsDialog;
use crate::i18n::tr;
use crate::theme;

const FIELD_HEIGHT: f32 = 36.;
const DROPDOWN_WIDTH: f32 = 210.;

pub type EditOptions = Rc<dyn Fn(&dyn Fn(&mut MeetingOptions), &mut App)>;

/// The calling crate keeps English choice labels; the label doubles as the lookup key.
pub fn choice_text(label: &str) -> String {
    let slug = label
        .to_lowercase()
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    tr(&format!("calls.options.choice.{slug}"))
}

fn choice_label(choices: &[(&str, &str)], value: &str) -> String {
    choices
        .iter()
        .find(|(wire, _)| *wire == value)
        .map_or_else(|| value.to_owned(), |(_, label)| choice_text(label))
}

fn choice_dropdown(
    id: &'static str,
    edit_options: &EditOptions,
    choices: &'static [(&'static str, &'static str)],
    current: &str,
    edit: fn(&mut MeetingOptions, &str),
) -> AnyElement {
    let edit_options = edit_options.clone();
    let current = current.to_owned();
    Button::new(id)
        .label(choice_label(choices, &current))
        .icon(IconName::ChevronDown)
        .ghost()
        .h(px(FIELD_HEIGHT))
        .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, _, _| {
            let mut popup = popup.min_w(px(DROPDOWN_WIDTH));
            if !choices.iter().any(|(wire, _)| *wire == current) {
                popup = popup.item(PopupMenuItem::new(current.clone()).checked(true));
            }
            for (wire, label) in choices {
                let edit_options = edit_options.clone();
                popup = popup.item(
                    PopupMenuItem::new(choice_text(label))
                        .checked(*wire == current)
                        .on_click(move |_, _, cx| edit_options(&|options| edit(options, wire), cx)),
                );
            }
            popup
        })
        .into_any_element()
}

fn switch_field(
    id: &'static str,
    edit_options: &EditOptions,
    on: bool,
    edit: fn(&mut MeetingOptions, bool),
) -> AnyElement {
    let edit_options = edit_options.clone();
    Switch::new(id)
        .checked(on)
        .on_click(move |checked, _, cx| {
            let checked = *checked;
            edit_options(&|options| edit(options, checked), cx)
        })
        .into_any_element()
}

pub fn option_row(label: String, control: AnyElement) -> Div {
    h_flex()
        .w_full()
        .min_h(px(FIELD_HEIGHT))
        .gap(px(12.))
        .items_center()
        .justify_between()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(theme::text_body())
                .child(label),
        )
        .child(control)
}

fn options_fields(edit_options: &EditOptions, options: &MeetingOptions) -> Div {
    use calling::meeting_options::{BYPASS_CHOICES, CHAT_CHOICES, PRESENTER_CHOICES};
    v_flex()
        .w_full()
        .gap(px(6.))
        .child(option_row(
            tr("calls.options.bypass_lobby"),
            choice_dropdown(
                "options-bypass",
                edit_options,
                &BYPASS_CHOICES,
                &options.bypass_lobby,
                |options, value| options.bypass_lobby = value.to_owned(),
            ),
        ))
        .child(option_row(
            tr("calls.options.presenters"),
            choice_dropdown(
                "options-present",
                edit_options,
                &PRESENTER_CHOICES,
                &options.presenters,
                |options, value| options.presenters = value.to_owned(),
            ),
        ))
        .child(option_row(
            tr("calls.options.attendee_mic"),
            switch_field(
                "options-mic",
                edit_options,
                options.attendee_mic,
                |options, on| options.attendee_mic = on,
            ),
        ))
        .child(option_row(
            tr("calls.options.attendee_camera"),
            switch_field(
                "options-camera",
                edit_options,
                options.attendee_camera,
                |options, on| options.attendee_camera = on,
            ),
        ))
        .child(option_row(
            tr("calls.options.chat"),
            choice_dropdown(
                "options-chat",
                edit_options,
                &CHAT_CHOICES,
                &options.meeting_chat,
                |options, value| options.meeting_chat = value.to_owned(),
            ),
        ))
        .child(option_row(
            tr("calls.options.reactions"),
            switch_field(
                "options-reactions",
                edit_options,
                options.reactions,
                |options, on| options.reactions = on,
            ),
        ))
        .child(option_row(
            tr("calls.options.record"),
            switch_field(
                "options-record",
                edit_options,
                options.record_automatically,
                |options, on| options.record_automatically = on,
            ),
        ))
}

pub fn meeting_options_body(edit_options: &EditOptions, dialog: &OptionsDialog) -> Div {
    let body = v_flex().w_full().gap(px(12.));
    let body = match &dialog.draft {
        Some(draft) => body.child(options_fields(edit_options, draft)),
        None if dialog.is_loading() => body.child(
            div()
                .text_size(theme::text_label())
                .text_color(theme::text_muted())
                .child(tr("calls.options.loading")),
        ),
        None => body,
    };
    body.children(dialog.error.as_ref().map(|error| {
        div()
            .id("options-error")
            .w_full()
            .text_size(theme::text_label())
            .text_color(theme::red())
            .child(error.clone())
    }))
}
