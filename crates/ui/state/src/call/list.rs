use std::collections::HashMap;
use std::ops::Range;

use app_base::format::Zone;
use app_base::ui_locale::active_language;
use chrono::{DateTime, Duration, FixedOffset, NaiveDate, Utc};
use store::ChatRecord;
use teams_core::{CallDirection, CallLogEntry};

use super::history::{CallRow, call_rows};

pub const CALL_ROW_HEIGHT: f32 = 54.;
pub const EMPTY_HEIGHT: f32 = 56.;
const MAX_AGE_SECONDS: i64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HistoryFilter {
    #[default]
    All,
    Missed,
    Incoming,
    Outgoing,
}

impl HistoryFilter {
    pub const ALL: [HistoryFilter; 4] = [
        HistoryFilter::All,
        HistoryFilter::Missed,
        HistoryFilter::Incoming,
        HistoryFilter::Outgoing,
    ];

    pub fn label(self) -> &'static str {
        match self {
            HistoryFilter::All => app_call_model::i18n::tr_static("calls.model.filter_all"),
            HistoryFilter::Missed => app_call_model::i18n::tr_static("calls.model.filter_missed"),
            HistoryFilter::Incoming => app_call_model::i18n::tr_static("calls.model.log_incoming"),
            HistoryFilter::Outgoing => app_call_model::i18n::tr_static("calls.model.log_outgoing"),
        }
    }

    fn empty_text(self) -> &'static str {
        match self {
            HistoryFilter::All => app_call_model::i18n::tr_static("calls.notice.no_calls"),
            HistoryFilter::Missed => app_call_model::i18n::tr_static("calls.model.no_missed"),
            HistoryFilter::Incoming => app_call_model::i18n::tr_static("calls.model.no_incoming"),
            HistoryFilter::Outgoing => app_call_model::i18n::tr_static("calls.model.no_outgoing"),
        }
    }

    fn admits(self, entry: &CallLogEntry) -> bool {
        match self {
            HistoryFilter::All => true,
            HistoryFilter::Missed => entry.missed(),
            HistoryFilter::Incoming => {
                entry.direction == CallDirection::Incoming && !entry.missed()
            }
            HistoryFilter::Outgoing => entry.direction == CallDirection::Outgoing,
        }
    }
}

/// The number of every call with a phone, by call id.
fn phone_numbers(history: &[CallLogEntry]) -> HashMap<&str, &str> {
    history
        .iter()
        .filter_map(|entry| {
            let number = entry.peer_id.as_deref()?.strip_prefix("4:")?;
            Some((entry.call_id.as_str(), number))
        })
        .collect()
}

