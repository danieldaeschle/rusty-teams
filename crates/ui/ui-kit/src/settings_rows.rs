use std::panic::Location;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    button::Button,
    h_flex,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::copied::{copied_news, copy_at_button, copy_label};
use crate::settings_search::marked;
use crate::spoken::SpokenControl as _;
use crate::theme;
use crate::widgets::icon;

pub const ROW_INSET: f32 = 12.;
pub const SELECT_WIDTH: f32 = 216.;
const ROW_PADDING: f32 = 12.;
const ROW_GAP: f32 = 12.;
const ROW_RADIUS: f32 = 8.;
/// With less room than this for its title, a row puts the control on a line below.
const TITLE_MIN_WIDTH: f32 = 120.;
const BUTTON_HEIGHT: f32 = 32.;
const BUTTON_RADIUS: f32 = 8.;
const SCROLL_MENU_AFTER: usize = 10;
const MENU_MAX_HEIGHT: f32 = 320.;
const RADIO_SIZE: f32 = 16.;
const RADIO_DOT_SIZE: f32 = 8.;

pub struct Choice {
    pub label: SharedString,
    pub checked: bool,
    pub choose: Rc<dyn Fn(&mut App)>,
}

impl Choice {
    pub fn new(
        label: impl Into<SharedString>,
        checked: bool,
        choose: impl Fn(&mut App) + 'static,
    ) -> Self {
        Choice {
            label: label.into(),
            checked,
            choose: Rc::new(choose),
        }
    }
}

/// White, or black on the white track of the high contrast theme.
fn knob_color(track: Hsla) -> Hsla {
    if track.l > 0.9 { black() } else { white() }
}

pub fn switch(on: bool) -> Div {
    let track = if on {
        theme::accent()
    } else {
        theme::border_strong()
    };
    div()
        .w(px(36.))
        .h(px(20.))
        .flex_none()
        .rounded_full()
        .relative()
        .bg(track)
        .child(
            div()
                .absolute()
                .top(px(2.))
                .left(px(if on { 18. } else { 2. }))
                .size(px(16.))
                .rounded_full()
                .bg(knob_color(track)),
        )
}

