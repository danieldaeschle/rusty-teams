//! The page with the saved contacts, laid out like the list of Teams' People app.

mod folders;

use std::ops::Range;

use app_ui_kit::list_cursor::{
    ListCursor, ListKey, RowSpot, TabStop as _, at_spot, part_in_view, with_mouse_press,
};
use app_ui_kit::spoken::{SpokenControl as _, joined, read_heading, read_text};
use chatsvc::contact_book::Contact;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::avatar::person_avatar;
use super::contact_categories::{category_icon, open_contact_categories};
use super::contact_dialog::{confirm_delete_contact, open_contact_form, shown_name};
use super::new_chat::{FoundPeople, Pick, SearchFailed, find_people};
use super::widgets::{icon, menu_icon};
use crate::active_locale::{ActiveLocale, localized_input};
use crate::app_state::{AppEvent, AppState};
use crate::contacts::{ContactFolder, ContactSort, listed_contacts};
use crate::i18n::tr;
use crate::profile_model::mailto_url;
use crate::theme;

pub const CONTACTS_VIEW_TAG: &str = "shell/islands/main/contacts-view";
pub const CONTACTS_CURSOR_TAG: &str = "shell/islands/main/contacts-view/cursor";
const HEADER_HEIGHT: f32 = 48.;
const TOOLBAR_HEIGHT: f32 = 44.;
const COLUMNS_HEIGHT: f32 = 32.;
const PAGE_PADDING: f32 = 24.;
/// Rows reach into the page's padding, so that their text lines up with the title.
const ROW_INSET: f32 = 10.;
const ROW_HEIGHT: f32 = 52.;
/// Rows this far out of view are drawn too.
const VIEWPORT_MARGIN: f32 = 300.;
const AVATAR_SIZE: f32 = 32.;
const COLUMN_GAP: f32 = 16.;
const ACTIONS_WIDTH: f32 = 128.;
const ACTION_SIZE: f32 = 28.;
const SHOWN_CATEGORIES: usize = 3;
const SEARCH_WIDTH: f32 = 220.;
/// Of the window without the folders.
const OFFICE_MIN_WIDTH: f32 = 1040.;
const COMPANY_MIN_WIDTH: f32 = 800.;
const FOLDERS_MIN_WINDOW_WIDTH: f32 = 1000.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    Chat,
    Call,
    SpeedDial,
}

pub struct ContactsView {
    app: Entity<AppState>,
    search: Entity<InputState>,
    sort: ContactSort,
    ascending: bool,
    folder: ContactFolder,
    categories_open: bool,
    listed: Vec<Contact>,
    spots: Vec<(SharedString, RowSpot)>,
    visits: usize,
    scroll: ScrollHandle,
    cursor: ListCursor,
    focus_handle: FocusHandle,
    /// The list had the keyboard before a card or a dialog took it.
    return_to_list: bool,
    _subscriptions: [Subscription; 3],
}

