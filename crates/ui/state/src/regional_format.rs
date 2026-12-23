//! Regional format on `AppState`: the saved choice and the date style every label reads.

use app_base::regional::{self, FormatSources, RegionalPrefs, SystemFormat};
use gpui_kit::Context;
use store::Store;

use crate::app_state::{AppEvent, AppState, CalendarRequest};
use crate::call::calendar_prefs::{CALENDAR_PREFS_KEY, CalendarPrefs};
use crate::format::{self, DateStyle};

/// The saved choice. Before the first save, a first day set in the calendar settings carries over.
pub(crate) fn load_regional_prefs(store: &Store) -> RegionalPrefs {
    if let Some(prefs) = regional::load(store) {
        return prefs;
    }
    let first_day = store
        .meta(CALENDAR_PREFS_KEY)
        .ok()
        .flatten()
        .as_deref()
        .and_then(CalendarPrefs::legacy_first_day);
    let prefs = RegionalPrefs {
        first_day,
        ..RegionalPrefs::default()
    };
    if first_day.is_some() {
        regional::save(store, &prefs);
    }
    prefs
}

impl AppState {
    /// The style `prefs` resolve to with the OS, account and mailbox as they are now.
    pub fn regional_style(&self, prefs: &RegionalPrefs, system: &SystemFormat) -> DateStyle {
        let display_locale = self
            .translation
            .settings
            .as_ref()
            .and_then(|settings| settings.display_locale.as_deref());
        regional::resolve(
            prefs,
            FormatSources {
                system,
                display_locale,
                mailbox_locale: self.mailbox_locale.as_deref(),
            },
        )
    }

    /// Set the date style that labels read; call after any of its sources changed.
    pub fn apply_regional_format(&self) {
        let style = self.regional_style(&self.regional_prefs, &SystemFormat::read());
        format::set_date_style(Some(style));
        teams_core::set_quote_time_formatter(app_base::format::quote_time_label);
    }

    /// The mailbox language can move the first day of week and the date labels.
    pub fn set_mailbox_locale(&mut self, locale: Option<String>, cx: &mut Context<Self>) {
        if self.mailbox_locale == locale {
            return;
        }
        self.mailbox_locale = locale;
        self.apply_regional_format();
        self.changed(cx);
    }

    pub fn set_regional_prefs(&mut self, prefs: RegionalPrefs, cx: &mut Context<Self>) {
        if prefs == self.regional_prefs {
            return;
        }
        self.regional_prefs = prefs;
        regional::save(&self.store, &prefs);
        self.apply_regional_format();
        cx.emit(AppEvent::Calendar(CalendarRequest::WeekStart));
        self.changed(cx);
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Local, TimeZone, Utc, Weekday};

    use super::*;

    #[test]
    fn the_calendar_first_day_carries_over_once() {
        let store = Store::open_in_memory().unwrap();
        store
            .set_meta(CALENDAR_PREFS_KEY, r#"{"first_day":"Sat"}"#)
            .unwrap();
        assert_eq!(load_regional_prefs(&store).first_day, Some(Weekday::Sat));
        store.set_meta(CALENDAR_PREFS_KEY, "{}").unwrap();
        assert_eq!(load_regional_prefs(&store).first_day, Some(Weekday::Sat));
    }

    #[test]
    fn quoted_reply_time_uses_the_regional_format() {
        use app_base::regional::{ClockPreference, Region};
        use teams_core::{QuoteInfo, Span, html_to_spans};

        let store = std::sync::Arc::new(Store::open_in_memory().unwrap());
        let mut state = AppState::new(store, crate::app_state::Mode::default());
        state.regional_prefs.region = Some(Region::UnitedStates);
        state.regional_prefs.clock = ClockPreference::Hours12;
        state.apply_regional_format();
        let local = Local
            .with_ymd_and_hms(2026, 12, 18, 14, 19, 0)
            .single()
            .expect("local time");
        let millis = local.with_timezone(&Utc).timestamp_millis();
        let html = teams_core::quote_html(&QuoteInfo {
            message_id: millis.to_string(),
            preview: "earlier".to_owned(),
            sender_name: Some("Ada".to_owned()),
        });
        assert!(
            html.contains(&format!(
                "<span itemprop=\"time\" itemid=\"{millis}\"></span>"
            )),
            "{html}"
        );
        let spans = html_to_spans(&html);
        let [Span::Quote { children, .. }] = spans.as_slice() else {
            panic!("expected a quote, got {spans:?}");
        };
        assert!(
            children.contains(&Span::Text(" 12/18/2026 2:19 PM".to_owned())),
            "{children:?}"
        );

        state.regional_prefs.region = Some(Region::Germany);
        state.regional_prefs.clock = ClockPreference::Hours24;
        state.apply_regional_format();
        let spans = html_to_spans(&html);
        let [Span::Quote { children, .. }] = spans.as_slice() else {
            panic!("expected a quote, got {spans:?}");
        };
        assert!(
            children.contains(&Span::Text(" 18.12.2026 14:19".to_owned())),
            "{children:?}"
        );
        format::set_date_style(None);
    }
}
