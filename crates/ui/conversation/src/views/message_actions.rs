use std::collections::HashSet;
use std::rc::Rc;

use app_ui_kit::key_stops::{key_stop, key_stops_wanted};
use app_ui_kit::spoken::{SpokenControl as _, joined};
use gpui_kit::assets::IconName;
use gpui_kit::base::GlobalState;
use gpui_kit::component::{
    FocusableExt as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    popover::Popover,
    tooltip::Tooltip,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::reaction_picker::{DoneHandler, Offer, PickHandler, ReactionPicker, emoji_name};
use super::reaction_pills::quick_reaction;
use super::reminder_time_dialog::open_reminder_time;
use super::toolbar_placement::{HoverChange, TOOLBAR_HEIGHT, toolbar_slot};
use super::widgets::{icon, symbol};
use crate::app_state::{AppHandle, AppState};
use crate::emoticons::without_tone;
use crate::forward_selection::{forward_label, multiple_messages_label, this_message_label};
use crate::i18n::{tr, tr_with};
use crate::post_follow::follow_label;
use crate::reminders::ReminderChoice;
use crate::rows::{ReadBy, reaction_glyph};
use crate::share_outlook::share_to_outlook_label;
use crate::theme::{self, ElevatedSurface as _};
use app_cards::views::dialog_overlay::app_icon;
use app_widgets::views::delegate_menu::delegate_entries;
pub use app_widgets::views::delegate_menu::{Action, DelegateEntry};

pub const MESSAGE_TOOLBAR_TAG: &str = "message-toolbar";
pub const TOOLBAR_EDIT_TAG: &str = "message-toolbar-edit";
pub const TOOLBAR_REPLY_TAG: &str = "message-toolbar-reply";
pub const TOOLBAR_THREAD_TAG: &str = "message-toolbar-reply-in-thread";
const BAR_BUTTON: f32 = 32.;
const BAR_PADDING: f32 = 3.;
const BAR_ICON: f32 = 16.;
/// The smiley has more room around it in its picture than the other icons.
const PICKER_ICON: f32 = 18.;
const QUICK_REACTION_SIZE: f32 = 18.;
const READ_BY_HEIGHT: f32 = 320.;
const DELEGATE_AGENT_SIZE: f32 = 11.;
const REMIND_ITEM_WIDTH: f32 = 188.;
const APP_ICON_SIZE: f32 = 18.;
const APP_ICON_RADIUS: f32 = 4.;
const ADD_REACTION_ICON: f32 = 15.;
const ADD_REACTION_EXTRA_WIDTH: f32 = 8.;

/// Sets a reminder at the time the menu showed for the picked choice.
pub type RemindAction = Rc<dyn Fn(chrono::DateTime<chrono::Utc>, &mut Window, &mut App)>;
pub type OpenChange = Rc<dyn Fn(bool, &mut Window, &mut App)>;

#[derive(Clone)]
pub struct AppActionEntry {
    pub title: String,
    pub app_name: String,
    pub icon_url: Option<String>,
    pub start: Action,
}

pub struct MessageMenu {
    pub app: Entity<AppState>,
    pub key: String,
    pub react: PickHandler,
    pub reply: Option<Action>,
    /// A post of a Threads channel opens its thread without a quote.
    pub open_thread: Option<Action>,
    pub forward: Option<Action>,
    pub forward_multiple: Option<Action>,
    pub copy_link: Option<Action>,
    pub copy: Action,
    pub immersive_reader: Option<Action>,
    pub translate: Option<Action>,
    pub translate_label: SharedString,
    pub share_to_outlook: Option<Action>,
    pub save: Option<Action>,
    pub saved: bool,
    pub remind: Option<RemindAction>,
    pub remove_reminder: Option<Action>,
    pub reminder_at: Option<chrono::DateTime<chrono::Utc>>,
    pub toggle_pinned: Option<Action>,
    pub pinned: bool,
    pub toggle_follow: Option<Action>,
    pub followed: bool,
    pub edit: Option<Action>,
    pub delete: Option<Action>,
    pub report: Option<Action>,
    pub mark_unread: Option<Action>,
    pub refresh_card: Option<Action>,
    pub read_by: Option<ReadBy>,
    /// Only on a channel post: its thread in a window of its own.
    pub pop_out: Option<Action>,
    /// What apps offer for the message.
    pub app_actions: Vec<AppActionEntry>,
    pub delegate: Vec<DelegateEntry>,
    pub manage_agents: Option<Action>,
    pub pin: OpenChange,
    pub hover: HoverChange,
    pub picker: Entity<ReactionPicker>,
    /// A key opened the picker, not a click.
    pub picker_open: bool,
    pub quick: Vec<String>,
    pub mine: HashSet<String>,
    pub done: DoneHandler,
    pub offer: Offer,
}

fn element_id(prefix: &str, key: &str) -> ElementId {
    ElementId::Name(format!("{prefix}-{key}").into())
}

fn bar_variant(cx: &App) -> ButtonCustomVariant {
    ButtonCustomVariant::new(cx)
        .foreground(theme::text_soft())
        .hover(theme::popup_hover())
        .active(theme::popup_hover())
}

pub(super) fn bar_button(id: ElementId, name: String) -> Stateful<Div> {
    div()
        .id(id)
        .button_named(name)
        .size(px(BAR_BUTTON))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(7.))
        .cursor_pointer()
        .hover(|button| button.bg(theme::popup_hover()))
}