impl ContactsView {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = localized_input(|| tr("contacts.find"), window, cx);
        let subscriptions = [
            cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.start_at_the_top();
                    this.list_again(cx);
                }
            }),
            cx.subscribe_in(
                &app,
                window,
                |this, app, event: &AppEvent, window, cx| match event {
                    AppEvent::Contacts => {
                        let visits = app.read(cx).contacts.visits;
                        if std::mem::replace(&mut this.visits, visits) != visits {
                            this.start_at_the_top();
                            this.folder = ContactFolder::All;
                            let search = this.search.clone();
                            search.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        this.list_again(cx)
                    }
                    AppEvent::Refresh => cx.notify(),
                    _ => {}
                },
            ),
            cx.observe_global::<ActiveLocale>(|_, cx| cx.notify()),
        ];
        ContactsView {
            app,
            search,
            sort: ContactSort::default(),
            ascending: true,
            folder: ContactFolder::All,
            categories_open: true,
            listed: Vec::new(),
            spots: Vec::new(),
            visits: 0,
            scroll: ScrollHandle::new(),
            cursor: ListCursor::new(CONTACTS_CURSOR_TAG, cx),
            focus_handle: cx.focus_handle(),
            return_to_list: false,
            _subscriptions: subscriptions,
        }
    }

    /// Gives the page the keyboard, where it was before something covered the page.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        if self.return_to_list && !self.listed.is_empty() {
            self.cursor.focus(window, cx);
        } else {
            window.focus(&self.focus_handle, cx);
        }
    }

    fn note_the_focus(&mut self, window: &Window, cx: &App) {
        if self.has_focus(window, cx) {
            self.return_to_list = self.cursor.has_focus(window);
        }
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
    }

    fn start_at_the_top(&mut self) {
        self.scroll.set_offset(Point::default());
        self.cursor.reset();
        self.return_to_list = false;
    }

    fn list_again(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value();
        let contacts = &self.app.read(cx).contacts;
        // A category goes with the last contact in it.
        if let ContactFolder::Category(name) = &self.folder
            && !(contacts.categories().iter()).any(|category| category.name == *name)
        {
            self.folder = ContactFolder::All;
        }
        self.listed = listed_contacts(&contacts.list, &query, self.sort, self.ascending);
        (self.listed).retain(|contact| contacts.is_in(&self.folder, contact));
        self.spots = spots(&self.listed);
        cx.notify();
    }

    fn sort_by(&mut self, sort: ContactSort, ascending: bool, cx: &mut Context<Self>) {
        (self.sort, self.ascending) = (sort, ascending);
        self.cursor.reset();
        self.list_again(cx);
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        let app = self.app.clone();
        h_flex()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .px(px(PAGE_PADDING))
            .gap(px(8.))
            .items_center()
            .child(
                read_heading("contacts-title", tr("contacts.title"))
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(div().flex_1())
            .child(
                h_flex()
                    .debug_selector(|| "contacts-find".into())
                    .w(px(SEARCH_WIDTH))
                    .min_w_0()
                    .h(px(32.))
                    .px(px(8.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(8.))
                    .bg(theme::surface_raised())
                    .child(icon(IconName::Search, 14., theme::text_muted()))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.search)
                                .appearance(false)
                                .bordered(false)
                                .aria_label(tr("contacts.find")),
                        ),
                    ),
            )
            .child(
                Button::new("contacts-add")
                    .debug_selector(|| "contacts-add".into())
                    .primary()
                    .flex_none()
                    .icon(IconName::Plus)
                    .label(tr("contacts.add_contact"))
                    .on_click(move |_, window, cx| {
                        open_contact_form(&app, None, Contact::default(), window, cx)
                    }),
            )
            .child(
                action_button("contacts-close", IconName::Close, tr("common.close"))
                    .tab_stop_with_ring()
                    .on_press(cx.listener(|this, _, _, cx| {
                        this.app.update(cx, |state, cx| state.close_contacts(cx));
                    })),
            )
    }

    fn toolbar(&self, has_folders: bool, cx: &mut Context<Self>) -> Div {
        let (view, sort, ascending) = (cx.weak_entity(), self.sort, self.ascending);
        let label = format!(
            "{} ({})",
            folders::folder_name(&self.folder),
            self.listed.len()
        );
        let heading = match has_folders {
            true => read_heading("contacts-count", label)
                .min_w_0()
                .truncate()
                .text_size(theme::text_body())
                .font_weight(FontWeight::SEMIBOLD)
                .into_any_element(),
            false => self.folder_menu(label, cx).into_any_element(),
        };
        h_flex()
            .h(px(TOOLBAR_HEIGHT))
            .flex_none()
            .px(px(PAGE_PADDING))
            .items_center()
            .justify_between()
            .child(heading)
            .child(
                div().debug_selector(|| "contacts-sort".into()).child(
                    Button::new("contacts-sort")
                        .ghost()
                        .small()
                        .icon(IconName::ArrowUpDown)
                        .label(tr("contacts.sort_by"))
                        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                            sort_menu(menu, &view, sort, ascending)
                        }),
                ),
            )
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.cursor.key(event, &self.spots, window) else {
            return;
        };
        cx.stop_propagation();
        cx.notify();
        if let ListKey::Press(id) = key
            && let Some(contact) = self.listed.iter().find(|contact| contact.id == *id)
        {
            let position = self.cursor.corner(&self.spots, &self.scroll);
            open_contact(&self.app, contact, position, window, cx);
        }
    }

    fn list_height(&self) -> f32 {
        self.listed.len() as f32 * ROW_HEIGHT + PAGE_PADDING - ROW_INSET
    }

    /// The rows in view, and some around them.
    fn drawn_rows(&self, window: &Window) -> Range<usize> {
        let shown = part_in_view(&self.scroll, self.list_height(), window);
        let first = ((shown.start - VIEWPORT_MARGIN).max(0.) / ROW_HEIGHT) as usize;
        let end = ((shown.end + VIEWPORT_MARGIN) / ROW_HEIGHT).ceil() as usize;
        first.min(self.listed.len())..end.min(self.listed.len())
    }

    fn row(
        &self,
        contact: &Contact,
        columns: Columns,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let has_keys = self.cursor.is_on(&contact.id, window);
        let row = contact_row(&self.app, self.app.read(cx), contact, columns, has_keys);
        let id = SharedString::from(contact.id.clone());
        with_mouse_press(
            row,
            cx.listener(move |view, _, _, _| view.cursor.go_to(id.clone())),
        )
    }

    fn list(&mut self, columns: Columns, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        self.cursor.follow(&self.spots, &self.scroll, window);
        let drawn = self.drawn_rows(window);
        let (from, to) = (
            drawn.start as f32 * ROW_HEIGHT,
            drawn.end as f32 * ROW_HEIGHT,
        );
        let rows = self.listed[drawn].iter();
        let undrawn = self.cursor.undrawn_row(&self.spots, from..to, window);
        let undrawn = undrawn.and_then(|(id, spot)| {
            let contact = self.listed.iter().find(|contact| contact.id == **id)?;
            let row = self.row(contact, columns, window, cx);
            Some(at_spot(*spot, PAGE_PADDING - ROW_INSET, row))
        });
        let list = v_flex()
            .w_full()
            .h(px(self.list_height()))
            .flex_none()
            .px(px(PAGE_PADDING - ROW_INSET))
            .pt(px(from))
            .children(rows.map(|contact| self.row(contact, columns, window, cx)))
            .children(undrawn);
        let held = self.cursor.hold(
            list,
            ("contacts-rows", tr("contacts.all")),
            &self.spots,
            &self.scroll,
            window,
            cx,
        );
        div()
            .id("contacts-list")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(held.on_key_down(cx.listener(Self::on_key)))
            .into_any_element()
    }

    fn body(&mut self, columns: Columns, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let contacts = &self.app.read(cx).contacts;
        if !self.listed.is_empty() {
            return v_flex()
                .flex_1()
                .min_h_0()
                .child(column_titles(columns))
                .child(self.list(columns, window, cx))
                .into_any_element();
        }
        let app = self.app.clone();
        let message = v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .px(px(PAGE_PADDING));
        if contacts.failed {
            return message
                .child(message_title(tr("contacts.load_failed")))
                .child(
                    Button::new("contacts-refresh")
                        .label(tr("contacts.refresh"))
                        .on_click(move |_, _, cx| {
                            app.update(cx, |state, cx| state.load_contacts(cx))
                        }),
                )
                .into_any_element();
        }
        if !contacts.loaded {
            return message
                .child(
                    read_text("contacts-loading", tr("contacts.loading"))
                        .text_size(theme::text_label())
                        .text_color(theme::text_muted()),
                )
                .into_any_element();
        }
        if contacts.list.is_empty() {
            return message
                .child(message_title(tr("contacts.empty")))
                .into_any_element();
        }
        if self.folder == ContactFolder::Favorites && self.search.read(cx).value().is_empty() {
            return message
                .child(message_title(tr("contact_tags.no_favorites")))
                .child(
                    Button::new("contacts-go-to-all")
                        .debug_selector(|| "contacts-go-to-all".into())
                        .label(tr("contact_tags.go_to_all"))
                        .on_click(
                            cx.listener(|view, _, _, cx| view.show_folder(ContactFolder::All, cx)),
                        ),
                )
                .into_any_element();
        }
        message
            .gap(px(4.))
            .child(message_title(tr("contacts.no_match")))
            .child(
                read_text("contacts-try-again", tr("contacts.try_again"))
                    .text_size(theme::text_label())
                    .text_color(theme::text_muted()),
            )
            .into_any_element()
    }
}

