use calling::Reaction;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::*;

use super::call_apps::apps_submenu;
use super::call_breakout::toggle_breakout_panel;
use super::call_toolbar::{
    GROUP_DIVIDER_WIDTH, GROUP_GAP, SPLIT_CHEVRON_WIDTH, TOOL_GAP, TOOL_WIDTH, tool_width,
};
use super::call_view::reaction_glyph;
use super::call_view_menu::view_items;
use crate::app_state::AppState;
use crate::call::CallModel;
use crate::i18n::{tr, tr_with};

pub(super) const TITLE_RESERVE: f32 = 280.;
const LEAVE_WIDTH: f32 = 96.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Foldable {
    Rooms,
    Apps,
    View,
    Reactions,
    RaiseHand,
    People,
    Chat,
    PopOut,
    /// "Return to main meeting" in a breakout room whose toolbar has no
    /// room for it beside Leave.
    ReturnMain,
}

#[derive(Clone, Debug, Default)]
pub struct FoldedControls {
    pub items: Vec<Foldable>,
    pub fullscreen: bool,
    pub people_open: bool,
    pub rooms_open: bool,
    pub chat_open: bool,
    pub chat_unread: u32,
}

impl FoldedControls {
    pub fn folds(&self, control: Foldable) -> bool {
        self.items.contains(&control)
    }
}

pub fn fixed_controls_width(
    has_camera_menu: bool,
    has_more: bool,
    has_leave_menu: bool,
    has_pop_out: bool,
) -> f32 {
    // Starting to share turns Share into Stop, which must not fold other controls.
    let share = tool_width(&tr("calls.chrome.share")).max(tool_width(&tr("common.stop")));
    let devices = [
        tool_width(&tr("calls.chrome.camera"))
            + if has_camera_menu {
                SPLIT_CHEVRON_WIDTH
            } else {
                0.
            },
        tool_width(&tr("calls.chrome.mic")) + SPLIT_CHEVRON_WIDTH,
        share,
    ];
    let devices_width = devices.iter().sum::<f32>() + TOOL_GAP * (devices.len() - 1) as f32;
    let more_width = if has_more {
        tool_width(&tr("calls.organizer.more"))
    } else {
        0.
    } + if has_pop_out {
        tool_width(&tr("calls.stage.pop_out")) + TOOL_GAP
    } else {
        0.
    };
    devices_width
        + more_width
        + leave_width(has_leave_menu)
        + 5. * GROUP_GAP
        + 2. * GROUP_DIVIDER_WIDTH
}

/// The width of the Leave button, with its menu chevron when it has one.
pub fn leave_width(has_leave_menu: bool) -> f32 {
    LEAVE_WIDTH
        + if has_leave_menu {
            SPLIT_CHEVRON_WIDTH + 1.
        } else {
            0.
        }
}

pub fn in_more_menu(folded: Vec<Foldable>) -> Vec<Foldable> {
    let mut items = vec![Foldable::View];
    for control in folded {
        items.push(control);
        if control == Foldable::Reactions {
            items.push(Foldable::RaiseHand);
        }
    }
    items
}

fn foldable_width(control: Foldable) -> f32 {
    match control {
        Foldable::Rooms => tool_width(&tr("calls.breakout.tool")),
        Foldable::Apps => tool_width(&tr("composer.apps.title")),
        Foldable::Reactions => tool_width(&tr("calls.chrome.reactions")),
        Foldable::People => tool_width(&tr("calls.people.title")),
        Foldable::Chat => tool_width(&tr("common.chat")),
        Foldable::PopOut => tool_width(&tr("calls.stage.pop_out")),
        Foldable::View | Foldable::RaiseHand | Foldable::ReturnMain => TOOL_WIDTH,
    }
}

/// Folds from the front until the controls that are left fit.
pub fn folded_for_width(available: f32, fixed: f32, present: &[Foldable]) -> Vec<Foldable> {
    let mut room = available - TITLE_RESERVE - fixed;
    let fitting = present
        .iter()
        .rev()
        .take_while(|control| {
            room -= foldable_width(**control) + TOOL_GAP;
            room >= 0.
        })
        .count();
    present[..present.len() - fitting].to_vec()
}