/// Whether a press takes the own reaction back: it does so in any skin tone.
fn has_reacted(mine: &HashSet<String>, glyph: &str) -> bool {
    let wanted = without_tone(&reaction_glyph(glyph));
    mine.iter().any(|own| without_tone(own) == wanted)
}

pub(super) fn reaction_button(
    menu: &MessageMenu,
    glyph: &str,
    index: usize,
    is_in_menu: bool,
    cx: &App,
) -> AnyElement {
    let (react, done, picked) = (menu.react.clone(), menu.done.clone(), glyph.to_owned());
    let selected = menu.mine.contains(&reaction_glyph(glyph));
    bar_button(
        element_id(&format!("quick-reaction-{index}"), &menu.key),
        emoji_name(glyph),
    )
    .when(is_in_menu, key_stop)
    .aria_toggled(has_reacted(&menu.mine, glyph).into())
    .text_size(px(17.))
    .font_family(theme::EMOJI_FONT_FAMILY)
    .when(selected, |button| button.bg(theme::reaction_on_own()))
    .child(quick_reaction(
        glyph,
        QUICK_REACTION_SIZE,
        &menu.app.read(cx).directory,
    ))
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        react(&picked, window, cx);
        done(window, cx);
    })
    .into_any_element()
}

#[derive(Clone)]
pub struct ReactionAdder {
    pub key: String,
    pub picker: Entity<ReactionPicker>,
    pub react: PickHandler,
    pub done: DoneHandler,
    pub mine: HashSet<String>,
    pub pin: OpenChange,
    pub offer: Offer,
}

impl MessageMenu {
    pub fn reaction_adder(&self) -> ReactionAdder {
        ReactionAdder {
            key: self.key.clone(),
            picker: self.picker.clone(),
            react: self.react.clone(),
            done: self.done.clone(),
            mine: self.mine.clone(),
            pin: self.pin.clone(),
            offer: self.offer,
        }
    }
}

