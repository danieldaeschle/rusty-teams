//! The date chip of a message search: four ranges and own dates in one popover, as in Teams.

use std::ops::Bound;
use std::rc::Rc;

use app_base::format::date_label;
use app_base::month_grid::first_of_month;
use app_base::ui_locale::tr;
use chrono::{Local, NaiveDate, Weekday};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::fluent::{
    MENU_ICON_GAP, MENU_ICON_GLYPH, MENU_ICON_SLOT, MENU_ITEM_GAP, MENU_ITEM_HEIGHT,
    MENU_ITEM_PADDING_X, MENU_LABEL_INSET, MENU_LIST_PADDING,
};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::{Disableable as _, ElementExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::mini_month::{mini_month_grid, month_header};
use crate::search_filters::DateRange;
use crate::spoken::joined;
use crate::theme;
use crate::widgets::icon;

const CHIP_TAG: &str = "date-filter/chip";
const POPOVER_TAG: &str = "date-filter";
const RANGE_TAGS: [&str; 4] = [
    "date-filter/today",
    "date-filter/yesterday",
    "date-filter/this-week",
    "date-filter/this-month",
];
const CLEAR_TAG: &str = "date-filter/clear";
const APPLY_TAG: &str = "date-filter/apply";
const CALENDAR_TAG: &str = "date-filter/calendar";
const DAY_GRID: &str = "date-filter-day";
const PADDING: f32 = 12.;
const CELL_SIZE: f32 = 32.;
const WIDTH: f32 = 7. * CELL_SIZE + 2. * PADDING;
/// The padding, the month, the letters of the weekdays and six weeks.
const CALENDAR_HEIGHT: f32 = 2. * PADDING + 32. + 7. * CELL_SIZE;
const CALENDAR_MARGIN: f32 = 12.;
const ROW_RADIUS: f32 = 6.;
const CALENDAR_ICON_SIZE: f32 = 14.;

type OnChoose = Rc<dyn Fn(Option<DateRange>, &mut Window, &mut App)>;

/// Opens the popover below `chip`.
#[derive(IntoElement)]
pub struct DateFilter {
    chip: Button,
    chosen: Option<DateRange>,
    on_choose: OnChoose,
}

impl DateFilter {
    /// `on_choose` gets None when the filter goes away.
    pub fn new(
        chip: Button,
        chosen: Option<DateRange>,
        on_choose: impl Fn(Option<DateRange>, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            chip,
            chosen,
            on_choose: Rc::new(on_choose),
        }
    }
}

impl RenderOnce for DateFilter {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let around_chip = window
            .use_keyed_state("date-filter-focus", cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        let open_form = window.use_keyed_state("date-filter-form", cx, |_, _| None);
        let closing_form = open_form.clone();
        let focus_chip = around_chip.clone();
        let (chosen, on_choose) = (self.chosen, self.on_choose);
        let popover = Popover::new("date-filter-popover")
            .accessibility_label(tr("search_page.select_date"))
            .p(px(0.))
            // A click in the calendar of a field is outside too, so the form decides.
            .overlay_closable(false)
            .trigger(self.chip)
            .on_open_change(move |open, window, cx| {
                if *open {
                    return;
                }
                let closed: Option<(Entity<DateForm>, FocusHandle)> =
                    closing_form.update(cx, |form, _| form.take());
                // The popover gave the keyboard back, unless nothing had it before.
                if closed.is_some_and(|(_, focus)| focus.contains_focused(window, cx)) {
                    window.focus(&focus_chip, cx);
                    window.focus_next(cx);
                }
            })
            .content(move |_, window, cx| {
                if let Some((form, _)) = open_form.read(cx).clone() {
                    return form;
                }
                let popover = cx.weak_entity();
                let form = cx.new(|cx| DateForm::new(chosen, on_choose.clone(), popover, cx));
                let focus = form.read(cx).focus.clone();
                window.focus(&focus, cx);
                open_form.update(cx, |open, _| *open = Some((form.clone(), focus)));
                form
            });
        div()
            .debug_selector(|| CHIP_TAG.into())
            .flex_none()
            .tab_group()
            .track_focus(&around_chip)
            .child(popover)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    From,
    To,
}

impl Field {
    fn tag(self) -> &'static str {
        match self {
            Field::From => "date-filter/from",
            Field::To => "date-filter/to",
        }
    }

    fn label(self) -> String {
        tr(match self {
            Field::From => "search_page.from_day",
            Field::To => "search_page.to_day",
        })
    }
}

struct DateForm {
    chosen: Option<DateRange>,
    first: Option<NaiveDate>,
    last: NaiveDate,
    /// The field whose calendar is open, and the month it shows.
    calendar: Option<(Field, NaiveDate)>,
    /// Where the two fields are.
    field_bounds: [Bounds<Pixels>; 2],
    on_choose: OnChoose,
    popover: WeakEntity<PopoverState>,
    focus: FocusHandle,
}

impl DateForm {
    fn new(
        chosen: Option<DateRange>,
        on_choose: OnChoose,
        popover: WeakEntity<PopoverState>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (first, last) = match chosen {
            Some(DateRange::Between(first, last)) => (Some(first), last),
            _ => (None, today()),
        };
        Self {
            chosen,
            first,
            last,
            calendar: None,
            field_bounds: Default::default(),
            on_choose,
            popover,
            focus: cx.focus_handle(),
        }
    }

    fn close(&self, window: &mut Window, cx: &mut App) {
        self.popover
            .update(cx, |popover, cx| popover.dismiss(window, cx))
            .ok();
    }

    fn choose(&self, range: Option<DateRange>, window: &mut Window, cx: &mut App) {
        if range != self.chosen {
            (self.on_choose)(range, window, cx);
        }
        self.close(window, cx);
    }

    fn own_dates(&self) -> Option<DateRange> {
        Some(DateRange::Between(self.first?, self.last))
    }

    fn day(&self, field: Field) -> Option<NaiveDate> {
        match field {
            Field::From => self.first,
            Field::To => Some(self.last),
        }
    }

    /// The first day is never after the last one, and the last one never after today.
    fn allowed(&self, field: Field) -> (Bound<NaiveDate>, Bound<NaiveDate>) {
        match field {
            Field::From => (Bound::Unbounded, Bound::Included(self.last)),
            Field::To => (
                self.first.map_or(Bound::Unbounded, Bound::Included),
                Bound::Included(today()),
            ),
        }
    }

    fn show_calendar(&mut self, field: Field, open: bool, cx: &mut Context<Self>) {
        let is_open = self.calendar.is_some_and(|(shown, _)| shown == field);
        if open {
            let day = self.day(field).unwrap_or(self.last);
            self.calendar = Some((field, first_of_month(day)));
        } else if is_open {
            self.calendar = None;
        }
        cx.notify();
    }

    fn pick(&mut self, field: Field, day: NaiveDate, cx: &mut Context<Self>) {
        match field {
            Field::From => self.first = Some(day),
            Field::To => self.last = day,
        }
        self.calendar = None;
        cx.notify();
    }

    /// Up and down walk through the popover as through a menu, but not out of it.
    fn step(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let before = window.focused(cx);
        match event.keystroke.key.as_str() {
            "down" => window.focus_next(cx),
            "up" => window.focus_prev(cx),
            _ => return,
        }
        cx.stop_propagation();
        if !self.focus.contains_focused(window, cx)
            && let Some(before) = before
        {
            window.focus(&before, cx);
        }
    }

    fn ranges(&self, cx: &mut Context<Self>) -> Div {
        let has_check = self
            .chosen
            .is_some_and(|range| DateRange::ALL.contains(&range));
        let rows = DateRange::ALL.into_iter().zip(RANGE_TAGS);
        v_flex()
            .p(MENU_LIST_PADDING)
            .gap(MENU_ITEM_GAP)
            .children(rows.map(|(range, tag)| {
                let checked = self.chosen == Some(range);
                range_row(range, tag, has_check, checked).on_click(cx.listener(
                    move |form, _, window, cx| {
                        form.choose((!checked).then_some(range), window, cx);
                    },
                ))
            }))
    }

    /// The calendar opens above its field when only that side has room.
    fn calendar_anchor(&self, field: Field, window: &Window) -> Anchor {
        let bounds = self.field_bounds[field as usize];
        let height = px(CALENDAR_HEIGHT + CALENDAR_MARGIN);
        let fits_below = bounds.bottom() + height <= window.viewport_size().height;
        if fits_below || bounds.top() < height {
            Anchor::TopLeft
        } else {
            Anchor::BottomLeft
        }
    }

    fn field(&self, field: Field, window: &Window, cx: &mut Context<Self>) -> Div {
        let form = cx.entity();
        let (content_form, measured_form) = (form.clone(), form.clone());
        let is_open = self.calendar.is_some_and(|(shown, _)| shown == field);
        let calendar = Popover::new(field.tag())
            .accessibility_label(joined([field.label(), tr("search_page.select_date")]))
            .p(px(0.))
            .anchor(self.calendar_anchor(field, window))
            .trigger_style(StyleRefinement::default().w_full())
            .open(is_open)
            .trigger(field_button(field, self.day(field)))
            .on_open_change(move |open, _, cx| {
                form.update(cx, |form, cx| form.show_calendar(field, *open, cx));
            })
            .content(move |_, _, cx| content_form.update(cx, |form, cx| form.calendar(field, cx)));
        v_flex()
            .gap(px(4.))
            .child(
                div()
                    .text_size(theme::text_small())
                    .text_color(theme::text_soft())
                    .child(field.label()),
            )
            .child(
                div()
                    // Before the field: what measures sits where the next child would.
                    .on_prepaint(move |bounds, _, cx| {
                        measured_form
                            .update(cx, |form, _| form.field_bounds[field as usize] = bounds);
                    })
                    .child(calendar),
            )
    }

    fn calendar(&self, field: Field, cx: &mut Context<Self>) -> Div {
        let day = self.day(field);
        let month = self.calendar.map_or_else(today, |(_, month)| month);
        let on_move = cx.listener(move |form, month: &NaiveDate, _, cx| {
            form.calendar = Some((field, *month));
            cx.notify();
        });
        let on_pick = cx.listener(move |form, day: &NaiveDate, _, cx| form.pick(field, *day, cx));
        v_flex()
            .debug_selector(|| CALENDAR_TAG.into())
            .p(px(PADDING))
            .gap(px(4.))
            .child(month_header(
                month,
                self.allowed(field),
                Rc::new(move |month, window, cx| on_move(&month, window, cx)),
            ))
            .child(mini_month_grid(
                DAY_GRID,
                month,
                day.as_slice(),
                // As in Teams, whatever the region.
                Weekday::Sun,
                today(),
                CELL_SIZE,
                false,
                self.allowed(field),
                Rc::new(move |day, window, cx| on_pick(&day, window, cx)),
            ))
    }

    fn buttons(&self, cx: &mut Context<Self>) -> Div {
        let own_dates = self.own_dates();
        h_flex()
            .justify_end()
            .gap(px(8.))
            .child(
                Button::new(CLEAR_TAG)
                    .debug_selector(|| CLEAR_TAG.into())
                    .label(tr("search_page.clear"))
                    .on_click(cx.listener(|form, _, window, cx| form.choose(None, window, cx))),
            )
            .child(
                Button::new(APPLY_TAG)
                    .debug_selector(|| APPLY_TAG.into())
                    .primary()
                    .label(tr("composer.format.link_apply"))
                    .disabled(own_dates.is_none())
                    .on_click(cx.listener(move |form, _, window, cx| {
                        form.choose(own_dates, window, cx);
                    })),
            )
    }
}

impl Render for DateForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("date-filter-form")
            .debug_selector(|| POPOVER_TAG.into())
            // It has the keyboard first: with a role a screen reader finds it in the popover.
            .role(Role::Group)
            .track_focus(&self.focus)
            .w(px(WIDTH))
            .on_key_down(cx.listener(Self::step))
            .on_mouse_down_out(cx.listener(|form, event: &MouseDownEvent, window, cx| {
                // The second click on a day is outside: the first one closed its calendar.
                if form.calendar.is_none() && event.click_count == 1 {
                    form.close(window, cx);
                }
            }))
            .child(self.ranges(cx))
            .child(div().h(px(1.)).w_full().bg(theme::popup_hover()))
            .child(
                v_flex()
                    .p(px(PADDING))
                    .gap(px(PADDING))
                    .child(self.field(Field::From, window, cx))
                    .child(self.field(Field::To, window, cx))
                    .child(self.buttons(cx)),
            )
    }
}