/// Where the row of each contact lies.
fn spots(contacts: &[Contact]) -> Vec<(SharedString, RowSpot)> {
    let spot = |(index, contact): (usize, &Contact)| {
        let (top, height) = (index as f32 * ROW_HEIGHT, ROW_HEIGHT);
        (contact.id.clone().into(), RowSpot { top, height })
    };
    contacts.iter().enumerate().map(spot).collect()
}

impl Render for ContactsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.note_the_focus(window, cx);
        let width = f32::from(window.viewport_size().width);
        let has_folders = width >= FOLDERS_MIN_WINDOW_WIDTH;
        let list_width = match has_folders {
            true => width - folders::WIDTH,
            false => width,
        };
        let columns = Columns {
            company: list_width >= COMPANY_MIN_WIDTH,
            office: list_width >= OFFICE_MIN_WIDTH,
        };
        v_flex()
            .id("contacts-view")
            .debug_selector(|| CONTACTS_VIEW_TAG.into())
            .track_focus(&self.focus_handle)
            .size_full()
            .rounded(px(10.))
            .overflow_hidden()
            .bg(theme::surface())
            .text_color(theme::text())
            .child(self.header(cx))
            .child(div().w_full().h(px(1.)).flex_none().bg(theme::border()))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .when(has_folders, |page| page.child(self.folders(cx)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.toolbar(has_folders, cx))
                            .child(self.body(columns, window, cx)),
                    ),
            )
    }
}

