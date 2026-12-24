use super::*;

/// The time process starts are counted from here, so that they have a minute before them.
const BASE: u64 = 1_000 * SECOND;

/// The id of the app itself in a [`Fake`], which no other process of one has.
const APP: u32 = 9_000;

/// A system made up of processes `(id, parent, second of its start)`. Nothing real is looked at
/// or ended.
#[derive(Clone, Default)]
struct Fake {
    runs: Vec<Seen>,
    /// The ids of those that cannot be ended.
    stay: Vec<u32>,
    /// The ids of those whose command line names the session, and of those that hide theirs.
    named: Vec<u32>,
    hidden: Vec<u32>,
    /// The second Windows started at.
    started: u64,
    /// What starts when the process with the id ends.
    then: Vec<(u32, Seen)>,
    looks_fail: bool,
    ended: Vec<u32>,
    waits: u32,
    /// The ids of those that exit on their own once the process with the other id ends.
    follow: Vec<(u32, u32)>,
    /// What the app remembers of the stops of this system, and what it saved of the last one.
    stops: Arc<Stops>,
    left: LeftRunning,
    /// The looks that fail, by their number from 1.
    failing: Vec<u32>,
    looks: u32,
    /// Hears of the first wait, which then takes a moment.
    at_wait: Option<std::sync::mpsc::Sender<()>>,
    /// There is time for one pass only.
    last_pass: bool,
    exits_after_look: Vec<u32>,
    /// What starts right after the first look.
    starts_after_look: Vec<Seen>,
}

fn seen((id, parent, second): (u32, u32, u64)) -> Seen {
    Seen {
        id,
        parent,
        start: BASE + second * SECOND,
    }
}

impl Fake {
    fn of(processes: &[(u32, u32, u64)]) -> Self {
        Self {
            runs: processes.iter().copied().map(seen).collect(),
            ..Self::default()
        }
    }

    fn ids(&self) -> Vec<u32> {
        self.runs.iter().map(|process| process.id).collect()
    }
}

impl System for Fake {
    type Held = Seen;

    fn app_id(&self) -> u32 {
        APP
    }

    fn look(&mut self) -> Option<Vec<Seen>> {
        let seen = self.runs.clone();
        let exits = &self.exits_after_look;
        self.runs.retain(|process| !exits.contains(&process.id));
        self.runs.append(&mut self.starts_after_look);
        self.looks += 1;
        (!self.looks_fail && !self.failing.contains(&self.looks)).then_some(seen)
    }

    fn started(&mut self) -> u64 {
        BASE + self.started * SECOND
    }

    fn now(&mut self) -> u64 {
        BASE + 5_000 * SECOND
    }

    fn hold(&mut self, process: &Seen) -> Option<Seen> {
        self.runs.contains(process).then_some(*process)
    }

    fn names(&mut self, process: &Seen, session_id: &str) -> Option<bool> {
        assert_eq!(session_id, "sess-1");
        (!self.hidden.contains(&process.id)).then(|| self.named.contains(&process.id))
    }

    fn end(&mut self, process: &Seen) -> bool {
        if self.stay.contains(&process.id) {
            return false;
        }
        if self.runs.contains(process) {
            self.ended.push(process.id);
            self.runs.retain(|other| other != process);
            let follow = &self.follow;
            self.runs
                .retain(|other| !follow.contains(&(process.id, other.id)));
            for (id, starts) in &self.then {
                if *id == process.id {
                    self.runs.push(*starts);
                }
            }
        }
        true
    }

    fn wait(&mut self) -> bool {
        self.waits += 1;
        if let Some(waits) = self.at_wait.take() {
            waits.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(300));
        }
        !self.last_pass && self.waits < 5
    }
}

/// The stop of the saved process 100, which started at second 100. What it leaves is known to the
/// next one, as in the app, also when the app was started again since the last one.
fn stop(mark: &SavedMark, since: u64, fake: &mut Fake) -> bool {
    let saved = SavedProcess {
        process_id: 100,
        mark: mark.clone(),
        since,
        launched: 0,
    };
    fake.waits = 0;
    let mut restarted = fake.clone();
    let json = serde_json::to_string(&fake.left).unwrap();
    let left = serde_json::from_str(&json).unwrap();
    let after_restart = Stops::default().end(&saved, &left, &mut restarted);

    // Only what the app remembers.
    let stops = fake.stops.clone();
    let result = stops.end(&saved, &LeftRunning::default(), fake);
    assert_eq!(after_restart, result, "after a restart of the app");
    assert_eq!(
        (&restarted.runs, &restarted.ended),
        (&fake.runs, &fake.ended)
    );
    fake.left = result.clone().err().unwrap_or_default();
    result.is_ok()
}

