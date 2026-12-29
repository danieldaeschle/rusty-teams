//! Calendar view settings: local preferences plus the mailbox work hours.

use std::collections::HashMap;

use app_base::ui_locale::tr;
use chatsvc::CalendarEvent;
use chrono::{Local, NaiveDate};
use gpui_kit::Context;
use graph::MailboxWorkingHours;

use crate::CalendarState;
use crate::call::calendar_prefs::{CalendarPrefs, WorkHours, save_calendar_prefs};
use crate::call::week_grid::CalendarSpan;

/// The color preset of the event's first category that has one, as Outlook and Teams paint it.
pub fn category_preset(event: &CalendarEvent, presets: &HashMap<String, u8>) -> Option<u8> {
    event
        .categories
        .iter()
        .find_map(|name| presets.get(name).copied())
}

impl CalendarState {
    /// Read the Outlook category colors once the session is there.
    pub(crate) fn load_categories(&mut self, cx: &mut Context<Self>) {
        if self.mode.demo {
            return;
        }
        let Some(engine) = self.engine(cx) else {
            return;
        };
        let receiver =
            crate::runtime::spawn(async move { engine.remote().master_categories().await });
        cx.spawn(async move |this, cx| {
            let Ok(result) = receiver.await else {
                return;
            };
            this.update(cx, |state, cx| match result {
                Ok(categories) => {
                    let shared = categories.clone();
                    state.update_app(cx, |app, cx| {
                        app.outlook_categories = shared;
                        cx.notify();
                    });
                    state.category_presets = categories
                        .into_iter()
                        .filter_map(|category| Some((category.name, category.preset?)))
                        .collect();
                    cx.notify();
                }
                Err(error) => {
                    state.mailbox_settings_failed = true;
                    state
                        .diagnostics
                        .record(format!("calendar: Outlook categories not read: {error}"));
                }
            })
            .ok();
        })
        .detach();
    }

    /// Read Outlook's "Shorten duration for all events" once the session is there. Until it
    /// arrives, or when it cannot be read, new meetings keep the picked times.
    pub(crate) fn load_shorten_events(&mut self, cx: &mut Context<Self>) {
        if self.mode.demo {
            return;
        }
        let Some(engine) = self.engine(cx) else {
            return;
        };
        let receiver = crate::runtime::spawn(async move {
            chatsvc::outlook_cloud_settings::read_shorten_events(engine.remote().session()).await
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = receiver.await else {
                return;
            };
            this.update(cx, |state, _| match result {
                Ok(settings) => state.shorten_events = settings,
                Err(error) => {
                    state.mailbox_settings_failed = true;
                    state.diagnostics.record(format!(
                        "calendar: shorten events setting not read: {error}"
                    ));
                }
            })
            .ok();
        })
        .detach();
    }

    /// Leaves out what a "Show this only" hides until the account has it.
    pub(crate) fn save_prefs(&self) {
        let mut prefs = self.calendar_prefs.clone();
        prefs.own_hidden &= self.people_calendars.hidden_by_only.is_none();
        save_calendar_prefs(&self.store, &prefs);
    }

    /// Change local calendar preferences, save them and redraw the visible range.
    pub fn update_calendar_prefs(
        &mut self,
        change: impl FnOnce(&mut CalendarPrefs),
        cx: &mut Context<Self>,
    ) {
        let shown = self.calendar_dates();
        change(&mut self.calendar_prefs);
        self.save_prefs();
        // The mailbox language can move the first day of week.
        let locale = self.calendar_prefs.mailbox_locale.clone();
        self.update_app(cx, |state, cx| state.set_mailbox_locale(locale, cx));
        self.reanchor_calendar(&shown, cx);
        cx.notify();
    }

    /// Change a preference that only affects how the calendar opens things, not what it shows:
    /// saved without reloading the visible range.
    pub fn update_calendar_behaviour(
        &mut self,
        change: impl FnOnce(&mut CalendarPrefs),
        cx: &mut Context<Self>,
    ) {
        change(&mut self.calendar_prefs);
        self.save_prefs();
        cx.notify();
    }

    /// Week start or work days may have moved: keep today, or most of the `shown` days.
    pub(crate) fn reanchor_calendar(&mut self, shown: &[NaiveDate], cx: &mut Context<Self>) {
        if let Some(start) = self.calendar_week.start {
            let span = self.calendar_week.span;
            let layout = self.calendar_layout();
            let today = Local::now().date_naive();
            let shows_today = span != CalendarSpan::Month && self.calendar_shows_today();
            self.calendar_week.start = Some(if shows_today {
                span.start_for(today, &layout)
            } else {
                span.realigned(start, shown, &layout)
            });
            self.request_calendar_scroll_to_now(cx);
            self.load_calendar_week(cx);
        }
    }