fn picker_popover(
    adder: ReactionAdder,
    prefix: &str,
    trigger: Button,
    anchor: Anchor,
    open: bool,
) -> AnyElement {
    let ReactionAdder {
        key,
        picker,
        react,
        done,
        mine,
        pin,
        offer,
    } = adder;
    let picker_reset = picker.clone();
    Popover::new(element_id(prefix, &key))
        .accessibility_label(tr("reactions.choose_emoji"))
        .anchor(anchor)
        .trigger(trigger)
        .default_open(open)
        .on_open_change(move |open, window, cx| {
            pin(*open, window, cx);
            if *open {
                picker_reset.update(cx, |picker, cx| picker.reset(window, cx));
            }
        })
        .content(move |_, _, cx| {
            let popover = cx.entity().downgrade();
            picker.update(cx, |picker, cx| {
                picker.set_target(
                    react.clone(),
                    done.clone(),
                    popover,
                    mine.clone(),
                    offer,
                    cx,
                )
            });
            picker.clone()
        })
        .into_any_element()
}

/// The Tab key stops at it in a menu, and not in the toolbar that goes when the pointer moves away.
pub(super) fn picker_button(menu: &MessageMenu, is_in_menu: bool, cx: &App) -> AnyElement {
    let trigger = Button::new(element_id("add-reaction", &menu.key))
        .tab_stop(is_in_menu)
        .focus_ring(!is_in_menu)
        .accessibility_label(tr("reactions.choose_emoji"))
        .child(symbol("mood", PICKER_ICON, theme::text_soft()))
        .custom(bar_variant(cx))
        .rounded(px(7.))
        .p_0()
        .size(px(BAR_BUTTON));
    picker_popover(
        menu.reaction_adder(),
        // An element of its own, as it counts as open from its first frame only.
        match menu.picker_open {
            true => "keyed-reaction-picker",
            false => "reaction-picker",
        },
        trigger,
        Anchor::TopRight,
        menu.picker_open,
    )
}

pub fn add_reaction_pill(adder: ReactionAdder, height: f32, cx: &App) -> AnyElement {
    let trigger = Button::new(element_id("pill-add-reaction", &adder.key))
        .tab_stop(key_stops_wanted())
        .focus_ring(!key_stops_wanted())
        .accessibility_label(tr("reactions.choose_emoji"))
        .child(symbol("mood", ADD_REACTION_ICON, theme::text_muted()))
        .custom(
            ButtonCustomVariant::new(cx)
                .color(theme::border_strong())
                .foreground(theme::text_muted())
                .hover(theme::popup_hover())
                .active(theme::popup_hover()),
        )
        .rounded(px(height / 2.))
        .p_0()
        .h(px(height))
        .w(px(height + ADD_REACTION_EXTRA_WIDTH));
    picker_popover(
        adder,
        "pill-reaction-picker",
        trigger,
        Anchor::TopLeft,
        false,
    )
}

/// The actions of one message, shared by the toolbar's more menu and the right-click menu.
#[derive(Clone)]
pub struct MenuActions {
    reply: Option<Action>,
    open_thread: Option<Action>,
    forward: Option<Action>,
    forward_multiple: Option<Action>,
    copy_link: Option<Action>,
    copy: Action,
    immersive_reader: Option<Action>,
    translate: Option<Action>,
    translate_label: SharedString,
    save: Option<Action>,
    saved: bool,
    remind: Option<RemindAction>,
    remove_reminder: Option<Action>,
    reminder_at: Option<chrono::DateTime<chrono::Utc>>,
    toggle_pinned: Option<Action>,
    pinned: bool,
    toggle_follow: Option<Action>,
    followed: bool,
    edit: Option<Action>,
    delete: Option<Action>,
    report: Option<Action>,
    mark_unread: Option<Action>,
    refresh_card: Option<Action>,
    read_by: Option<ReadBy>,
    pop_out: Option<Action>,
    share_to_outlook: Option<Action>,
    app_actions: Vec<AppActionEntry>,
    delegate: Vec<DelegateEntry>,
    manage_agents: Option<Action>,
}