pub fn radio(selected: bool) -> Div {
    div()
        .size(px(RADIO_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(if selected {
            theme::accent()
        } else {
            theme::text_muted()
        })
        .when(selected, |radio| {
            radio.child(
                div()
                    .size(px(RADIO_DOT_SIZE))
                    .rounded_full()
                    .bg(theme::accent()),
            )
        })
}

fn title_text(title: SharedString) -> Div {
    div()
        .text_size(theme::text_body())
        .line_height(px(20.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text())
        .child(marked(title))
}

fn detail_text(detail: SharedString, color: Hsla) -> Div {
    div()
        .text_size(theme::text_small())
        .line_height(px(16.))
        .text_color(color)
        .child(marked(detail))
}

/// What a row says under its title.
pub struct Detail {
    text: SharedString,
    is_news: bool,
}

impl Detail {
    /// A detail that a screen reader says when it appears.
    pub fn news(text: impl Into<SharedString>) -> Self {
        Detail {
            text: text.into(),
            is_news: true,
        }
    }

    fn read(self, color: Hsla) -> Stateful<Div> {
        detail_text(self.text.clone(), color)
            .id("detail")
            .text_reading(self.text)
            .when(self.is_news, |detail| detail.aria_live_polite())
    }
}

impl<T: Into<SharedString>> From<T> for Detail {
    fn from(text: T) -> Self {
        Detail {
            text: text.into(),
            is_news: false,
        }
    }
}

fn title_column(title: SharedString) -> Div {
    v_flex()
        .flex_1()
        .min_w(px(0.))
        .gap(px(2.))
        .child(title_text(title))
}

/// A title over its explanation, for a parent that is named after the title.
pub fn titled(
    title: impl Into<SharedString>,
    detail: impl Into<Detail>,
    detail_color: Hsla,
) -> Div {
    let detail = detail.into();
    title_column(title.into()).when(!detail.text.is_empty(), |column| {
        column.child(detail.read(detail_color))
    })
}

/// The place in the code tells two rows with the same title apart, but not two rows of one list.
#[track_caller]
fn row_id(title: &SharedString) -> ElementId {
    (ElementId::from(Location::caller()), title.clone()).into()
}

pub fn row() -> Div {
    h_flex()
        .w_full()
        .px(px(ROW_INSET))
        .py(px(ROW_PADDING))
        .gap(px(ROW_GAP))
        .items_center()
        .rounded(px(ROW_RADIUS))
}

/// The control is read as a part of the row, so "Remove" needs no name of its own. Rows of a list go
/// into a `listed_row`.
#[track_caller]
pub fn control_row(
    title: impl Into<SharedString>,
    detail: impl Into<Detail>,
    control: impl IntoElement,
) -> Stateful<Div> {
    let name = title.into();
    let title = titled(name.clone(), detail, theme::text_muted());
    row()
        .id(row_id(&name))
        .group_named(name)
        .flex_wrap()
        .child(title.min_w(px(TITLE_MIN_WIDTH)))
        .child(control)
}

/// Tells the rows of a list apart, whose titles can be the same.
pub fn listed_row(id: impl Into<ElementId>, row: impl IntoElement) -> Stateful<Div> {
    div().id(id).w_full().child(row)
}

/// One of several controls in a row, named for a screen reader only.
pub fn named_part(name: impl Into<SharedString>, control: impl IntoElement) -> Stateful<Div> {
    let name = name.into();
    div().id(name.clone()).group_named(name).child(control)
}

/// A row that only says something.
#[track_caller]
pub fn note_row(title: impl Into<SharedString>, detail: impl Into<Detail>) -> Stateful<Div> {
    let (title, detail): (SharedString, Detail) = (title.into(), detail.into());
    row()
        .id(row_id(&title))
        .map(|row| match detail.text.is_empty() {
            true => row.text_reading(title.clone()),
            false => row.group_named(title.clone()),
        })
        .child(titled(title, detail, theme::text_muted()))
}

/// Several controls of one row, on more lines when they don't fit on one.
pub fn control_group() -> Div {
    h_flex().flex_wrap().gap(px(8.)).items_center()
}

/// Label above a full-width control. Use for text inputs so `Input::size_full`
/// does not squeeze a horizontal title to zero width.
#[track_caller]
pub fn stacked_field(
    title: impl Into<SharedString>,
    detail: impl Into<Detail>,
    control: impl IntoElement,
) -> Stateful<Div> {
    let (title, detail): (SharedString, Detail) = (title.into(), detail.into());
    v_flex()
        .id(row_id(&title))
        .group_named(title.clone())
        .w_full()
        .px(px(ROW_INSET))
        .py(px(ROW_PADDING))
        .gap(px(6.))
        .rounded(px(ROW_RADIUS))
        .child(title_text(title))
        .when(!detail.text.is_empty(), |column| {
            column.child(detail.read(theme::text_muted()))
        })
        .child(div().w_full().child(control))
}

pub fn toggle_row(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    detail_color: Hsla,
    on: bool,
) -> Stateful<Div> {
    switch_row(id, title, detail, detail_color, on)
        .cursor_pointer()
        .hover(|row| row.bg(theme::popup_hover()))
}

/// A toggle row that cannot be clicked right now: no pointer cursor, no hover.
pub fn locked_toggle_row(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    detail_color: Hsla,
    on: bool,
) -> Stateful<Div> {
    switch_row(id, title, detail, detail_color, on).aria_disabled(true)
}

/// The whole row is the switch: what is drawn inside it is its name and its description.
fn switch_row(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    detail_color: Hsla,
    on: bool,
) -> Stateful<Div> {
    let (title, detail) = (title.into(), detail.into());
    let texts = title_column(title.clone()).when(!detail.is_empty(), |column| {
        column.child(detail_text(detail.clone(), detail_color))
    });
    row()
        .id(id)
        .role(Role::Switch)
        .aria_label(title)
        .when(!detail.is_empty(), |row| row.aria_description(detail))
        .aria_toggled(on.into())
        .child(texts)
        .child(switch(on))
}

#[track_caller]
pub fn caption(label: impl Into<SharedString>) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(row_id(&label))
        .heading_reading(label.clone())
        .w_full()
        .px(px(ROW_INSET))
        .pt(px(18.))
        .pb(px(6.))
        .text_size(theme::text_small())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_muted())
        .child(marked(label))
}

pub fn text_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .button_named(label.clone())
        .h(px(BUTTON_HEIGHT))
        .px(px(14.))
        .flex()
        .flex_none()
        .items_center()
        .rounded(px(BUTTON_RADIUS))
        .border_1()
        .border_color(theme::border_strong())
        .cursor_pointer()
        .text_size(theme::text_label())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text())
        .hover(|button| button.bg(theme::popup_hover()))
        .child(label)
}

