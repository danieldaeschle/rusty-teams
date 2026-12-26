use std::cell::RefCell;
use std::rc::Rc;

use chrono::{Local, NaiveDate, Weekday};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::v_flex;
use gpui_kit::*;

use crate::CalendarState;
use crate::call::week_grid::first_of_month;
use app_ui_kit::mini_month::{mini_month_grid, month_header};

pub const DATE_PICKER_TAG: &str = "shell/islands/calendar/date-picker";
const CELL_SIZE: f32 = 32.;
const PICKER_PADDING: f32 = 12.;

pub struct DatePicker {
    calendar_state: Entity<CalendarState>,
    month: NaiveDate,
    shown: Vec<NaiveDate>,
    first_day: Weekday,
    show_week_numbers: bool,
    popover: WeakEntity<PopoverState>,
}

impl DatePicker {
    fn new(
        calendar_state: Entity<CalendarState>,
        shown: Vec<NaiveDate>,
        first_day: Weekday,
        month: NaiveDate,
        show_week_numbers: bool,
        popover: WeakEntity<PopoverState>,
    ) -> Self {
        DatePicker {
            calendar_state,
            month: first_of_month(month),
            shown,
            first_day,
            show_week_numbers,
            popover,
        }
    }

    fn show_month(&mut self, month: NaiveDate, cx: &mut Context<Self>) {
        self.month = month;
        cx.notify();
    }

    fn pick(&mut self, date: NaiveDate, window: &mut Window, cx: &mut Context<Self>) {
        self.calendar_state
            .update(cx, |state, cx| state.show_calendar_date(date, cx));
        self.popover
            .update(cx, |popover, cx| popover.dismiss(window, cx))
            .ok();
    }
}

impl Render for DatePicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let today = Local::now().date_naive();
        let picker = cx.entity().downgrade();
        let on_move = Rc::new({
            let picker = picker.clone();
            move |month, _: &mut Window, cx: &mut App| {
                picker
                    .update(cx, |picker, cx| picker.show_month(month, cx))
                    .ok();
            }
        });
        let grid = mini_month_grid(
            "date-picker",
            self.month,
            &self.shown,
            self.first_day,
            today,
            CELL_SIZE,
            self.show_week_numbers,
            ..,
            Rc::new(move |date, window, cx| {
                picker
                    .update(cx, |picker, cx| picker.pick(date, window, cx))
                    .ok();
            }),
        );
        v_flex()
            .debug_selector(|| DATE_PICKER_TAG.into())
            .p(px(PICKER_PADDING))
            .gap(px(4.))
            .child(month_header(self.month, .., on_move))
            .child(grid)
    }
}

pub fn date_picker_button(
    calendar_state: &Entity<CalendarState>,
    title: String,
    shown: Vec<NaiveDate>,
    first_day: Weekday,
    month: NaiveDate,
    show_week_numbers: bool,
) -> AnyElement {
    let calendar_state = calendar_state.clone();
    let picker: Rc<RefCell<Option<Entity<DatePicker>>>> = Rc::default();
    let reset = picker.clone();
    Popover::new("calendar-date-picker")
        .anchor(Anchor::TopLeft)
        .p(px(0.))
        .trigger(
            Button::new("calendar-date-title")
                .small()
                .ghost()
                .label(title)
                .dropdown_caret(true),
        )
        .on_open_change(move |open, _, _| {
            if !*open {
                reset.borrow_mut().take();
            }
        })
        .content(move |_, _, cx| {
            if let Some(existing) = picker.borrow().clone() {
                return existing;
            }
            let popover = cx.entity().downgrade();
            let calendar_state = calendar_state.clone();
            let created = cx.new(|_| {
                DatePicker::new(
                    calendar_state,
                    shown.clone(),
                    first_day,
                    month,
                    show_week_numbers,
                    popover,
                )
            });
            *picker.borrow_mut() = Some(created.clone());
            created
        })
        .into_any_element()
}