/// Spaces and signs that people write into a number do not count.
fn number_matches(number: &str, query: &str) -> bool {
    let is_number = |sign: char| sign.is_ascii_digit() || " +-()/.".contains(sign);
    let digits = |text: &str| -> String { text.chars().filter(char::is_ascii_digit).collect() };
    let wanted = digits(query);
    query.chars().all(is_number) && !wanted.is_empty() && digits(number).contains(&wanted)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListEntry {
    Call(CallRow),
    Empty(&'static str),
    /// The retention policy of the organization took the older calls away.
    Expired,
}

impl ListEntry {
    pub fn height(&self) -> f32 {
        match self {
            ListEntry::Call(_) => CALL_ROW_HEIGHT,
            ListEntry::Empty(_) | ListEntry::Expired => EMPTY_HEIGHT,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct VisibleWindow {
    pub range: Range<usize>,
    pub before: f32,
    pub after: f32,
}

#[derive(Debug, Clone)]
struct BuiltAt {
    day: NaiveDate,
    time: DateTime<Utc>,
    language: String,
}

#[derive(Debug, Default)]
pub struct CallsList {
    entries: Vec<ListEntry>,
    ends_early: bool,
    starts: Vec<f32>,
    ends: Vec<f32>,
    built_at: Option<BuiltAt>,
    invalidated: bool,
    filter: HistoryFilter,
    query: String,
}

impl CallsList {
    pub fn invalidate(&mut self) {
        self.invalidated = true;
    }

    pub fn filter(&self) -> HistoryFilter {
        self.filter
    }

    pub fn set_filter(&mut self, filter: HistoryFilter) {
        if self.filter != filter {
            self.filter = filter;
            self.invalidated = true;
        }
    }

    /// Shows only calls whose name has every word of the text, or whose number contains it.
    pub fn set_query(&mut self, query: &str) {
        let query = query.trim().to_lowercase();
        if self.query != query {
            self.query = query;
            self.invalidated = true;
        }
    }

    pub fn needs_rebuild(&self, now: DateTime<Utc>, offset: FixedOffset) -> bool {
        let Some(built_at) = &self.built_at else {
            return true;
        };
        self.invalidated
            || built_at.day != now.with_timezone(&offset).date_naive()
            || now - built_at.time >= Duration::seconds(MAX_AGE_SECONDS)
            || built_at.language != active_language()
    }

    /// Whether the retention policy took older calls away: the list then says so at its end.
    pub fn set_ends_early(&mut self, ends_early: bool) {
        self.ends_early = ends_early;
        self.invalidated = true;
    }

    pub fn entries(&self) -> &[ListEntry] {
        &self.entries
    }

    pub fn rebuild(
        &mut self,
        history: &[CallLogEntry],
        chats: &[ChatRecord],
        now: DateTime<Utc>,
        zone: impl Into<Zone>,
    ) {
        let zone = zone.into();
        let mut entries = Vec::new();
        let filter = self.filter;
        let admitted = history.iter().filter(|entry| filter.admits(entry));
        let mut calls = call_rows(admitted, chats, now, zone);
        let any = !calls.is_empty();
        if any && !self.query.is_empty() {
            let numbers = phone_numbers(history);
            calls.retain(|row| {
                let title = row.title.to_lowercase();
                (self.query.split_whitespace()).all(|word| title.contains(word))
                    || (numbers.get(row.key.as_str()))
                        .is_some_and(|number| number_matches(number, &self.query))
            });
        }
        if calls.is_empty() {
            entries.push(ListEntry::Empty(if any {
                app_call_model::i18n::tr_static("calls.model.no_match")
            } else {
                self.filter.empty_text()
            }));
        }
        entries.extend(calls.into_iter().map(ListEntry::Call));
        if self.ends_early {
            entries.push(ListEntry::Expired);
        }
        self.set_entries(entries);
        self.built_at = Some(BuiltAt {
            day: zone.at(now).date_naive(),
            time: now,
            language: active_language(),
        });
        self.invalidated = false;
    }

    fn set_entries(&mut self, entries: Vec<ListEntry>) {
        let mut position = 0.;
        self.starts = Vec::with_capacity(entries.len());
        self.ends = Vec::with_capacity(entries.len());
        for entry in &entries {
            self.starts.push(position);
            position += entry.height();
            self.ends.push(position);
        }
        self.entries = entries;
    }

    /// The calls with the top and the height of each.
    pub fn calls(&self) -> impl Iterator<Item = (&CallRow, f32, f32)> {
        let entries = self.entries.iter().zip(&self.starts);
        entries.filter_map(|(entry, start)| match entry {
            ListEntry::Call(row) => Some((row, *start, entry.height())),
            _ => None,
        })
    }

    pub fn total_height(&self) -> f32 {
        self.ends.last().copied().unwrap_or(0.)
    }

    pub fn window(&self, from: f32, to: f32) -> VisibleWindow {
        let first = self.ends.partition_point(|end| *end < from);
        let last = self.starts.partition_point(|start| *start <= to).max(first);
        VisibleWindow {
            before: self
                .starts
                .get(first)
                .copied()
                .unwrap_or(self.total_height()),
            after: match last.checked_sub(1).and_then(|index| self.ends.get(index)) {
                Some(end) if last > first => self.total_height() - end,
                _ => 0.,
            },
            range: first..last,
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use teams_core::{CallDirection, CallOutcome};

    use super::*;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 12, 8, 0, 0).unwrap()
    }

    fn zero() -> FixedOffset {
        FixedOffset::east_opt(0).unwrap()
    }

    fn call(id: &str) -> CallLogEntry {
        CallLogEntry {
            call_id: id.into(),
            message_ids: vec![id.into()],
            started_at: now() - Duration::hours(3),
            duration_seconds: Some(60),
            direction: CallDirection::Outgoing,
            outcome: CallOutcome::Accepted,
            is_meeting: false,
            peer_id: Some("8:orgid:bea".into()),
            peer_name: Some("Bea".into()),
            thread_id: None,
        }
    }

    fn built(calls: usize) -> CallsList {
        let history: Vec<CallLogEntry> =
            (0..calls).map(|index| call(&format!("c{index}"))).collect();
        let mut list = CallsList::default();
        list.rebuild(&history, &[], now(), zero());
        list
    }

    #[test]
    fn an_empty_history_shows_its_empty_text() {
        assert_eq!(built(0).entries(), [ListEntry::Empty("No calls yet")]);
    }

    #[test]
    fn a_history_cut_by_the_retention_policy_says_so_at_its_end() {
        let mut list = CallsList::default();
        list.set_ends_early(true);
        list.rebuild(&[call("c1")], &[], now(), zero());
        assert_eq!(list.entries().len(), 2);
        assert_eq!(list.entries().last(), Some(&ListEntry::Expired));
    }

    #[test]
    fn the_history_filter_keeps_only_matching_calls() {
        let missed = CallLogEntry {
            direction: CallDirection::Incoming,
            outcome: CallOutcome::Missed,
            ..call("missed")
        };
        let incoming = CallLogEntry {
            direction: CallDirection::Incoming,
            ..call("incoming")
        };
        let history = [missed, incoming, call("outgoing")];
        let keys = |filter: HistoryFilter| -> Vec<String> {
            let mut list = CallsList::default();
            list.set_filter(filter);
            list.rebuild(&history, &[], now(), zero());
            list.entries()
                .iter()
                .filter_map(|entry| match entry {
                    ListEntry::Call(row) => Some(row.key.clone()),
                    ListEntry::Empty(text) => Some((*text).to_owned()),
                    ListEntry::Expired => None,
                })
                .collect()
        };
        assert_eq!(keys(HistoryFilter::All), ["missed", "incoming", "outgoing"]);
        assert_eq!(keys(HistoryFilter::Missed), ["missed"]);
        assert_eq!(keys(HistoryFilter::Incoming), ["incoming"]);
        assert_eq!(keys(HistoryFilter::Outgoing), ["outgoing"]);
        let mut list = CallsList::default();
        list.set_filter(HistoryFilter::Missed);
        list.rebuild(&[call("outgoing")], &[], now(), zero());
        assert_eq!(
            list.entries().last(),
            Some(&ListEntry::Empty("No missed calls"))
        );
    }

    #[test]
    fn the_query_finds_names_and_numbers() {
        let phone = CallLogEntry {
            peer_id: Some("4:+493012345".into()),
            peer_name: Some("Front desk".into()),
            ..call("phone")
        };
        let history = [call("bea"), phone];
        let found = |query: &str| -> Vec<String> {
            let mut list = CallsList::default();
            list.set_query(query);
            list.rebuild(&history, &[], now(), zero());
            list.entries()
                .iter()
                .map(|entry| match entry {
                    ListEntry::Call(row) => row.key.clone(),
                    ListEntry::Empty(text) => (*text).to_owned(),
                    ListEntry::Expired => unreachable!(),
                })
                .collect()
        };
        assert_eq!(found(" "), ["bea", "phone"]);
        assert_eq!(found("BE"), ["bea"]);
        assert_eq!(found("desk fr"), ["phone"]);
        assert_eq!(found("+49 30 123"), ["phone"]);
        assert_eq!(found("desk 30"), ["No calls found"]);
    }

    #[test]
    fn a_fresh_list_needs_a_rebuild_until_built() {
        let mut list = CallsList::default();
        assert!(list.needs_rebuild(now(), zero()));
        list.rebuild(&[], &[], now(), zero());
        assert!(!list.needs_rebuild(now() + Duration::seconds(30), zero()));
    }

    #[test]
    fn invalidation_age_and_a_new_day_force_a_rebuild() {
        let mut list = built(0);
        list.invalidate();
        assert!(list.needs_rebuild(now(), zero()));
        list.rebuild(&[], &[], now(), zero());
        assert!(list.needs_rebuild(now() + Duration::seconds(61), zero()));
        assert!(list.needs_rebuild(now() + Duration::hours(17), zero()));
    }

    #[test]
    fn a_language_change_forces_a_rebuild() {
        let _guard = app_base::ui_locale::locale_test_lock();
        let list = built(1);
        assert!(!list.needs_rebuild(now(), zero()));
        app_base::ui_locale::apply_locale("de");
        assert!(list.needs_rebuild(now(), zero()));
        app_base::ui_locale::apply_locale("en");
    }

    #[test]
    fn the_window_keeps_only_rows_on_screen_and_spacers_for_the_rest() {
        let list = built(100);
        let total = list.total_height();
        let window = list.window(1000., 1200.);
        assert!(window.range.len() < 12);
        assert!(window.range.start > 10);
        assert_eq!(window.before, list.starts[window.range.start]);
        let shown: f32 = list.entries()[window.range.clone()]
            .iter()
            .map(ListEntry::height)
            .sum();
        assert!((window.before + shown + window.after - total).abs() < 0.01);
    }

    #[test]
    fn the_window_clamps_at_both_ends() {
        let list = built(100);
        let top = list.window(-300., 100.);
        assert_eq!(top.range.start, 0);
        assert_eq!(top.before, 0.);
        let bottom = list.window(list.total_height() - 100., list.total_height() + 500.);
        assert_eq!(bottom.range.end, list.entries().len());
        assert_eq!(bottom.after, 0.);
        let empty = CallsList::default().window(0., 100.);
        assert_eq!(empty.range, 0..0);
        assert_eq!(empty.before, 0.);
        assert_eq!(empty.after, 0.);
    }
}