fn by_start() -> SavedMark {
    SavedMark::Start(BASE + 100 * SECOND)
}

fn by_session() -> SavedMark {
    SavedMark::SessionId("sess-1".to_owned())
}

#[test]
fn a_windows_stop_ends_only_what_the_saved_process_started() {
    // 100 with a child and a grandchild. 400 is a child of an earlier process with the id 100,
    // 500 another program.
    let tree = &[
        (100, 4, 100),
        (200, 100, 200),
        (300, 200, 300),
        (400, 100, 50),
        (500, 4, 10),
    ][..];
    let gone_with_child = &[(200, 100, 200), (500, 4, 10)][..];
    // The id is another process's now. 300 is its child, 200 is from before it.
    let id_taken = &[(100, 4, 400), (200, 100, 200), (300, 100, 500)][..];
    let id_taken_by_parent = &[(100, 4, 400), (300, 100, 500)][..];
    let only_older = &[(400, 100, 50)][..];
    let nothing = &[(500, 4, 10)][..];
    // 300 is older than its parent 200: the child of an earlier process with that id.
    let older_than_parent = &[(100, 4, 100), (200, 100, 200), (300, 200, 150)][..];
    // The parent of 100 is gone, and its child got that id.
    let id_of_its_parent = &[(100, 200, 100), (200, 100, 200)][..];
    // The app itself, started by the agent, with a child of its own.
    let with_app = &[(100, 4, 100), (APP, 100, 200), (300, APP, 300)][..];
    let app_left = &[(APP, 100, 200)][..];
    let unknown = || SavedMark::Unknown;
    type Case<'a> = (&'a [(u32, u32, u64)], SavedMark, bool, &'a [u32]);
    let cases: &[Case] = &[
        (tree, by_start(), true, &[300, 200, 100]),
        (tree, by_session(), true, &[300, 200, 100]),
        (tree, unknown(), false, &[]),
        // Gone: its child may be another program's, which had the id since.
        (gone_with_child, by_start(), false, &[]),
        (gone_with_child, by_session(), false, &[]),
        (gone_with_child, unknown(), false, &[]),
        (id_taken, by_start(), false, &[]),
        (id_taken_by_parent, by_start(), true, &[]),
        (id_taken_by_parent, unknown(), false, &[]),
        (only_older, by_start(), true, &[]),
        // Without a time to compare with, an older child cannot be told from one of its own.
        (only_older, by_session(), false, &[]),
        (nothing, by_start(), true, &[]),
        (nothing, by_session(), true, &[]),
        (nothing, unknown(), true, &[]),
        (older_than_parent, by_start(), true, &[200, 100]),
        (id_of_its_parent, by_start(), true, &[200, 100]),
        (with_app, by_start(), true, &[100]),
        (app_left, by_start(), true, &[]),
    ];
    for (processes, mark, stopped, ended) in cases {
        let mut fake = Fake::of(processes);
        // The process with the id names the session, unless it is another one now.
        if processes.contains(&(100, 4, 100)) {
            fake.named.push(100);
        }
        assert_eq!(
            (stop(mark, 0, &mut fake), fake.ended.as_slice()),
            (*stopped, *ended),
            "{mark:?} among {processes:?}"
        );
    }
}

#[test]
fn a_windows_stop_without_a_saved_start_goes_by_the_time_of_the_run() {
    let since = BASE + 100 * SECOND;
    for mark in [by_session(), SavedMark::Unknown] {
        // More than a minute older than the run: from an earlier process with the id.
        let mut fake = Fake::of(&[(400, 100, 30)]);
        assert!(stop(&mark, since, &mut fake), "{mark:?}");
        // Within the minute the clock may have been set back, or since.
        for second in [60, 200] {
            let mut fake = Fake::of(&[(200, 100, second)]);
            assert!(!stop(&mark, since, &mut fake), "{mark:?} at {second}");
            assert!(fake.ended.is_empty());
        }
    }
    // A command line that cannot be read may be the saved one's, unless that is too old.
    for (second, stopped) in [(100, false), (30, true)] {
        let mut fake = Fake::of(&[(100, 4, second)]);
        fake.hidden.push(100);
        assert_eq!(stop(&by_session(), since, &mut fake), stopped);
        assert!(fake.ended.is_empty());
    }
}

