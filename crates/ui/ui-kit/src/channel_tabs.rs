use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::ChannelTabRecord;
use teams_core::channel_tab_link;

use crate::list_cursor::{RING_WIDTH, TabStop as _};
use crate::spoken::{SpokenControl as _, counted};
use crate::theme;
use crate::widgets::{icon, menu_icon};
use app_base::ui_locale::tr;

const TAB_GAP: f32 = 4.;
const TAB_PADDING: f32 = 10.;
const TAB_TEXT_SIZE: f32 = 14.;
const INDICATOR_HEIGHT: f32 = 3.;
const CHAR_WIDTH: f32 = 7.5;
const LINK_ICON_SIZE: f32 = 13.;
/// The icon with the gap before it.
const LINK_ICON_WIDTH: f32 = LINK_ICON_SIZE + 5.;
const OVERFLOW_WIDTH: f32 = 44.;
/// What added tabs need at least: the "+N" button they fold into.
pub const FOLDED_TABS_WIDTH: f32 = TAB_GAP + OVERFLOW_WIDTH;
const ADD_BUTTON_SIZE: f32 = 28.;
/// What the "+" after the tabs needs.
pub const ADD_TAB_WIDTH: f32 = TAB_GAP + ADD_BUTTON_SIZE;
pub const ADD_TAB_TAG: &str = "shell/islands/main/add-tab";
pub const TAB_OVERFLOW_TAG: &str = "shell/islands/main/tab-overflow";
pub const TITLE_TEXT_SIZE: f32 = 15.;
pub const HEADER_TITLE_MAX_WIDTH: f32 = 240.;

pub const CHAT_SHARED_TAB_TAG: &str = "shell/islands/main/chat-shared-tab";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelPane {
    Posts,
    Shared,
    Recap,
    Whiteboard,
    Storyline,
}

pub type SelectPane = Rc<dyn Fn(ChannelPane, &mut App)>;
pub type OpenTab = Rc<dyn Fn(usize, &mut Window, &mut App)>;

