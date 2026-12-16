use std::fmt::Display;

use app_base::ui_locale::tr_with;
use chrono::{DateTime, Datelike, TimeZone, Utc};

use crate::rows::ReactionChip;

const FACE_LIMIT: usize = 3;
const TOOLTIP_NAME_LIMIT: usize = 3;
const TOOLTIP_LEAD_NAMES: usize = 2;
pub const UNKNOWN_REACTOR: &str = "Unknown";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reactor {
    pub user_id: Option<String>,
    pub name: String,
    pub is_own: bool,
    pub created_at: Option<DateTime<Utc>>,
}

impl Reactor {
    pub fn display_name(&self) -> String {
        // The optimistic own-reaction name stays language-independent in the cache.
        if self.is_own && self.name == "You" {
            app_base::ui_locale::tr("common.you")
        } else if self.name == UNKNOWN_REACTOR {
            app_base::ui_locale::tr("common.unknown")
        } else {
            self.name.clone()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactionTab {
    pub glyph: Option<String>,
    pub label: String,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactionEntry {
    pub reactor: Reactor,
    pub glyph: String,
    pub label: String,
}

pub fn shows_faces(count: usize) -> bool {
    (1..=FACE_LIMIT).contains(&count)
}

pub fn tooltip_text(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [only] => (*only).to_owned(),
        names if names.len() <= TOOLTIP_NAME_LIMIT => {
            let (last, lead) = names.split_last().expect("not empty");
            app_base::ui_locale::tr_with(
                "state.reactions.and_last",
                &[("names", &lead.join(", ")), ("last", last)],
            )
        }
        names => app_base::ui_locale::tr_with(
            "state.reactions.and_others",
            &[
                ("names", &names[..TOOLTIP_LEAD_NAMES].join(", ")),
                ("count", &(names.len() - TOOLTIP_LEAD_NAMES).to_string()),
            ],
        ),
    }
}

pub fn chip_tooltip(chip: &ReactionChip) -> String {
    let names: Vec<String> = chip.reactors.iter().map(Reactor::display_name).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    tooltip_text(&names)
}

pub fn reaction_time_label<Zone>(time: DateTime<Utc>, now: &DateTime<Zone>) -> String
where
    Zone: TimeZone,
    Zone::Offset: Display,
{
    let local = time.with_timezone(&now.timezone());
    let day = local.date_naive();
    let today = now.date_naive();
    let clock = local.format(app_base::format::clock_format()).to_string();
    let clock = ("clock", clock.as_str());
    if day == today {
        tr_with("regional.today_at", &[clock])
    } else if today.pred_opt() == Some(day) {
        tr_with("regional.yesterday_at", &[clock])
    } else {
        let date = if day.year() == today.year() {
            app_base::format::day_month_label(day)
        } else {
            app_base::format::date_label(day)
        };
        tr_with("regional.date_at", &[("date", &date), clock])
    }
}

pub fn reaction_tabs(chips: &[ReactionChip]) -> Vec<ReactionTab> {
    if chips.len() < 2 {
        return Vec::new();
    }
    let total = chips.iter().map(|chip| chip.reactors.len()).sum();
    std::iter::once(ReactionTab {
        glyph: None,
        label: app_base::ui_locale::tr("state.reactions.all"),
        count: total,
    })
    .chain(chips.iter().map(|chip| ReactionTab {
        glyph: Some(chip.glyph()),
        label: chip.label.clone(),
        count: chip.reactors.len(),
    }))
    .collect()
}

pub fn reaction_entries(chips: &[ReactionChip], tab: Option<&str>) -> Vec<ReactionEntry> {
    let mut entries: Vec<ReactionEntry> = chips
        .iter()
        .filter(|chip| tab.is_none_or(|glyph| chip.glyph() == glyph))
        .flat_map(|chip| {
            chip.reactors.iter().map(|reactor| ReactionEntry {
                reactor: reactor.clone(),
                glyph: chip.glyph(),
                label: chip.label.clone(),
            })
        })
        .collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.reactor.created_at));
    entries
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, FixedOffset};

    use super::*;