/// Copies the text, if there is one, and says so.
pub fn copy_button(
    id: &'static str,
    label: String,
    text: impl Fn(&App) -> Option<String> + 'static,
) -> Div {
    div()
        .flex_none()
        .child(
            text_button(id, copy_label(id, label.clone()))
                .aria_label(label)
                .on_press(move |_, _, cx| {
                    if let Some(text) = text(cx) {
                        copy_at_button(id, text, cx);
                    }
                }),
        )
        .children(copied_news(id))
}

pub fn select_selector(id: &str) -> String {
    format!("settings-select/{id}")
}

pub fn select(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    disabled: bool,
    choices: Vec<Choice>,
) -> impl IntoElement {
    select_with_width(id, label, SELECT_WIDTH, disabled, choices)
}

/// A select list with more than `SCROLL_MENU_AFTER` rows stops at `MENU_MAX_HEIGHT` and
/// scrolls; a shorter one shows every row.
pub fn scroll_long_list(menu: PopupMenu, rows: usize) -> PopupMenu {
    if rows > SCROLL_MENU_AFTER {
        menu.max_h(px(MENU_MAX_HEIGHT)).scrollable(true)
    } else {
        menu
    }
}

pub fn select_with_width(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    width: f32,
    disabled: bool,
    choices: Vec<Choice>,
) -> impl IntoElement {
    let rows = choices.len();
    menu_select(id, label, width, disabled, move |menu| {
        let menu = scroll_long_list(menu, rows);
        choices.iter().fold(menu, |menu, choice| {
            let choose = choice.choose.clone();
            menu.item(
                PopupMenuItem::new(choice.label.clone())
                    .checked(choice.checked)
                    .on_click(move |_, _, cx| choose(cx)),
            )
        })
    })
}

/// A select-looking button whose menu is built by `build`, for menus that are not a plain list.
pub fn menu_select(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    width: f32,
    disabled: bool,
    build: impl Fn(PopupMenu) -> PopupMenu + 'static,
) -> impl IntoElement {
    let (id, label): (ElementId, SharedString) = (id.into(), label.into());
    Button::new(id.clone())
        .accessibility_label(label.clone())
        .debug_selector(|| select_selector(&id.to_string()))
        .outline()
        .w(px(width))
        .flex_none()
        .disabled(disabled)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap(px(8.))
                .items_center()
                .justify_between()
                .child(div().flex_1().min_w_0().truncate().child(label))
                .child(icon(IconName::ChevronDown, 12., theme::text_muted())),
        )
        .dropdown_menu(move |menu, _, _| build(menu))
        .listbox()
}

#[cfg(test)]
mod tests {
    use gpui_kit::{
        Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
        TestAppContext, Window, div, px,
    };

    use super::{ROW_INSET, control_row};

    const ROW: &str = "row";
    const CONTROL: &str = "row/control";

    struct Row {
        width: f32,
        control: f32,
    }

    impl Render for Row {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let detail = "A longer text that says what the setting does and wraps";
            let control = div()
                .debug_selector(|| CONTROL.into())
                .flex_none()
                .size(px(self.control));
            let row = control_row("Color scheme", detail, control);
            div()
                .w(px(self.width))
                .child(row.debug_selector(|| ROW.into()))
        }
    }

    #[gpui_kit::test]
    fn a_narrow_row_puts_the_control_below_the_title(cx: &mut TestAppContext) {
        // The settings in the narrowest window, then with a pixel too few, enough, and plenty.
        for (width, control, below) in [
            (264., 240., true),
            (264., 72., false),
            (395., 240., true),
            (396., 240., false),
            (744., 240., false),
        ] {
            let (_, cx) = cx.add_window_view(|_, _| Row { width, control });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let row = cx.debug_bounds(ROW).unwrap();
            let control = cx.debug_bounds(CONTROL).unwrap();
            let inner = row.inset(px(ROW_INSET));
            assert!(control.right() <= inner.right(), "{width}: {control:?}");
            let left = if below {
                inner.left()
            } else {
                inner.right() - control.size.width
            };
            assert_eq!(control.left(), left, "{width}");
        }
    }
}
