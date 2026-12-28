//! The Scheduler of a new meeting: who is busy when, and the times that suit everybody.

use chatsvc::BusyTime;
use chrono::{DateTime, Duration, Utc};
use futures_util::future::join_all;
use tokio::sync::oneshot;

use super::rooms::SCHEDULE_CHUNK;
use super::schedule::Invitee;
use crate::app_state::AppState;
use crate::runtime;

const SUGGESTION_STEP_MINUTES: i64 = 30;
/// The status of somebody who works, only somewhere else.
const WORKING_ELSEWHERE: &str = "workingelsewhere";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaneKind {
    Required,
    Optional,
    Room,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneOwner {
    pub kind: LaneKind,
    pub invitee: Invitee,
}

/// One person or room and the entries of the days that were asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lane {
    pub owner: LaneOwner,
    /// `None` when the calendar cannot be read, as for people outside the organization.
    pub busy: Option<Vec<BusyTime>>,
}

pub fn blocks(entry: &BusyTime) -> bool {
    !entry.status.eq_ignore_ascii_case(WORKING_ELSEWHERE)
}

impl Lane {
    /// `None` when nobody knows.
    pub fn is_free(&self, start: DateTime<Utc>, end: DateTime<Utc>) -> Option<bool> {
        let busy = self.busy.as_ref()?;
        Some(
            !busy
                .iter()
                .filter(|entry| blocks(entry))
                .any(|entry| entry.start < end && entry.end > start),
        )
    }
}

/// The times of everybody together, for the row on top. Optional people do not count.
pub fn everybody(lanes: &[Lane]) -> Vec<BusyTime> {
    let mut entries: Vec<BusyTime> = lanes
        .iter()
        .filter(|lane| lane.owner.kind != LaneKind::Optional)
        .flat_map(|lane| lane.busy.iter().flatten())
        .filter(|entry| blocks(entry))
        .cloned()
        .collect();
    entries.sort_by_key(|entry| entry.start);
    let mut joined: Vec<BusyTime> = Vec::new();
    for entry in entries {
        match joined.last_mut() {
            Some(last) if entry.start <= last.end => last.end = last.end.max(entry.end),
            _ => joined.push(BusyTime {
                status: "busy".to_owned(),
                ..entry
            }),
        }
    }
    joined
}

/// Starts between `from` and `until` where nobody required and no room is busy. A meeting has to
/// end by `until`.
pub fn suggestions(
    lanes: &[Lane],
    from: DateTime<Utc>,
    until: DateTime<Utc>,
    length: Duration,
) -> Vec<DateTime<Utc>> {
    let mut found = Vec::new();
    let mut start = from;
    while start + length <= until {
        let suits = lanes
            .iter()
            .filter(|lane| lane.owner.kind != LaneKind::Optional)
            .all(|lane| lane.is_free(start, start + length) != Some(false));
        if suits {
            found.push(start);
        }
        start += Duration::minutes(SUGGESTION_STEP_MINUTES);
    }
    found
}

impl AppState {
    /// What these people and rooms have between `start` and `end`. A calendar that cannot be read has no entries.
    pub fn day_lanes(
        &self,
        owners: Vec<LaneOwner>,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> oneshot::Receiver<Vec<Lane>> {
        let (sender, receiver) = oneshot::channel();
        if self.mode.demo {
            let _ = sender.send(crate::demo::day_lanes(owners, start));
            return receiver;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            return receiver;
        };
        runtime::spawn(async move {
            let addresses =
                join_all(owners.iter().map(|owner| launcher.mail_of(&owner.invitee))).await;
            let asked: Vec<String> = addresses.iter().flatten().cloned().collect();
            let answers = join_all(
                asked
                    .chunks(SCHEDULE_CHUNK)
                    .map(|chunk| launcher.schedules(chunk, start, end)),
            )
            .await;
            let schedules: Vec<chatsvc::PersonSchedule> = answers
                .into_iter()
                .filter_map(|answer| {
                    answer
                        .inspect_err(|_| {
                            crate::diagnostics::record("scheduler: availability request failed")
                        })
                        .ok()
                })
                .flatten()
                .collect();
            let lanes = owners
                .into_iter()
                .zip(addresses)
                .map(|(owner, address)| {
                    let schedule = address.and_then(|address| {
                        schedules
                            .iter()
                            .find(|schedule| schedule.email.eq_ignore_ascii_case(&address))
                    });
                    Lane {
                        owner,
                        busy: schedule
                            .filter(|schedule| schedule.error.is_none())
                            .map(|schedule| schedule.busy.clone()),
                    }
                })
                .collect();
            let _ = sender.send(lanes);
        });
        receiver
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone as _;

    use super::*;

    fn at(hour: u32, minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 28, hour, minute, 0).unwrap()
    }

    fn lane(kind: LaneKind, busy: Option<&[(u32, u32, &str)]>) -> Lane {
        Lane {
            owner: LaneOwner {
                kind,
                invitee: Invitee {
                    user_id: "id".into(),
                    name: "Name".into(),
                    mail: None,
                },
            },
            busy: busy.map(|entries| {
                entries
                    .iter()
                    .map(|(start, end, status)| BusyTime {
                        start: at(*start, 0),
                        end: at(*end, 0),
                        status: (*status).into(),
                    })
                    .collect()
            }),
        }
    }

    #[test]
    fn suggested_times_suit_everybody_required_and_the_rooms() {
        let lanes = [
            lane(LaneKind::Required, Some(&[(9, 10, "busy")])),
            lane(LaneKind::Required, None),
            lane(LaneKind::Optional, Some(&[(10, 12, "busy")])),
            lane(
                LaneKind::Room,
                Some(&[(11, 12, "tentative"), (8, 9, "workingElsewhere")]),
            ),
        ];
        let found = suggestions(&lanes, at(8, 0), at(12, 0), Duration::hours(1));
        assert_eq!(found, [at(8, 0), at(10, 0)]);
        assert!(suggestions(&lanes, at(9, 0), at(10, 0), Duration::hours(1)).is_empty());
    }

    #[test]
    fn a_calendar_nobody_can_read_is_unknown_and_not_free() {
        assert_eq!(
            lane(LaneKind::Required, None).is_free(at(9, 0), at(10, 0)),
            None
        );
        let known = lane(LaneKind::Required, Some(&[(9, 10, "oof")]));
        assert_eq!(known.is_free(at(9, 30), at(10, 0)), Some(false));
        assert_eq!(known.is_free(at(10, 0), at(11, 0)), Some(true));
    }

    #[test]
    fn the_row_of_everybody_joins_what_overlaps() {
        let lanes = [
            lane(
                LaneKind::Required,
                Some(&[(9, 11, "busy"), (14, 15, "oof")]),
            ),
            lane(LaneKind::Room, Some(&[(10, 12, "busy")])),
            lane(LaneKind::Optional, Some(&[(16, 17, "busy")])),
        ];
        let times: Vec<_> = everybody(&lanes)
            .into_iter()
            .map(|entry| (entry.start, entry.end))
            .collect();
        assert_eq!(times, [(at(9, 0), at(12, 0)), (at(14, 0), at(15, 0))]);
    }
}