/// The user's Retry runs the same stop again: it must not take for gone what the first one could
/// not end.
#[test]
fn a_windows_stop_tried_again_still_finds_what_could_not_be_ended() {
    let mut fake = Fake::of(&[
        (100, 4, 100),
        (200, 100, 200),
        (300, 200, 300),
        (400, 100, 400),
    ]);
    fake.stay.push(300);
    assert!(!stop(&by_start(), 0, &mut fake));
    assert_eq!(fake.ended, [400], "what leads to 300 is kept");
    assert!(!stop(&by_start(), 0, &mut fake));
    assert_eq!(fake.ids(), [100, 200, 300]);
    // It ends in the end, and so does the rest.
    fake.stay.clear();
    assert!(stop(&by_start(), 0, &mut fake));
    assert!(fake.runs.is_empty());
}

/// What a failed stop saw running is found again also when its parent is gone by then.
#[test]
fn a_windows_stop_tried_again_finds_what_lost_its_parent() {
    // 200 exits on its own as its other child 400 ends, and 300 cannot be ended.
    let mut fake = Fake::of(&[
        (100, 4, 100),
        (200, 100, 200),
        (300, 200, 300),
        (400, 200, 400),
    ]);
    fake.stay.push(300);
    fake.follow.push((400, 200));
    for _ in 0..3 {
        assert!(!stop(&by_start(), 0, &mut fake));
        assert_eq!(fake.ids(), [300]);
    }
    fake.stay.clear();
    assert!(stop(&by_start(), 0, &mut fake));
    assert!(fake.runs.is_empty());

    // 200 starts 700 as its child ends, at the end of the time of the stop.
    let mut fake = Fake::of(&[(100, 4, 100), (200, 100, 200), (300, 200, 300)]);
    fake.then = vec![(300, seen((700, 200, 900)))];
    fake.last_pass = true;
    assert!(!stop(&by_start(), 0, &mut fake));
    assert_eq!(fake.ids(), [700]);
    // A look that fails forgets nothing.
    fake.looks_fail = true;
    assert!(!stop(&by_start(), 0, &mut fake));
    fake.looks_fail = false;
    assert!(stop(&by_start(), 0, &mut fake));
    assert_eq!(fake.ended, [300, 200, 100, 700]);
}

/// After a stop whose looks fail once it has ended all it saw, something may run that started in
/// that moment. It is not ended, as its parent is gone, but it holds the next stop.
#[test]
fn a_windows_stop_that_cannot_look_again_holds_the_next_one() {
    let mut fake = Fake::of(&[(100, 4, 100), (200, 100, 200), (300, 200, 300)]);
    fake.then = vec![(300, seen((700, 200, 900)))];
    // The first look sees the tree. All others of this stop fail.
    fake.failing = (2..20).collect();
    assert!(!stop(&by_start(), 0, &mut fake));
    assert_eq!(fake.ended, [300, 200, 100]);
    fake.looks = 20;
    assert!(!stop(&by_start(), 0, &mut fake));
    assert_eq!(fake.ids(), [700]);
    // Nor does a look that fails before anything is done make it forget.
    fake.looks_fail = true;
    assert!(!stop(&by_start(), 0, &mut fake));
    fake.looks_fail = false;
    assert!(!stop(&by_start(), 0, &mut fake));
    fake.runs.clear();
    assert!(stop(&by_start(), 0, &mut fake));
}

#[test]
fn a_windows_stop_looks_again_when_one_look_fails() {
    let mut fake = Fake::of(&[(100, 4, 100), (200, 100, 200)]);
    fake.failing = vec![1, 3, 5];
    assert!(stop(&by_start(), 0, &mut fake));
    assert_eq!(fake.ended, [200, 100]);
}

/// 200 starts 700 and exits between two stops, and the second one is held by 300 only.
#[test]
fn a_windows_stop_that_runs_out_of_time_remembers_those_that_were_gone() {
    let mut fake = Fake::of(&[(100, 4, 100), (200, 100, 200), (300, 100, 300)]);
    fake.stay = vec![200, 300];
    assert!(!stop(&by_start(), 0, &mut fake));
    fake.runs = [(300, 100, 300), (700, 200, 900)].map(seen).to_vec();
    assert!(!stop(&by_start(), 0, &mut fake));
    fake.stay.clear();
    assert!(!stop(&by_start(), 0, &mut fake));
    assert_eq!(fake.ids(), [700], "its parent is gone, so it is not ended");
    fake.runs.clear();
    assert!(stop(&by_start(), 0, &mut fake));
}