    /// Read the mailbox settings once the session is there and cache work hours and out-of-office.
    pub(crate) fn load_work_hours(&mut self, cx: &mut Context<Self>) {
        if self.mode.demo {
            return;
        }
        let Some(engine) = self.engine(cx) else {
            return;
        };
        let Some((generation, read_seq)) = self
            .app
            .upgrade()
            .map(|app| app.update(cx, |state, _| state.begin_out_of_office_read()))
        else {
            return;
        };
        let receiver =
            crate::runtime::spawn(async move { engine.remote().mailbox_settings().await });
        cx.spawn(async move |this, cx| {
            let Ok(result) = receiver.await else {
                return;
            };
            this.update(cx, |state, cx| match result {
                Ok(mailbox) => {
                    if let Some(hours) = &mailbox.working_hours {
                        state.mailbox_time_zone = hours.time_zone.clone();
                        let work_hours = work_hours_from(hours);
                        let locale = hours.locale.clone();
                        let prefs = &state.calendar_prefs;
                        if work_hours != prefs.work_hours || locale != prefs.mailbox_locale {
                            state.update_calendar_prefs(
                                |prefs| {
                                    prefs.work_hours = work_hours;
                                    prefs.mailbox_locale = locale;
                                },
                                cx,
                            );
                        }
                    }
                    if let Some(replies) = &mailbox.automatic_replies {
                        let time_zone = state.mailbox_time_zone.clone();
                        state.update_app(cx, |app, cx| {
                            if time_zone.is_some() {
                                app.mailbox_time_zone = time_zone;
                            }
                            app.apply_automatic_replies_if_current(
                                replies, generation, read_seq, cx,
                            );
                        });
                    }
                }
                Err(error) => {
                    state.mailbox_settings_failed = true;
                    state
                        .diagnostics
                        .record(format!("calendar: mailbox settings not read: {error}"));
                }
            })
            .ok();
        })
        .detach();
    }

