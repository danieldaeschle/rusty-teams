//! The print preview of the meeting form.

use app_base::print_page::PrintRow;
use app_ui_kit::form_field::under_label;
use chatsvc::ShowAs;
use chatsvc::ical::TimeZoneChoice;
use chrono::NaiveDateTime;
use gpui_kit::component::v_flex;
use gpui_kit::*;

use super::new_meeting_dialog::show_as_label;
use crate::format::{clock_label, weekday_date_year_label};
use crate::i18n::{tr, tr_with};
use crate::theme;

/// How many people of a group are named without "Show all attendees".
const FEW_PEOPLE: usize = 5;
const PADDING: f32 = 20.;
const ROW_GAP: f32 = 12.;
pub const PRINT_PREVIEW_TAG: &str = "new-meeting/print-preview";

pub struct MeetingPrint {
    pub title: String,
    pub places: Vec<String>,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    pub all_day: bool,
    /// The zone when it is not the one of the computer.
    pub zone: Option<TimeZoneChoice>,
    pub show_as: ShowAs,
    pub required: Vec<String>,
    pub optional: Vec<String>,
}

impl MeetingPrint {
    /// Whether "Show all attendees" changes anything.
    pub fn has_more_people(&self) -> bool {
        self.required.len().max(self.optional.len()) > FEW_PEOPLE
    }

    fn moment(&self, moment: NaiveDateTime) -> String {
        let day = weekday_date_year_label(moment.date());
        if self.all_day {
            return day;
        }
        let time = format!("{day} {}", clock_label(&moment.time()));
        match &self.zone {
            Some(zone) => format!("{time} {}", zone.label_at(moment)),
            None => time,
        }
    }

    /// Fields without a value are left out.
    pub fn rows(&self, all_people: bool) -> Vec<PrintRow> {
        let people = |names: &[String]| {
            let shown = match all_people {
                true => names.len(),
                false => names.len().min(FEW_PEOPLE),
            };
            let mut lines = names[..shown].to_vec();
            if names.len() > shown {
                let count = (names.len() - shown).to_string();
                lines.push(tr_with("calls.meeting.print_more", &[("count", &count)]));
            }
            lines
        };
        [
            ("calls.meeting.location", self.places.clone()),
            ("calls.meeting.start", vec![self.moment(self.start)]),
            ("calls.meeting.end", vec![self.moment(self.end)]),
            ("calls.meeting.show_as", vec![show_as_label(self.show_as)]),
            ("calls.meeting.required_people", people(&self.required)),
            ("calls.meeting.optional_people", people(&self.optional)),
        ]
        .into_iter()
        .filter(|(_, values)| !values.is_empty())
        .map(|(key, values)| PrintRow {
            label: tr(key),
            values,
        })
        .collect()
    }

    pub fn preview(&self, all_people: bool) -> impl IntoElement + use<> {
        v_flex()
            .debug_selector(|| PRINT_PREVIEW_TAG.into())
            .w_full()
            .p(px(PADDING))
            .gap(px(ROW_GAP))
            .rounded(px(8.))
            .bg(theme::surface_raised())
            .child(
                div()
                    .text_size(theme::text_title())
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.title.clone()),
            )
            .children(self.rows(all_people).into_iter().map(|row| {
                under_label(
                    &row.label,
                    v_flex().children(row.values.into_iter().map(|value| div().child(value))),
                )
            }))
    }
}

#[cfg(test)]
mod tests {
    use chatsvc::ShowAs;

    use super::MeetingPrint;
    use crate::format::weekday_date_year_label;

    fn print(people: usize) -> MeetingPrint {
        let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 23).unwrap();
        MeetingPrint {
            title: "Sync".into(),
            places: Vec::new(),
            start: day.and_hms_opt(12, 0, 0).unwrap(),
            end: day.and_hms_opt(12, 30, 0).unwrap(),
            all_day: false,
            zone: None,
            show_as: ShowAs::Busy,
            required: (0..people).map(|index| format!("Guest {index}")).collect(),
            optional: Vec::new(),
        }
    }

    #[test]
    fn a_long_list_of_people_is_cut_until_all_are_wanted() {
        let people = |print: &MeetingPrint, all| print.rows(all).pop().unwrap().values;
        assert!(!print(5).has_more_people());
        assert_eq!(people(&print(5), false).len(), 5);
        let many = print(7);
        assert!(many.has_more_people());
        let cut = people(&many, false);
        assert_eq!((cut.len(), cut[5].contains('2')), (6, true));
        assert_eq!(people(&many, true).last().unwrap(), "Guest 6");
    }

    #[test]
    fn empty_fields_are_left_out_and_a_whole_day_has_no_time() {
        let mut print = print(0);
        assert_eq!(print.rows(false).len(), 3);
        print.zone = chatsvc::ical::time_zone_choices()
            .into_iter()
            .find(|choice| choice.name == "Tokyo Standard Time");
        assert!(print.rows(false)[0].values[0].ends_with("Tokyo"));
        print.all_day = true;
        let start = &print.rows(false)[0].values[0];
        assert_eq!(*start, weekday_date_year_label(print.start.date()));
    }
}
