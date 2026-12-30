//! The Teams options of a meeting that does not exist yet. What Teams gives a new meeting is not
//! known here, so an option nobody touched reads "Default" and is not written.

use std::rc::Rc;

use calling::OptionPicks;
use calling::meeting_options::{BYPASS_CHOICES, CHAT_CHOICES, PRESENTER_CHOICES};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::v_flex;
use gpui_kit::*;

use super::meeting_options::{choice_text, option_row};
use crate::i18n::tr;

const FIELD_HEIGHT: f32 = 36.;
const MENU_WIDTH: f32 = 210.;
const ON_OFF: [(bool, &str); 2] = [(true, "On"), (false, "Off")];

pub type EditPicks = Rc<dyn Fn(&dyn Fn(&mut OptionPicks), &mut App)>;

fn pick_menu<T: Copy + PartialEq + 'static>(
    id: &'static str,
    edit_picks: &EditPicks,
    choices: &'static [(T, &'static str)],
    current: Option<T>,
    edit: fn(&mut OptionPicks, Option<T>),
) -> AnyElement {
    let label = |pick: Option<T>| {
        let known = choices.iter().find(|(value, _)| Some(*value) == pick);
        known.map_or_else(
            || tr("calls.options.choice.default"),
            |(_, label)| choice_text(label),
        )
    };
    let entries: Vec<(Option<T>, String)> = std::iter::once(None)
        .chain(choices.iter().map(|(value, _)| Some(*value)))
        .map(|pick| (pick, label(pick)))
        .collect();
    let edit_picks = edit_picks.clone();
    Button::new(id)
        .debug_selector(|| id.into())
        .label(label(current))
        .icon(IconName::ChevronDown)
        .ghost()
        .h(px(FIELD_HEIGHT))
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            entries
                .iter()
                .cloned()
                .fold(menu.min_w(px(MENU_WIDTH)), |menu, (pick, label)| {
                    let edit_picks = edit_picks.clone();
                    menu.item(
                        PopupMenuItem::new(label)
                            .checked(pick == current)
                            .on_click(move |_, _, cx| edit_picks(&|picks| edit(picks, pick), cx)),
                    )
                })
        })
        .into_any_element()
}

pub fn option_picks_view(
    edit_picks: &EditPicks,
    picks: &OptionPicks,
    show_facilitator: bool,
) -> Div {
    v_flex()
        .w_full()
        .gap(px(6.))
        .child(option_row(
            tr("calls.options.bypass_lobby"),
            pick_menu(
                "pick-bypass",
                edit_picks,
                &BYPASS_CHOICES,
                picks.bypass_lobby,
                |picks, value| picks.bypass_lobby = value,
            ),
        ))
        .child(option_row(
            tr("calls.options.presenters"),
            pick_menu(
                "pick-present",
                edit_picks,
                &PRESENTER_CHOICES,
                picks.presenters,
                |picks, value| picks.presenters = value,
            ),
        ))
        .child(option_row(
            tr("calls.options.attendee_mic"),
            pick_menu(
                "pick-mic",
                edit_picks,
                &ON_OFF,
                picks.attendee_mic,
                |picks, value| picks.attendee_mic = value,
            ),
        ))
        .child(option_row(
            tr("calls.options.attendee_camera"),
            pick_menu(
                "pick-camera",
                edit_picks,
                &ON_OFF,
                picks.attendee_camera,
                |picks, value| picks.attendee_camera = value,
            ),
        ))
        .child(option_row(
            tr("calls.options.chat"),
            pick_menu(
                "pick-chat",
                edit_picks,
                &CHAT_CHOICES,
                picks.meeting_chat,
                |picks, value| picks.meeting_chat = value,
            ),
        ))
        .child(option_row(
            tr("calls.options.reactions"),
            pick_menu(
                "pick-reactions",
                edit_picks,
                &ON_OFF,
                picks.reactions,
                |picks, value| picks.reactions = value,
            ),
        ))
        .child(option_row(
            tr("calls.options.record"),
            pick_menu(
                "pick-record",
                edit_picks,
                &ON_OFF,
                picks.record_automatically,
                |picks, value| picks.record_automatically = value,
            ),
        ))
        .children(show_facilitator.then(|| {
            option_row(
                tr("calls.options.facilitator"),
                pick_menu(
                    "pick-facilitator",
                    edit_picks,
                    &ON_OFF,
                    picks.facilitator,
                    |picks, value| picks.facilitator = value,
                ),
            )
        }))
}
