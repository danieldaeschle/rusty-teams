//! The meeting options, in the call window and in the calendar.

use std::cell::RefCell;
use std::rc::Rc;

use app_ui_kit::spoken::{joined, read_news, read_text};
use calling::meeting_options::{LabelChoice, LabelOption};
use calling::{CoOrganizers, MeetingOptions};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable as _, Icon,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    switch::Switch,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::interpreter_options::interpreter_fields;
use crate::call::OptionsDialog;
use crate::i18n::tr;
use crate::theme;

pub(super) const FIELD_HEIGHT: f32 = 36.;
pub(super) const DROPDOWN_WIDTH: f32 = 210.;
pub(super) const LABEL_MENU_HEIGHT: f32 = 320.;
const CO_ORGANIZERS_WIDTH: f32 = 240.;
pub const CO_ORGANIZERS_TAG: &str = "options-co-organizers";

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
        .map(|(_, label)| choice_text(label))
        .unwrap_or_else(|| match value {
            "SpecifiedPeople" => choice_text("Specific people"),
            _ => value.to_owned(),
        })
}

fn choice_row(
    label: String,
    id: &'static str,
    edit_options: &EditOptions,
    choices: &'static [(&'static str, &'static str)],
    current: &str,
    edit: fn(&mut MeetingOptions, &str),
) -> Div {
    let edit_options = edit_options.clone();
    let current = current.to_owned();
    let chosen = choice_label(choices, &current);
    let dropdown = Button::new(id)
        .accessibility_label(joined([label.clone(), chosen.clone()]))
        .label(chosen)
        .icon(IconName::ChevronDown)
        .ghost()
        .h(px(FIELD_HEIGHT))
        .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, _, _| {
            let mut popup = popup.min_w(px(DROPDOWN_WIDTH));
            if !choices.iter().any(|(wire, _)| *wire == current) {
                popup =
                    popup.item(PopupMenuItem::new(choice_label(choices, &current)).checked(true));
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
        });
    option_row(label, dropdown.into_any_element())
}

/// The menu of sensitivity labels, with "None" for no label.
pub fn label_menu(
    button: Button,
    current: &LabelChoice,
    choices: Vec<LabelChoice>,
    on_pick: impl Fn(LabelChoice, &mut App) + 'static,
) -> AnyElement {
    let current = current.clone();
    let on_pick = Rc::new(on_pick);
    let title = label_title(&current);
    button
        .accessibility_label(joined([tr("calendar.peek.sensitivity"), title.clone()]))
        .label(title)
        .icon(IconName::ChevronDown)
        .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, _, _| {
            let popup = popup
                .min_w(px(DROPDOWN_WIDTH))
                .max_h(px(LABEL_MENU_HEIGHT))
                .scrollable(true);
            choices.iter().cloned().fold(popup, |popup, choice| {
                let on_pick = on_pick.clone();
                popup.item(
                    PopupMenuItem::new(label_title(&choice))
                        .checked(choice.id == current.id)
                        .on_click(move |_, _, cx| on_pick(choice.clone(), cx)),
                )
            })
        })
        .into_any_element()
}

fn label_title(label: &LabelChoice) -> String {
    match label.name.as_str() {
        "" => tr("calls.options.no_label"),
        _ => label.title(),
    }
}

fn label_dropdown(edit_options: &EditOptions, label: &LabelOption) -> AnyElement {
    let edit_options = edit_options.clone();
    let button = Button::new("options-sensitivity")
        .debug_selector(|| "options-sensitivity".into())
        .ghost()
        .h(px(FIELD_HEIGHT));
    label_menu(
        button,
        &label.current,
        label.choices.clone(),
        move |picked, cx| {
            edit_options(
                &|options| {
                    if let Some(label) = &mut options.sensitivity_label {
                        label.current = picked.clone();
                        label.lowering_reason = None;
                    }
                },
                cx,
            )
        },
    )
}

