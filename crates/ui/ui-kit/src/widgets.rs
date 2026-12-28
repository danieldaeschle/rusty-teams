use chrono::{NaiveDate, NaiveTime};
use gpui_kit::assets::IconName;
use gpui_kit::component::date_picker::DatePickerState;
use gpui_kit::component::time_field::{HourCycle, TimeFieldState};
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;
use app_base::format;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unread {
    None,
    Silent,
    Dot,
    Count(u32),
}

impl Unread {
    pub fn is_unread(self) -> bool {
        self != Unread::None
    }
}

pub fn icon(name: IconName, size: f32, color: Hsla) -> Icon {
    Icon::new(name).size(px(size)).text_color(color)
}

pub fn filled_icon(name: IconName, size: f32, color: Hsla) -> Icon {
    let path = name
        .path()
        .replacen("icons/", crate::assets::FILLED_PREFIX, 1);
    Icon::empty().path(path).size(px(size)).text_color(color)
}

pub fn menu_icon(name: IconName) -> Icon {
    Icon::new(name)
}

/// A date in the app language and the regional format, in a calendar that starts on the regional
/// first day.
pub fn date_field(
    date: Option<NaiveDate>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<DatePickerState> {
    cx.new(|cx| {
        let mut picker = DatePickerState::new(window, cx)
            .date_formatter(|value| {
                value
                    .start()
                    .map(|start| format::weekday_date_year_label(start.date()))
                    .unwrap_or_default()
            })
            .first_day_of_week(format::regional_first_day());
        if let Some(date) = date {
            picker.set_date(date, window, cx);
        }
        picker
    })
}

/// A time of day on the regional 12- or 24-hour clock.
pub fn time_field(time: NaiveTime, window: &mut Window, cx: &mut App) -> Entity<TimeFieldState> {
    let hour_cycle = if format::twelve_hour_clock() {
        HourCycle::H12
    } else {
        HourCycle::H23
    };
    cx.new(|cx| {
        let mut field = TimeFieldState::new(window, cx).hour_cycle(hour_cycle);
        field.set_time(time, window, cx);
        field
    })
}

/// A menu row with its hint, such as a shortcut, at the right edge.
pub fn menu_hint_row(label: String, hint: String) -> Div {
    h_flex()
        .w_full()
        .gap(px(16.))
        .items_center()
        .justify_between()
        .child(label)
        .child(
            div()
                .text_size(px(12.))
                .text_color(theme::text_muted())
                .child(hint),
        )
}

pub fn symbol(name: &str, size: f32, color: Hsla) -> Icon {
    Icon::empty()
        .path(format!("symbols/{name}.svg"))
        .size(px(size))
        .text_color(color)
}

#[derive(Clone, Copy)]
pub enum Corner {
    TopRight,
    BottomRight,
}

pub fn corner_badge(corner: Corner, overhang: f32) -> Div {
    corner_badge_at(corner, overhang, overhang)
}

/// A corner badge that sticks out `side` past the right edge and `edge` past
/// the top or bottom edge.
pub fn corner_badge_at(corner: Corner, side: f32, edge: f32) -> Div {
    let badge = div().absolute().right(px(-side));
    match corner {
        Corner::TopRight => badge.top(px(-edge)),
        Corner::BottomRight => badge.bottom(px(-edge)),
    }
}

#[derive(Clone, Copy)]
pub struct BadgeMetrics {
    pub height: f32,
    pub padding_x: f32,
    pub font_size: f32,
}

pub const COUNT_BADGE: BadgeMetrics = BadgeMetrics {
    height: 18.,
    padding_x: 5.,
    font_size: 11.,
};

pub const RAIL_BADGE: BadgeMetrics = BadgeMetrics {
    height: 16.,
    padding_x: 4.,
    font_size: 10.,
};

pub fn badge_selector(text: &str) -> String {
    format!("count-badge/{text}")
}

pub fn badge_text_selector(text: &str) -> String {
    format!("count-badge/{text}/text")
}

pub fn badge_pill(count: u32, metrics: BadgeMetrics, background: Hsla, foreground: Hsla) -> Div {
    let text = format::badge_text(count);
    div()
        .debug_selector(|| badge_selector(&text))
        .relative()
        .min_w(px(metrics.height))
        .h(px(metrics.height))
        .px(px(metrics.padding_x))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(metrics.height / 2.))
        .bg(background)
        .text_size(px(metrics.font_size))
        .line_height(px(metrics.height))
        .font_weight(FontWeight::BOLD)
        .child(
            div()
                .debug_selector(|| badge_text_selector(&text))
                .flex_none()
                .text_color(transparent_black())
                .child(text.clone()),
        )
        .child(badge_ink(text, metrics.font_size, foreground))
}

fn badge_ink(text: String, font_size: f32, color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            let run = TextRun {
                len: text.len(),
                font: badge_font(window),
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let line =
                window
                    .text_system()
                    .shape_line(text.clone().into(), px(font_size), &[run], None);
            let origin = badge_text_origin(window, &text, font_size, bounds);
            let _ = line.paint(
                point(origin.x, origin.y - line.ascent),
                line.ascent + line.descent,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        },
    )
    .absolute()
    .inset_0()
}

fn badge_font(window: &Window) -> Font {
    let mut font = window.text_style().font();
    font.weight = FontWeight::BOLD;
    font
}