    fn reactor(name: &str, created_at: Option<DateTime<Utc>>) -> Reactor {
        Reactor {
            user_id: None,
            name: name.to_owned(),
            is_own: false,
            created_at,
        }
    }

    #[test]
    fn unknown_reactor_label_is_localized_without_changing_the_sentinel() {
        let _guard = app_base::ui_locale::locale_test_lock();
        app_base::ui_locale::apply_locale("fr");
        let unknown = reactor(UNKNOWN_REACTOR, None);
        assert_eq!(unknown.display_name(), "Inconnu");
        assert_eq!(unknown.name, UNKNOWN_REACTOR);
        assert_eq!(chip_tooltip(&chip("like", vec![unknown])), "Inconnu");
    }

    fn chip(reaction_type: &str, reactors: Vec<Reactor>) -> ReactionChip {
        ReactionChip {
            reaction_type: reaction_type.to_owned(),
            label: crate::rows::reaction_label(reaction_type),
            click_glyph: crate::rows::reaction_glyph(reaction_type),
            count: reactors.len(),
            mine: false,
            reactors,
        }
    }

    fn utc(day: u32, hour: u32, minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, day, hour, minute, 0)
            .unwrap()
    }

    #[test]
    fn faces_show_up_to_three_people_then_a_count() {
        assert!(!shows_faces(0));
        assert!(shows_faces(1));
        assert!(shows_faces(3));
        assert!(!shows_faces(4));
    }

    #[test]
    fn tooltip_lists_names_then_others() {
        assert_eq!(tooltip_text(&["Priya Nair"]), "Priya Nair");
        assert_eq!(tooltip_text(&["Priya Nair", "Lea"]), "Priya Nair and Lea");
        assert_eq!(tooltip_text(&["A", "B", "C"]), "A, B and C");
        assert_eq!(
            tooltip_text(&["Jonas Ortega", "Tobias Klein", "C", "D", "E"]),
            "Jonas Ortega, Tobias Klein and 3 others"
        );
    }

    #[test]
    fn time_label_reads_today_yesterday_or_date() {
        let now = FixedOffset::east_opt(0)
            .unwrap()
            .with_ymd_and_hms(2026, 10, 8, 12, 0, 0)
            .unwrap();
        assert_eq!(reaction_time_label(utc(8, 1, 5), &now), "today at 01:05");
        assert_eq!(
            reaction_time_label(utc(7, 17, 31), &now),
            "yesterday at 17:31"
        );
        assert_eq!(reaction_time_label(utc(4, 17, 31), &now), "Oct 4 at 17:31");
    }

    #[test]
    fn tabs_appear_only_for_several_kinds() {
        let one = vec![chip("like", vec![reactor("A", None)])];
        assert!(reaction_tabs(&one).is_empty());
        let two = vec![
            chip("like", vec![reactor("A", None), reactor("B", None)]),
            chip("heart", vec![reactor("C", None)]),
        ];
        let tabs = reaction_tabs(&two);
        assert_eq!(tabs.len(), 3);
        assert_eq!((tabs[0].glyph.clone(), tabs[0].count), (None, 3));
        assert_eq!(tabs[1].count, 2);
        assert_eq!(tabs[2].count, 1);
    }

    #[test]
    fn entries_are_newest_first_and_filtered_by_tab() {
        let chips = vec![
            chip(
                "like",
                vec![
                    reactor("old", Some(utc(1, 9, 0))),
                    reactor("none", None),
                    reactor("new", Some(utc(1, 9, 0) + Duration::hours(2))),
                ],
            ),
            chip("heart", vec![reactor("mid", Some(utc(1, 10, 0)))]),
        ];
        let names = |entries: Vec<ReactionEntry>| -> Vec<String> {
            entries
                .into_iter()
                .map(|entry| entry.reactor.name)
                .collect()
        };
        assert_eq!(
            names(reaction_entries(&chips, None)),
            ["new", "mid", "old", "none"]
        );
        let like = chips[0].glyph();
        assert_eq!(
            names(reaction_entries(&chips, Some(&like))),
            ["new", "old", "none"]
        );
    }
}