pub fn folded_items(
    mut popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    app: &Entity<AppState>,
    model: &CallModel,
    folded: &FoldedControls,
) -> PopupMenu {
    if folded.items.is_empty() {
        return popup;
    }
    for item in &folded.items {
        popup = match item {
            Foldable::View => view_submenu(popup, window, cx, app, folded.fullscreen),
            Foldable::Reactions => reactions_submenu(popup, window, cx, app, model),
            Foldable::RaiseHand => hand_item(popup, app, model),
            Foldable::Rooms => rooms_item(popup, app, folded.rooms_open),
            Foldable::Apps => apps_submenu(popup, window, cx, app),
            Foldable::People => people_item(popup, app, folded.people_open),
            Foldable::Chat => chat_item(popup, app, folded),
            Foldable::PopOut => pop_out_item(popup, app),
            Foldable::ReturnMain => return_main_item(popup, app),
        };
    }
    popup.separator()
}

fn view_submenu(
    popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    app: &Entity<AppState>,
    fullscreen: bool,
) -> PopupMenu {
    let app = app.clone();
    popup.submenu_with_icon(
        Some(Icon::new(IconName::LayoutGrid)),
        tr("calls.chrome.view"),
        window,
        cx,
        move |menu, _, cx| {
            let state = app.read(cx);
            let Some(call) = state.call.as_ref() else {
                return menu;
            };
            view_items(menu, &app, &call.model, fullscreen)
        },
    )
}

/// Call reactions travel under their wire names; unknown ones show as they are.
pub(super) fn reaction_text(name: &str) -> String {
    match name {
        "like" | "heart" | "applause" | "laugh" | "surprised" => {
            tr(&format!("calls.reaction.{name}"))
        }
        other => other.to_owned(),
    }
}

fn reactions_submenu(
    popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    app: &Entity<AppState>,
    model: &CallModel,
) -> PopupMenu {
    let app = app.clone();
    let can_react = model.can_react();
    popup.submenu_with_icon(
        Some(Icon::new(IconName::FaceSlightlySmiling)),
        tr("calls.chrome.reactions"),
        window,
        cx,
        move |mut menu, _, _| {
            for reaction in Reaction::ALL {
                let app = app.clone();
                menu = menu.item(
                    PopupMenuItem::new(format!(
                        "{} {}",
                        reaction_glyph(&reaction),
                        reaction_text(reaction.name())
                    ))
                    .disabled(!can_react)
                    .on_click(move |_, _, cx| {
                        app.update(cx, |state, cx| {
                            state.send_call_reaction(reaction.clone(), cx)
                        })
                    }),
                );
            }
            menu
        },
    )
}

fn hand_item(popup: PopupMenu, app: &Entity<AppState>, model: &CallModel) -> PopupMenu {
    let app = app.clone();
    let raised = model.own_hand.is_some();
    popup.item(
        PopupMenuItem::new(if raised {
            tr("calls.chrome.lower_hand")
        } else {
            tr("calls.chrome.raise_hand")
        })
        .icon(IconName::Hand)
        .disabled(!model.can_react())
        .on_click(move |_, _, cx| app.update(cx, |state, cx| state.toggle_call_hand(cx))),
    )
}

fn rooms_item(popup: PopupMenu, app: &Entity<AppState>, open: bool) -> PopupMenu {
    let app = app.clone();
    popup.item(
        PopupMenuItem::new(tr("calls.breakout.title"))
            .icon(IconName::DoorOpen)
            .checked(open)
            .on_click(move |_, window, cx| toggle_breakout_panel(&app, window, cx)),
    )
}

fn people_item(popup: PopupMenu, app: &Entity<AppState>, open: bool) -> PopupMenu {
    let app = app.clone();
    popup.item(
        PopupMenuItem::new(if open {
            tr("calls.people.close_list")
        } else {
            tr("calls.people.show")
        })
        .icon(IconName::Users)
        .on_click(move |_, _, cx| app.update(cx, |state, cx| state.toggle_call_people(cx))),
    )
}

