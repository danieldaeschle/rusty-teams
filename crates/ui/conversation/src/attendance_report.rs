//! The attendance report as a file, laid out as the one of Teams: UTF-16 with tabs, which Excel opens in every language.

use chatsvc::AttendanceReport;
use chrono::{DateTime, FixedOffset, Local, Offset as _, Utc};

use crate::i18n::tr;

pub fn role_label(role: &str) -> String {
    match role {
        "Organizer" => tr("recap.role_organizer"),
        "Presenter" => tr("recap.role_presenter"),
        "Attendee" => tr("recap.role_attendee"),
        other => other.to_owned(),
    }
}

/// A guest chooses their own name: a spreadsheet must not read it as a formula.
fn safe_cell(text: &str) -> String {
    let text = text.replace(['\t', '\r', '\n', '"'], " ");
    if text.starts_with(['=', '+', '-', '@']) {
        format!("'{text}")
    } else {
        text
    }
}

fn time_text(time: Option<DateTime<Utc>>, offset: FixedOffset) -> String {
    time.map(|time| {
        time.with_timezone(&offset)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string()
    })
    .unwrap_or_default()
}

fn duration_text(seconds: u64) -> String {
    format!(
        "{}:{:02}:{:02}",
        seconds / 3600,
        seconds % 3600 / 60,
        seconds % 60
    )
}

fn report_text(title: &str, report: &AttendanceReport, offset: FixedOffset) -> String {
    let mut lines: Vec<Vec<String>> = vec![
        vec![format!("1. {}", tr("recap.report_summary"))],
        vec![tr("recap.report_title"), title.to_owned()],
        vec![tr("recap.participants"), report.people.len().to_string()],
        vec![
            tr("recap.report_start"),
            time_text(report.started_at, offset),
        ],
        vec![tr("recap.report_end"), time_text(report.ended_at, offset)],
        vec![
            tr("recap.meeting_duration"),
            duration_text(report.meeting_seconds()),
        ],
        vec![
            tr("recap.average_attendance"),
            duration_text(report.average_seconds()),
        ],
        Vec::new(),
        vec![format!("2. {}", tr("recap.participants"))],
        vec![
            tr("recap.name"),
            tr("recap.first_join"),
            tr("recap.last_leave"),
            tr("recap.report_in_meeting"),
            tr("recap.report_email"),
            tr("recap.role"),
        ],
    ];
    lines.extend(report.people.iter().map(|person| {
        vec![
            person.name.clone(),
            time_text(person.joined_at, offset),
            time_text(person.left_at, offset),
            duration_text(person.duration_seconds),
            person.email.clone(),
            role_label(&person.role),
        ]
    }));
    lines.extend([
        Vec::new(),
        vec![format!("3. {}", tr("recap.report_activities"))],
        vec![
            tr("recap.name"),
            tr("recap.report_join"),
            tr("recap.report_leave"),
            tr("recap.duration"),
            tr("recap.report_email"),
            tr("recap.role"),
        ],
    ]);
    for person in &report.people {
        lines.extend(person.visits.iter().map(|visit| {
            vec![
                person.name.clone(),
                time_text(visit.joined_at, offset),
                time_text(visit.left_at, offset),
                duration_text(visit.duration_seconds),
                person.email.clone(),
                role_label(&person.role),
            ]
        }));
    }
    lines
        .iter()
        .map(|cells| {
            let cells: Vec<String> = cells.iter().map(|cell| safe_cell(cell)).collect();
            cells.join("\t") + "\r\n"
        })
        .collect()
}

/// Local time of the day the meeting was held: clocks may have changed since.
pub fn meeting_offset(report: &AttendanceReport) -> FixedOffset {
    let held_at = report.started_at.unwrap_or_else(Utc::now);
    held_at.with_timezone(&Local).offset().fix()
}

pub fn attendance_file(title: &str, report: &AttendanceReport) -> Vec<u8> {
    std::iter::once(0xFEFF)
        .chain(report_text(title, report, meeting_offset(report)).encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(test)]
mod tests {
    use chatsvc::{AttendanceRecord, AttendanceReport, AttendanceVisit};
    use chrono::{DateTime, FixedOffset, Utc};

    use super::{attendance_file, report_text};

    fn report() -> AttendanceReport {
        let at = |text: &str| Some(text.parse::<DateTime<Utc>>().unwrap());
        let visit = |joined, left, duration_seconds| AttendanceVisit {
            joined_at: at(joined),
            left_at: at(left),
            duration_seconds,
        };
        AttendanceReport {
            started_at: at("2026-03-02T10:00:00Z"),
            ended_at: at("2026-03-02T11:01:05Z"),
            people: vec![AttendanceRecord {
                name: "=HYPERLINK(\"x\")".to_owned(),
                email: "guest@example.com".to_owned(),
                role: "Attendee".to_owned(),
                joined_at: at("2026-03-02T10:00:00Z"),
                left_at: at("2026-03-02T10:30:00Z"),
                duration_seconds: 1500,
                visits: vec![
                    visit("2026-03-02T10:00:00Z", "2026-03-02T10:05:00Z", 300),
                    visit("2026-03-02T10:10:00Z", "2026-03-02T10:30:00Z", 1200),
                ],
            }],
        }
    }

    #[test]
    fn the_report_has_the_three_parts_of_teams() {
        let offset = FixedOffset::east_opt(3600).unwrap();
        let text = report_text("Sprint review", &report(), offset);
        let lines: Vec<&str> = text.split("\r\n").collect();
        assert_eq!(lines[0], "1. Summary");
        assert_eq!(lines[1], "Meeting title\tSprint review");
        assert_eq!(lines[3], "Start time\t2026-03-02 11:00:00");
        assert_eq!(lines[5], "Meeting duration\t1:01:05");
        assert_eq!(lines[8], "2. Participants");
        assert_eq!(
            lines[10],
            "'=HYPERLINK( x )\t2026-03-02 11:00:00\t2026-03-02 11:30:00\t0:25:00\tguest@example.com\tAttendee"
        );
        assert_eq!(lines[12], "3. In-Meeting Activities");
        assert!(lines[14].contains("\t0:05:00\t") && lines[15].contains("\t0:20:00\t"));
    }

    #[test]
    fn the_file_starts_with_the_mark_of_utf_16() {
        let bytes = attendance_file("Jour fixe", &report());
        assert_eq!(bytes[..4], [0xFF, 0xFE, b'1', 0]);
    }
}