/// The menu stays open, so several people can be picked in a row.
pub(super) fn people_dropdown(
    id: String,
    name: String,
    nobody: String,
    current: CoOrganizers,
    anchor: Anchor,
    on_pick: impl Fn(CoOrganizers, &mut App) + 'static,
) -> AnyElement {
    let names: Vec<&str> = current.chosen.iter().map(|person| person.title()).collect();
    let label = match names.as_slice() {
        [] => nobody,
        names => names.join(", "),
    };
    let spoken = match current.chosen.is_empty() && label == name {
        true => name,
        false => joined([name, label.clone()]),
    };
    let on_pick = Rc::new(on_pick);
    let tag: SharedString = id.into();
    let selector = tag.to_string();
    Button::new(tag.clone())
        .debug_selector(move || selector)
        .ghost()
        .h(px(FIELD_HEIGHT))
        .max_w(px(CO_ORGANIZERS_WIDTH))
        .disabled(current.people.is_empty())
        .child(
            h_flex()
                .min_w_0()
                .gap(px(6.))
                .child(Icon::new(IconName::ChevronDown).flex_none())
                .child(div().min_w_0().truncate().child(label.clone())),
        )
        .accessibility_label(spoken)
        .dropdown_menu_with_anchor(anchor, move |popup, _, _| {
            let shown = Rc::new(RefCell::new(current.clone()));
            let popup = popup
                .min_w(px(DROPDOWN_WIDTH))
                .max_h(px(LABEL_MENU_HEIGHT))
                .scrollable(true);
            (current.people.iter()).fold(popup, |popup, person| {
                let (mri, name) = (person.mri.clone(), person.title().to_owned());
                let (drawn, toggled, full) = (shown.clone(), shown.clone(), shown.clone());
                let (picked, on_pick, tag) = (shown.clone(), on_pick.clone(), tag.clone());
                let (drawn_mri, toggled_mri, full_mri) = (mri.clone(), mri.clone(), mri.clone());
                let row_name = name.clone();
                popup.item(
                    PopupMenuItem::element(move |_, _| {
                        let chosen = drawn.borrow().is_chosen(&drawn_mri);
                        h_flex()
                            .debug_selector({
                                let selector = format!("{tag}/{drawn_mri}");
                                move || selector
                            })
                            .w_full()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .size(px(16.))
                                    .flex_none()
                                    .when(chosen, |mark| mark.child(IconName::Check)),
                            )
                            .child(row_name.clone())
                    })
                    .aria_label(name)
                    .toggled_when(move |_| toggled.borrow().is_chosen(&toggled_mri))
                    .inactive_when(move |_| {
                        let people = full.borrow();
                        people.is_full() && !people.is_chosen(&full_mri)
                    })
                    .keep_open(true)
                    .on_click(move |_, _, cx| {
                        picked.borrow_mut().toggle(&mri);
                        let people = picked.borrow().clone();
                        on_pick(people, cx);
                    }),
                )
            })
        })
        .into_any_element()
}

fn co_organizers_dropdown(
    edit_options: &EditOptions,
    options: &MeetingOptions,
) -> Option<AnyElement> {
    let mut current = options.co_organizers.clone()?;
    if let Some(interpreters) = &options.interpreters {
        let chosen = current.clone();
        (current.people)
            .retain(|person| chosen.is_chosen(&person.mri) || !interpreters.is_chosen(&person.mri));
    }
    let edit_options = edit_options.clone();
    Some(people_dropdown(
        CO_ORGANIZERS_TAG.into(),
        tr("calls.options.co_organizers"),
        tr("calls.options.no_label"),
        current,
        Anchor::TopRight,
        move |people, cx| edit_options(&|options| options.choose_co_organizers(people.clone()), cx),
    ))
}