/// Pen origin on the baseline that puts the ink centre of `text` on the centre of `bounds`.
pub fn badge_text_origin(
    window: &Window,
    text: &str,
    font_size: f32,
    bounds: Bounds<Pixels>,
) -> Point<Pixels> {
    let (ink_centre, cap_height) = badge_ink_centre(window, text, font_size);
    let centre = bounds.center();
    point(
        px(f32::from(centre.x) - ink_centre),
        px(f32::from(centre.y) + cap_height / 2.),
    )
}

/// Horizontal ink centre from the pen origin, and the cap height.
pub fn badge_ink_centre(window: &Window, text: &str, font_size: f32) -> (f32, f32) {
    let text_system = window.text_system();
    let font_id = text_system.resolve_font(&badge_font(window));
    let size = px(font_size);
    let cap_height = f32::from(text_system.cap_height(font_id, size));
    let mut pen = 0.;
    let mut ink_left = None;
    let mut ink_right = 0.;
    for character in text.chars() {
        let advance = text_system
            .advance(font_id, size, character)
            .map_or(0., |advance| f32::from(advance.width));
        if let Ok(ink) = text_system.typographic_bounds(font_id, size, character) {
            let left = pen + f32::from(ink.origin.x);
            ink_left.get_or_insert(left);
            ink_right = left + f32::from(ink.size.width);
        }
        pen += advance;
    }
    let ink_centre = ink_left.map_or(pen / 2., |left| (left + ink_right) / 2.);
    (ink_centre, cap_height)
}

pub fn count_badge(count: u32, muted: bool) -> Div {
    let (background, foreground) = if muted {
        (theme::badge_muted(), theme::text_strong())
    } else {
        (theme::accent(), theme::on_accent())
    };
    badge_pill(count, COUNT_BADGE, background, foreground)
}

pub fn page_header(title: &str) -> Div {
    page_header_with_note(title, None)
}

/// `note` stands next to the title and gives way first.
pub fn page_header_with_note(title: &str, note: Option<AnyElement>) -> Div {
    div()
        .h(px(52.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .pl(px(16.))
        .pr(px(12.))
        .child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_baseline()
                .gap(px(10.))
                .text_size(px(16.))
                .font_weight(FontWeight::BOLD)
                .child(
                    div()
                        .min_w_0()
                        .when(note.is_some(), |title| title.flex_none().max_w_full())
                        .debug_selector(|| "page-header-title".to_owned())
                        .truncate()
                        .child(title.to_owned()),
                )
                .children(note),
        )
}

pub fn dot(size: f32) -> Div {
    div()
        .size(px(size))
        .flex_none()
        .rounded_full()
        .bg(theme::accent())
}

pub fn unread_marker(unread: Unread, muted: bool) -> Option<Div> {
    match unread {
        Unread::None | Unread::Silent => None,
        Unread::Dot if muted => Some(dot(8.).bg(theme::badge_muted())),
        Unread::Dot => Some(dot(8.)),
        Unread::Count(count) => Some(count_badge(count, muted)),
    }
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;
    use gpui_kit::component::date_picker::{DatePicker, DatePickerState};
    use gpui_kit::component::time_field::{TimeField, TimeFieldState};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
        Render, Styled as _, TestAppContext, VisualTestContext, Window, WindowOptions, div, px,
    };

    use super::{date_field, format, page_header_with_note, time_field};

    struct Fields(Entity<DatePickerState>, Entity<TimeFieldState>);

    impl Render for Fields {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .child(DatePicker::new(&self.0))
                .child(TimeField::new(&self.1))
        }
    }

    struct NarrowHeader;

    impl Render for NarrowHeader {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let note = div().min_w_0().truncate().child("42 of 120");
            let buttons = div()
                .debug_selector(|| "buttons".into())
                .flex_none()
                .size(px(96.));
            let title = "Conversation ".repeat(6);
            div()
                .w(px(220.))
                .child(page_header_with_note(&title, Some(note.into_any_element())).child(buttons))
        }
    }

    #[gpui_kit::test]
    fn a_long_title_beside_a_note_stays_clear_of_the_buttons(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| NarrowHeader);
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let title = cx.debug_bounds("page-header-title").unwrap();
        let buttons = cx.debug_bounds("buttons").unwrap();
        assert!(title.right() <= buttons.left(), "{title:?} {buttons:?}");
        assert!(buttons.right() <= px(220.), "{buttons:?}");
    }

    #[gpui_kit::test]
    fn date_and_time_fields_read_in_the_regional_format(cx: &mut TestAppContext) {
        let _english = app_base::ui_locale::locale_test_lock();
        cx.update(gpui_kit::init);
        let noon = NaiveDate::from_ymd_opt(2026, 12, 23)
            .and_then(|date| date.and_hms_opt(12, 0, 0))
            .unwrap();
        for (region, date, time) in [
            ("de-DE", "Wed 23.12.2026", "12:00"),
            ("en-US", "Wed 12/23/2026", "12:00 PM"),
        ] {
            format::set_date_locale(Some(region));
            let (handle, fields) = cx.update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    let date = date_field(Some(noon.date()), window, cx);
                    let time = time_field(noon.time(), window, cx);
                    cx.new(|_| Fields(date, time))
                })
                .unwrap()
            });
            let mut visual = VisualTestContext::from_window(handle, cx);
            let (picker, clock) = fields.read_with(&visual, |fields, _| {
                (fields.0.entity_id(), fields.1.entity_id())
            });
            visual.update(|window, cx| {
                window.render_frame(cx);
                assert_eq!(window.find(("date-picker", picker)).value(), Some(date));
                assert_eq!(window.find(("time-field", clock)).value(), Some(time));
            });
        }
        format::set_date_locale(None);
    }
}
