//! "Categorize": the categories of a contact, and a new one with its colour.

use app_ui_kit::list_cursor::TabStop as _;
use app_ui_kit::spoken::{SpokenControl as _, read_news, read_text};
use chatsvc::contact_book::ContactCategory;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::widgets::icon;
use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::theme;

const DIALOG_WIDTH: f32 = 380.;
const LIST_HEIGHT: f32 = 220.;
const ROW_HEIGHT: f32 = 34.;
const SWATCH: f32 = 24.;
const SWATCHES_IN_A_ROW: usize = 10;
const TAG_SIZE: f32 = 20.;

/// Background and icon of each colour in Teams, in the order of its picker.
const COLORS: [(Option<u8>, &str, u32, u32); 26] = [
    (None, "default", 0xFCE9EA, 0xD01B2A),
    (Some(0), "red", 0xFCE9EA, 0xD01B2A),
    (Some(15), "red_dark", 0xC09BA4, 0x750B1C),
    (Some(1), "orange", 0xFFF1E0, 0xA35A00),
    (Some(16), "orange_dark", 0xF9EAE2, 0xB3480F),
    (Some(2), "peach", 0xFFF5E8, 0xA35A00),
    (Some(4), "green_light", 0xE9F9E8, 0x257E20),
    (Some(19), "green_dark", 0xC8DACC, 0x004B1C),
    (Some(5), "teal_light", 0xE6F8F9, 0x1D797C),
    (Some(20), "teal_dark", 0xCEDCDE, 0x004B50),
    (Some(7), "blue_sky", 0xE0F7FD, 0x007899),
    (Some(22), "blue_dark", 0xA6ACC4, 0x002050),
    (Some(8), "purple_light", 0xF0ECF6, 0x7D57B2),
    (Some(23), "purple_dark", 0xB5ACC8, 0x32145A),
    (Some(9), "pink", 0xFEF2F7, 0xD8186E),
    (Some(24), "magenta_dark", 0xD1B8D1, 0x5C005C),
    (Some(3), "yellow_light", 0xFFFDE0, 0x7A7400),
    (Some(18), "yellow_dark", 0xF7F3E0, 0x856A00),
    (Some(6), "olive", 0xEEF5E4, 0x527A1A),
    (Some(21), "olive_dark", 0xC3DAC3, 0x0B6A0B),
    (Some(10), "steel_light", 0xF3F5F6, 0x5E7373),
    (Some(11), "steel_grey", 0xD0E0E2, 0x004B60),
    (Some(12), "grey_light", 0xF6F5F5, 0x776E6E),
    (Some(13), "grey_dark", 0xD4D4D4, 0x5D5A58),
    (Some(14), "black", 0x969696, 0x000000),
    (Some(17), "brown_medium", 0xF5ECE2, 0x9D590B),
];
/// Teams starts with red.
const FIRST_COLOR: usize = 1;

/// Background and text.
pub fn category_colors(color: Option<u8>) -> (Hsla, Hsla) {
    let known = COLORS.iter().find(|(known, ..)| *known == color);
    let (_, _, background, text) = known.unwrap_or(&COLORS[0]);
    (theme::color(*background), theme::color(*text))
}

pub fn category_icon(color: Option<u8>) -> Div {
    let (background, text) = category_colors(color);
    div()
        .size(px(TAG_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .bg(background)
        .child(icon(IconName::Tag, 12., text))
}

struct CategoriesForm {
    app: Entity<AppState>,
    contact_id: String,
    input: Entity<InputState>,
    color: usize,
    _typed: Subscription,
}

impl CategoriesForm {
    fn typed(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_owned()
    }

    fn on_input(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { .. } => self.enter(window, cx),
            _ => {}
        }
    }

    /// Takes the category with the typed name, or makes a new one.
    fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.typed(cx);
        if name.is_empty() {
            return;
        }
        let known = self.app.read(cx).contacts.categories();
        let known = known
            .into_iter()
            .find(|known| same_name(&known.name, &name));
        let color = COLORS[self.color].0;
        let category = known.unwrap_or(ContactCategory { name, color });
        self.set(category, true, window, cx);
    }

    /// Each choice is saved at once and closes the dialog, as the menu of Teams does.
    fn set(
        &mut self,
        category: ContactCategory,
        on: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.app.update(cx, |state, cx| {
            state.set_contact_category(&self.contact_id, category, on, cx)
        });
        window.close_dialog(cx);
    }

    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.app.update(cx, |state, cx| {
            state.clear_contact_categories(&self.contact_id, cx)
        });
        window.close_dialog(cx);
    }

    fn row(&self, category: &ContactCategory, on: bool, cx: &mut Context<Self>) -> Div {
        let picked = category.clone();
        h_flex()
            .h(px(ROW_HEIGHT))
            .flex_none()
            .gap(px(8.))
            .items_center()
            .child(category_icon(category.color))
            .child(
                div().flex_1().min_w_0().child(
                    Checkbox::new(SharedString::from(format!("category-{}", category.name)))
                        .label(category.name.clone())
                        .checked(on)
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .on_click(cx.listener(move |form, on: &bool, window, cx| {
                            form.set(picked.clone(), *on, window, cx)
                        })),
                ),
            )
    }

    fn pick_color(&mut self, color: usize, cx: &mut Context<Self>) {
        self.color = color;
        cx.notify();
    }

    fn on_color_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let last = COLORS.len() - 1;
        let to = match event.keystroke.key.as_str() {
            "left" => self.color.saturating_sub(1),
            "right" => (self.color + 1).min(last),
            "up" => (self.color.checked_sub(SWATCHES_IN_A_ROW)).unwrap_or(self.color),
            "down" => Some(self.color + SWATCHES_IN_A_ROW)
                .filter(|to| *to <= last)
                .unwrap_or(self.color),
            "home" => 0,
            "end" => last,
            _ => return,
        };
        cx.stop_propagation();
        self.pick_color(to, cx);
    }

    fn palette(&self, cx: &mut Context<Self>) -> Div {
        let swatch = |index: usize, cx: &mut Context<Self>| {
            let (color, name, ..) = COLORS[index];
            let (background, text) = category_colors(color);
            div()
                .id(("category-color", index))
                .debug_selector(move || format!("category-color/{name}"))
                .size(px(SWATCH))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .bg(background)
                .icon_button_named(tr(&format!("contact_tags.color_{name}")))
                .aria_selected(index == self.color)
                .child(match index == self.color {
                    true => icon(IconName::Check, 14., text).into_any_element(),
                    false => icon(IconName::Tag, 12., text).into_any_element(),
                })
                .on_click(cx.listener(move |form, _, _, cx| form.pick_color(index, cx)))
        };
        let rows = (0..COLORS.len()).step_by(SWATCHES_IN_A_ROW).map(|first| {
            let row = first..(first + SWATCHES_IN_A_ROW).min(COLORS.len());
            let swatches: Vec<_> = row.map(|index| swatch(index, cx)).collect();
            h_flex().gap(px(8.)).children(swatches)
        });
        let rows: Vec<Div> = rows.collect();
        let name = tr(&format!("contact_tags.color_{}", COLORS[self.color].1));
        v_flex()
            .gap(px(8.))
            .child(
                v_flex()
                    .id("category-colors")
                    .debug_selector(|| "category-colors".into())
                    .py(px(4.))
                    .gap(px(8.))
                    .rounded(px(8.))
                    .group_named(name.clone())
                    .tab_stop_with_ring()
                    .on_key_down(cx.listener(Self::on_color_key))
                    .children(rows),
            )
            .child(
                read_news("category-color-name", name)
                    .text_size(theme::text_small())
                    .text_color(theme::text_soft()),
            )
    }
}