impl MenuActions {
    pub fn of(menu: &MessageMenu) -> Self {
        MenuActions {
            reply: menu.reply.clone(),
            open_thread: menu.open_thread.clone(),
            forward: menu.forward.clone(),
            forward_multiple: menu.forward_multiple.clone(),
            copy_link: menu.copy_link.clone(),
            copy: menu.copy.clone(),
            immersive_reader: menu.immersive_reader.clone(),
            translate: menu.translate.clone(),
            translate_label: menu.translate_label.clone(),
            save: menu.save.clone(),
            saved: menu.saved,
            remind: menu.remind.clone(),
            remove_reminder: menu.remove_reminder.clone(),
            reminder_at: menu.reminder_at,
            toggle_pinned: menu.toggle_pinned.clone(),
            pinned: menu.pinned,
            toggle_follow: menu.toggle_follow.clone(),
            followed: menu.followed,
            edit: menu.edit.clone(),
            delete: menu.delete.clone(),
            report: menu.report.clone(),
            mark_unread: menu.mark_unread.clone(),
            refresh_card: menu.refresh_card.clone(),
            read_by: menu.read_by.clone(),
            pop_out: menu.pop_out.clone(),
            share_to_outlook: menu.share_to_outlook.clone(),
            app_actions: menu.app_actions.clone(),
            delegate: menu.delegate.clone(),
            manage_agents: menu.manage_agents.clone(),
        }
    }

    pub fn for_context_menu(menu: &MessageMenu, selection: Option<&str>) -> Self {
        let mut actions = Self::of(menu);
        if let Some(selection) = selection {
            let text = selection.to_owned();
            actions.copy = Rc::new(move |_, cx| {
                if app_ui_kit::copy_guard::refused(cx) {
                    return;
                }
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            });
        }
        actions
    }

    /// The right-click menu adds the agent actions as a submenu; the toolbar has its own button for them. Reply is on top,
    /// except in the toolbar's menu when the bar itself shows Reply.
    pub fn fill(
        &self,
        popup: PopupMenu,
        right_click: bool,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let mut popup = popup;
        if let Some(reply) = self.reply.clone()
            && (right_click || self.edit.is_some())
        {
            popup = popup.item(
                PopupMenuItem::new(tr("message_menu.reply"))
                    .icon(IconName::Reply)
                    .on_click(move |_, window, cx| reply(window, cx)),
            );
        }
        if right_click && let Some(open_thread) = self.open_thread.clone() {
            popup = popup.item(
                PopupMenuItem::new(tr("composer.reply_in_thread"))
                    .icon(IconName::MessageSquare)
                    .on_click(move |_, window, cx| open_thread(window, cx)),
            );
        }
        if right_click && self.manage_agents.is_some() {
            let (entries, manage_agents) = (self.delegate.clone(), self.manage_agents.clone());
            popup = popup.submenu_with_icon(
                Some(IconName::Bot.into()),
                tr("message_menu.agents"),
                window,
                cx,
                move |submenu, _, _| delegate_entries(submenu, &entries, manage_agents.clone()),
            );
        }
        popup = self.fill_rest(popup, window, cx);
        popup
    }