/// A command line that cannot be read any more does not make a stop forget what it saw.
#[test]
fn a_windows_stop_that_cannot_tell_the_process_keeps_what_it_knows() {
    let mut fake = Fake::of(&[(100, 4, 100), (200, 100, 200), (300, 200, 300)]);
    fake.named.push(100);
    fake.stay.push(300);
    assert!(!stop(&by_session(), 0, &mut fake));
    fake.runs.retain(|process| process.id != 200);
    fake.hidden.push(100);
    assert!(!stop(&by_session(), 0, &mut fake));
    fake.runs.retain(|process| process.id == 300);
    assert!(!stop(&by_session(), 0, &mut fake));
    fake.stay.clear();
    assert!(stop(&by_session(), 0, &mut fake));
    assert!(fake.runs.is_empty());
}

/// The user's Retry while the first stop still tries: it waits for it, and knows what it left.
#[test]
fn a_windows_stop_during_another_one_waits_for_it() {
    let mut fake = Fake::of(&[
        (100, 4, 100),
        (200, 100, 200),
        (300, 200, 300),
        (400, 200, 400),
    ]);
    fake.stay.push(300);
    fake.follow.push((400, 200));
    let (waits, waiting) = std::sync::mpsc::channel();
    fake.at_wait = Some(waits);
    // 100 is gone for the second one, and nothing shows by itself that 300 is of it.
    let mut later = Fake::of(&[(300, 200, 300)]);
    later.stay.push(300);
    let stops = fake.stops.clone();
    let end = |stops: &Stops, fake: &mut Fake| {
        let saved = SavedProcess {
            process_id: 100,
            mark: by_start(),
            since: 0,
            launched: 0,
        };
        stops.end(&saved, &LeftRunning::default(), fake)
    };
    let first = std::thread::spawn(move || end(&fake.stops.clone(), &mut fake));
    waiting.recv().unwrap();
    assert!(end(&stops, &mut later).is_err());
    assert!(first.join().unwrap().is_err());
}

/// A process that exits before it can be held may have lent its id to another program, whose child
/// this could be. It is not ended, but holds the stop.
#[test]
fn a_windows_stop_ends_no_child_of_a_process_it_could_not_hold() {
    let mut fake = Fake::of(&[(100, 4, 100)]);
    fake.exits_after_look.push(100);
    fake.starts_after_look = [(200, 100, 200), (300, 100, 300)].map(seen).to_vec();
    for _ in 0..2 {
        assert!(!stop(&by_start(), 0, &mut fake));
        assert_eq!(fake.ids(), [200, 300]);
    }
    fake.runs.clear();
    assert!(stop(&by_start(), 0, &mut fake));
    assert!(fake.ended.is_empty());
}

/// The look that finds the saved process also shows what it started. That is ended, whoever of
/// them exits before the next look.
#[test]
fn a_windows_stop_ends_what_its_first_look_showed() {
    let tree = [(100, 4, 100), (200, 100, 200), (300, 200, 300)];
    for exits in [&[100][..], &[200], &[100, 200]] {
        for mark in [by_start(), by_session()] {
            let mut fake = Fake::of(&tree);
            fake.named.push(100);
            fake.exits_after_look = exits.to_vec();
            assert!(stop(&mark, 0, &mut fake), "{exits:?}");
            assert!(fake.runs.is_empty(), "{exits:?}");
            assert!(fake.ended.contains(&300), "{exits:?}");
        }
    }
}

#[test]
fn a_windows_stop_ends_what_starts_while_it_runs() {
    let mut fake = Fake::of(&[(100, 4, 100), (200, 100, 200), (300, 200, 300)]);
    // 200 starts 700 as its child ends. Another program gets the id of 200 and starts 800.
    fake.then = vec![
        (300, seen((700, 200, 900))),
        (200, seen((200, 4, 950))),
        (200, seen((800, 200, 960))),
    ];
    assert!(stop(&by_start(), 0, &mut fake));
    assert_eq!(fake.ended, [300, 200, 100, 700]);
    assert_eq!(fake.ids(), [200, 800]);
}

