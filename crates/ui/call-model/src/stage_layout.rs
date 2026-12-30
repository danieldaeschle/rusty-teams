use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const GALLERY_MAX: usize = 9;
const GALLERY_MIN: usize = 2;
const GALLERY_TILE_MIN: f32 = 160.;
pub const FILMSTRIP_MAX: usize = 6;
pub const FILMSTRIP_MIN_WIDTH: f32 = 160.;
pub const SWAP_AFTER_SPEAKING: Duration = Duration::from_secs(2);
pub const SWAP_INTERVAL: Duration = Duration::from_secs(5);
pub const SPEAKER_HOLD: Duration = Duration::from_millis(1500);
pub const SPEAKER_SWITCH_AFTER: Duration = Duration::from_millis(800);
pub const RECENT_SPEAKER: Duration = Duration::from_secs(3);
const KEEP_RECENT_ON_TOP: Duration = Duration::from_secs(20);
const TILE_ASPECT: f32 = 16. / 9.;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GalleryGrid {
    pub columns: usize,
    pub tile_width: f32,
    pub tile_height: f32,
}

pub fn gallery_grid(cells: usize, stage_width: f32, stage_height: f32, gap: f32) -> GalleryGrid {
    let cells = cells.max(1);
    let mut best = GalleryGrid {
        columns: 1,
        tile_width: 0.,
        tile_height: 0.,
    };
    for columns in 1..=cells {
        let rows = cells.div_ceil(columns);
        let cell_width = (stage_width - gap * (columns - 1) as f32) / columns as f32;
        let cell_height = (stage_height - gap * (rows - 1) as f32) / rows as f32;
        let tile_width = cell_width.min(cell_height * TILE_ASPECT).max(0.);
        if tile_width > best.tile_width {
            best = GalleryGrid {
                columns,
                tile_width,
                tile_height: tile_width / TILE_ASPECT,
            };
        }
    }
    best
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Overflow {
    pub shown: usize,
    pub hidden: usize,
}

pub fn split_overflow(others: usize, own_cells: usize, capacity: usize) -> Overflow {
    if others + own_cells <= capacity {
        return Overflow {
            shown: others,
            hidden: 0,
        };
    }
    let shown = capacity.saturating_sub(own_cells + 1);
    Overflow {
        shown,
        hidden: others - shown,
    }
}

/// The first gallery page holds the own tile and the speakers; later pages hold the rest, a full grid each, like Teams.
/// `cells`: what one page holds, see [`gallery_cells`].
pub fn first_page_size(others: usize, own_cells: usize, cells: usize) -> usize {
    others.min(cells.saturating_sub(own_cells).max(1))
}

/// How many tiles fit on a page before they get too small to see anybody.
pub fn gallery_cells(width: f32, height: f32, gap: f32) -> usize {
    (GALLERY_MIN + 1..=GALLERY_MAX)
        .rev()
        .find(|cells| gallery_grid(*cells, width, height, gap).tile_width >= GALLERY_TILE_MIN)
        .unwrap_or(GALLERY_MIN)
}

pub fn gallery_pages(others: usize, own_cells: usize, cells: usize) -> usize {
    let rest = others - first_page_size(others, own_cells, cells);
    1 + rest.div_ceil(cells)
}

pub fn gallery_page_range(
    others: usize,
    own_cells: usize,
    cells: usize,
    page: usize,
) -> std::ops::Range<usize> {
    let first = first_page_size(others, own_cells, cells);
    if page == 0 {
        return 0..first;
    }
    let start = (first + (page - 1) * cells).min(others);
    start..(start + cells).min(others)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Filmstrip {
    pub tile_width: f32,
    pub tile_height: f32,
    pub overflow: Overflow,
}

pub fn focus_stage_size(
    stage: (f32, f32),
    padding: f32,
    gap: f32,
    filmstrip_height: Option<f32>,
) -> (f32, f32) {
    let strip = filmstrip_height.map_or(0., |height| height + gap);
    (
        (stage.0 - 2. * padding).max(0.),
        (stage.1 - 2. * padding - strip).max(0.),
    )
}

pub fn contain_size(container: (f32, f32), picture: (f32, f32)) -> (f32, f32) {
    if picture.0 <= 0. || picture.1 <= 0. {
        return (0., 0.);
    }
    let scale = (container.0 / picture.0)
        .min(container.1 / picture.1)
        .max(0.);
    (picture.0 * scale, picture.1 * scale)
}

pub fn filmstrip(
    others: usize,
    own_cells: usize,
    stage_width: f32,
    gap: f32,
    max_tile_width: f32,
) -> Filmstrip {
    let fitting = ((stage_width + gap) / (FILMSTRIP_MIN_WIDTH + gap)) as usize;
    let capacity = FILMSTRIP_MAX.min(fitting.max(1));
    let overflow = split_overflow(others, own_cells, capacity);
    let cells = (overflow.shown + own_cells + usize::from(overflow.hidden > 0)).max(1);
    let tile_width = ((stage_width - gap * (cells - 1) as f32) / cells as f32)
        .clamp(FILMSTRIP_MIN_WIDTH, max_tile_width);
    Filmstrip {
        tile_width,
        tile_height: tile_width / TILE_ASPECT,
        overflow,
    }
}

/// The people beside shared content, and how many columns they need. As in the gallery, a call
/// receives the videos of [`GALLERY_MAX`] others at once.
pub fn side_gallery(
    others: usize,
    own_cells: usize,
    width: f32,
    height: f32,
    gap: f32,
    max_tile_width: f32,
) -> (Filmstrip, usize) {
    let grid = |cells: usize| gallery_grid(cells, width, height, gap);
    let capacity = (1..=(others.min(GALLERY_MAX) + own_cells).max(1))
        .rev()
        .find(|cells| grid(*cells).tile_width >= FILMSTRIP_MIN_WIDTH)
        .unwrap_or(1);
    let overflow = split_overflow(others, own_cells, capacity);
    let grid = grid(overflow.shown + own_cells + usize::from(overflow.hidden > 0));
    let tile_width = grid.tile_width.min(max_tile_width).floor();
    let strip = Filmstrip {
        tile_width,
        tile_height: tile_width / TILE_ASPECT,
        overflow,
    };
    (strip, grid.columns)
}

#[derive(Debug, Clone, Default)]
pub struct VisibleRotation {
    order: Vec<String>,
    speaking_since: HashMap<String, Instant>,
    last_spoke: HashMap<String, Instant>,
    last_swap: Option<Instant>,
}

impl VisibleRotation {
    pub fn order(&self) -> &[String] {
        &self.order
    }

    pub fn last_speaker(&self) -> Option<&str> {
        self.order
            .iter()
            .filter_map(|mri| Some((mri, self.last_spoke.get(mri)?)))
            .max_by_key(|(_, spoke)| **spoke)
            .map(|(mri, _)| mri.as_str())
    }

    pub fn spoke_within(&self, mri: &str, now: Instant, window: Duration) -> bool {
        self.last_spoke
            .get(mri)
            .is_some_and(|spoke| now.saturating_duration_since(*spoke) <= window)
    }

    pub fn steady_speaker(&self, now: Instant, members: &[String]) -> Option<&str> {
        self.speaking_since
            .iter()
            .filter(|(mri, since)| {
                members.contains(mri)
                    && now.saturating_duration_since(**since) >= SPEAKER_SWITCH_AFTER
            })
            .min_by_key(|(_, since)| **since)
            .map(|(mri, _)| mri.as_str())
    }

    pub fn update(
        &mut self,
        now: Instant,
        members: &[String],
        priority: &[String],
        speaking: &[String],
        capacity: usize,
    ) -> bool {
        let before = self.order.clone();
        self.track_speakers(now, speaking);
        self.order.retain(|mri| members.contains(mri));
        let mut arrivals: Vec<(usize, &String)> = members
            .iter()
            .enumerate()
            .filter(|(_, mri)| !self.order.contains(mri))
            .collect();
        arrivals.sort_by_key(|(index, mri)| {
            (
                !priority.contains(mri),
                std::cmp::Reverse(self.last_spoke.get(*mri).copied()),
                *index,
            )
        });
        let (spoken, silent): (Vec<_>, Vec<_>) = arrivals
            .into_iter()
            .map(|(_, mri)| mri.clone())
            .partition(|mri| !priority.contains(mri) && self.last_spoke.contains_key(mri));
        let front = self.front_slot(priority);
        self.order.splice(front..front, spoken);
        self.order.extend(silent);
        if capacity > 0 && capacity < self.order.len() {
            self.pull_in_priority(priority, capacity);
        }
        self.promote_speaker(now, priority, capacity);
        self.order != before
    }

    fn track_speakers(&mut self, now: Instant, speaking: &[String]) {
        self.speaking_since.retain(|mri, _| speaking.contains(mri));
        for mri in speaking {
            self.speaking_since.entry(mri.clone()).or_insert(now);
            self.last_spoke.insert(mri.clone(), now);
        }
    }

    fn pull_in_priority(&mut self, priority: &[String], capacity: usize) {
        for mri in priority {
            // Behind nobody but other priority people, there is no better place.
            let front = self.front_slot(priority);
            if let Some(index) = self.order.iter().position(|other| other == mri)
                && index >= capacity.max(front)
            {
                let pinned = self.order.remove(index);
                self.order.insert(front, pinned);
                self.drop_least_recent(front, priority, capacity);
            }
        }
    }

    fn front_slot(&self, priority: &[String]) -> usize {
        self.order
            .iter()
            .position(|mri| !priority.contains(mri))
            .unwrap_or(self.order.len())
    }

    /// Like Teams, a steady speaker moves up ahead of everyone who spoke less recently, so recent speakers stay on top.
    fn promote_speaker(&mut self, now: Instant, priority: &[String], capacity: usize) {
        let rested = self
            .last_swap
            .is_none_or(|swapped| now.saturating_duration_since(swapped) >= SWAP_INTERVAL);
        if !rested {
            return;
        }
        let front = self.front_slot(priority);
        let mut candidates: Vec<(usize, Instant)> = self
            .order
            .iter()
            .enumerate()
            .skip(front)
            .filter(|(_, mri)| !priority.contains(mri))
            .filter_map(|(index, mri)| Some((index, *self.speaking_since.get(mri)?)))
            .filter(|(_, since)| now.saturating_duration_since(*since) >= SWAP_AFTER_SPEAKING)
            .collect();
        candidates.sort_by_key(|(index, since)| (*since, *index));
        let Some((index, target)) = candidates.into_iter().find_map(|(index, since)| {
            Some((index, self.promotion_target(front, index, since, priority)?))
        }) else {
            return;
        };
        let speaker = self.order.remove(index);
        self.order.insert(target, speaker);
        if capacity > 0 && index >= capacity {
            self.drop_least_recent(target, priority, capacity);
        }
        self.last_swap = Some(now);
    }

    fn promotion_target(
        &self,
        front: usize,
        index: usize,
        since: Instant,
        priority: &[String],
    ) -> Option<usize> {
        self.order[front..index]
            .iter()
            .position(|mri| {
                !priority.contains(mri)
                    && !self.speaking_since.contains_key(mri)
                    && self.last_spoke.get(mri).is_none_or(|spoke| {
                        since.saturating_duration_since(*spoke) >= KEEP_RECENT_ON_TOP
                    })
            })
            .map(|offset| front + offset)
    }

    fn drop_least_recent(&mut self, newcomer: usize, priority: &[String], capacity: usize) {
        let victim = self.order[..=capacity]
            .iter()
            .enumerate()
            .filter(|(position, mri)| *position != newcomer && !priority.contains(mri))
            .min_by_key(|(position, mri)| {
                (
                    self.last_spoke.get(*mri).copied(),
                    std::cmp::Reverse(*position),
                )
            })
            .map(|(position, _)| position);
        if let Some(victim) = victim {
            let dropped = self.order.remove(victim);
            self.order.insert(capacity, dropped);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contain_letterboxes_wide_and_tall_containers() {
        let (wide_width, wide_height) = contain_size((1000., 400.), (640., 360.));
        assert!((wide_width - 711.111).abs() < 0.01);
        assert!((wide_height - 400.).abs() < 0.01);
        assert_eq!(contain_size((400., 1000.), (640., 360.)), (400., 225.));
        assert_eq!(contain_size((640., 360.), (640., 360.)), (640., 360.));
        assert_eq!(contain_size((100., 100.), (0., 0.)), (0., 0.));
    }

    #[test]
    fn focus_stage_takes_the_stage_minus_padding_and_filmstrip() {
        assert_eq!(
            focus_stage_size((1000., 600.), 24., 20., Some(100.)),
            (952., 432.)
        );
        assert_eq!(
            focus_stage_size((1000., 600.), 24., 20., None),
            (952., 552.)
        );
        assert_eq!(focus_stage_size((10., 10.), 24., 20., Some(100.)), (0., 0.));
    }

    fn names(count: usize) -> Vec<String> {
        (0..count).map(|index| format!("p{index}")).collect()
    }

    fn visible(rotation: &VisibleRotation, capacity: usize) -> Vec<String> {
        rotation.order()[..capacity].to_vec()
    }

    fn speak(mris: &[&str]) -> Vec<String> {
        mris.iter().map(|mri| (*mri).to_owned()).collect()
    }

    #[test]
    fn steady_speaker_needs_a_moment_of_speech_and_stays_recent_after() {
        let start = Instant::now();
        let members = names(4);
        let mut rotation = VisibleRotation::default();
        rotation.update(start, &members, &[], &speak(&["p2"]), 4);
        assert_eq!(
            rotation.steady_speaker(start + Duration::from_millis(300), &members),
            None
        );
        rotation.update(
            start + SPEAKER_SWITCH_AFTER,
            &members,
            &[],
            &speak(&["p2"]),
            4,
        );
        assert_eq!(
            rotation.steady_speaker(start + SPEAKER_SWITCH_AFTER, &members),
            Some("p2")
        );
        let silent = start + SPEAKER_SWITCH_AFTER + Duration::from_secs(1);
        rotation.update(silent, &members, &[], &[], 4);
        assert!(rotation.spoke_within("p2", silent, SPEAKER_HOLD));
        assert!(!rotation.spoke_within("p2", silent + RECENT_SPEAKER, RECENT_SPEAKER));
    }

    #[test]
    fn a_single_tile_takes_the_whole_stage() {
        let grid = gallery_grid(1, 1600., 900., 20.);
        assert_eq!(grid.columns, 1);
        assert!((grid.tile_width - 1600.).abs() < 0.01);
    }

    #[test]
    fn two_tiles_sit_side_by_side_on_a_wide_stage() {
        let grid = gallery_grid(2, 1600., 900., 20.);
        assert_eq!(grid.columns, 2);
        assert_eq!(grid.tile_width, 790.);
    }

    #[test]
    fn nine_tiles_make_three_by_three_and_fit_the_stage() {
        let grid = gallery_grid(9, 1600., 900., 20.);
        assert_eq!(grid.columns, 3);
        assert!(grid.tile_width * 3. + 40. <= 1600.);
        assert!(grid.tile_height * 3. + 40. <= 900.);
    }

    #[test]
    fn a_tall_stage_prefers_fewer_columns() {
        let grid = gallery_grid(4, 500., 1200., 20.);
        assert_eq!(grid.columns, 1);
    }

    #[test]
    fn tiles_stay_sixteen_by_nine() {
        let grid = gallery_grid(7, 1234., 777., 20.);
        assert!((grid.tile_width / grid.tile_height - 16. / 9.).abs() < 0.001);
    }

    #[test]
    fn a_small_stage_shows_fewer_people_per_page() {
        assert_eq!(gallery_cells(1600., 900., 20.), GALLERY_MAX);
        assert_eq!(gallery_cells(590., 500., 20.), GALLERY_MAX);
        for (width, height) in [(440., 500.), (272., 400.), (400., 260.), (200., 900.)] {
            let cells = gallery_cells(width, height, 20.);
            assert!(
                (3..GALLERY_MAX).contains(&cells),
                "{width}x{height}: {cells}"
            );
            assert!(gallery_grid(cells, width, height, 20.).tile_width >= 160.);
            assert!(gallery_grid(cells + 1, width, height, 20.).tile_width < 160.);
        }
        assert_eq!(
            gallery_cells(100., 80., 20.),
            2,
            "never a page for one person"
        );
        assert_eq!(gallery_pages(9, 1, 4), 3);
        assert_eq!(gallery_page_range(9, 1, 4, 0), 0..3);
        assert_eq!(gallery_page_range(9, 1, 4, 2), 7..9);
    }

    #[test]
    fn a_big_gallery_pages_through_everyone_once() {
        assert_eq!(gallery_pages(8, 1, GALLERY_MAX), 1);
        assert_eq!(gallery_pages(9, 1, GALLERY_MAX), 2);
        assert_eq!(gallery_pages(9, 0, GALLERY_MAX), 1);
        assert_eq!(gallery_pages(26, 1, GALLERY_MAX), 3);
        assert_eq!(gallery_page_range(26, 1, GALLERY_MAX, 0), 0..8);
        assert_eq!(gallery_page_range(26, 1, GALLERY_MAX, 1), 8..17);
        assert_eq!(gallery_page_range(26, 1, GALLERY_MAX, 2), 17..26);
        assert_eq!(gallery_page_range(0, 1, GALLERY_MAX, 0), 0..0);
        assert_eq!(gallery_pages(0, 1, GALLERY_MAX), 1);
    }

    #[test]
    fn nine_people_fit_and_ten_end_in_a_plus_tile() {
        assert_eq!(
            split_overflow(8, 1, GALLERY_MAX),
            Overflow {
                shown: 8,
                hidden: 0
            }
        );
        assert_eq!(
            split_overflow(9, 1, GALLERY_MAX),
            Overflow {
                shown: 7,
                hidden: 2
            }
        );
        assert_eq!(
            split_overflow(12, 0, GALLERY_MAX),
            Overflow {
                shown: 8,
                hidden: 4
            }
        );
    }

    #[test]
    fn the_filmstrip_holds_six_tiles_then_a_plus_tile() {
        let strip = filmstrip(5, 1, 1600., 12., 240.);
        assert_eq!(strip.overflow.hidden, 0);
        let strip = filmstrip(6, 1, 1600., 12., 240.);
        assert_eq!(
            strip.overflow,
            Overflow {
                shown: 4,
                hidden: 2
            }
        );
        assert_eq!(strip.tile_width, 240.);
    }

    #[test]
    fn a_narrow_filmstrip_keeps_tiles_at_the_minimum_and_adds_the_plus_tile() {
        let strip = filmstrip(5, 1, 504., 12., 240.);
        assert_eq!(strip.tile_width, FILMSTRIP_MIN_WIDTH);
        assert_eq!(strip.tile_height, 90.);
        assert_eq!(
            strip.overflow,
            Overflow {
                shown: 1,
                hidden: 4
            }
        );
    }

    #[test]
    fn new_members_start_in_priority_order_and_stay_put() {
        let mut rotation = VisibleRotation::default();
        let now = Instant::now();
        let members = names(5);
        rotation.update(now, &members, &speak(&["p3"]), &[], 4);
        assert_eq!(rotation.order()[0], "p3");
        let before = visible(&rotation, 4);
        rotation.update(now, &members, &speak(&["p3"]), &[], 4);
        assert_eq!(visible(&rotation, 4), before);
    }

    #[test]
    fn an_outside_speaker_swaps_in_only_after_two_seconds_of_speech() {
        let mut rotation = VisibleRotation::default();
        let start = Instant::now();
        let members = names(6);
        rotation.update(start, &members, &[], &[], 4);
        let outside = "p5";
        rotation.update(start, &members, &[], &speak(&[outside]), 4);
        rotation.update(
            start + Duration::from_millis(1900),
            &members,
            &[],
            &speak(&[outside]),
            4,
        );
        assert!(!visible(&rotation, 4).contains(&outside.to_owned()));
        rotation.update(
            start + SWAP_AFTER_SPEAKING,
            &members,
            &[],
            &speak(&[outside]),
            4,
        );
        assert!(visible(&rotation, 4).contains(&outside.to_owned()));
    }

    #[test]
    fn interrupted_speech_restarts_the_two_second_clock() {
        let mut rotation = VisibleRotation::default();
        let start = Instant::now();
        let members = names(6);
        rotation.update(start, &members, &[], &[], 4);
        rotation.update(start, &members, &[], &speak(&["p5"]), 4);
        rotation.update(start + Duration::from_millis(1500), &members, &[], &[], 4);
        rotation.update(
            start + Duration::from_millis(2500),
            &members,
            &[],
            &speak(&["p5"]),
            4,
        );
        rotation.update(
            start + Duration::from_millis(3500),
            &members,
            &[],
            &speak(&["p5"]),
            4,
        );
        assert!(!visible(&rotation, 4).contains(&"p5".to_owned()));
    }

    #[test]
    fn a_new_speaker_moves_up_and_the_least_recent_speaker_drops_out() {
        let mut rotation = VisibleRotation::default();
        let start = Instant::now();
        let members = names(6);
        rotation.update(start, &members, &[], &[], 4);
        rotation.update(start, &members, &[], &speak(&["p0", "p1", "p3"]), 4);
        let talking = speak(&["p5", "p0", "p1", "p3"]);
        rotation.update(start, &members, &[], &talking, 4);
        rotation.update(start + SWAP_AFTER_SPEAKING, &members, &[], &talking, 4);
        assert_eq!(visible(&rotation, 4), speak(&["p0", "p1", "p3", "p2"]));
        rotation.update(
            start + SWAP_AFTER_SPEAKING + SWAP_INTERVAL,
            &members,
            &[],
            &talking,
            4,
        );
        assert_eq!(visible(&rotation, 4), speak(&["p0", "p1", "p3", "p5"]));
    }

    #[test]
    fn recent_speakers_stay_on_top_after_they_fall_silent() {
        let mut rotation = VisibleRotation::default();
        let start = Instant::now();
        let members = names(6);
        rotation.update(start, &members, &[], &[], 4);
        rotation.update(start, &members, &[], &speak(&["p3"]), 4);
        let promoted = start + SWAP_AFTER_SPEAKING;
        rotation.update(promoted, &members, &[], &speak(&["p3"]), 4);
        assert_eq!(rotation.order()[0], "p3");
        let quiet = promoted + Duration::from_secs(1);
        rotation.update(quiet, &members, &[], &[], 4);
        rotation.update(quiet + Duration::from_secs(30), &members, &[], &[], 4);
        assert_eq!(rotation.order()[0], "p3");
    }

    #[test]
    fn two_people_taking_turns_keep_their_places() {
        let mut rotation = VisibleRotation::default();
        let start = Instant::now();
        let members = names(4);
        rotation.update(start, &members, &[], &speak(&["p2"]), 4);
        rotation.update(
            start + SWAP_AFTER_SPEAKING,
            &members,
            &[],
            &speak(&["p2"]),
            4,
        );
        let mut now = start + SWAP_AFTER_SPEAKING;
        for _ in 0..2 {
            now += Duration::from_secs(1);
            rotation.update(now, &members, &[], &speak(&["p3"]), 4);
            now += SWAP_INTERVAL;
            rotation.update(now, &members, &[], &speak(&["p3"]), 4);
            now += Duration::from_secs(1);
            rotation.update(now, &members, &[], &speak(&["p2"]), 4);
            now += SWAP_INTERVAL;
            rotation.update(now, &members, &[], &speak(&["p2"]), 4);
        }
        assert_eq!(
            rotation.order(),
            speak(&["p2", "p3", "p0", "p1"]).as_slice()
        );
    }

    #[test]
    fn at_most_one_speaker_swaps_in_per_five_seconds() {
        let mut rotation = VisibleRotation::default();
        let start = Instant::now();
        let members = names(7);
        rotation.update(start, &members, &[], &[], 4);
        let talking = speak(&["p5", "p6"]);
        rotation.update(start, &members, &[], &talking, 4);
        rotation.update(start + SWAP_AFTER_SPEAKING, &members, &[], &talking, 4);
        let swapped = visible(&rotation, 4)
            .iter()
            .filter(|mri| *mri == "p5" || *mri == "p6")
            .count();
        assert_eq!(swapped, 1);
        rotation.update(
            start + SWAP_AFTER_SPEAKING + Duration::from_secs(4),
            &members,
            &[],
            &talking,
            4,
        );
        let still = visible(&rotation, 4)
            .iter()
            .filter(|mri| *mri == "p5" || *mri == "p6")
            .count();
        assert_eq!(still, 1);
        rotation.update(
            start + SWAP_AFTER_SPEAKING + SWAP_INTERVAL,
            &members,
            &[],
            &talking,
            4,
        );
        let both = visible(&rotation, 4)
            .iter()
            .filter(|mri| *mri == "p5" || *mri == "p6")
            .count();
        assert_eq!(both, 2);
    }

    #[test]
    fn a_pinned_person_outside_the_grid_swaps_in_at_once_and_is_never_replaced() {
        let mut rotation = VisibleRotation::default();
        let start = Instant::now();
        let members = names(6);
        rotation.update(start, &members, &[], &[], 4);
        let pinned = speak(&["p5"]);
        rotation.update(start, &members, &pinned, &[], 4);
        assert!(visible(&rotation, 4).contains(&"p5".to_owned()));
        let talking = speak(&["p4"]);
        rotation.update(
            start + Duration::from_secs(1),
            &members,
            &pinned,
            &talking,
            4,
        );
        rotation.update(
            start + Duration::from_secs(4),
            &members,
            &pinned,
            &talking,
            4,
        );
        assert!(visible(&rotation, 4).contains(&"p5".to_owned()));
    }

    #[test]
    fn more_raised_hands_than_places_keep_the_hands_ahead_of_the_others() {
        let now = Instant::now();
        let members = names(6);
        for hands in 0..=6 {
            for capacity in 0..=6 {
                let mut rotation = VisibleRotation::default();
                rotation.update(now, &members, &[], &[], capacity);
                // The hands go up from the back, where the people outside the grid are.
                let raised: Vec<String> = members.iter().rev().take(hands).cloned().collect();
                rotation.update(now, &members, &raised, &[], capacity);
                rotation.update(now, &members, &raised, &[], capacity);
                let shown = visible(&rotation, capacity);
                let shown_hands = shown.iter().filter(|mri| raised.contains(mri)).count();
                assert_eq!(shown_hands, hands.min(capacity), "{hands} in {capacity}");
                if (1..=hands).contains(&capacity) {
                    let first = &rotation.order()[..hands];
                    assert!(first.iter().all(|mri| raised.contains(mri)), "{first:?}");
                }
            }
        }
    }

    #[test]
    fn people_who_leave_drop_out_and_the_next_one_moves_up() {
        let mut rotation = VisibleRotation::default();
        let now = Instant::now();
        let members = names(5);
        rotation.update(now, &members, &[], &[], 3);
        let remaining: Vec<String> = members.into_iter().filter(|mri| mri != "p1").collect();
        rotation.update(now, &remaining, &[], &[], 3);
        assert_eq!(visible(&rotation, 3), vec!["p0", "p2", "p3"]);
    }
}