    fn fill_rest(
        &self,
        popup: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        fn item(label: impl Into<SharedString>, glyph: IconName, action: Action) -> PopupMenuItem {
            PopupMenuItem::new(label)
                .icon(glyph)
                .on_click(move |_, window, cx| action(window, cx))
        }
        let mut popup = popup;
        match (self.forward.clone(), self.forward_multiple.clone()) {
            (Some(forward), Some(forward_multiple)) => {
                popup = popup.submenu_with_icon(
                    Some(IconName::Forward.into()),
                    forward_label(),
                    window,
                    cx,
                    move |submenu, _, _| {
                        let (single, multiple) = (forward.clone(), forward_multiple.clone());
                        submenu
                            .item(
                                PopupMenuItem::new(this_message_label())
                                    .on_click(move |_, window, cx| single(window, cx)),
                            )
                            .item(
                                PopupMenuItem::new(multiple_messages_label())
                                    .on_click(move |_, window, cx| multiple(window, cx)),
                            )
                    },
                );
            }
            (Some(forward), None) => {
                popup = popup.item(item(forward_label(), IconName::Forward, forward));
            }
            (None, _) => {}
        }
        if let Some(pop_out) = self.pop_out.clone() {
            popup = popup.item(item(
                tr("chat_pop_out.new_window_thread"),
                IconName::ExternalLink,
                pop_out,
            ));
        }
        if let Some(copy_link) = self.copy_link.clone() {
            popup = popup.item(item(tr("common.copy_link"), IconName::Link, copy_link));
        }
        popup = popup.item(item(
            tr("message_menu.copy_text"),
            IconName::Copy,
            self.copy.clone(),
        ));
        if let Some(save) = self.save.clone() {
            popup = popup.item(if self.saved {
                item(tr("message_menu.unsave"), IconName::BookmarkOff, save)
            } else {
                item(tr("message_menu.save"), IconName::Bookmark, save)
            });
        }
        if let Some(remind) = self.remind.clone() {
            // Teams: "Remind me", or "Edit reminder" once one is set, with Remove reminder last.
            let remove = self.remove_reminder.clone();
            let reminder_at = self.reminder_at;
            let label = if remove.is_some() {
                tr("message_menu.edit_reminder")
            } else {
                tr("message_menu.remind_me")
            };
            popup = popup.submenu_with_icon(
                Some(IconName::AlarmClock.into()),
                label,
                window,
                cx,
                move |submenu, _, _| remind_entries(submenu, &remind, reminder_at, remove.clone()),
            );
        }
        if let Some(toggle_pinned) = self.toggle_pinned.clone() {
            popup = popup.item(if self.pinned {
                item(tr("message_menu.unpin"), IconName::PinOff, toggle_pinned)
            } else {
                item(tr("message_menu.pin"), IconName::Pin, toggle_pinned)
            });
        }
        if let Some(edit) = self.edit.clone() {
            popup = popup.item(item(tr("message_menu.edit"), IconName::Pencil, edit));
        }
        if let Some(toggle_follow) = self.toggle_follow.clone() {
            let glyph = if self.followed {
                "unfollow_thread"
            } else {
                "follow_thread"
            };
            popup = popup.item(
                PopupMenuItem::new(follow_label(self.followed))
                    .icon(symbol(glyph, 18., theme::text()))
                    .on_click(move |_, window, cx| toggle_follow(window, cx)),
            );
        }
        if let Some(refresh_card) = self.refresh_card.clone() {
            popup = popup.item(item(
                tr("message_menu.refresh_card"),
                IconName::RefreshCw,
                refresh_card,
            ));
        }
        popup = popup.separator();
        if let Some(mark_unread) = self.mark_unread.clone() {
            popup = popup.item(item(
                tr("message_menu.mark_unread"),
                IconName::EyeOff,
                mark_unread,
            ));
        }
        if let Some(share_to_outlook) = self.share_to_outlook.clone() {
            popup = popup.item(item(
                share_to_outlook_label(),
                IconName::Mail,
                share_to_outlook,
            ));
        }
        if let Some(immersive_reader) = self.immersive_reader.clone() {
            popup = popup.item(item(
                tr("message_menu.immersive_reader"),
                IconName::BookOpen,
                immersive_reader,
            ));
        }
        let translate_label = self.translate_label.clone();
        if let Some(translate) = self.translate.clone() {
            popup = popup.submenu_with_icon(
                Some(IconName::Languages.into()),
                tr("message_menu.translation"),
                window,
                cx,
                move |submenu, _, _| {
                    let translate = translate.clone();
                    submenu.item(
                        PopupMenuItem::new(translate_label.clone())
                            .on_click(move |_, window, cx| translate(window, cx)),
                    )
                },
            );
        }
        if let Some(read_by) = self.read_by.clone() {
            let label = tr_with(
                "message_menu.read_by",
                &[
                    ("count", &read_by.names.len().to_string()),
                    ("total", &read_by.total.to_string()),
                ],
            );
            popup = popup.submenu_with_icon(
                Some(IconName::Eye.into()),
                label,
                window,
                cx,
                move |submenu, _, _| {
                    read_by.names.iter().fold(
                        submenu.scrollable(true).max_h(px(READ_BY_HEIGHT)),
                        |submenu, name| submenu.item(PopupMenuItem::new(name.clone())),
                    )
                },
            );
        }
        if !self.app_actions.is_empty() {
            let entries = self.app_actions.clone();
            popup = popup.submenu_with_icon(
                Some(IconName::LayoutGrid.into()),
                tr("card.more_actions"),
                window,
                cx,
                move |submenu, _, _| entries.iter().cloned().fold(submenu, app_action),
            );
        }
        if let Some(report) = self.report.clone() {
            popup = popup.item(item(tr("message_menu.report"), IconName::Flag, report));
        }
        if let Some(delete) = self.delete.clone() {
            popup = popup
                .separator()
                .item(item(tr("common.delete"), IconName::Trash, delete));
        }
        popup
    }
}