    /// Save work days and hours to the mailbox; on failure the previous value returns.
    pub fn set_work_hours(&mut self, hours: WorkHours, cx: &mut Context<Self>) {
        let previous = self.calendar_prefs.work_hours.clone();
        if previous == hours {
            return;
        }
        let wanted = hours.clone();
        self.update_calendar_prefs(|prefs| prefs.work_hours = wanted, cx);
        if self.mode.demo {
            return;
        }
        let Some(engine) = self.engine(cx) else {
            self.revert_work_hours(previous, "no session".to_owned(), cx);
            return;
        };
        let mailbox = MailboxWorkingHours {
            days: hours.days,
            start: hours.start,
            end: hours.end,
            time_zone: self.mailbox_time_zone.clone(),
            locale: None,
        };
        let receiver =
            crate::runtime::spawn(async move { engine.remote().set_working_hours(&mailbox).await });
        cx.spawn(async move |this, cx| {
            let result = receiver
                .await
                .unwrap_or_else(|_| Err(graph::Error::Decode("mailbox task cancelled".into())));
            this.update(cx, |state, cx| {
                if let Err(error) = result {
                    state.revert_work_hours(previous, error.to_string(), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn revert_work_hours(&mut self, previous: WorkHours, error: String, cx: &mut Context<Self>) {
        self.diagnostics
            .record(format!("calendar: mailbox work hours not saved: {error}"));
        self.update_calendar_prefs(|prefs| prefs.work_hours = previous, cx);
        self.raise_notice(tr("settings.calendar.work_hours_not_saved"), cx);
    }
}

fn work_hours_from(mailbox: &MailboxWorkingHours) -> WorkHours {
    WorkHours {
        days: mailbox.days.clone(),
        start: mailbox.start,
        end: mailbox.end,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::{Duration, Local, Weekday};
    use gpui_kit::TestAppContext;
    use store::Store;

    use crate::app_state::Mode;
    use crate::backend::{BackendEvent, ConnectionState};
    use crate::call::calendar_prefs::{CalendarPrefs, DefaultView, WorkHours, load_calendar_prefs};
    use crate::call::week_grid::{CalendarSpan, week_start};
    use crate::test_support::calendar_with;

    #[gpui_kit::test]
    fn the_week_start_follows_the_mailbox_language(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (app_state, app) = calendar_with(store, Mode::default(), cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state
                    .update_calendar_prefs(|prefs| prefs.mailbox_locale = Some("en-US".into()), cx);
                assert_eq!(state.calendar_layout().first_day, Weekday::Sun);
                state
                    .update_calendar_prefs(|prefs| prefs.mailbox_locale = Some("en-CH".into()), cx);
                assert_eq!(state.calendar_layout().first_day, Weekday::Mon);
                state
                    .update_calendar_prefs(|prefs| prefs.mailbox_locale = Some("fr-CA".into()), cx);
                assert_eq!(state.calendar_layout().first_day, Weekday::Sun);
                state
                    .update_calendar_prefs(|prefs| prefs.mailbox_locale = Some("en-AU".into()), cx);
                assert_eq!(state.calendar_layout().first_day, Weekday::Mon);
            });
            app_state.update(cx, |state, cx| {
                let prefs = crate::regional::RegionalPrefs {
                    first_day: Some(Weekday::Sat),
                    ..state.regional_prefs
                };
                state.set_regional_prefs(prefs, cx);
            });
            assert_eq!(app.read(cx).calendar_layout().first_day, Weekday::Sat);
        });
    }

    #[gpui_kit::test]
    fn today_stays_in_view_when_the_week_starts_on_another_day(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_app_state, app) = calendar_with(store, Mode::default(), cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                for span in [CalendarSpan::Day, CalendarSpan::Week] {
                    state.set_calendar_span(span, cx);
                    state.show_calendar_date(Local::now().date_naive(), cx);
                    for locale in ["en-US", "en-CH", "en-US"] {
                        let locale = Some(locale.to_owned());
                        state.update_calendar_prefs(|prefs| prefs.mailbox_locale = locale, cx);
                        assert!(state.calendar_shows_today(), "{span:?}");
                    }
                }
            })
        });
    }

    #[gpui_kit::test]
    fn the_shown_work_day_stays_when_work_days_and_week_start_change_together(
        cx: &mut TestAppContext,
    ) {
        use Weekday::{Sat, Sun, Wed};
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_app_state, app) = calendar_with(store, Mode::default(), cx);
        let wednesday = week_start(Local::now().date_naive() + Duration::weeks(10), Wed);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.update_calendar_prefs(|prefs| set_week(prefs, &[Wed], "en-GB"), cx);
                state.show_calendar_date(wednesday, cx);
                assert_eq!(state.calendar_dates(), [wednesday]);
                let change = |prefs: &mut _| set_week(prefs, &[Wed, Sat, Sun], "ar-EG");
                state.update_calendar_prefs(change, cx);
                assert!(state.calendar_dates().contains(&wednesday));
            })
        });
    }

    fn set_week(prefs: &mut CalendarPrefs, work_days: &[Weekday], locale: &str) {
        prefs.work_hours.days = work_days.to_vec();
        prefs.mailbox_locale = Some(locale.to_owned());
    }

    #[gpui_kit::test]
    fn the_chosen_span_survives_a_restart(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_first_state, first) = calendar_with(store.clone(), Mode::default(), cx);
        cx.update(|cx| {
            first.update(cx, |state, cx| {
                assert_eq!(state.calendar_week.span, CalendarSpan::WorkWeek);
                state.set_calendar_span(CalendarSpan::Month, cx);
                // A day opened from a month cell is temporary navigation.
                let today = chrono::Local::now().date_naive();
                state.show_calendar_day(today, cx);
            })
        });
        let (_second_state, second) = calendar_with(store.clone(), Mode::default(), cx);
        cx.update(|cx| {
            second.update(cx, |state, cx| {
                assert_eq!(state.calendar_week.span, CalendarSpan::Month);
                state.update_calendar_prefs(|prefs| prefs.default_view = DefaultView::Week, cx);
                state.set_calendar_span(CalendarSpan::Day, cx);
            })
        });
        let (_third_state, third) = calendar_with(store, Mode::default(), cx);
        cx.update(|cx| {
            third.update(cx, |state, _| {
                assert_eq!(state.calendar_week.span, CalendarSpan::Week)
            })
        });
    }

    #[gpui_kit::test]
    fn work_hours_fall_back_when_the_mailbox_cannot_be_written(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (app_state, app) = calendar_with(store.clone(), Mode::default(), cx);
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let mut hours = WorkHours::default();
                hours.days.retain(|day| *day != Weekday::Fri);
                state.set_work_hours(hours, cx);
                assert_eq!(state.calendar_prefs.work_hours, WorkHours::default());
            })
        });
        assert!(app_state.read_with(cx, |state, _| state.notice.is_some()));
        assert_eq!(load_calendar_prefs(&store).work_hours, WorkHours::default());
    }

    #[gpui_kit::test]
    fn mailbox_settings_not_read_are_read_again_once_online(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (app_state, app) = calendar_with(store, Mode::default(), cx);
        app.update(cx, |state, _| state.mailbox_settings_failed = true);
        let connection = |connection, cx: &mut TestAppContext| {
            app_state.update(cx, |state, cx| {
                state.apply(BackendEvent::Connection(connection), cx)
            });
            cx.run_until_parked();
            app.read_with(cx, |state, _| state.mailbox_settings_failed)
        };
        assert!(connection(ConnectionState::LoginRequired, cx));
        assert!(!connection(ConnectionState::Online, cx));
    }

    #[test]
    fn the_first_category_with_a_color_wins() {
        let presets = std::collections::HashMap::from([
            ("Orange category".to_owned(), 1),
            ("Travel".to_owned(), 24),
        ]);
        let event = |names: &[&str]| chatsvc::CalendarEvent {
            categories: names.iter().map(|name| (*name).to_owned()).collect(),
            ..Default::default()
        };
        assert_eq!(
            super::category_preset(&event(&["Gone", "Travel", "Orange category"]), &presets),
            Some(24)
        );
        assert_eq!(super::category_preset(&event(&["Gone"]), &presets), None);
        assert_eq!(super::category_preset(&event(&[]), &presets), None);
    }
}