/// Which columns a window has room for, beside the name and the ways to reach somebody.
#[derive(Debug, Clone, Copy)]
struct Columns {
    company: bool,
    office: bool,
}

fn message_title(text: String) -> impl IntoElement {
    read_text("contacts-message", text)
        .text_center()
        .text_size(theme::text_body())
        .font_weight(FontWeight::SEMIBOLD)
}

fn action_button(id: &'static str, glyph: IconName, label: String) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .size(px(ACTION_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|button| button.bg(theme::popup_hover()))
        .icon_button_named(label)
        .child(icon(glyph, 16., theme::text_soft()))
}

fn column(share: f32) -> Div {
    div().flex_basis(relative(0.)).flex_grow(share).min_w_0()
}

fn column_titles(columns: Columns) -> Div {
    let title = |key: &str, share: f32| column(share).truncate().child(tr(key));
    h_flex()
        .h(px(COLUMNS_HEIGHT))
        .flex_none()
        .px(px(PAGE_PADDING))
        .gap(px(COLUMN_GAP))
        .items_center()
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
        .child(title("contacts.name", 3.))
        .child(title("contacts.contact_info", 3.))
        .when(columns.company, |row| {
            row.child(title("contacts.company", 2.))
        })
        .when(columns.office, |row| {
            row.child(title("contacts.office", 2.))
        })
        .child(div().w(px(ACTIONS_WIDTH)).flex_none())
}