fn app_action(popup: PopupMenu, entry: AppActionEntry) -> PopupMenu {
    let AppActionEntry {
        title,
        app_name,
        icon_url,
        start,
    } = entry;
    let spoken = joined([title.clone(), app_name.clone()]);
    popup.item(
        PopupMenuItem::element(move |_, cx| {
            let state = cx.global::<AppHandle>().0.read(cx);
            h_flex()
                .gap(px(8.))
                .items_center()
                .child(app_icon(
                    state,
                    icon_url.as_deref(),
                    &app_name,
                    APP_ICON_SIZE,
                    APP_ICON_RADIUS,
                ))
                .child(title.clone())
        })
        .aria_label(spoken)
        .on_click(move |_, window, cx| start(window, cx)),
    )
}

fn more_button(menu: &MessageMenu, cx: &App) -> AnyElement {
    let actions = MenuActions::of(menu);
    let pin = menu.pin.clone();
    Button::new(element_id("message-more", &menu.key))
        .tab_stop(false)
        .accessibility_label(tr("card.more_actions"))
        .child(icon(IconName::Ellipsis, BAR_ICON, theme::text_soft()))
        .custom(bar_variant(cx))
        .rounded(px(7.))
        .size(px(BAR_BUTTON))
        .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, window, cx| {
            actions.fill(popup, false, window, cx)
        })
        .on_open_change(move |open, window, cx| pin(*open, window, cx))
        .into_any_element()
}

/// Teams' choices, each with the time it lands on, like the scheduled-send presets.
fn remind_entries(
    popup: PopupMenu,
    remind: &RemindAction,
    set_at: Option<chrono::DateTime<chrono::Utc>>,
    remove: Option<Action>,
) -> PopupMenu {
    let now = chrono::Local::now();
    let mut popup = popup;
    for choice in ReminderChoice::ALL {
        let (label, time, at) = (
            choice.label(),
            choice.hint(now).unwrap_or_default(),
            choice.at(now),
        );
        let remind = remind.clone();
        let spoken = joined([label.clone(), time.clone()]);
        popup = popup.item(
            PopupMenuItem::element(move |_, _| {
                h_flex()
                    .w(px(REMIND_ITEM_WIDTH))
                    .gap(px(12.))
                    .items_center()
                    .justify_between()
                    .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(DELEGATE_AGENT_SIZE))
                            .text_color(theme::text_faint())
                            .child(time.clone()),
                    )
            })
            .aria_label(spoken)
            .on_click(move |_, window, cx| remind(at, window, cx)),
        );
    }
    let custom = remind.clone();
    popup = popup.item(
        PopupMenuItem::new(tr("composer.schedule.custom"))
            .on_click(move |_, window, cx| open_reminder_time(set_at, custom.clone(), window, cx)),
    );
    if let Some(remove) = remove {
        popup = popup.separator().item(
            PopupMenuItem::new(tr("message_menu.remove_reminder"))
                .icon(IconName::Trash)
                .on_click(move |_, window, cx| remove(window, cx)),
        );
    }
    popup
}