pub(super) fn switch_row(
    label: String,
    id: &'static str,
    edit_options: &EditOptions,
    on: bool,
    edit: fn(&mut MeetingOptions, bool),
) -> Div {
    let edit_options = edit_options.clone();
    let switch = Switch::new(id)
        .checked(on)
        .accessibility_label(label.clone())
        .on_click(move |checked, _, cx| {
            let checked = *checked;
            edit_options(&|options| edit(options, checked), cx)
        });
    option_row(label, switch.into_any_element())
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

fn green_room_fields(edit_options: &EditOptions, options: &MeetingOptions) -> Option<Div> {
    let on = options.has_green_room()?;
    let allowed = options.allows_green_room();
    let edit_options = edit_options.clone();
    let label = tr("calls.options.green_room");
    let hint = match (allowed, on) {
        (false, _) => Some(tr("calls.options.green_room_needs_presenters")),
        (true, true) => Some(tr("calls.options.green_room_start")),
        (true, false) => None,
    };
    // A switch does not tell a screen reader that it is off limits, so its name says why.
    let spoken = match &hint {
        Some(hint) if !allowed => joined([label.clone(), hint.clone()]),
        _ => label.clone(),
    };
    let switch = Switch::new("options-green-room")
        .checked(on)
        .disabled(!allowed)
        .accessibility_label(spoken)
        .on_click(move |checked, _, cx| {
            let checked = *checked;
            edit_options(&|options| options.green_room = Some(checked), cx)
        });
    let hint = hint.map(|hint| {
        read_text("options-green-room-hint", hint)
            .text_size(theme::text_label())
            .text_color(theme::text_muted())
    });
    Some(
        v_flex()
            .w_full()
            .child(option_row(label, switch.into_any_element()))
            .children(hint),
    )
}

fn options_fields(edit_options: &EditOptions, options: &MeetingOptions) -> Div {
    use calling::meeting_options::{
        ADMIT_CHOICES, BYPASS_CHOICES, CHAT_CHOICES, PRESENTER_CHOICES, RECORDING_ACCESS_CHOICES,
    };
    v_flex()
        .w_full()
        .gap(px(6.))
        .children(options.sensitivity_label.as_ref().map(|label| {
            option_row(
                tr("calendar.peek.sensitivity"),
                label_dropdown(edit_options, label),
            )
        }))
        .children(
            co_organizers_dropdown(edit_options, options)
                .map(|dropdown| option_row(tr("calls.options.co_organizers"), dropdown)),
        )
        .child(choice_row(
            tr("calls.options.bypass_lobby"),
            "options-bypass",
            edit_options,
            &BYPASS_CHOICES,
            &options.bypass_lobby,
            |options, value| options.bypass_lobby = value.to_owned(),
        ))
        .children(options.phone_bypasses_lobby.map(|on| {
            switch_row(
                tr("calls.options.phone_bypasses_lobby"),
                "options-phone-bypass",
                edit_options,
                on,
                |options, on| options.phone_bypasses_lobby = Some(on),
            )
        }))
        .children(options.admit_from_lobby.as_ref().map(|current| {
            choice_row(
                tr("calls.options.admit_from_lobby"),
                "options-admit",
                edit_options,
                &ADMIT_CHOICES,
                current,
                |options, value| options.admit_from_lobby = Some(value.to_owned()),
            )
        }))
        .children(options.announce_phone.map(|on| {
            switch_row(
                tr("calls.options.announce_phone"),
                "options-announce-phone",
                edit_options,
                on,
                |options, on| options.announce_phone = Some(on),
            )
        }))
        .child(choice_row(
            tr("calls.options.presenters"),
            "options-present",
            edit_options,
            &PRESENTER_CHOICES,
            &options.presenters,
            |options, value| options.presenters = value.to_owned(),
        ))
        .children(green_room_fields(edit_options, options))
        .child(switch_row(
            tr("calls.options.attendee_mic"),
            "options-mic",
            edit_options,
            options.attendee_mic,
            |options, on| options.attendee_mic = on,
        ))
        .child(switch_row(
            tr("calls.options.attendee_camera"),
            "options-camera",
            edit_options,
            options.attendee_camera,
            |options, on| options.attendee_camera = on,
        ))
        .child(choice_row(
            tr("calls.options.chat"),
            "options-chat",
            edit_options,
            &CHAT_CHOICES,
            &options.meeting_chat,
            |options, value| options.meeting_chat = value.to_owned(),
        ))
        .child(switch_row(
            tr("calls.options.reactions"),
            "options-reactions",
            edit_options,
            options.reactions,
            |options, on| options.reactions = on,
        ))
        .child(switch_row(
            tr("calls.options.record"),
            "options-record",
            edit_options,
            options.record_automatically,
            |options, on| options.record_automatically = on,
        ))
        .children(options.recording_access.as_ref().map(|current| {
            choice_row(
                tr("calls.options.recording_access"),
                "options-recording-access",
                edit_options,
                &RECORDING_ACCESS_CHOICES,
                current,
                |options, value| options.recording_access = Some(value.to_owned()),
            )
        }))
        .children(options.questions.map(|on| {
            switch_row(
                tr("calls.options.questions"),
                "options-questions",
                edit_options,
                on,
                |options, on| options.questions = Some(on),
            )
        }))
        .children(options.attendance_report.map(|on| {
            switch_row(
                tr("calls.options.attendance_report"),
                "options-attendance-report",
                edit_options,
                on,
                |options, on| options.attendance_report = Some(on),
            )
        }))
        .children(options.facilitator.map(|on| {
            switch_row(
                tr("calls.options.facilitator"),
                "options-facilitator",
                edit_options,
                on,
                |options, on| options.facilitator = Some(on),
            )
        }))
        .children(interpreter_fields(edit_options, options))
}

pub fn meeting_options_body(edit_options: &EditOptions, dialog: &OptionsDialog) -> Div {
    let body = v_flex().w_full().gap(px(12.));
    let body = match &dialog.draft {
        Some(draft) => body.child(options_fields(edit_options, draft)),
        None if dialog.is_loading() => body.child(
            read_text("options-loading", tr("calls.options.loading"))
                .text_size(theme::text_label())
                .text_color(theme::text_muted()),
        ),
        None => body,
    };
    body.children(dialog.error.as_ref().map(|error| {
        read_news("options-error", error.clone())
            .w_full()
            .text_size(theme::text_label())
            .text_color(theme::red())
    }))
}