fn sort_menu(
    menu: PopupMenu,
    view: &WeakEntity<ContactsView>,
    sort: ContactSort,
    ascending: bool,
) -> PopupMenu {
    let choice = |key: &str, checked: bool, to: (ContactSort, bool)| {
        let view = view.clone();
        PopupMenuItem::new(tr(key))
            .checked(checked)
            .on_click(move |_, _, cx| {
                view.update(cx, |view, cx| view.sort_by(to.0, to.1, cx))
                    .ok();
            })
    };
    let menu =
        ContactSort::ALL
            .into_iter()
            .fold(menu.label(tr("contacts.sort_by")), |menu, field| {
                let key = match field {
                    ContactSort::FirstName => "contacts.first_name",
                    ContactSort::LastName => "contacts.last_name",
                    ContactSort::Company => "contacts.company",
                    ContactSort::RecentlyAdded => "contacts.recently_added",
                };
                // The newest contact is the one looked for in that order.
                let first = field != ContactSort::RecentlyAdded;
                menu.item(choice(key, field == sort, (field, first)))
            });
    let (up, down) = match sort {
        ContactSort::RecentlyAdded => ("contacts.old_to_new", "contacts.new_to_old"),
        _ => ("contacts.a_to_z", "contacts.z_to_a"),
    };
    menu.separator()
        .label(tr("contacts.sort_order"))
        .item(choice(up, ascending, (sort, true)))
        .item(choice(down, !ascending, (sort, false)))
}

struct Person {
    user_id: String,
    name: String,
}

/// The Teams account behind the contact, or behind one of its addresses.
fn person_behind(
    app: &Entity<AppState>,
    contact: &Contact,
    cx: &App,
) -> Task<Result<Option<Person>, SearchFailed>> {
    let state = app.read(cx);
    if !contact.user_id.is_empty() {
        return Task::ready(Ok(Some(Person {
            user_id: contact.user_id.clone(),
            name: shown_name(contact),
        })));
    }
    let demo = state.mode.demo;
    let searches: Vec<(String, Task<FoundPeople>)> = contact
        .emails
        .iter()
        .map(|email| {
            // The sample people are found by name only.
            let query = if demo { contact.title() } else { email };
            (email.clone(), find_people(app, query, cx))
        })
        .collect();
    cx.background_spawn(async move {
        let mut nobody = Ok(None);
        for (email, found) in searches {
            let mut people = match found.await {
                Ok(people) => people.into_iter(),
                Err(failed) => {
                    nobody = Err(failed);
                    continue;
                }
            };
            if let Some(person) = people.find(|person| has_address(person, &email)) {
                let (user_id, name) = (person.user_id, person.name);
                return Ok(Some(Person { user_id, name }));
            }
        }
        nobody
    })
}

fn reach(app: &Entity<AppState>, contact: &Contact, way: Reach, cx: &mut App) {
    let person = person_behind(app, contact, cx);
    let app = app.downgrade();
    cx.spawn(async move |cx| {
        let person = person.await;
        app.update(cx, |state, cx| match (person, way) {
            (Ok(Some(person)), Reach::Chat) => state.open_chat_with(&person.user_id, cx),
            (Ok(Some(person)), Reach::Call) => state.call_person(&person.user_id, false, cx),
            (Ok(Some(person)), Reach::SpeedDial) => {
                state.add_to_speed_dial(&person.user_id, &person.name, cx)
            }
            (Ok(None), _) => state.raise_notice(tr("contacts.no_match"), None, cx),
            (Err(SearchFailed), _) => state.raise_notice(tr("new_chat.search_failed"), None, cx),
        })
        .ok();
    })
    .detach();
}

fn has_address(person: &Pick, email: &str) -> bool {
    let mut addresses = person.mail.iter().chain(&person.aliases);
    addresses.any(|address| address.eq_ignore_ascii_case(email))
}

fn favorite_label(favorite: bool) -> String {
    tr(match favorite {
        true => "contact_tags.remove_favorite",
        false => "contact_tags.add_favorite",
    })
}