#[test]
fn nothing_of_a_saved_process_is_left_once_windows_started_again() {
    // 200 is another program's: the saved process ran before Windows started at 900.
    let after = &[(4, 0, 900), (200, 100, 910)][..];
    let cases = [
        (after, 900, by_start(), true),
        // Without its start nothing shows when it ran.
        (after, 900, by_session(), false),
        (after, 900, SavedMark::Unknown, false),
        // Within the minute that the clock may have been set back.
        (&[(4, 0, 150), (200, 100, 910)], 150, by_start(), false),
        // Set forward: Windows started at 90 by the clock of then.
        (&[(4, 0, 90), (200, 100, 910)], 900, by_start(), false),
        // Set back: by the clock of now, Windows started at 90.
        (after, 90, by_start(), false),
    ];
    for (processes, started, mark, stopped) in cases {
        let mut fake = Fake::of(processes);
        fake.started = started;
        assert_eq!(
            stop(&mark, 0, &mut fake),
            stopped,
            "{mark:?} among {processes:?}, started at {started}"
        );
        assert!(fake.ended.is_empty());
    }
}

/// What an earlier stop left, when Windows may have started again since: its ids say nothing then.
/// Without that, a stop that did not see what it left is never confirmed.
#[test]
fn a_windows_stop_goes_by_what_was_left_until_windows_started_again() {
    let saw = |process| LeftRunning {
        seen: vec![seen(process)],
        unseen_since: None,
        not_looked_since: None,
    };
    let unseen = || LeftRunning {
        seen: Vec::new(),
        unseen_since: Some(BASE + 500 * SECOND),
        not_looked_since: None,
    };
    type Case<'a> = (&'a [(u32, u32, u64)], u64, LeftRunning, bool, &'a [u32]);
    let cases: &[Case] = &[
        // 300 lost its parent.
        (&[(300, 200, 300)], 0, saw((300, 200, 300)), true, &[300]),
        // 700 may be of 300, or of another program that had its id.
        (&[(700, 300, 600)], 0, saw((300, 200, 300)), false, &[]),
        (&[(700, 300, 910)], 900, saw((300, 200, 300)), true, &[]),
        // The agent started this app.
        (&[(APP, 200, 300)], 0, saw((APP, 200, 300)), true, &[]),
        (
            &[(100, 4, 100), (200, 100, 200)],
            0,
            unseen(),
            false,
            &[200, 100],
        ),
        (&[(300, 200, 300)], 0, unseen(), false, &[]),
        // Within the minute that the clock may have been set back.
        (&[(4, 0, 550)], 550, unseen(), false, &[]),
        (&[(4, 0, 900), (700, 300, 910)], 900, unseen(), true, &[]),
    ];
    for (processes, started, left, stopped, ended) in cases {
        for mark in [by_start(), by_session(), SavedMark::Unknown] {
            let mut fake = Fake::of(processes);
            fake.started = *started;
            fake.named.push(100);
            let saved = SavedProcess {
                process_id: 100,
                mark: mark.clone(),
                since: BASE + 100 * SECOND,
                launched: 0,
            };
            let result = Stops::default().end(&saved, left, &mut fake);
            // One that cannot be told is not ended.
            let ended = match mark {
                SavedMark::Unknown if processes[0].0 == 100 => &[],
                _ => *ended,
            };
            assert_eq!(
                (result.is_ok(), fake.ended.as_slice()),
                (*stopped, ended),
                "{mark:?} among {processes:?} after {left:?}"
            );
            if left.unseen_since.is_some() && !stopped {
                assert_eq!(result.unwrap_err().unseen_since, left.unseen_since);
            }
        }
    }
}

/// The launcher 100 and its child 200 exit after a stop that could not look, and 300 goes on.
#[test]
fn a_windows_stop_that_could_not_look_holds_the_next_one_once_the_process_is_gone() {
    let tree = [(100, 4, 100), (200, 100, 200), (300, 200, 300)];
    for (still_there, again) in [(false, false), (false, true), (true, false)] {
        let mut fake = Fake::of(&tree);
        fake.looks_fail = true;
        assert!(!stop(&by_start(), 0, &mut fake));
        fake.looks_fail = false;
        if !still_there {
            fake.runs.drain(..2);
        }
        assert_eq!(stop(&by_start(), 0, &mut fake), still_there);
        // Found, all of the tree is ended. Not found, 300 may be anyone's.
        assert_eq!(fake.ids(), if still_there { vec![] } else { vec![300] });
        if again {
            fake.runs.clear();
            assert!(!stop(&by_start(), 0, &mut fake));
            // Only a start of Windows since then tells that nothing is left.
            fake.started = 6_000;
            assert!(stop(&by_start(), 0, &mut fake));
        }
    }
}