fn chat_item(popup: PopupMenu, app: &Entity<AppState>, folded: &FoldedControls) -> PopupMenu {
    let app = app.clone();
    let label = match (folded.chat_open, folded.chat_unread) {
        (true, _) => tr("calls.chrome.close_chat"),
        (false, 0) => tr("calls.chrome.open_chat"),
        (false, unread) => tr_with(
            "calls.chrome.open_chat_unread",
            &[("count", &unread.to_string())],
        ),
    };
    popup.item(
        PopupMenuItem::new(label)
            .icon(IconName::MessageCircle)
            .on_click(move |_, _, cx| app.update(cx, |state, cx| state.toggle_call_chat(cx))),
    )
}

fn pop_out_item(popup: PopupMenu, app: &Entity<AppState>) -> PopupMenu {
    let app = app.clone();
    popup.item(
        PopupMenuItem::new(tr("calls.stage.pop_out"))
            .icon(IconName::ExternalLink)
            .on_click(move |_, _, cx| app.update(cx, |state, cx| state.pop_out_stage(cx))),
    )
}

fn return_main_item(popup: PopupMenu, app: &Entity<AppState>) -> PopupMenu {
    let app = app.clone();
    popup.item(
        PopupMenuItem::new(tr("calls.chrome.return_main"))
            .on_click(move |_, _, cx| app.update(cx, |state, cx| state.return_to_main_meeting(cx))),
    )
}

#[cfg(test)]
mod tests {
    use super::{Foldable, TITLE_RESERVE, fixed_controls_width, folded_for_width, in_more_menu};

    const ALL: [Foldable; 3] = [Foldable::Reactions, Foldable::People, Foldable::Chat];
    const SLOT: f32 = 56. + 2.;
    const FIXED: f32 = 400.;

    fn width_for(fitting: f32) -> f32 {
        FIXED + TITLE_RESERVE + fitting * SLOT
    }

    #[test]
    fn nothing_folds_when_everything_fits() {
        assert!(folded_for_width(width_for(3.), FIXED, &ALL).is_empty());
        assert!(folded_for_width(width_for(9.), FIXED, &ALL).is_empty());
    }

    #[test]
    fn folds_reactions_first_then_people() {
        assert_eq!(
            folded_for_width(width_for(2.), FIXED, &ALL),
            [Foldable::Reactions]
        );
        assert_eq!(
            folded_for_width(width_for(1.), FIXED, &ALL),
            [Foldable::Reactions, Foldable::People]
        );
    }

    #[test]
    fn everything_folds_when_only_the_fixed_controls_fit() {
        assert_eq!(folded_for_width(width_for(0.), FIXED, &ALL), ALL);
        assert_eq!(folded_for_width(100., FIXED, &ALL), ALL);
    }

    #[test]
    fn long_labels_fold_the_others_earlier() {
        let _lock = crate::i18n::locale_test_lock();
        let english = fixed_controls_width(false, false, false, false);
        app_base::ui_locale::apply_locale("fr");
        assert_eq!(
            folded_for_width(width_for(3.), FIXED, &ALL),
            [Foldable::Reactions]
        );
        app_base::ui_locale::apply_locale("uk");
        assert!(fixed_controls_width(false, false, false, false) > english);
    }

    #[test]
    fn multi_word_labels_fold_the_others_earlier() {
        let _lock = crate::i18n::locale_test_lock();
        let english = fixed_controls_width(false, false, false, false);
        app_base::ui_locale::apply_locale("pt-BR");
        assert_eq!(
            folded_for_width(width_for(3.), FIXED, &ALL),
            [Foldable::Reactions]
        );
        app_base::ui_locale::apply_locale("el");
        assert!(fixed_controls_width(false, false, false, false) > english);
    }

    #[test]
    fn view_always_sits_in_more_and_the_hand_follows_the_reactions() {
        assert_eq!(in_more_menu(Vec::new()), [Foldable::View]);
        assert_eq!(
            in_more_menu(vec![Foldable::Reactions, Foldable::Chat]),
            [
                Foldable::View,
                Foldable::Reactions,
                Foldable::RaiseHand,
                Foldable::Chat
            ]
        );
    }

    #[test]
    fn fixed_width_counts_optional_controls() {
        let base = fixed_controls_width(false, false, false, false);
        assert_eq!(fixed_controls_width(true, false, false, false), base + 24.);
        assert_eq!(fixed_controls_width(false, true, false, false), base + 56.);
        assert_eq!(fixed_controls_width(false, false, true, false), base + 25.);
        assert_eq!(fixed_controls_width(false, false, false, true), base + 58.);
    }
}
