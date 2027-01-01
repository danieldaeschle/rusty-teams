//! The left side of the page: all contacts, the favorites and the categories.

use app_ui_kit::list_cursor::TabStop as _;
use app_ui_kit::spoken::{SpokenControl as _, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::contact_categories::category_icon;
use super::super::widgets::icon;
use super::ContactsView;
use crate::contacts::ContactFolder;
use crate::i18n::tr;
use crate::theme;

pub(super) const WIDTH: f32 = 208.;
const ROW_HEIGHT: f32 = 34.;
const ICON_SIZE: f32 = 20.;

pub(super) fn folder_name(folder: &ContactFolder) -> String {
    match folder {
        ContactFolder::All => tr("contacts.all"),
        ContactFolder::Favorites => tr("contact_tags.favorites"),
        ContactFolder::Category(name) => name.clone(),
    }
}

fn glyph(name: IconName) -> Div {
    div()
        .size(px(ICON_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .child(icon(name, 16., theme::text_soft()))
}

fn plain_row(id: SharedString) -> Stateful<Div> {
    h_flex()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .h(px(ROW_HEIGHT))
        .flex_none()
        .w_full()
        .px(px(8.))
        .gap(px(8.))
        .items_center()
        .rounded(px(8.))
        .text_size(theme::text_body())
}

impl ContactsView {
    pub(super) fn show_folder(&mut self, folder: ContactFolder, cx: &mut Context<Self>) {
        self.folder = folder;
        self.start_at_the_top();
        self.list_again(cx);
    }

    fn folder_row(
        &self,
        folder: ContactFolder,
        glyph: Div,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (name, chosen) = (folder_name(&folder), self.folder == folder);
        let id = match &folder {
            ContactFolder::All => "contacts-folder/all".into(),
            ContactFolder::Favorites => "contacts-folder/favorites".into(),
            ContactFolder::Category(name) => format!("contacts-folder/category/{name}"),
        };
        plain_row(id.into())
            .button_named(name.clone())
            .aria_selected(chosen)
            .tab_stop_with_ring()
            .cursor_pointer()
            .when(chosen, |row| {
                row.bg(theme::row_hover()).font_weight(FontWeight::SEMIBOLD)
            })
            .hover(|row| row.bg(theme::row_hover()))
            .child(glyph)
            .child(div().flex_1().min_w_0().truncate().child(name))
            .on_press(cx.listener(move |view, _, _, cx| view.show_folder(folder.clone(), cx)))
    }

    pub(super) fn folders(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let categories = self.app.read(cx).contacts.categories();
        let open = self.categories_open;
        let head = plain_row("contacts-categories".into())
            .tab_stop_with_ring()
            .cursor_pointer()
            .hover(|row| row.bg(theme::row_hover()))
            .button_named(tr("contact_tags.categories"))
            .aria_expanded(open)
            .child(glyph(match open {
                true => IconName::ChevronDown,
                false => IconName::ChevronRight,
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(tr("contact_tags.categories")),
            )
            .on_press(cx.listener(|view, _, _, cx| {
                view.categories_open = !view.categories_open;
                cx.notify();
            }));
        let all = self.folder_row(ContactFolder::All, glyph(IconName::Users), cx);
        let favorites = self.folder_row(ContactFolder::Favorites, glyph(IconName::Star), cx);
        let none = categories.is_empty();
        let rows: Vec<_> = (categories.into_iter().filter(|_| open))
            .map(|category| {
                let icon = category_icon(category.color);
                self.folder_row(ContactFolder::Category(category.name), icon, cx)
            })
            .collect();
        v_flex()
            .w(px(WIDTH))
            .flex_none()
            .h_full()
            .border_r_1()
            .border_color(theme::border())
            .child(
                v_flex()
                    .size_full()
                    .overflow_y_scrollbar()
                    .p(px(8.))
                    .gap(px(2.))
                    .child(all)
                    .child(favorites)
                    .child(head)
                    .children(rows)
                    .when(open && none, |list| {
                        list.child(
                            read_text("contacts-no-categories", tr("contact_tags.no_categories"))
                                .px(px(8.))
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted()),
                        )
                    }),
            )
    }

    /// Takes the place of the left side in a narrow window.
    pub(super) fn folder_menu(&self, label: String, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let chosen = self.folder.clone();
        let categories = self.app.read(cx).contacts.categories();
        let named = categories.into_iter().map(|category| category.name);
        let folders: Vec<ContactFolder> = [ContactFolder::All, ContactFolder::Favorites]
            .into_iter()
            .chain(named.map(ContactFolder::Category))
            .collect();
        div()
            .debug_selector(|| "contacts-folder-menu".into())
            .min_w_0()
            .child(
                Button::new("contacts-folder-menu")
                    .ghost()
                    .small()
                    .label(label)
                    .dropdown_caret(true)
                    .dropdown_menu(move |menu, _, _| {
                        folders.iter().fold(menu.scrollable(true), |menu, folder| {
                            let (view, to) = (view.clone(), folder.clone());
                            menu.item(
                                PopupMenuItem::new(folder_name(folder))
                                    .checked(*folder == chosen)
                                    .on_click(move |_, _, cx| {
                                        view.update(cx, |view, cx| {
                                            view.show_folder(to.clone(), cx)
                                        })
                                        .ok();
                                    }),
                            )
                        })
                    }),
            )
    }
}