fn contact_menu(menu: PopupMenu, app: &Entity<AppState>, contact: &Contact, cx: &App) -> PopupMenu {
    let contacts = &app.read(cx).contacts;
    let way = |key: &str, glyph: IconName, way: Reach| {
        let (app, contact) = (app.clone(), contact.clone());
        PopupMenuItem::new(tr(key))
            .icon(menu_icon(glyph))
            .on_click(move |_, _, cx| reach(&app, &contact, way, cx))
    };
    let (edit_app, edited) = (app.clone(), contact.clone());
    let (delete_app, deleted) = (app.clone(), contact.clone());
    let menu = menu.item(
        PopupMenuItem::new(tr("contacts.edit"))
            .icon(menu_icon(IconName::Pencil))
            .on_click(move |_, window, cx| {
                open_contact_form(&edit_app, Some(edited.clone()), edited.clone(), window, cx)
            }),
    );
    let menu = match contacts.marks.get(&contact.id) {
        Some(marks) => {
            let (app, id, favorite) = (app.clone(), contact.id.clone(), marks.favorite);
            let glyph = match favorite {
                true => IconName::StarFill,
                false => IconName::Star,
            };
            menu.item(
                PopupMenuItem::new(favorite_label(favorite))
                    .icon(menu_icon(glyph))
                    .on_click(move |_, _, cx| {
                        app.update(cx, |state, cx| {
                            state.set_contact_favorite(&id, !favorite, cx)
                        });
                    }),
            )
        }
        None => menu,
    };
    let can_reach = can_reach(contact);
    let menu = menu.when(can_reach, |menu| {
        menu.item(way(
            "calls.page.speed_dial_add",
            IconName::Grip,
            Reach::SpeedDial,
        ))
    });
    let menu = menu.when(contacts.marks.contains_key(&contact.id), |menu| {
        let (app, id) = (app.clone(), contact.id.clone());
        menu.item(
            PopupMenuItem::new(tr("contact_tags.categorize"))
                .icon(menu_icon(IconName::Tag))
                .on_click(move |_, window, cx| open_contact_categories(&app, &id, window, cx)),
        )
    });
    let menu = menu.when(can_reach, |menu| {
        menu.separator()
            .item(way("common.chat", IconName::MessageSquare, Reach::Chat))
            .item(way("calls.chrome.audio_call", IconName::Phone, Reach::Call))
    });
    let menu = match contact.emails.first().cloned() {
        Some(email) => menu.item(
            PopupMenuItem::new(tr("profile_card.email"))
                .icon(menu_icon(IconName::Mail))
                .on_click(move |_, _, cx| {
                    app_base::open_link::open_url(cx, &mailto_url(&email));
                }),
        ),
        None => menu,
    };
    let menu = menu.separator();
    let blocked = contacts.is_blocked(contact);
    let can_block = contacts.can_block(contact, app.read(cx).may_block_colleagues);
    let menu = match blocked || can_block {
        true => {
            let (app, user_id) = (app.clone(), contact.user_id.clone());
            let label = match blocked {
                true => "contact_tags.unblock",
                false => "contact_tags.block",
            };
            menu.item(
                PopupMenuItem::new(tr(label))
                    .icon(menu_icon(IconName::Ban))
                    .on_click(move |_, _, cx| {
                        app.update(cx, |state, cx| {
                            state.set_contact_blocked(&user_id, !blocked, cx)
                        });
                    }),
            )
        }
        false => menu,
    };
    menu.item(
        PopupMenuItem::new(tr("common.delete"))
            .icon(menu_icon(IconName::Delete))
            .on_click(move |_, window, cx| {
                confirm_delete_contact(&delete_app, &deleted, window, cx)
            }),
    )
}

fn can_reach(contact: &Contact) -> bool {
    !contact.emails.is_empty() || !contact.user_id.is_empty()
}

