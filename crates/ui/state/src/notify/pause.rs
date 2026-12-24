use chrono::{DateTime, Datelike, Local, NaiveDateTime, NaiveTime, Timelike, Utc, Weekday};
use gpui_kit::Context;
use store::Store;

use crate::app_state::AppState;
use crate::own_status::until_label;

const META_KEY: &str = "notify_paused_until";

const SCHEDULE_KEY: &str = "notify_weekly_pause";

/// Each selected weekday marks the start of a pause, including overnight pauses.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct WeeklyPause {
    pub enabled: bool,
    pub days: u8,
    pub start: NaiveTime,
    pub end: NaiveTime,
}

impl Default for WeeklyPause {
    fn default() -> Self {
        Self {
            enabled: false,
            days: 0b001_1111,
            start: NaiveTime::from_hms_opt(18, 0, 0).unwrap(),
            end: NaiveTime::from_hms_opt(8, 0, 0).unwrap(),
        }
    }
}

impl WeeklyPause {
    fn valid(&self) -> bool {
        (1..=127).contains(&self.days)
            && self.start != self.end
            && [self.start, self.end].iter().all(|time| {
                time.minute().is_multiple_of(30) && time.second() == 0 && time.nanosecond() == 0
            })
    }

    pub fn load(store: &Store) -> Self {
        store
            .meta(SCHEDULE_KEY)
            .ok()
            .flatten()
            .and_then(|text| serde_json::from_str::<Self>(&text).ok())
            .filter(Self::valid)
            .unwrap_or_default()
    }

    pub fn includes(&self, day: Weekday) -> bool {
        self.days & (1 << day.num_days_from_monday()) != 0
    }

    pub fn active(&self, local: NaiveDateTime) -> bool {
        if !self.enabled || !self.valid() {
            return false;
        }
        let day = local.weekday();
        let time = local.time();
        if self.start < self.end {
            self.includes(day) && (self.start..self.end).contains(&time)
        } else {
            (time >= self.start && self.includes(day))
                || (time < self.end && self.includes(day.pred()))
        }
    }
}

impl AppState {
    pub fn set_weekly_pause(&mut self, pause: WeeklyPause, cx: &mut Context<Self>) {
        if !pause.valid() {
            return;
        }
        let saved = serde_json::to_string(&pause)
            .is_ok_and(|text| self.store.set_meta(SCHEDULE_KEY, &text).is_ok());
        if !saved {
            self.raise_notice(
                app_base::ui_locale::tr("settings.notifications.schedule_error"),
                None,
                cx,
            );
            return;
        }
        self.weekly_pause = pause;
        self.changed(cx);
    }
}

pub fn pause_label() -> String {
    app_base::ui_locale::tr("state.pause.menu_label")
}

pub fn load(store: &Store) -> Option<DateTime<Utc>> {
    store
        .meta(META_KEY)
        .ok()
        .flatten()
        .and_then(|text| DateTime::parse_from_rfc3339(&text).ok())
        .map(|until| until.with_timezone(&Utc))
}

pub fn is_paused(until: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    until.is_some_and(|until| now < until)
}

pub fn menu_label(until: Option<DateTime<Utc>>, now: DateTime<Local>, scheduled: bool) -> String {
    // A manual deadline can expire while a scheduled pause is still active.
    if scheduled {
        return app_base::ui_locale::tr("settings.notifications.scheduled_now");
    }
    match until.filter(|until| now.with_timezone(&Utc) < *until) {
        Some(until) => app_base::ui_locale::tr_with(
            "state.pause.paused_until",
            &[("until", &until_label(until, &now))],
        ),
        None => pause_label(),
    }
}

impl AppState {
    pub fn notifications_paused(&self, now: DateTime<Utc>) -> bool {
        is_paused(self.notifications_paused_until, now)
            || self
                .weekly_pause
                .active(now.with_timezone(&Local).naive_local())
    }

    pub fn pause_notifications(&mut self, until: DateTime<Utc>, cx: &mut Context<Self>) {
        let _ = self.store.set_meta(META_KEY, &until.to_rfc3339());
        self.notifications_paused_until = Some(until);
        self.changed(cx);
    }