/// Looks like an entry of a dropdown menu.
fn range_row(range: DateRange, tag: &'static str, has_check: bool, checked: bool) -> Stateful<Div> {
    let check = checked.then(|| icon(IconName::Check, f32::from(MENU_ICON_GLYPH), theme::text()));
    h_flex()
        .id(tag)
        .debug_selector(move || tag.into())
        .role(Role::MenuItemCheckBox)
        .aria_toggled(checked.into())
        .aria_label(range.label())
        .tab_index(0)
        .h(MENU_ITEM_HEIGHT)
        .px(MENU_ITEM_PADDING_X)
        .gap(MENU_ICON_GAP)
        .items_center()
        .rounded(px(ROW_RADIUS))
        .cursor_pointer()
        .text_sm()
        .text_color(theme::text())
        .hover(|row| row.bg(theme::popup_hover()))
        .focus_visible(|row| row.bg(theme::popup_hover()))
        .when(has_check, |row| {
            row.child(
                h_flex()
                    .size(MENU_ICON_SLOT)
                    .flex_none()
                    .justify_center()
                    .children(check),
            )
        })
        .child(div().px(MENU_LABEL_INSET).child(range.label()))
}

fn field_button(field: Field, day: Option<NaiveDate>) -> Button {
    let text = day.map_or_else(|| tr("search_page.select_date"), date_label);
    Button::new(("date-filter-field", field as usize))
        .debug_selector(move || field.tag().into())
        .accessibility_label(format!("{} {text}", field.label()))
        .w_full()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .child(
                    div()
                        .truncate()
                        .when(day.is_none(), |text| text.text_color(theme::text_muted()))
                        .child(text),
                )
                .child(icon(
                    IconName::Calendar,
                    CALENDAR_ICON_SIZE,
                    theme::text_muted(),
                )),
        )
}