fn same_name(one: &str, other: &str) -> bool {
    one.to_lowercase() == other.to_lowercase()
}

impl Render for CategoriesForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let contacts = &self.app.read(cx).contacts;
        let all = contacts.categories();
        let own = contacts.categories_of(&self.contact_id).to_vec();
        let typed = self.typed(cx);
        let lower = typed.to_lowercase();
        let found: Vec<&ContactCategory> = (all.iter())
            .filter(|category| category.name.to_lowercase().contains(&lower))
            .collect();
        let is_new = !typed.is_empty() && !all.iter().any(|known| same_name(&known.name, &typed));
        let note = match (all.is_empty(), found.is_empty(), typed.is_empty()) {
            (true, _, true) => Some("contact_tags.about"),
            (_, true, false) => Some("contact_tags.none_found"),
            _ => None,
        };
        let rows: Vec<Div> = found
            .iter()
            .map(|category| {
                let on = own.iter().any(|known| known.name == category.name);
                self.row(category, on, cx)
            })
            .collect();
        let label = tr(match all.is_empty() {
            true => "contact_tags.create_new",
            false => "contact_tags.create_or_find",
        });
        v_flex()
            .id("contact-categories")
            .debug_selector(|| "contact-categories".into())
            .gap(px(12.))
            .pb(px(4.))
            .child(
                v_flex()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(theme::text_small())
                            .text_color(theme::text_soft())
                            .child(label.clone()),
                    )
                    .child(Input::new(&self.input).aria_label(label)),
            )
            .children(note.map(|note| {
                read_text("categories-note", tr(note))
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
            }))
            .when(!rows.is_empty(), |form| {
                form.child(
                    div()
                        .max_h(px(LIST_HEIGHT))
                        .overflow_y_scrollbar()
                        .child(v_flex().children(rows)),
                )
            })
            .when(is_new, |form| {
                form.child(self.palette(cx)).child(
                    Button::new("category-create")
                        .debug_selector(|| "category-create".into())
                        .label(tr_with("contact_tags.create", &[("name", &typed)]))
                        .on_click(cx.listener(|form, _, window, cx| form.enter(window, cx))),
                )
            })
            .when(typed.is_empty() && !own.is_empty(), |form| {
                form.child(
                    Button::new("categories-clear")
                        .debug_selector(|| "categories-clear".into())
                        .label(tr(match own.len() {
                            1 => "contact_tags.clear_one",
                            _ => "contact_tags.clear_all",
                        }))
                        .on_click(cx.listener(|form, _, window, cx| form.clear(window, cx))),
                )
            })
    }
}

pub fn open_contact_categories(
    app: &Entity<AppState>,
    contact_id: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let (app, contact_id) = (app.clone(), contact_id.to_owned());
    let form = cx.new(|cx| {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("contact_tags.type_name")));
        CategoriesForm {
            _typed: cx.subscribe_in(&input, window, CategoriesForm::on_input),
            app,
            contact_id,
            input,
            color: FIRST_COLOR,
        }
    });
    let input = form.read(cx).input.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, _| {
        dialog
            .title(tr("contact_tags.categorize"))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            // Enter in the field takes the category, an empty field keeps the dialog open.
            .on_ok(|_, _, _| false)
    });
    window.defer(cx, move |window, cx| {
        input.update(cx, |input, cx| input.focus(window, cx));
    });
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use chatsvc::contact_book::CATEGORY_COLORS;

    use super::COLORS;

    #[test]
    fn every_color_of_teams_can_be_picked_once() {
        let colors: HashSet<Option<u8>> = COLORS.iter().map(|(color, ..)| *color).collect();
        assert_eq!(colors.len(), COLORS.len());
        assert!((0..CATEGORY_COLORS).all(|color| colors.contains(&Some(color))));
    }
}