    pub fn resume_notifications(&mut self, cx: &mut Context<Self>) {
        let _ = self.store.set_meta(META_KEY, "");
        self.notifications_paused_until = None;
        self.changed(cx);
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn a_pause_ends_at_its_time() {
        let until = Utc.with_ymd_and_hms(2026, 11, 8, 15, 0, 0).unwrap();
        let before = Utc.with_ymd_and_hms(2026, 11, 8, 14, 59, 0).unwrap();
        assert!(is_paused(Some(until), before));
        assert!(!is_paused(Some(until), until));
        assert!(!is_paused(None, before));
        let later = Local.from_utc_datetime(&until.naive_utc());
        assert_eq!(menu_label(Some(until), later, false), pause_label());
    }

    #[test]
    fn manual_deadline_is_not_an_end_time_for_a_scheduled_pause() {
        let now = Local::now();
        let until = now.with_timezone(&Utc) + chrono::Duration::minutes(30);
        assert_eq!(
            menu_label(Some(until), now, true),
            menu_label(None, now, true)
        );
        assert_ne!(
            menu_label(Some(until), now, false),
            menu_label(None, now, true)
        );
    }

    fn local(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap()
    }

    #[test]
    fn pauses_use_local_start_days_and_exclude_the_end() {
        let mut pause = WeeklyPause {
            enabled: true,
            days: 1 << 4,
            ..Default::default()
        };
        for (time, expected) in [
            ("2026-12-11 07:59", false),
            ("2026-12-11 17:59", false),
            ("2026-12-11 18:00", true),
            ("2026-12-12 00:00", true),
            ("2026-12-12 07:59", true),
            ("2026-12-12 08:00", false),
            ("2026-12-12 18:00", false),
        ] {
            assert_eq!(pause.active(local(time)), expected, "{time}");
        }
        std::mem::swap(&mut pause.start, &mut pause.end);
        assert!(pause.active(local("2026-12-11 08:00")));
        assert!(!pause.active(local("2026-12-11 18:00")));
        assert!(!pause.active(local("2026-12-12 08:00")));
        pause.enabled = false;
        assert!(!pause.active(local("2026-12-11 12:00")));
    }

    #[test]
    fn overnight_pause_follows_the_clock_when_the_offset_changes() {
        let pause = WeeklyPause {
            enabled: true,
            days: 1 << 5,
            ..Default::default()
        };
        for time in [
            "2026-03-08T01:59:00-08:00",
            "2026-03-08T03:00:00-07:00",
            "2026-11-01T01:30:00-07:00",
            "2026-11-01T01:30:00-08:00",
        ] {
            assert!(pause.active(DateTime::parse_from_rfc3339(time).unwrap().naive_local()));
        }
        let sunday = WeeklyPause {
            days: 1 << 6,
            ..pause
        };
        assert!(sunday.active(local("2026-12-14 07:59")));
    }

    #[test]
    fn utc_notifications_follow_the_local_clock_across_dst() {
        let store = std::sync::Arc::new(Store::open_in_memory().unwrap());
        let mut state = AppState::new(store, crate::app_state::Mode::default());
        state.weekly_pause = WeeklyPause {
            enabled: true,
            days: 1 << 5,
            end: NaiveTime::from_hms_opt(3, 0, 0).unwrap(),
            ..Default::default()
        };
        for (time, paused) in [
            ("2026-03-08 01:59", true),
            ("2026-03-08 03:00", false),
            ("2026-11-01 01:30", true),
            ("2026-11-01 03:00", false),
        ] {
            // With TZ=America/Los_Angeles the repeated hour has two UTC instants.
            let instants = Local.from_local_datetime(&local(time));
            for instant in [instants.earliest(), instants.latest()]
                .into_iter()
                .flatten()
            {
                assert_eq!(
                    state.notifications_paused(instant.to_utc()),
                    paused,
                    "{instant}"
                );
            }
        }
    }

    #[test]
    fn invalid_saved_schedules_leave_notifications_on() {
        let store = Store::open_in_memory().unwrap();
        assert!(!WeeklyPause::load(&store).enabled);
        store.set_meta(SCHEDULE_KEY, "{").unwrap();
        assert!(!WeeklyPause::load(&store).enabled);
        let pause = WeeklyPause {
            enabled: true,
            ..Default::default()
        };
        for invalid in [
            WeeklyPause { days: 0, ..pause },
            WeeklyPause { days: 128, ..pause },
            WeeklyPause {
                end: pause.start,
                ..pause
            },
            WeeklyPause {
                start: NaiveTime::from_hms_opt(1, 1, 0).unwrap(),
                ..pause
            },
        ] {
            store
                .set_meta(SCHEDULE_KEY, &serde_json::to_string(&invalid).unwrap())
                .unwrap();
            assert!(!WeeklyPause::load(&store).enabled);
        }
    }

    #[gpui_kit::test]
    fn switching_cached_orgs_refreshes_shared_pauses(cx: &mut gpui_kit::TestAppContext) {
        use crate::app_state::Mode;
        use gpui_kit::AppContext as _;
        use std::sync::Arc;

        cx.update(gpui_kit::init);
        let home = Arc::new(Store::open_in_memory().unwrap());
        let guest = Arc::new(Store::open_in_memory().unwrap());
        guest.take_app_settings_from(home.clone());
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let pause = WeeklyPause {
            enabled: true,
            days: 1 << 4,
            ..Default::default()
        };
        let until = Utc::now() + chrono::Duration::hours(1);
        cx.update(|cx| {
            let home = cx.new(|_| AppState::new(home, mode));
            let guest = cx.new(|_| AppState::new(guest, mode));
            home.update(cx, |state, cx| {
                state.set_weekly_pause(pause, cx);
                state.pause_notifications(until, cx);
                state.set_shown(false, cx);
            });
            guest.update(cx, |state, cx| {
                state.set_shown(true, cx);
                assert_eq!(state.weekly_pause, pause);
                assert_eq!(state.notifications_paused_until, Some(until));
                state.set_weekly_pause(WeeklyPause::default(), cx);
                state.resume_notifications(cx);
                state.set_shown(false, cx);
            });
            home.update(cx, |state, cx| {
                state.set_shown(true, cx);
                assert!(!state.weekly_pause.enabled);
                assert_eq!(state.notifications_paused_until, None);
            });
        });
    }

    #[gpui_kit::test]
    fn manual_resume_does_not_cancel_the_weekly_pause(cx: &mut gpui_kit::TestAppContext) {
        use crate::app_state::Mode;
        use gpui_kit::AppContext as _;
        cx.update(gpui_kit::init);
        let store = std::sync::Arc::new(Store::open_in_memory().unwrap());
        let pause = WeeklyPause {
            enabled: true,
            days: 127,
            ..Default::default()
        };
        let now = Local
            .with_ymd_and_hms(2026, 12, 11, 20, 0, 0)
            .unwrap()
            .with_timezone(&Utc);
        let later = Local
            .with_ymd_and_hms(2026, 12, 12, 10, 0, 0)
            .unwrap()
            .with_timezone(&Utc);
        cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
            app.update(cx, |state, cx| {
                state.set_weekly_pause(pause, cx);
                state.pause_notifications(later + chrono::Duration::hours(1), cx);
            });
            let reopened = cx.new(|_| AppState::new(store.clone(), Mode::default()));
            reopened.update(cx, |state, cx| {
                assert_eq!(state.weekly_pause, pause);
                assert!(state.notifications_paused(later));
                state.resume_notifications(cx);
                assert!(state.notifications_paused(now));
                assert!(!state.notifications_paused(later));
                state.set_weekly_pause(
                    WeeklyPause {
                        enabled: false,
                        ..pause
                    },
                    cx,
                );
                assert!(!state.notifications_paused(now));
                assert!(!WeeklyPause::load(&store).enabled);
            });
        });
    }
}