fn delegate_button(menu: &MessageMenu, cx: &App) -> AnyElement {
    let (entries, manage_agents, pin) = (
        menu.delegate.clone(),
        menu.manage_agents.clone(),
        menu.pin.clone(),
    );
    Button::new(element_id("message-delegate", &menu.key))
        .tab_stop(false)
        .accessibility_label(tr("message_menu.agents"))
        .child(icon(IconName::Bot, BAR_ICON, theme::text_soft()))
        .custom(bar_variant(cx))
        .rounded(px(7.))
        .size(px(BAR_BUTTON))
        .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, _, _| {
            delegate_entries(popup, &entries, manage_agents.clone())
        })
        .on_open_change(move |open, window, cx| pin(*open, window, cx))
        .into_any_element()
}

pub fn message_toolbar(menu: MessageMenu, cx: &App) -> AnyElement {
    let hover = menu.hover.clone();
    let mut children: Vec<AnyElement> = menu
        .quick
        .iter()
        .enumerate()
        .map(|(index, glyph)| reaction_button(&menu, glyph, index, false, cx))
        .collect();
    children.push(picker_button(&menu, false, cx));
    children.push(
        div()
            .w(px(1.))
            .h_full()
            .mx(px(4.))
            .flex_none()
            .bg(theme::popup_hover())
            .into_any_element(),
    );
    // Teams: own messages have Edit here and Reply in the more menu.
    if let Some(edit) = menu.edit.clone() {
        children.push(
            bar_button(
                element_id("toolbar-edit", &menu.key),
                tr("message_menu.edit"),
            )
            .debug_selector(|| TOOLBAR_EDIT_TAG.into())
            .child(icon(IconName::Pencil, BAR_ICON, theme::text_soft()))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                edit(window, cx);
            })
            .into_any_element(),
        );
    } else if let Some(reply) = menu.reply.clone() {
        children.push(
            bar_button(
                element_id("toolbar-reply", &menu.key),
                tr("message_menu.reply"),
            )
            .debug_selector(|| TOOLBAR_REPLY_TAG.into())
            .child(icon(IconName::Reply, 16., theme::text_soft()))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                reply(window, cx);
            })
            .into_any_element(),
        );
    }
    if let Some(open_thread) = menu.open_thread.clone() {
        children.push(
            bar_button(
                element_id("toolbar-reply-in-thread", &menu.key),
                tr("composer.reply_in_thread"),
            )
            .debug_selector(|| TOOLBAR_THREAD_TAG.into())
            .tooltip(|window, cx| Tooltip::new(tr("composer.reply_in_thread")).build(window, cx))
            .child(icon(IconName::MessageSquare, 16., theme::text_soft()))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                open_thread(window, cx);
            })
            .into_any_element(),
        );
    }
    if menu.manage_agents.is_some() {
        children.push(delegate_button(&menu, cx));
    }
    children.push(more_button(&menu, cx));
    let bar = h_flex()
        .debug_selector(|| MESSAGE_TOOLBAR_TAG.into())
        .h(px(TOOLBAR_HEIGHT))
        .px(px(BAR_PADDING))
        .gap(px(1.))
        .items_center()
        .rounded(px(10.))
        .flyout_surface()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            GlobalState::suppress_text_selection(cx)
        })
        .children(children);
    toolbar_slot(element_id("message-toolbar", &menu.key), hover, bar).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::has_reacted;

    #[test]
    fn a_reaction_is_the_own_one_in_any_skin_tone() {
        let mine = |glyph: &str| [glyph.to_owned()].into();
        assert!(has_reacted(&mine("👍"), "👍🏽"));
        assert!(has_reacted(&mine("👍🏽"), "👍"));
        assert!(has_reacted(&mine("❤"), "❤\u{FE0F}"));
        assert!(!has_reacted(&mine("👍"), "👏🏽"));
    }
}