/// Teams opens the profile card of somebody with an account. Everybody else has the contact.
fn open_contact(
    app: &Entity<AppState>,
    contact: &Contact,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let person = person_behind(app, contact, cx);
    let (app, contact) = (app.clone(), contact.clone());
    window
        .spawn(cx, async move |cx| {
            let person = person.await;
            cx.update(|window, cx| match person {
                // A second click was faster, or the page is left.
                _ if window.has_active_dialog(cx) || !app.read(cx).contacts.open => {}
                Ok(Some(person)) => app.update(cx, |state, cx| {
                    state.open_profile_card(&person.user_id, position, cx)
                }),
                // The contact is there without the directory too.
                Ok(None) | Err(SearchFailed) => {
                    open_contact_form(&app, Some(contact.clone()), contact, window, cx)
                }
            })
            .ok();
        })
        .detach();
}

fn contact_row(
    app: &Entity<AppState>,
    state: &AppState,
    contact: &Contact,
    columns: Columns,
    has_keys: bool,
) -> AnyElement {
    let group = SharedString::from(format!("contact-{}", contact.id));
    let title = shown_name(contact);
    let email = contact.emails.first().cloned().unwrap_or_default();
    let phone = contact.phones().next().unwrap_or_default().to_owned();
    let selector = format!("contact/{title}");
    let contacts = &state.contacts;
    let (favorite, blocked) = (
        contacts.is_favorite(&contact.id),
        contacts.is_blocked(contact),
    );
    let categories = contacts.categories_of(&contact.id);
    let spoken_if = |on: bool, key: &str| on.then(|| tr(key)).unwrap_or_default();
    let words = joined([
        title.clone(),
        spoken_if(favorite, "contact_tags.favorite"),
        spoken_if(blocked, "contact_tags.blocked"),
        (categories.iter().map(|category| category.name.as_str()))
            .collect::<Vec<_>>()
            .join(", "),
        contact.job_title.clone(),
        email.clone(),
        phone.clone(),
        contact.company.clone(),
        contact.office.clone(),
    ]);
    let line = |text: &str, muted: bool| {
        (!text.is_empty()).then(|| {
            div()
                .truncate()
                .text_size(match muted {
                    true => theme::text_small(),
                    false => theme::text_label(),
                })
                .text_color(match muted {
                    true => theme::text_muted(),
                    false => theme::text(),
                })
                .child(text.to_owned())
        })
    };
    let can_reach = can_reach(contact);
    let tags = categories.iter().take(SHOWN_CATEGORIES).enumerate();
    let tags: Vec<_> = tags
        .map(|(index, category)| {
            let name = category.name.clone();
            category_icon(category.color)
                .id(("contact-category", index))
                .tooltip(move |window, cx| Tooltip::new(name.clone()).build(window, cx))
        })
        .collect();
    let star = contacts.marks.contains_key(&contact.id).then(|| {
        let (app, id) = (app.clone(), contact.id.clone());
        let glyph = match favorite {
            true => IconName::StarFill,
            false => IconName::Star,
        };
        action_button("contact-favorite", glyph, favorite_label(favorite))
            .when(!favorite, |star| {
                star.invisible()
                    .group_hover(group.clone(), |star| star.visible())
            })
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                app.update(cx, |state, cx| {
                    state.set_contact_favorite(&id, !favorite, cx)
                });
            })
    });
    let action = |id: &'static str, glyph: IconName, label: String, way: Reach| {
        let (app, contact) = (app.clone(), contact.clone());
        action_button(id, glyph, label)
            .invisible()
            .group_hover(group.clone(), |button| button.visible())
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                reach(&app, &contact, way, cx)
            })
    };
    let (menu_app, menu_contact) = (app.clone(), contact.clone());
    let (context_app, context_contact) = (app.clone(), contact.clone());
    let (open_app, opened) = (app.clone(), contact.clone());
    h_flex()
        .id(group.clone())
        .debug_selector(move || selector)
        .group(group.clone())
        .button_named(words)
        .when(has_keys, |row| row.aria_active_descendant())
        .h(px(ROW_HEIGHT))
        .flex_none()
        .w_full()
        .px(px(ROW_INSET))
        .gap(px(COLUMN_GAP))
        .items_center()
        .rounded(px(8.))
        .cursor_pointer()
        .hover(|row| row.bg(theme::row_hover()))
        .child(
            column(3.).child(
                h_flex()
                    .gap(px(10.))
                    .items_center()
                    .child(person_avatar(
                        &state.directory,
                        Some(contact.user_id.as_str()).filter(|id| !id.is_empty()),
                        &title,
                        AVATAR_SIZE,
                    ))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .children(line(&title, false))
                            .children(line(&contact.job_title, true)),
                    )
                    .children(blocked.then(|| {
                        div()
                            .flex_none()
                            .text_size(theme::text_small())
                            .text_color(theme::red_soft())
                            .child(tr("contact_tags.blocked"))
                    }))
                    .children(tags),
            ),
        )
        .child(
            column(3.)
                .children(line(&email, email.is_empty()))
                .children(line(&phone, !email.is_empty())),
        )
        .when(columns.company, |row| {
            row.child(column(2.).children(line(&contact.company, false)))
        })
        .when(columns.office, |row| {
            row.child(column(2.).children(line(&contact.office, false)))
        })
        .child(
            h_flex()
                .w(px(ACTIONS_WIDTH))
                .flex_none()
                .gap(px(4.))
                .justify_end()
                .children(star)
                .when(can_reach, |actions| {
                    actions
                        .child(action(
                            "contact-chat",
                            IconName::MessageSquare,
                            tr("common.chat"),
                            Reach::Chat,
                        ))
                        .child(action(
                            "contact-call",
                            IconName::Phone,
                            tr("calls.chrome.audio_call"),
                            Reach::Call,
                        ))
                })
                .child(
                    div()
                        .debug_selector(|| "contact-more".into())
                        // A press on the button must not open the contact under it.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            Button::new(SharedString::from(format!("{group}-more")))
                                .ghost()
                                .small()
                                .icon(IconName::Ellipsis)
                                .accessibility_label(tr("sidebar.more_options"))
                                // The same menu opens on the row with a key.
                                .tab_stop(false)
                                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, cx| {
                                    contact_menu(menu, &menu_app, &menu_contact, cx)
                                }),
                        ),
                ),
        )
        .on_press(move |event: &ClickEvent, window, cx| {
            open_contact(&open_app, &opened, event.position(), window, cx)
        })
        .context_menu(move |menu, _, cx| contact_menu(menu, &context_app, &context_contact, cx))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};

    use super::{Contact, SearchFailed, has_address, person_behind};
    use crate::app_state::{AppState, failing_test_engine};
    use crate::views::new_chat::Pick;

    #[gpui_kit::test]
    async fn a_failed_search_does_not_say_that_the_contact_has_no_account(cx: &mut TestAppContext) {
        // The engine answers from a thread of its own.
        cx.executor().allow_parking();
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store.clone(), Default::default()));
        let contact = Contact {
            emails: vec!["ada@example.com".into()],
            ..Default::default()
        };
        let signed_out = cx.update(|cx| person_behind(&app, &contact, cx)).await;
        assert_eq!(signed_out.err(), Some(SearchFailed));
        app.update(cx, |state, _| {
            state.engine = Some(failing_test_engine(store));
        });
        let failed = cx.update(|cx| person_behind(&app, &contact, cx)).await;
        assert_eq!(failed.err(), Some(SearchFailed));
    }

    #[test]
    fn a_contact_is_the_person_with_the_same_address_only() {
        let person = Pick {
            user_id: "ada".into(),
            name: "Ada Example".into(),
            mail: Some("Ada@example.com".into()),
            aliases: vec!["a.example@example.com".into()],
            organization: None,
        };
        assert!(has_address(&person, "ada@example.com"));
        assert!(has_address(&person, "A.Example@example.com"));
        assert!(!has_address(&person, "adam@example.com"));
    }
}