fn today() -> NaiveDate {
    Local::now().date_naive()
}

#[cfg(test)]
mod tests {
    use chrono::{Days, NaiveDate};
    use gpui_kit::component::button::Button;
    use gpui_kit::component::v_flex;
    use gpui_kit::{
        Context, Entity, FocusHandle, InteractiveElement as _, IntoElement, KeyUpEvent, Keystroke,
        MouseDownEvent, ParentElement as _, Render, Styled as _, TestAppContext, VisualTestContext,
        Window, div, point, px, size,
    };

    use super::{
        APPLY_TAG, CALENDAR_TAG, CHIP_TAG, CLEAR_TAG, DAY_GRID, DateFilter, POPOVER_TAG,
        first_of_month, today,
    };
    use crate::search_filters::DateRange;

    const FROM: &str = "date-filter/from";
    const TO: &str = "date-filter/to";

    struct Host {
        chosen: Option<DateRange>,
        other_field: FocusHandle,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let host = cx.weak_entity();
            let chip = Button::new("chip").label("Date");
            v_flex()
                .size_full()
                .items_start()
                .pt(px(100.))
                .child(DateFilter::new(chip, self.chosen, move |range, _, cx| {
                    host.update(cx, |host, _| host.chosen = range).unwrap();
                }))
                .child(div().h(px(20.)).track_focus(&self.other_field))
        }
    }

    fn host(
        chosen: Option<DateRange>,
        cx: &mut TestAppContext,
    ) -> (Entity<Host>, &mut VisualTestContext) {
        cx.update(gpui_kit::init);
        let (host, cx) = cx.add_window_view(|_, cx| Host {
            chosen,
            other_field: cx.focus_handle(),
        });
        cx.update(|window, _| window.activate_window());
        draw(cx);
        (host, cx)
    }

    /// Twice: a popover shows up one frame after its trigger.
    fn draw(cx: &mut VisualTestContext) {
        for _ in 0..2 {
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
        }
    }

    fn click(tag: &str, cx: &mut VisualTestContext) {
        let bounds = cx.debug_bounds(tag.to_owned().leak()).expect(tag);
        cx.simulate_click(bounds.center(), Default::default());
        draw(cx);
    }

    fn click_day(day: NaiveDate, cx: &mut VisualTestContext) {
        click(&format!("{DAY_GRID}-{day}"), cx);
    }

    fn press(key: &str, cx: &mut VisualTestContext) {
        cx.simulate_keystrokes(key);
        let keystroke = Keystroke::parse(key).unwrap();
        cx.simulate_event(KeyUpEvent { keystroke });
        draw(cx);
    }

    fn is_open(cx: &mut VisualTestContext) -> bool {
        cx.debug_bounds(POPOVER_TAG).is_some()
    }

    fn has_calendar(cx: &mut VisualTestContext) -> bool {
        cx.debug_bounds(CALENDAR_TAG).is_some()
    }

    fn march(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 3, day).unwrap()
    }

    #[gpui_kit::test]
    fn a_range_applies_and_a_second_click_takes_it_away(cx: &mut TestAppContext) {
        let (host, cx) = host(None, cx);
        for expected in [Some(DateRange::ThisWeek), None] {
            click(CHIP_TAG, cx);
            click("date-filter/this-week", cx);
            assert!(!is_open(cx));
            host.read_with(cx, |host, _| assert_eq!(host.chosen, expected));
        }
    }

    #[gpui_kit::test]
    fn own_dates_apply_once_both_days_are_set(cx: &mut TestAppContext) {
        let (host, cx) = host(Some(DateRange::Yesterday), cx);
        click(CHIP_TAG, cx);
        click(APPLY_TAG, cx);
        assert!(is_open(cx), "the first day is missing");

        click(FROM, cx);
        click("date-picker-back", cx);
        let first = first_of_month(first_of_month(today()) - Days::new(1));
        click_day(first, cx);
        assert!(is_open(cx) && !has_calendar(cx));
        host.read_with(cx, |host, _| {
            assert_eq!(host.chosen, Some(DateRange::Yesterday), "not applied yet");
        });

        click(APPLY_TAG, cx);
        assert!(!is_open(cx));
        host.read_with(cx, |host, _| {
            assert_eq!(host.chosen, Some(DateRange::Between(first, today())));
        });
    }

    #[gpui_kit::test]
    fn each_calendar_ends_at_the_other_day(cx: &mut TestAppContext) {
        let (host, cx) = host(Some(DateRange::Between(march(10), march(20))), cx);
        click(CHIP_TAG, cx);
        click(FROM, cx);
        click_day(march(21), cx);
        click("date-picker-forward", cx);
        assert!(has_calendar(cx), "after the last day");
        click_day(march(12), cx);
        assert!(!has_calendar(cx));

        click(TO, cx);
        click_day(march(11), cx);
        click("date-picker-back", cx);
        assert!(has_calendar(cx), "before the first day");
        click_day(march(12), cx);
        click(APPLY_TAG, cx);
        host.read_with(cx, |host, _| {
            assert_eq!(host.chosen, Some(DateRange::Between(march(12), march(12))));
        });
    }

    #[gpui_kit::test]
    fn no_day_after_today(cx: &mut TestAppContext) {
        let (_, cx) = host(None, cx);
        click(CHIP_TAG, cx);
        for field in [FROM, TO] {
            click(field, cx);
            click_day(today() + Days::new(1), cx);
            assert!(has_calendar(cx), "{field}");
            click_day(today(), cx);
            assert!(!has_calendar(cx), "{field}");
        }
    }

    #[gpui_kit::test]
    fn the_calendar_never_covers_its_field_when_a_side_has_room(cx: &mut TestAppContext) {
        let (_, cx) = host(None, cx);
        for (height, is_below) in [(900., true), (550., false)] {
            cx.simulate_resize(size(px(800.), px(height)));
            draw(cx);
            click(CHIP_TAG, cx);
            click(TO, cx);
            let field = cx.debug_bounds(TO).unwrap();
            let calendar = cx.debug_bounds(CALENDAR_TAG).unwrap();
            if is_below {
                assert!(field.bottom() < calendar.top());
            } else {
                assert!(calendar.bottom() < field.top());
            }
            assert!(calendar.top() >= px(0.) && calendar.bottom() <= px(height));
            press("escape", cx);
            press("escape", cx);
        }
    }

    #[gpui_kit::test]
    fn clear_takes_any_filter_away(cx: &mut TestAppContext) {
        for chosen in [
            None,
            Some(DateRange::Today),
            Some(DateRange::Between(march(10), march(20))),
        ] {
            let (host, cx) = host(chosen, cx);
            click(CHIP_TAG, cx);
            click(CLEAR_TAG, cx);
            assert!(!is_open(cx));
            host.read_with(cx, |host, _| assert_eq!(host.chosen, None));
        }
    }

    #[gpui_kit::test]
    fn escape_and_a_click_outside_close_one_layer_at_a_time(cx: &mut TestAppContext) {
        let chosen = Some(DateRange::Between(march(10), march(20)));
        let (host, cx) = host(chosen, cx);
        let leave: [fn(&mut VisualTestContext); 2] = [
            |cx| press("escape", cx),
            |cx| {
                cx.simulate_click(point(px(900.), px(700.)), Default::default());
                draw(cx);
            },
        ];
        for leave in leave {
            click(CHIP_TAG, cx);
            click(FROM, cx);
            leave(cx);
            assert!(is_open(cx) && !has_calendar(cx));
            leave(cx);
            assert!(!is_open(cx));
            host.read_with(cx, |host, _| assert_eq!(host.chosen, chosen));
        }
    }

    #[gpui_kit::test]
    fn a_double_click_on_a_day_keeps_the_popover_open(cx: &mut TestAppContext) {
        let (_, cx) = host(Some(DateRange::Between(march(10), march(20))), cx);
        click(CHIP_TAG, cx);
        click(TO, cx);
        let day = format!("{DAY_GRID}-{}", march(31));
        let position = cx.debug_bounds(day.clone().leak()).unwrap().center();
        assert!(!cx.debug_bounds(POPOVER_TAG).unwrap().contains(&position));
        click(&day, cx);
        cx.simulate_event(MouseDownEvent {
            position,
            click_count: 2,
            ..Default::default()
        });
        draw(cx);
        assert!(is_open(cx) && !has_calendar(cx));
    }

    #[gpui_kit::test]
    fn the_keyboard_goes_back_to_where_it_was(cx: &mut TestAppContext) {
        let (host, cx) = host(Some(DateRange::Between(march(10), march(20))), cx);
        let other_field = host.read_with(cx, |host, _| host.other_field.clone());
        let close: [fn(&mut VisualTestContext); 4] = [
            |cx| press("escape", cx),
            |cx| click(APPLY_TAG, cx),
            |cx| click(CLEAR_TAG, cx),
            |cx| click("date-filter/today", cx),
        ];
        for close in close {
            cx.update(|window, cx| window.focus(&other_field, cx));
            click(CHIP_TAG, cx);
            close(cx);
            cx.update(|window, _| assert!(other_field.is_focused(window)));

            cx.update(|window, cx| window.blur(cx));
            click(CHIP_TAG, cx);
            close(cx);
            assert!(!is_open(cx));
            press("enter", cx);
            assert!(is_open(cx), "the chip has the keyboard");
            press("escape", cx);
        }
    }

    #[gpui_kit::test]
    fn another_field_keeps_the_keyboard(cx: &mut TestAppContext) {
        let (host, cx) = host(Some(DateRange::Between(march(10), march(20))), cx);
        let other_field = host.read_with(cx, |host, _| host.other_field.clone());
        for tag in [APPLY_TAG, CLEAR_TAG] {
            cx.update(|window, cx| window.blur(cx));
            click(CHIP_TAG, cx);
            cx.update(|window, cx| window.focus(&other_field, cx));
            draw(cx);
            click(tag, cx);
            assert!(!is_open(cx));
            cx.update(|window, _| assert!(other_field.is_focused(window), "{tag}"));
        }
    }

    #[gpui_kit::test]
    fn the_keyboard_walks_through_the_popover(cx: &mut TestAppContext) {
        let (host, cx) = host(None, cx);
        click(CHIP_TAG, cx);
        press("up", cx);
        press("down", cx);
        press("down", cx);
        press("enter", cx);
        assert!(!is_open(cx));
        host.read_with(cx, |host, _| {
            assert_eq!(host.chosen, Some(DateRange::Yesterday));
        });

        click(CHIP_TAG, cx);
        for _ in 0..5 {
            press("down", cx);
        }
        press("enter", cx);
        assert!(has_calendar(cx), "the field after the four ranges");
        press("escape", cx);
        for _ in 0..9 {
            press("down", cx);
        }
        press("enter", cx);
        assert!(!is_open(cx));
        host.read_with(cx, |host, _| assert_eq!(host.chosen, None, "at Clear"));
    }
}
