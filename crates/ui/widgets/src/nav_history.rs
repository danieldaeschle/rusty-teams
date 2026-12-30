//! The places the main window showed, for the Back and Forward arrows in the title bar.
//! Browser rules: a new place after going back drops the places ahead, the same place twice in a
//! row is one entry, and stepping itself never adds one.

/// At most this many places (issue #391); older places fall off the front.
const LIMIT: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Back,
    Forward,
}

#[derive(Debug, Clone)]
pub struct NavHistory<P> {
    entries: Vec<P>,
    cursor: usize,
}

impl<P> Default for NavHistory<P> {
    fn default() -> Self {
        NavHistory {
            entries: Vec::new(),
            cursor: 0,
        }
    }
}

impl<P: Clone + PartialEq> NavHistory<P> {
    pub fn current(&self) -> Option<&P> {
        self.entries.get(self.cursor)
    }

    pub fn current_entry(&self) -> Option<(usize, &P)> {
        Some((self.cursor, self.current()?))
    }

    pub fn can_go(&self, direction: Direction) -> bool {
        match direction {
            Direction::Back => self.cursor > 0,
            Direction::Forward => self.cursor + 1 < self.entries.len(),
        }
    }

    /// The places in `direction` with their index, the nearest first.
    pub fn places(&self, direction: Direction) -> Vec<(usize, &P)> {
        let entries = self.entries.iter().enumerate();
        match direction {
            Direction::Back => entries.take(self.cursor).rev().collect(),
            Direction::Forward => entries.skip(self.cursor + 1).collect(),
        }
    }

    /// Goes to `place` at `index`, unless the history changed since the index was read.
    pub fn jump(&mut self, index: usize, place: &P) -> bool {
        let there = self.entries.get(index) == Some(place);
        if there {
            self.cursor = index;
        }
        there
    }

    /// The user opened `place`.
    pub fn visit(&mut self, place: P) {
        if self.current() == Some(&place) {
            return;
        }
        self.entries.truncate(self.cursor + 1);
        self.entries.push(place);
        if self.entries.len() > LIMIT {
            self.entries.remove(0);
        }
        self.cursor = self.entries.len() - 1;
    }

    /// Moves one place in `direction`, past places for which `exists` says no. Those are dropped,
    /// so the arrow turns off once nothing is left that way.
    pub fn step(&mut self, direction: Direction, mut exists: impl FnMut(&P) -> bool) -> Option<P> {
        loop {
            let target = match direction {
                Direction::Back => self.cursor.checked_sub(1)?,
                Direction::Forward => {
                    Some(self.cursor + 1).filter(|index| *index < self.entries.len())?
                }
            };
            if exists(&self.entries[target]) {
                self.cursor = target;
                return Some(self.entries[target].clone());
            }
            self.entries.remove(target);
            if direction == Direction::Back {
                self.cursor -= 1;
            }
        }
    }

    /// What the window shows after a step, when part of the place could not come back (a thread
    /// that is gone). A place that now equals its neighbour merges into it.
    pub fn settle(&mut self, place: P) {
        let Some(current) = self.entries.get_mut(self.cursor) else {
            return;
        };
        *current = place;
        if self.cursor + 1 < self.entries.len()
            && self.entries[self.cursor + 1] == self.entries[self.cursor]
        {
            self.entries.remove(self.cursor + 1);
        }
        if self.cursor > 0 && self.entries[self.cursor - 1] == self.entries[self.cursor] {
            self.entries.remove(self.cursor);
            self.cursor -= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visited(places: &[&'static str]) -> NavHistory<&'static str> {
        let mut history = NavHistory::default();
        for place in places {
            history.visit(*place);
        }
        history
    }

    #[test]
    fn back_and_forward_walk_the_visited_places() {
        let mut history = visited(&["a", "b", "c"]);
        assert!(!history.can_go(Direction::Forward));
        assert_eq!(history.step(Direction::Back, |_| true), Some("b"));
        assert_eq!(history.step(Direction::Back, |_| true), Some("a"));
        assert!(!history.can_go(Direction::Back));
        assert_eq!(history.step(Direction::Back, |_| true), None);
        assert_eq!(history.step(Direction::Forward, |_| true), Some("b"));
        assert_eq!(history.current(), Some(&"b"));
    }

    #[test]
    fn a_jump_goes_over_several_places() {
        let mut history = visited(&["a", "b", "c", "d"]);
        assert_eq!(
            history.places(Direction::Back),
            [(2, &"c"), (1, &"b"), (0, &"a")]
        );
        assert!(history.jump(1, &"b"));
        assert_eq!(history.places(Direction::Back), [(0, &"a")]);
        assert_eq!(history.places(Direction::Forward), [(2, &"c"), (3, &"d")]);
        history.visit("e");
        assert!(!history.jump(3, &"d"), "the menu was older than the visit");
        assert_eq!(history.current(), Some(&"e"));
    }

    #[test]
    fn a_new_place_after_going_back_drops_the_places_ahead() {
        let mut history = visited(&["a", "b", "c"]);
        history.step(Direction::Back, |_| true);
        history.visit("d");
        assert!(!history.can_go(Direction::Forward));
        assert_eq!(history.step(Direction::Back, |_| true), Some("b"));
    }

    #[test]
    fn the_same_place_twice_is_one_entry() {
        let mut history = visited(&["a", "a", "b", "b"]);
        assert_eq!(history.step(Direction::Back, |_| true), Some("a"));
        assert!(!history.can_go(Direction::Back));
    }

    #[test]
    fn returning_to_the_current_place_keeps_the_places_ahead() {
        let mut history = visited(&["a", "b"]);
        history.step(Direction::Back, |_| true);
        history.visit("a");
        assert!(history.can_go(Direction::Forward));
    }

    #[test]
    fn old_places_fall_off_after_the_limit() {
        let mut history = NavHistory::default();
        for place in 0..LIMIT + 10 {
            history.visit(place);
        }
        let mut steps = 0;
        while history.step(Direction::Back, |_| true).is_some() {
            steps += 1;
        }
        assert_eq!(steps, LIMIT - 1);
        assert_eq!(history.current(), Some(&10));
    }

    #[test]
    fn places_that_are_gone_are_skipped_and_dropped() {
        let mut history = visited(&["a", "gone", "b", "gone", "c"]);
        assert_eq!(
            history.step(Direction::Back, |place| *place != "gone"),
            Some("b")
        );
        assert_eq!(
            history.step(Direction::Back, |place| *place != "gone"),
            Some("a")
        );
        assert_eq!(history.step(Direction::Forward, |_| true), Some("b"));
        assert_eq!(history.step(Direction::Forward, |_| true), Some("c"));
        let mut history = visited(&["gone", "a"]);
        assert_eq!(
            history.step(Direction::Back, |place| *place != "gone"),
            None
        );
        assert!(!history.can_go(Direction::Back));
        assert_eq!(history.current(), Some(&"a"));
    }

    #[test]
    fn a_settled_place_merges_into_an_equal_neighbour() {
        let mut history = visited(&["channel", "channel+thread", "chat"]);
        history.step(Direction::Back, |_| true);
        history.settle("channel");
        assert_eq!(history.current(), Some(&"channel"));
        assert!(!history.can_go(Direction::Back));
        assert_eq!(history.step(Direction::Forward, |_| true), Some("chat"));
    }
}