/// The same when the first stop could not tell whether 100 is the saved process.
#[test]
fn a_windows_stop_that_could_not_tell_the_process_holds_the_next_one_once_it_is_gone() {
    for mark in [by_session(), SavedMark::Unknown] {
        let mut fake = Fake::of(&[(100, 4, 100), (200, 100, 200), (300, 200, 300)]);
        fake.hidden.push(100);
        assert!(!stop(&mark, 0, &mut fake), "{mark:?}");
        fake.runs.drain(..2);
        assert!(!stop(&mark, 0, &mut fake), "{mark:?}");
        assert_eq!(fake.ids(), [300], "it may be anyone's");
        fake.runs.clear();
        assert!(!stop(&mark, 0, &mut fake), "{mark:?}");
        fake.started = 6_000;
        // Another process that cannot be told has the id by then.
        fake.runs = [(4, 0, 6_000), (100, 4, 6_010), (200, 100, 6_020)]
            .map(seen)
            .to_vec();
        assert!(stop(&mark, 0, &mut fake), "{mark:?}");
        assert!(fake.ended.is_empty());
    }
    // Recognized later, all of the tree is ended.
    let mut fake = Fake::of(&[(100, 4, 100), (200, 100, 200), (300, 200, 300)]);
    fake.hidden.push(100);
    assert!(!stop(&by_session(), 0, &mut fake));
    fake.hidden.clear();
    fake.named.push(100);
    assert!(stop(&by_session(), 0, &mut fake));
    assert!(fake.runs.is_empty());
}

/// The first stop after a restart of Windows, when another program has the id 100 by then.
#[test]
fn a_windows_stop_of_what_was_launched_before_windows_started_again_is_confirmed() {
    for mark in [by_start(), by_session(), SavedMark::Unknown] {
        for (launched, confirmed) in [(100, true), (920, false), (0, false)] {
            let mut fake = Fake::of(&[(4, 0, 900), (100, 4, 950), (200, 100, 960)]);
            fake.started = 900;
            fake.hidden.push(100);
            let saved = SavedProcess {
                process_id: 100,
                mark: mark.clone(),
                // A run that was continued since: its process may be of either start of Windows.
                since: BASE + 100 * SECOND,
                launched: match launched {
                    0 => 0,
                    at => BASE + at * SECOND,
                },
            };
            let result = Stops::default().end(&saved, &LeftRunning::default(), &mut fake);
            // The start of the process itself tells as much.
            let by_start = matches!(mark, SavedMark::Start(_));
            assert_eq!(result.is_ok(), confirmed || by_start, "{mark:?} {launched}");
            assert!(fake.ended.is_empty());
        }
    }
}

#[test]
fn a_windows_stop_that_cannot_look_is_not_confirmed() {
    let mut fake = Fake {
        looks_fail: true,
        ..Fake::default()
    };
    for mark in [by_start(), by_session(), SavedMark::Unknown] {
        assert!(!stop(&mark, 0, &mut fake), "{mark:?}");
    }
}

#[cfg(windows)]
mod on_windows {
    use std::process::Stdio;
    use std::time::Duration;

    use tokio::io::AsyncBufReadExt;

    use super::super::system::Windows;
    use super::*;
    use crate::{ProcessMark, kill_process_started_since};

    /// Ends a process when dropped, so that a test that fails leaves nothing running.
    struct EndedOnDrop(Seen);

    impl EndedOnDrop {
        fn runs(&self) -> bool {
            Windows::default().look().unwrap().contains(&self.0)
        }
    }

    impl Drop for EndedOnDrop {
        fn drop(&mut self) {
            let mut system = Windows::default();
            if let Some(held) = system.hold(&self.0) {
                system.end(&held);
            }
        }
    }

