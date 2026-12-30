//! The part of the meeting options for people who interpret the meeting.

use app_ui_kit::spoken::{joined, read_text};
use calling::interpretation::language_name;
use calling::{InterpreterGroup, Interpreters, MeetingOptions};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable as _, Icon,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::*;

use super::meeting_options::{
    DROPDOWN_WIDTH, EditOptions, FIELD_HEIGHT, LABEL_MENU_HEIGHT, people_dropdown, switch_row,
};
use crate::i18n::tr;
use crate::theme;

fn edit_interpreters(edit_options: &EditOptions, edit: impl Fn(&mut Interpreters), cx: &mut App) {
    edit_options(
        &|options| {
            if let Some(interpreters) = &mut options.interpreters {
                edit(interpreters);
            }
        },
        cx,
    )
}

fn shown_language(tag: &str) -> String {
    language_name(tag).unwrap_or_else(|| tag.to_owned())
}

fn language_dropdown(
    id: String,
    label: String,
    current: &str,
    languages: &[(String, String)],
    edit_options: &EditOptions,
    edit: impl Fn(&mut Interpreters, &str) + Clone + 'static,
) -> AnyElement {
    let (languages, edit_options) = (languages.to_vec(), edit_options.clone());
    let (chosen, spoken) = match current {
        "" => (label.clone(), label),
        tag => (shown_language(tag), joined([label, shown_language(tag)])),
    };
    let current = current.to_owned();
    let selector = id.clone();
    Button::new(SharedString::from(id))
        .debug_selector(move || selector)
        .accessibility_label(spoken)
        .ghost()
        .h(px(FIELD_HEIGHT))
        .flex_1()
        .min_w_0()
        .child(
            h_flex()
                .min_w_0()
                .gap(px(6.))
                .child(Icon::new(IconName::ChevronDown).flex_none())
                .child(div().min_w_0().truncate().child(chosen)),
        )
        .dropdown_menu_with_anchor(Anchor::TopLeft, move |popup, _, _| {
            let popup = popup
                .min_w(px(DROPDOWN_WIDTH))
                .max_h(px(LABEL_MENU_HEIGHT))
                .scrollable(true);
            languages.iter().cloned().fold(popup, |popup, (tag, name)| {
                let (edit_options, edit) = (edit_options.clone(), edit.clone());
                popup.item(PopupMenuItem::new(name).checked(tag == current).on_click(
                    move |_, _, cx| edit_interpreters(&edit_options, |all| edit(all, &tag), cx),
                ))
            })
        })
        .into_any_element()
}

fn group_fields(
    edit_options: &EditOptions,
    options: &MeetingOptions,
    interpreters: &Interpreters,
    languages: &[(String, String)],
    index: usize,
    group: &InterpreterGroup,
) -> AnyElement {
    let (pick_options, remove_options) = (edit_options.clone(), edit_options.clone());
    let remove = Button::new(("options-interpreters-remove", index))
        .icon(IconName::Close)
        .ghost()
        .accessibility_label(tr("common.remove"))
        .on_click(move |_, _, cx| {
            edit_interpreters(&remove_options, |all| all.remove_group(index), cx)
        });
    let people = people_dropdown(
        format!("options-interpreters-{index}"),
        tr("calls.options.interpreters"),
        tr("calls.options.interpreters"),
        interpreters.choice(index, options.co_organizers.as_ref()),
        Anchor::TopLeft,
        move |people, cx| {
            edit_interpreters(
                &pick_options,
                |all| {
                    if let Some(group) = all.groups.get_mut(index) {
                        group.people = people.chosen.clone();
                    }
                },
                cx,
            )
        },
    );
    let source = language_dropdown(
        format!("options-interpreters-source-{index}"),
        tr("calls.options.source_language"),
        &group.source,
        languages,
        edit_options,
        move |all, tag| {
            if let Some(group) = all.groups.get_mut(index) {
                group.source = tag.to_owned();
            }
        },
    );
    let target = language_dropdown(
        format!("options-interpreters-target-{index}"),
        tr("calls.options.target_language"),
        &group.target,
        languages,
        edit_options,
        move |all, tag| {
            if let Some(group) = all.groups.get_mut(index) {
                group.target = tag.to_owned();
            }
        },
    );
    let arrow = match mirrored() {
        true => IconName::ArrowLeft,
        false => IconName::ArrowRight,
    };
    v_flex()
        .w_full()
        .p(px(8.))
        .rounded(px(8.))
        .bg(theme::row_hover())
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .child(people)
                .child(remove),
        )
        .child(
            h_flex()
                .w_full()
                .gap(px(6.))
                .child(source)
                .child(Icon::new(arrow).flex_none().text_color(theme::text_muted()))
                .child(target),
        )
        .into_any_element()
}

pub(super) fn interpreter_fields(
    edit_options: &EditOptions,
    options: &MeetingOptions,
) -> Option<AnyElement> {
    let interpreters = options.interpreters.as_ref()?;
    let fields = v_flex().w_full().gap(px(6.)).child(switch_row(
        tr("calls.options.interpretation"),
        "options-interpretation",
        edit_options,
        interpreters.on,
        |options, on| {
            if let Some(interpreters) = &mut options.interpreters {
                interpreters.turn(on);
            }
        },
    ));
    if !interpreters.on {
        return Some(fields.into_any_element());
    }
    if interpreters.people.is_empty() {
        let hint = read_text(
            "options-interpreters-hint",
            tr("calls.options.interpreters_need_people"),
        );
        let hint = hint
            .text_size(theme::text_label())
            .text_color(theme::text_muted());
        return Some(fields.child(hint).into_any_element());
    }
    let mut languages: Vec<(String, String)> = (interpreters.languages.iter())
        .map(|tag| (tag.clone(), shown_language(tag)))
        .collect();
    languages.sort_by_key(|(_, name)| name.to_lowercase());
    let groups = interpreters
        .groups
        .iter()
        .enumerate()
        .map(|(index, group)| {
            group_fields(
                edit_options,
                options,
                interpreters,
                &languages,
                index,
                group,
            )
        });
    let add_options = edit_options.clone();
    let add = Button::new("options-interpreters-add")
        .debug_selector(|| "options-interpreters-add".into())
        .icon(IconName::Plus)
        .label(tr("common.add"))
        .ghost()
        .disabled(!interpreters.can_add_group())
        .on_click(move |_, _, cx| edit_interpreters(&add_options, Interpreters::add_group, cx));
    Some(
        fields
            .children(groups)
            .child(h_flex().child(add))
            .into_any_element(),
    )
}