pub type AddTab = Rc<dyn Fn(&mut Window, &mut App)>;
pub type TabMenu = Rc<dyn Fn(PopupMenu, usize, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

/// Where people may change the tabs.
#[derive(Clone)]
pub struct TabChanges {
    pub add: AddTab,
    pub menu: TabMenu,
}

#[derive(Clone)]
pub struct TabBarActions {
    pub select: SelectPane,
    pub open: OpenTab,
    pub changes: Option<TabChanges>,
}

impl TabBarActions {
    fn add_width(&self) -> f32 {
        self.changes.as_ref().map_or(0., |_| ADD_TAB_WIDTH)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabAction {
    Browser(String),
    ResolveLink,
}

pub fn tab_action(tab: &ChannelTabRecord, resolved_link: Option<&str>) -> TabAction {
    match (&tab.open_url, resolved_link) {
        (Some(url), _) => TabAction::Browser(url.clone()),
        (None, Some(link)) => TabAction::Browser(link.to_owned()),
        (None, None) => TabAction::ResolveLink,
    }
}

pub fn fallback_tab_link(tab: &ChannelTabRecord, channel_id: &str) -> String {
    channel_tab_link(channel_id, &tab.tab_id, &tab.name)
}

fn label_width(label: &str, external: bool) -> f32 {
    label.chars().count() as f32 * CHAR_WIDTH
        + 2. * TAB_PADDING
        + if external { LINK_ICON_WIDTH } else { 0. }
}

/// `built_in` are the labels of the tabs that always show.
pub fn visible_tab_count(
    built_in: &[String],
    tabs: &[ChannelTabRecord],
    available_width: f32,
) -> usize {
    let fixed = built_in
        .iter()
        .map(|label| label_width(label, false) + TAB_GAP)
        .sum::<f32>()
        - TAB_GAP;
    let widths: Vec<f32> = tabs
        .iter()
        .map(|tab| TAB_GAP + label_width(&tab.name, true))
        .collect();
    if fixed + widths.iter().sum::<f32>() <= available_width {
        return tabs.len();
    }
    let room = available_width - fixed - TAB_GAP - OVERFLOW_WIDTH;
    let mut used = 0.;
    widths
        .iter()
        .take_while(|width| {
            used += **width;
            used <= room
        })
        .count()
}

pub fn tab_label(
    id: ElementId,
    text: &str,
    active: bool,
    external: bool,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let color = if active {
        theme::text()
    } else {
        theme::text_muted()
    };
    h_flex()
        .id(id)
        .aria_label(text.to_owned())
        .map(|tab| match external {
            true => tab.role(Role::Link),
            false => tab.role(Role::Tab).aria_selected(active),
        })
        .relative()
        .h_full()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .px(px(TAB_PADDING - RING_WIDTH))
        .tab_stop_that_takes_clicks()
        .rounded(px(8.))
        .cursor_pointer()
        .text_size(px(TAB_TEXT_SIZE))
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .text_color(color)
        .hover(|tab| tab.text_color(theme::text()))
        .on_press(move |_, window, cx| on_click(window, cx))
        .child(text.to_owned())
        .when(external, |tab| {
            tab.child(icon(
                IconName::ExternalLink,
                LINK_ICON_SIZE,
                theme::text_faint(),
            ))
        })
        .when(active, |tab| tab.child(indicator()))
}

fn indicator() -> Div {
    div()
        .absolute()
        .bottom(px(-RING_WIDTH))
        .left(px(TAB_PADDING - RING_WIDTH))
        .right(px(TAB_PADDING - RING_WIDTH))
        .h(px(INDICATOR_HEIGHT))
        .rounded_full()
        .bg(theme::accent())
}

fn header_tab_row() -> Div {
    h_flex().h_full().gap(px(TAB_GAP)).items_center()
}

/// The tabs that always show.
fn built_in_tab_row() -> Stateful<Div> {
    header_tab_row()
        .id("built-in-tabs")
        .role(Role::TabList)
        .relative()
        .flex_none()
}

fn overflow_button(hidden: &[(usize, String)], actions: &TabBarActions) -> impl IntoElement {
    let entries = hidden.to_vec();
    let open = actions.open.clone();
    let changes = actions.changes.as_ref().map(|changes| changes.menu.clone());
    Button::new("channel-tab-overflow")
        .debug_selector(|| TAB_OVERFLOW_TAG.into())
        .ghost()
        .compact()
        .label(format!("+{}", hidden.len()))
        .accessibility_label(counted(&tr("calls.organizer.more"), hidden.len()))
        .dropdown_menu(move |menu, window, cx| {
            entries.iter().fold(menu, |menu, (index, name)| {
                let (open, index) = (open.clone(), *index);
                let submenu = changes.clone().map(|changes| {
                    PopupMenu::build(window, cx, move |popup, window, cx| {
                        changes(popup, index, window, cx)
                    })
                });
                let entry = match submenu.filter(|submenu| !submenu.read(cx).is_empty()) {
                    Some(submenu) => PopupMenuItem::submenu(name.clone(), submenu),
                    None => PopupMenuItem::new(name.clone()),
                };
                menu.item(
                    entry
                        .icon(menu_icon(IconName::ExternalLink))
                        .on_click(move |_, window, cx| open(index, window, cx)),
                )
            })
        })
}

/// The tabs people added, the last ones in a menu when there is no room for all.
fn added_tabs(
    tabs: &[ChannelTabRecord],
    visible: usize,
    actions: &TabBarActions,
) -> Vec<AnyElement> {
    let mut shown: Vec<AnyElement> = tabs
        .iter()
        .enumerate()
        .take(visible)
        .map(|(index, tab)| {
            let open = actions.open.clone();
            let label = tab_label(
                ElementId::NamedInteger("channel-tab".into(), index as u64),
                &tab.name,
                false,
                true,
                move |window, cx| open(index, window, cx),
            );
            let Some(menu) = actions.changes.as_ref().map(|changes| changes.menu.clone()) else {
                return label.into_any_element();
            };
            label
                .debug_selector(move || added_tab_selector(index))
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .menu_key_as_right_click()
                .context_menu(move |popup, window, cx| menu(popup, index, window, cx))
                .into_any_element()
        })
        .collect();
    let hidden: Vec<(usize, String)> = tabs
        .iter()
        .enumerate()
        .skip(visible)
        .map(|(index, tab)| (index, tab.name.clone()))
        .collect();
    if !hidden.is_empty() {
        shown.push(overflow_button(&hidden, actions).into_any_element());
    }
    if let Some(changes) = &actions.changes {
        shown.push(add_button(changes.add.clone()).into_any_element());
    }
    shown
}

pub fn added_tab_selector(index: usize) -> String {
    format!("shell/islands/main/added-tab-{index}")
}

fn add_button(add: AddTab) -> impl IntoElement {
    Button::new("chat-tab-add")
        .debug_selector(|| ADD_TAB_TAG.into())
        .ghost()
        .size(px(ADD_BUTTON_SIZE))
        .icon(IconName::Plus)
        .tooltip(tr("chat_tabs.add"))
        .accessibility_label(tr("chat_tabs.add"))
        .on_click(move |_, window, cx| add(window, cx))
}

/// Posts and Shared of a channel, then the tabs people added. `built_in_width` is laid over the
/// two that always show.
pub fn render_tab_bar(
    tabs: &[ChannelTabRecord],
    pane: ChannelPane,
    posts_label: &str,
    available_width: f32,
    built_in_width: impl IntoElement,
    actions: &TabBarActions,
) -> AnyElement {
    let built_in = [posts_label.to_owned(), tr("conversation.tab.shared")];
    let visible = visible_tab_count(&built_in, tabs, available_width - actions.add_width());
    let select = actions.select.clone();
    let posts = tab_label(
        "channel-tab-posts".into(),
        posts_label,
        pane == ChannelPane::Posts,
        false,
        {
            let select = select.clone();
            move |_, cx| select(ChannelPane::Posts, cx)
        },
    );
    let shared = tab_label(
        "channel-tab-shared".into(),
        &tr("conversation.tab.shared"),
        pane == ChannelPane::Shared,
        false,
        move |_, cx| select(ChannelPane::Shared, cx),
    );
    header_tab_row()
        .child(
            built_in_tab_row()
                .child(posts)
                .child(shared)
                .child(built_in_width),
        )
        .children(added_tabs(tabs, visible, actions))
        .into_any_element()
}

/// The built-in tabs that only some chats have.
#[derive(Debug, Clone, Copy, Default)]
pub struct ChatExtraTabs {
    pub recap: bool,
    pub whiteboard: bool,
    pub storyline: bool,
}

/// Chat, Shared and the built-in tabs that only some chats have, then the tabs people added.
/// `built_in_width` is laid over the tabs that always show.
pub fn render_chat_bar(
    tabs: &[ChannelTabRecord],
    pane: ChannelPane,
    extra: ChatExtraTabs,
    available_width: f32,
    built_in_width: impl IntoElement,
    actions: &TabBarActions,
) -> AnyElement {
    let select = actions.select.clone();
    let mut built_in = vec![tr("conversation.tab.chat"), tr("conversation.tab.shared")];
    if extra.recap {
        built_in.push(tr("conversation.tab.recap"));
    }
    if extra.whiteboard {
        built_in.push(tr("calls.organizer.whiteboard"));
    }
    if extra.storyline {
        built_in.push(tr("conversation.tab.storyline"));
    }
    let visible = visible_tab_count(&built_in, tabs, available_width - actions.add_width());
    let chat = tab_label(
        "chat-tab-chat".into(),
        &tr("conversation.tab.chat"),
        pane == ChannelPane::Posts,
        false,
        {
            let select = select.clone();
            move |_, cx| select(ChannelPane::Posts, cx)
        },
    );
    let shared = tab_label(
        "chat-tab-shared".into(),
        &tr("conversation.tab.shared"),
        pane == ChannelPane::Shared,
        false,
        {
            let select = select.clone();
            move |_, cx| select(ChannelPane::Shared, cx)
        },
    )
    .debug_selector(|| CHAT_SHARED_TAB_TAG.into());
    let recap = extra.recap.then(|| {
        let select = select.clone();
        tab_label(
            "chat-tab-recap".into(),
            &tr("conversation.tab.recap"),
            pane == ChannelPane::Recap,
            false,
            move |_, cx| select(ChannelPane::Recap, cx),
        )
        .debug_selector(|| "shell/islands/main/recap-tab".into())
    });
    let whiteboard = extra.whiteboard.then(|| {
        let select = select.clone();
        tab_label(
            "chat-tab-whiteboard".into(),
            &tr("calls.organizer.whiteboard"),
            pane == ChannelPane::Whiteboard,
            false,
            move |_, cx| select(ChannelPane::Whiteboard, cx),
        )
        .debug_selector(|| "shell/islands/main/whiteboard-tab".into())
    });
    let storyline = extra.storyline.then(|| {
        tab_label(
            "chat-tab-storyline".into(),
            &tr("conversation.tab.storyline"),
            pane == ChannelPane::Storyline,
            false,
            move |_, cx| select(ChannelPane::Storyline, cx),
        )
        .debug_selector(|| "shell/islands/main/storyline-tab".into())
    });
    header_tab_row()
        .child(
            built_in_tab_row()
                .child(chat)
                .child(shared)
                .children(recap)
                .children(whiteboard)
                .children(storyline)
                .child(built_in_width),
        )
        .children(added_tabs(tabs, visible, actions))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use store::ChannelTabRecord;

    use super::{TabAction, fallback_tab_link, tab_action, visible_tab_count};

    fn tab(name: &str, open_url: Option<&str>) -> ChannelTabRecord {
        ChannelTabRecord {
            tab_id: "tab-1".to_owned(),
            name: name.to_owned(),
            definition_id: "app".to_owned(),
            open_url: open_url.map(str::to_owned),
        }
    }

    fn website(url: &str) -> ChannelTabRecord {
        ChannelTabRecord {
            definition_id: "com.microsoft.teamspace.tab.web".to_owned(),
            ..tab("Docs", Some(url))
        }
    }

    #[test]
    fn website_tabs_open_in_the_browser() {
        assert_eq!(
            tab_action(&website("https://docs.example"), None),
            TabAction::Browser("https://docs.example".to_owned())
        );
    }

    #[test]
    fn other_tabs_with_a_page_open_it_in_the_browser() {
        let notes = tab("Notes", Some("https://onenote.example/web"));
        assert_eq!(
            tab_action(&notes, None),
            TabAction::Browser("https://onenote.example/web".to_owned())
        );
    }

    #[test]
    fn app_tabs_resolve_their_link_once_and_then_reuse_it() {
        let board = tab("Board", None);
        assert_eq!(tab_action(&board, None), TabAction::ResolveLink);
        assert_eq!(
            tab_action(&board, Some("https://teams.example/l/tab")),
            TabAction::Browser("https://teams.example/l/tab".to_owned())
        );
    }

    #[test]
    fn the_fallback_link_is_the_hand_built_deep_link() {
        assert_eq!(
            fallback_tab_link(&tab("Board", None), "19:c@thread.tacv2"),
            "https://teams.microsoft.com/l/channel/19:c@thread.tacv2/tab%3A%3Atab-1?label=Board"
        );
    }

    fn built_in() -> [String; 2] {
        ["Posts".to_owned(), "Shared".to_owned()]
    }

    #[test]
    fn every_tab_stays_visible_while_it_fits() {
        let tabs = [tab("Docs", None), tab("Planner", None)];
        assert_eq!(visible_tab_count(&built_in(), &tabs, 600.), 2);
    }

    #[test]
    fn tabs_that_do_not_fit_move_into_the_overflow() {
        let tabs: Vec<ChannelTabRecord> = (0..8)
            .map(|n| tab(&format!("Tab number {n}"), None))
            .collect();
        let visible = visible_tab_count(&built_in(), &tabs, 420.);
        assert!(visible > 0 && visible < tabs.len());
        assert_eq!(visible_tab_count(&built_in(), &tabs, 40.), 0);
    }
}