    /// A PowerShell that starts another one that starts a `ping` for five minutes, and then runs
    /// `then`. Returns it, its id and start, and the two it started.
    async fn leader(then: &str) -> (tokio::process::Child, u32, String, Vec<EndedOnDrop>) {
        let middle = "Start-Process -WindowStyle Hidden ping -ArgumentList '-n','300','127.0.0.1'; \
            Start-Sleep 300";
        let script = format!(
            "[Console]::Out.WriteLine((Start-Process -WindowStyle Hidden -PassThru powershell \
             -ArgumentList '-NoProfile','-Command',\"{middle}\").Id); {then}"
        );
        let mut leader = tokio::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let process_id = leader.id().unwrap();
        let identity = crate::runner::process_identity(&leader).await.unwrap();
        let mut line = String::new();
        let mut output = tokio::io::BufReader::new(leader.stdout.take().unwrap());
        tokio::time::timeout(Duration::from_secs(60), output.read_line(&mut line))
            .await
            .expect("the leader names what it started")
            .unwrap();
        let middle: u32 = line.trim().parse().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        let started = loop {
            let mut system = Windows::default();
            let all = system.look().unwrap();
            let middle = all.iter().find(|process| process.id == middle);
            // By its command line: `conhost` is a child of the middle one too.
            let ping = middle.and_then(|middle| {
                all.iter().find(|other| {
                    other.parent == middle.id
                        && other.start >= middle.start
                        && system.names(other, "127.0.0.1") == Some(true)
                })
            });
            if let (Some(middle), Some(ping)) = (middle, ping) {
                break vec![EndedOnDrop(*middle), EndedOnDrop(*ping)];
            }
            assert!(std::time::Instant::now() < deadline, "the ping starts");
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        (leader, process_id, identity, started)
    }

    async fn stop(process_id: u32, mark: ProcessMark<'_>) -> bool {
        let stop = kill_process_started_since(process_id, mark, None).unwrap();
        stop.run(Duration::from_secs(30)).await.is_ok()
    }

    /// Nothing is ended once the saved process is gone, as its id may have been another
    /// program's since, and the stop fails while what it started runs.
    #[tokio::test]
    async fn a_child_that_outlives_its_parent_keeps_the_stop_unconfirmed() {
        // The test keeps its handle, so that its id goes to no other process.
        let (mut leader, process_id, identity, started) = leader("exit 0").await;
        tokio::time::timeout(Duration::from_secs(60), leader.wait())
            .await
            .expect("the leader exits")
            .unwrap();
        let marks = [
            ProcessMark::Identity(&identity),
            ProcessMark::SessionId("fake-session-9"),
            ProcessMark::Unknown,
        ];
        for mark in marks {
            assert!(!stop(process_id, mark).await, "{mark:?}");
        }
        // A start in 1601 is before Windows last started: the child cannot be from then.
        assert!(stop(process_id, ProcessMark::Identity("10000000")).await);
        assert!(started.iter().all(EndedOnDrop::runs), "nothing was ended");
        drop(started);
        for mark in marks {
            assert!(stop(process_id, mark).await, "{mark:?} sees them ended");
        }
    }

    #[tokio::test]
    async fn a_saved_process_is_ended_with_all_it_started() {
        // Its command line names the session, as an agent's does.
        let (mut leader, process_id, identity, started) =
            leader("$session = 'fake-session-9'; Start-Sleep 300").await;
        assert!(started.iter().all(EndedOnDrop::runs));
        // Another start, or a session it does not name: it is another process.
        let other = (identity.parse::<u64>().unwrap() + 1).to_string();
        assert!(stop(process_id, ProcessMark::Identity(&other)).await);
        assert!(!stop(process_id, ProcessMark::Unknown).await);
        assert!(started.iter().all(EndedOnDrop::runs));
        assert!(leader.try_wait().unwrap().is_none());

        assert!(stop(process_id, ProcessMark::SessionId("fake-session-9")).await);
        assert!(!started.iter().any(EndedOnDrop::runs));
        let status = tokio::time::timeout(Duration::from_secs(10), leader.wait())
            .await
            .expect("the leader is ended")
            .unwrap();
        assert!(!status.success());
        // Gone with all it started: confirmed by its start as well.
        assert!(stop(process_id, ProcessMark::Identity(&identity)).await);
    }

    #[tokio::test]
    async fn a_saved_process_is_known_by_its_start() {
        let (mut leader, process_id, identity, started) = leader("Start-Sleep 300").await;
        assert!(stop(process_id, ProcessMark::Identity(&identity)).await);
        assert!(!started.iter().any(EndedOnDrop::runs));
        assert!(leader.wait().await.is_ok());
    }
}
