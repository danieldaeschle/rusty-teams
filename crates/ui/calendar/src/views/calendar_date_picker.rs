use std::rc::Rc;

use chrono::{Local, NaiveDate, Weekday};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::v_flex;
use gpui_kit::*;

use crate::CalendarState;
use crate::call::week_grid::first_of_month;
use crate::i18n::tr;
use app_ui_kit::mini_month::{mini_month_grid, month_header};

pub const DATE_PICKER_TAG: &str = "shell/islands/calendar/date-picker";
const CELL_SIZE: f32 = 32.;
const PICKER_PADDING: f32 = 12.;

/// What the calendar page shows.
#[derive(Clone)]
pub struct PageDates {
    pub shown: Vec<NaiveDate>,
    pub month: NaiveDate,
    pub first_day: Weekday,
    pub show_week_numbers: bool,
}

pub struct DatePicker {
    calendar_state: Entity<CalendarState>,
    page: PageDates,
    month: NaiveDate,
    popover: WeakEntity<PopoverState>,
}

impl DatePicker {
    fn new(
        calendar_state: Entity<CalendarState>,
        page: PageDates,
        popover: WeakEntity<PopoverState>,
    ) -> Self {
        DatePicker {
            calendar_state,
            month: first_of_month(page.month),
            page,
            popover,
        }
    }

    /// The page can move while the picker is open, and then the picker goes there too.
    fn follow_page(&mut self, page: PageDates) {
        if page.month != self.page.month {
            self.month = first_of_month(page.month);
        }
        self.page = page;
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
            &self.page.shown,
            self.page.first_day,
            today,
            CELL_SIZE,
            self.page.show_week_numbers,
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

/// The title of the calendar page, which opens the picker.
#[derive(IntoElement)]
pub struct DatePickerButton {
    pub calendar_state: Entity<CalendarState>,
    pub title: String,
    pub page: PageDates,
}

impl RenderOnce for DatePickerButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        // Kept while the page is drawn again, else the picker forgets the month it shows.
        let open_picker = window.use_keyed_state("calendar-open-date-picker", cx, |_, _| {
            None::<Entity<DatePicker>>
        });
        let closing_picker = open_picker.clone();
        Popover::new("calendar-date-picker")
            .accessibility_label(tr("search_page.select_date"))
            .anchor(Anchor::TopLeft)
            .p(px(0.))
            .trigger(
                Button::new("calendar-date-title")
                    .small()
                    .ghost()
                    .label(self.title)
                    .dropdown_caret(true),
            )
            .on_open_change(move |open, _, cx| {
                if !*open {
                    closing_picker.update(cx, |picker, _| *picker = None);
                }
            })
            .content(move |_, _, cx| {
                let page = self.page.clone();
                if let Some(picker) = open_picker.read(cx).clone() {
                    picker.update(cx, |picker, _| picker.follow_page(page));
                    return picker;
                }
                let popover = cx.entity().downgrade();
                let calendar_state = self.calendar_state.clone();
                let picker = cx.new(|_| DatePicker::new(calendar_state, page, popover));
                open_picker.update(cx, |open, _| *open = Some(picker.clone()));
                picker
            })
    }
}
