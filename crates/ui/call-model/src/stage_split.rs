use std::time::{Duration, Instant};

use calling::{TileDetail, VideoWant};

use crate::model::{ActiveCall, CallModel, Focus, Tile};
use crate::stage_layout::{
    Filmstrip, GalleryGrid, contain_size, filmstrip, focus_stage_size, gallery_cells, gallery_grid,
    gallery_page_range, gallery_pages, side_gallery,
};
use crate::view_settings::CallLayout;

pub const TILE_GAP: f32 = 20.;
pub const GRID_PADDING: f32 = 24.;
pub const STRIP_GAP: f32 = 12.;
pub const FILMSTRIP_TILE_MAX: f32 = 220.;
pub const PAGER_HEIGHT: f32 = 32.;
const FALLBACK_STAGE: (f32, f32) = (900., 560.);
const VIDEO_ASPECT: (f32, f32) = (16., 9.);
const PANORAMA_ASPECT: (f32, f32) = (6.667, 1.);
/// Of the stage. The rest belongs to the content.
const PANORAMA_HEIGHT_MAX: f32 = 0.35;

pub fn measured_stage(call: &ActiveCall) -> (f32, f32) {
    let (width, height) = call.stage_size.get();
    if width < 1. || height < 1. {
        return FALLBACK_STAGE;
    }
    (width, height)
}

/// The stage is drawn at least every [`STAGE_DRAWN_WITHIN`] while it is on screen: the call
/// refreshes its media twice a second.
pub const STAGE_DRAWN_WITHIN: Duration = Duration::from_secs(3);

/// Device pixels per layout pixel of the call stage, or `None` when the stage is not on screen:
/// the call is in the background (mini window, another view) or its window is minimized.
pub fn drawn_scale(call: &ActiveCall, now: Instant) -> Option<f32> {
    let drawn = call.stage_drawn.get()?;
    let scale = call.stage_scale.get();
    (call.viewing && scale > 0. && now.saturating_duration_since(drawn) <= STAGE_DRAWN_WITHIN)
        .then_some(scale)
}

const OWN_ON_TOP_SHARE: f32 = 0.2;
const OWN_ON_TOP_MIN: f32 = 150.;
const OWN_ON_TOP_MAX: f32 = 260.;

pub struct GalleryPage<'a> {
    pub tiles: Vec<&'a Tile>,
    pub own: bool,
    /// With one other person the own picture lies on top of theirs instead of in the grid.
    pub own_on_top: bool,
    pub page: usize,
    pub pages: usize,
}

pub fn gallery_page(model: &CallModel) -> GalleryPage<'_> {
    let others = model.layout_tiles();
    let own_on_top = model.own_cells() > 0 && others.len() == 1 && model.visible_tiles().len() == 1;
    let own_cells = if own_on_top { 0 } else { model.own_cells() };
    let pages = gallery_pages(others.len(), own_cells, model.gallery_cells);
    let page = model.gallery_page.min(pages - 1);
    let range = gallery_page_range(others.len(), own_cells, model.gallery_cells, page);
    GalleryPage {
        tiles: others[range].to_vec(),
        own: own_cells > 0 && page == 0,
        own_on_top,
        page,
        pages,
    }
}

/// How many people a gallery page of this stage holds, with room for the pager.
pub fn stage_gallery_cells(stage: (f32, f32)) -> usize {
    gallery_cells(
        stage.0 - 2. * GRID_PADDING,
        stage.1 - 2. * GRID_PADDING - PAGER_HEIGHT - TILE_GAP,
        TILE_GAP,
    )
}

/// The own picture on top of the other person's.
pub fn own_on_top_width(stage: (f32, f32)) -> f32 {
    (stage.0 * OWN_ON_TOP_SHARE)
        .clamp(OWN_ON_TOP_MIN, OWN_ON_TOP_MAX)
        .floor()
}

/// The grid of one gallery page, with room for the pager when there is more than one page.
pub fn gallery_page_grid(page: &GalleryPage, stage: (f32, f32)) -> GalleryGrid {
    let pager_room = if page.pages > 1 {
        PAGER_HEIGHT + TILE_GAP
    } else {
        0.
    };
    gallery_grid(
        page.tiles.len() + usize::from(page.own),
        stage.0 - 2. * GRID_PADDING,
        stage.1 - 2. * GRID_PADDING - pager_room,
        TILE_GAP,
    )
}

pub struct SpeakerSplit<'a> {
    pub focus: Option<Focus>,
    pub others: Vec<&'a Tile>,
    pub own_cells: usize,
    pub plan: Filmstrip,
}

pub fn speaker_split(model: &CallModel, stage: (f32, f32)) -> SpeakerSplit<'_> {
    let focus = model.speaker_focus();
    let focus_mri = focus.as_ref().map(|focus| focus.mri.as_str());
    let mut others: Vec<&Tile> = model
        .layout_members()
        .into_iter()
        .filter(|tile| Some(tile.mri.as_str()) != focus_mri)
        .collect();
    let own_cells = usize::from(model.own_cells() > 0 && !focus.as_ref().is_some_and(|f| f.own));
    let plan = filmstrip(
        others.len(),
        own_cells,
        stage.0 - 2. * GRID_PADDING,
        TILE_GAP,
        FILMSTRIP_TILE_MAX,
    );
    if plan.overflow.hidden > 0 && plan.overflow.shown > 0 {
        promote_recent_speaker(model, &mut others, plan.overflow.shown);
    }

    SpeakerSplit {
        focus,
        others,
        own_cells,
        plan,
    }
}

impl SpeakerSplit<'_> {
    /// Filmstrip tiles are 16:9 at the plan's width, rounded down like the drawn tiles.
    pub fn tile_width(&self) -> f32 {
        self.plan.tile_width.floor()
    }

    pub fn has_filmstrip(&self) -> bool {
        self.plan.overflow.shown + self.own_cells + usize::from(self.plan.overflow.hidden > 0) > 0
    }

    /// The box the speaker picture is fitted into.
    pub fn focus_size(&self, stage: (f32, f32)) -> (f32, f32) {
        let strip_height = self.tile_width() * VIDEO_ASPECT.1 / VIDEO_ASPECT.0;
        focus_stage_size(
            stage,
            GRID_PADDING,
            TILE_GAP,
            self.has_filmstrip().then_some(strip_height),
        )
    }
}

fn promote_recent_speaker(model: &CallModel, others: &mut [&Tile], shown: usize) {
    let candidate_index = (shown..others.len())
        .find(|index| model.tile_speaking(others[*index]))
        .or_else(|| {
            (shown..others.len()).find(|index| model.is_recent_speaker(&others[*index].mri))
        });
    let victim_index = (0..shown).rev().find(|index| {
        let tile = others[*index];
        !model.is_prioritized(tile)
            && !model.tile_speaking(tile)
            && !model.is_recent_speaker(&tile.mri)
    });

    if let (Some(candidate_index), Some(victim_index)) = (candidate_index, victim_index) {
        // Keep visible order stable and priority intact; only replace a stale, unprioritized tile.
        others.swap(victim_index, candidate_index);
    }
}

/// Narrower stages keep the people on top, so the shared content stays readable.
const SIDE_GALLERY_MIN_STAGE: f32 = 720.;
const SIDE_GALLERY_SHARE: f32 = 0.3;
const SIDE_GALLERY_WIDTH: (f32, f32) = (200., 480.);

pub struct StripSplit<'a> {
    pub others: Vec<&'a Tile>,
    pub plan: Filmstrip,
    /// How many columns the people have right of the shared content, `None` while they are in one
    /// row above it.
    pub side_columns: Option<usize>,
}

pub fn strip_split(model: &CallModel, stage: (f32, f32)) -> StripSplit<'_> {
    let others = model.strip_tiles();
    if !model.view.gallery_on_top && stage.0 >= SIDE_GALLERY_MIN_STAGE {
        let (plan, columns) = side_gallery(
            others.len(),
            model.own_cells(),
            (stage.0 * SIDE_GALLERY_SHARE).clamp(SIDE_GALLERY_WIDTH.0, SIDE_GALLERY_WIDTH.1),
            stage.1 - 2. * GRID_PADDING,
            STRIP_GAP,
            FILMSTRIP_TILE_MAX,
        );
        return StripSplit {
            others,
            plan,
            side_columns: Some(columns),
        };
    }
    let plan = filmstrip(
        others.len(),
        model.own_cells(),
        stage.0 - 2. * GRID_PADDING,
        STRIP_GAP,
        FILMSTRIP_TILE_MAX,
    );
    StripSplit {
        others,
        plan,
        side_columns: None,
    }
}

/// The stage while the people fill it and the shared content is small above them.
pub struct BesideContent {
    pub content: (f32, f32),
    pub people: (f32, f32),
}

pub fn beside_content(stage: (f32, f32)) -> BesideContent {
    let width = (stage.0 - 2. * GRID_PADDING).clamp(0., FILMSTRIP_TILE_MAX);
    let height = (width * VIDEO_ASPECT.1 / VIDEO_ASPECT.0).floor();
    BesideContent {
        content: (width, height),
        people: (stage.0, (stage.1 - GRID_PADDING - height).max(0.)),
    }
}

/// The wide picture of together mode above shared content.
pub fn panorama_size(stage: (f32, f32)) -> (f32, f32) {
    let place = (
        (stage.0 - 2. * GRID_PADDING).max(0.),
        stage.1 * PANORAMA_HEIGHT_MAX,
    );
    contain_size(place, PANORAMA_ASPECT)
}

/// The scene of together mode in the middle of its place.
pub fn scene_size(place: (f32, f32)) -> (f32, f32) {
    let padding = 2. * GRID_PADDING;
    contain_size(
        ((place.0 - padding).max(0.), (place.1 - padding).max(0.)),
        VIDEO_ASPECT,
    )
}

/// Device pixels of a tile `width` layout pixels wide, rounded up to 16 so a window that is
/// dragged a few pixels does not resend the wants.
fn device_width(width: f32, scale: f32) -> u32 {
    ((width * scale).max(0.).ceil() as u32).div_ceil(16) * 16
}

/// The width of a 16:9 picture with the same area as a picture drawn at `drawn`. The requests limit
/// the area (`max-fs`) and their steps are widths of 16:9 pictures: an upright 360x640 picture is
/// as large a request as 640x360.
fn landscape_width(drawn: (f32, f32)) -> f32 {
    (drawn.0 * drawn.1 * VIDEO_ASPECT.0 / VIDEO_ASPECT.1)
        .sqrt()
        .round()
}

/// The size of a picture that fills `tile`, with the parts the tile cuts off.
fn cover_size(tile: (f32, f32), picture: (f32, f32)) -> (f32, f32) {
    let scale = (tile.0 / picture.0).max(tile.1 / picture.1);
    (picture.0 * scale, picture.1 * scale)
}

/// What each visible remote tile asks the mixer for, sized to the tile as drawn: filmstrip
/// tiles small, gallery tiles by their cell, the speaker by the stage. `scale` turns layout
/// pixels into device pixels and is `None` while the stage is not drawn (call hidden or
/// minimized, mini window): then every tile asks for the small picture. `previous` are the
/// wants sent last, so a tile keeps its size around a step (see [`TileDetail::for_width`]).
/// `picture` gives the pixels of a person's last picture. Its shape decides how large it is drawn;
/// before the first one, 16:9 is assumed.
/// Shared content has its own request and stays at full size.
pub fn video_wants(
    model: &CallModel,
    stage: (f32, f32),
    scale: Option<f32>,
    previous: &[VideoWant],
    picture: impl Fn(&str) -> Option<(u32, u32)>,
) -> Vec<VideoWant> {
    let shape = |tile_mri: &str| {
        picture(tile_mri)
            .filter(|(width, height)| *width > 0 && *height > 0)
            .map(|(width, height)| (width as f32, height as f32))
    };
    let sized = |tile_mri: &str, width: f32, drawn: Option<(f32, f32)>| match scale {
        Some(scale) => {
            let held = previous
                .iter()
                .find(|want| want.mri == tile_mri)
                .map(|want| want.detail);
            let needed = device_width(drawn.map_or(width, landscape_width), scale);
            let width = device_width(width, scale);
            VideoWant {
                mri: tile_mri.to_owned(),
                detail: TileDetail::for_width(needed as f32, held),
                width,
            }
        }
        None => small(tile_mri, 0., None),
    };
    let aside = model.content_is_aside();
    let stage = if aside {
        beside_content(stage).people
    } else {
        stage
    };
    let strip_tile = |tile_mri: &str, width: f32| small(tile_mri, width, scale);
    if model.has_content() && !aside {
        match model.effective_layout() {
            CallLayout::Content => return Vec::new(),
            CallLayout::Together => {
                let wide = calling::together::TOGETHER_PANORAMA;
                let (width, _) = panorama_size(stage);
                return (model.together.has_panorama)
                    .then(|| sized(wide, width, None))
                    .into_iter()
                    .collect();
            }
            _ => {}
        }
        let split = strip_split(model, stage);
        return split.others[..split.plan.overflow.shown]
            .iter()
            .map(|tile| strip_tile(&tile.mri, split.plan.tile_width))
            .collect();
    }
    if model.effective_layout() == CallLayout::Together {
        let shown = (scene_size(stage).0, None);
        let bot = calling::together::TOGETHER_BOT_MRI;
        return (model.together.bot_here)
            .then(|| sized(bot, shown.0, shown.1))
            .into_iter()
            .collect();
    }
    if model.effective_layout() == CallLayout::Speaker {
        let split = speaker_split(model, stage);
        let focus_size = split.focus_size(stage);
        let focus_width = contain_size(focus_size, VIDEO_ASPECT).0;
        let stage_person = split.focus.iter().filter(|focus| !focus.own).map(|focus| {
            // The speaker is always shown whole.
            let drawn = shape(&focus.mri).map(|picture| contain_size(focus_size, picture));
            sized(&focus.mri, focus_width, drawn)
        });
        return stage_person
            .chain(
                split.others[..split.plan.overflow.shown]
                    .iter()
                    .map(|tile| strip_tile(&tile.mri, split.tile_width())),
            )
            .collect();
    }
    let page = gallery_page(model);
    let tile_width = gallery_page_grid(&page, stage).tile_width.floor();
    page.tiles
        .iter()
        .map(|tile| {
            let size = (tile_width, tile_width * VIDEO_ASPECT.1 / VIDEO_ASPECT.0);
            let drawn = shape(&tile.mri).map(|picture| {
                if model.is_fitted(&tile.mri) {
                    contain_size(size, picture)
                } else {
                    cover_size(size, picture)
                }
            });
            sized(&tile.mri, tile_width, drawn)
        })
        .collect()
}

fn small(mri: &str, width: f32, scale: Option<f32>) -> VideoWant {
    VideoWant {
        mri: mri.to_owned(),
        detail: TileDetail::Small,
        width: scale.map_or(0, |scale| device_width(width, scale)),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use calling::{CallUpdate, RosterEntry, TileDetail, VideoWant};

    use super::{
        FILMSTRIP_TILE_MAX, GRID_PADDING, STRIP_GAP, TILE_GAP, speaker_split, strip_split,
    };
    use crate::model::CallModel;
    use crate::stage_layout::{GALLERY_MAX, filmstrip, first_page_size};
    use crate::view_settings::CallLayout;

    const STAGE: (f32, f32) = (1400., 800.);

    /// Before any picture arrived.
    fn video_wants(
        model: &CallModel,
        stage: (f32, f32),
        scale: Option<f32>,
        previous: &[VideoWant],
    ) -> Vec<VideoWant> {
        super::video_wants(model, stage, scale, previous, |_| None)
    }

    fn person(index: usize, has_video: bool) -> RosterEntry {
        RosterEntry {
            mri: format!("8:orgid:p{index}"),
            display_name: format!("P{index}"),
            renamed: None,
            muted: false,
            on_hold: false,
            in_lobby: false,
            has_video,
            sharing: false,
            hand: None,
            spotlight: None,
            manages_rooms: None,
            organizer: false,
            role: None,
            limits: Default::default(),
            together_for_all: None,
            has_panorama: false,
        }
    }

    fn meeting(people: Vec<RosterEntry>) -> CallModel {
        let mut model = CallModel::meeting("Standup", false);
        model.apply(CallUpdate::OwnIdentity {
            mri: "8:orgid:me".into(),
        });
        model.apply(CallUpdate::Roster(people));
        model
    }

    fn crowd(count: usize) -> CallModel {
        meeting((0..count).map(|index| person(index, true)).collect())
    }

    fn speaker_crowd() -> CallModel {
        let mut model = crowd(12);
        model.view.choose(CallLayout::Speaker);
        model.toggle_pin("8:orgid:p0");
        model
    }

    fn details(wants: &[VideoWant]) -> Vec<TileDetail> {
        wants.iter().map(|want| want.detail).collect()
    }

    fn shown_speakers(model: &CallModel) -> Vec<String> {
        let split = speaker_split(model, STAGE);
        split.others[..split.plan.overflow.shown]
            .iter()
            .map(|tile| tile.mri.clone())
            .collect()
    }

    fn raised_person(index: usize, rank: u64) -> RosterEntry {
        RosterEntry {
            hand: Some(calling::RaisedHand {
                state_id: format!("hand-{rank}"),
                rank,
            }),
            ..person(index, true)
        }
    }

    fn spotlighted_person(index: usize, rank: u64) -> RosterEntry {
        RosterEntry {
            spotlight: Some(calling::Spotlight {
                state_id: format!("spotlight-{rank}"),
                rank,
            }),
            ..person(index, true)
        }
    }

    #[test]
    fn a_small_gallery_asks_for_pictures_the_size_of_its_tiles() {
        // Three people and me on a 1400x800 stage: a 2x2 grid of 650 px tiles.
        let model = crowd(3);
        for (scale, expected) in [
            (1., TileDetail::Small),
            (2., TileDetail::Medium),
            (3., TileDetail::Stage),
        ] {
            let wants = video_wants(&model, STAGE, Some(scale), &[]);
            assert_eq!(wants.len(), 3);
            assert!(
                details(&wants).iter().all(|detail| *detail == expected),
                "scale {scale}: {wants:?}"
            );
        }
    }

    #[test]
    fn with_one_other_person_the_own_picture_lies_on_top() {
        let model = crowd(1);
        let page = super::gallery_page(&model);
        assert!(page.own_on_top && !page.own);
        assert_eq!(
            details(&video_wants(&model, (1920., 1080.), Some(1.), &[])),
            vec![TileDetail::Stage]
        );

        let model = crowd(2);
        let page = super::gallery_page(&model);
        assert!(page.own && !page.own_on_top, "three people share the grid");

        let model = meeting(Vec::new());
        let page = super::gallery_page(&model);
        assert!(page.own && !page.own_on_top, "alone");

        let mut model = crowd(1);
        model.view.hide_me = true;
        let page = super::gallery_page(&model);
        assert!(!page.own && !page.own_on_top);
    }

    #[test]
    fn a_picked_person_gets_the_stage_while_content_is_shared() {
        let mut model = crowd(2);
        model.apply(CallUpdate::ScreenShare(Some("8:orgid:p1".into())));
        let details =
            |model: &CallModel| details(&video_wants(model, (1920., 1080.), Some(2.), &[]));
        assert_eq!(details(&model), vec![TileDetail::Small; 2]);

        model.set_content_aside(true);
        assert!(model.content_is_aside());
        assert_ne!(details(&model), vec![TileDetail::Small; 2]);

        model.view.choose(CallLayout::Content);
        assert!(!model.content_is_aside(), "only the content was asked for");
        model.view.choose(CallLayout::Gallery);

        model.apply(CallUpdate::ScreenShare(None));
        model.apply(CallUpdate::ScreenShare(Some("8:orgid:p0".into())));
        assert!(!model.content_is_aside(), "new content starts large");
        model.apply(CallUpdate::ScreenShare(None));
        model.set_content_aside(true);
        assert!(!model.content_is_aside());
    }

    #[test]
    fn someone_hidden_without_video_still_counts() {
        let mut model = meeting(vec![person(0, true), person(1, false)]);
        model.view.hide_no_video = true;
        let page = super::gallery_page(&model);
        assert_eq!(page.tiles.len(), 1);
        assert!(page.own && !page.own_on_top);
    }

    #[test]
    fn one_person_filling_the_gallery_gets_the_large_picture() {
        let mut model = meeting(vec![person(0, true)]);
        model.view.hide_me = true;
        model.refresh_layout(Instant::now());
        assert_eq!(
            details(&video_wants(&model, (1920., 1080.), Some(1.), &[])),
            vec![TileDetail::Stage]
        );
    }

    #[test]
    fn a_stage_that_is_not_drawn_asks_for_small_pictures() {
        let model = crowd(3);
        let wants = video_wants(&model, STAGE, None, &[]);
        assert_eq!(wants.len(), 3);
        assert!(
            wants
                .iter()
                .all(|want| want.detail == TileDetail::Small && want.width == 0)
        );
    }

    #[test]
    fn a_tile_just_below_a_step_keeps_its_larger_picture() {
        // 2x2 grid of 650 px tiles: Medium from 1.4x, back to Small only below about 1.12x.
        let model = crowd(3);
        let at =
            |scale: f32, previous: &[VideoWant]| video_wants(&model, STAGE, Some(scale), previous);
        let medium = at(1.4, &[]);
        assert!(
            details(&medium)
                .iter()
                .all(|detail| *detail == TileDetail::Medium)
        );
        assert!(
            details(&at(1.25, &medium))
                .iter()
                .all(|detail| *detail == TileDetail::Medium)
        );
        assert!(
            details(&at(1.25, &[]))
                .iter()
                .all(|detail| *detail == TileDetail::Small)
        );
        assert!(
            details(&at(1.1, &medium))
                .iter()
                .all(|detail| *detail == TileDetail::Small)
        );
    }

    #[test]
    fn an_upright_picture_asks_for_what_its_tile_needs_to_be_filled() {
        // 2x2 grid of 650 px tiles. 360 px drawn 650 px wide is too small, 720x1280 is enough.
        let mut model = crowd(3);
        let upright = model.tiles[0].mri.clone();
        let wants = |model: &CallModel, picture: (u32, u32)| {
            super::video_wants(model, STAGE, Some(1.), &[], |mri| {
                Some(if mri == upright { picture } else { (640, 360) })
            })
        };
        for picture in [(360, 640), (720, 1280)] {
            for want in wants(&model, picture) {
                let expected = if want.mri == upright {
                    TileDetail::Medium
                } else {
                    TileDetail::Small
                };
                assert_eq!((want.detail, want.width), (expected, 656), "{}", want.mri);
            }
        }
        // "Fit to frame" shows it whole, about 206 px wide.
        model.toggle_fit(&upright);
        assert!(
            details(&wants(&model, (360, 640)))
                .iter()
                .all(|detail| *detail == TileDetail::Small)
        );
    }

    #[test]
    fn an_upright_speaker_is_shown_whole_and_needs_less() {
        let mut model = crowd(5);
        model.view.choose(CallLayout::Speaker);
        model.refresh_layout(Instant::now());
        let detail =
            |picture| super::video_wants(&model, STAGE, Some(1.), &[], |_| Some(picture))[0].detail;
        assert_eq!(detail((640, 360)), TileDetail::Medium);
        // Up to the height of the stage: about 340 px wide.
        assert_eq!(detail((360, 640)), TileDetail::Small);
    }

    #[test]
    fn each_tile_reports_its_drawn_width_in_device_pixels() {
        let wants = video_wants(&crowd(3), STAGE, Some(1.5), &[]);
        assert!(wants.iter().all(|want| want.width == 976), "{wants:?}");
    }

    #[test]
    fn a_big_gallery_asks_for_small_pictures_and_skips_the_other_pages() {
        let model = crowd(14);
        let wants = video_wants(&model, STAGE, Some(1.), &[]);
        assert_eq!(wants.len(), first_page_size(14, 1, GALLERY_MAX));
        assert!(
            details(&wants)
                .iter()
                .all(|detail| *detail == TileDetail::Small)
        );
        let hidden: Vec<&str> = model.layout_tiles()[wants.len()..]
            .iter()
            .map(|tile| tile.mri.as_str())
            .collect();
        assert!(
            wants
                .iter()
                .all(|want| !hidden.contains(&want.mri.as_str()))
        );
    }

    #[test]
    fn people_hidden_for_having_no_video_get_no_picture_request() {
        let mut model = meeting(vec![person(0, true), person(1, false), person(2, false)]);
        model.view.hide_no_video = true;
        let wants = video_wants(&model, STAGE, Some(1.), &[]);
        assert_eq!(
            wants
                .iter()
                .map(|want| want.mri.as_str())
                .collect::<Vec<_>>(),
            vec!["8:orgid:p0"]
        );
    }

    #[test]
    fn the_speaker_stage_is_large_and_the_filmstrip_small() {
        let mut model = crowd(5);
        model.view.choose(CallLayout::Speaker);
        model.refresh_layout(Instant::now());
        let focus = model.speaker_focus().expect("a stage person").mri;
        // The speaker is fitted into about 1080x608 next to a 220 px filmstrip.
        let at_100 = &video_wants(&model, STAGE, Some(1.), &[])[0];
        assert_eq!((&at_100.mri, at_100.detail), (&focus, TileDetail::Medium));
        assert_eq!(at_100.width, 1088);
        let wants = video_wants(&model, STAGE, Some(2.), &[]);
        assert_eq!(
            (&wants[0].mri, wants[0].detail),
            (&focus, TileDetail::Stage)
        );
        assert_eq!(wants.len(), 5);
        assert!(
            wants[1..]
                .iter()
                .all(|want| want.detail == TileDetail::Small && want.mri != focus)
        );
    }

    #[test]
    fn the_speaker_filmstrip_drops_people_that_do_not_fit() {
        let mut model = crowd(12);
        model.view.choose(CallLayout::Speaker);
        model.refresh_layout(Instant::now());
        let wants = video_wants(&model, (500., 800.), Some(1.), &[]);
        let fitting = filmstrip(
            11,
            1,
            500. - 2. * GRID_PADDING,
            TILE_GAP,
            FILMSTRIP_TILE_MAX,
        )
        .overflow
        .shown;
        assert!(fitting < 11);
        assert_eq!(wants.len(), 1 + fitting);
    }

    #[test]
    fn the_speaker_filmstrip_keeps_visible_order_when_a_shown_person_speaks() {
        let mut model = speaker_crowd();
        let start = Instant::now();
        model.refresh_layout(start);
        let before = shown_speakers(&model);

        model.apply(CallUpdate::Speakers(vec![
            "8:orgid:p0".into(),
            "8:orgid:p2".into(),
        ]));
        model.refresh_layout(start + Duration::from_secs(1));
        model.refresh_layout(start + Duration::from_secs(3));

        let gallery_order: Vec<String> = model
            .layout_tiles()
            .iter()
            .map(|tile| tile.mri.clone())
            .collect();
        assert_eq!(gallery_order[1], "8:orgid:p2");
        assert!(model.is_recent_speaker("8:orgid:p2"));
        assert_eq!(shown_speakers(&model), before);
    }

    #[test]
    fn the_speaker_filmstrip_swaps_in_a_recent_off_strip_speaker() {
        let mut model = speaker_crowd();
        let start = Instant::now();
        model.refresh_layout(start);
        let before = speaker_split(&model, STAGE);
        let shown = before.plan.overflow.shown;
        let before_visible: Vec<String> = before.others[..shown]
            .iter()
            .map(|tile| tile.mri.clone())
            .collect();
        assert!(shown < before.others.len());
        assert!(!before_visible.contains(&"8:orgid:p11".to_owned()));

        model.apply(CallUpdate::Speakers(vec![
            "8:orgid:p0".into(),
            "8:orgid:p2".into(),
            "8:orgid:p11".into(),
        ]));
        model.refresh_layout(start + Duration::from_secs(1));
        model.refresh_layout(start + Duration::from_secs(3));

        assert!(model.is_recent_speaker("8:orgid:p11"));
        assert!(model.is_recent_speaker("8:orgid:p2"));
        let after = speaker_split(&model, STAGE);
        let after_visible: Vec<String> = after.others[..shown]
            .iter()
            .map(|tile| tile.mri.clone())
            .collect();
        assert_eq!(&after_visible[..shown - 1], &before_visible[..shown - 1]);
        assert_eq!(after_visible[shown - 1], "8:orgid:p11");
    }

    #[test]
    fn the_speaker_filmstrip_does_not_evict_priorities_for_a_recent_speaker() {
        let model_entries = vec![
            person(0, true),
            spotlighted_person(1, 1),
            raised_person(2, 1),
            spotlighted_person(3, 2),
            raised_person(4, 2),
            person(5, true),
            person(6, true),
            person(7, true),
            person(8, true),
            person(9, true),
            person(10, true),
            person(11, true),
        ];
        let mut model = meeting(model_entries);
        model.view.choose(CallLayout::Speaker);
        model.toggle_pin("8:orgid:p0");
        let start = Instant::now();
        model.refresh_layout(start);
        let before = speaker_split(&model, STAGE);
        let shown = before.plan.overflow.shown;
        assert!(shown < before.others.len());
        let before_visible: Vec<String> = before.others[..shown]
            .iter()
            .map(|tile| tile.mri.clone())
            .collect();
        assert!(
            before.others[..shown]
                .iter()
                .all(|tile| model.is_prioritized(tile))
        );

        model.apply(CallUpdate::Speakers(vec![
            "8:orgid:p0".into(),
            "8:orgid:p11".into(),
        ]));
        model.refresh_layout(start + Duration::from_secs(1));
        model.refresh_layout(start + Duration::from_secs(3));

        assert!(model.is_recent_speaker("8:orgid:p11"));
        let after = speaker_split(&model, STAGE);
        assert!(
            after.others[shown..]
                .iter()
                .any(|tile| tile.mri == "8:orgid:p11")
        );
        let after_visible: Vec<String> = after.others[..shown]
            .iter()
            .map(|tile| tile.mri.clone())
            .collect();
        assert_eq!(after_visible, before_visible);
    }

    #[test]
    fn the_sharing_strip_groups_prioritized_members_and_ignores_speech_order() {
        let model_entries = vec![
            person(0, true),
            raised_person(1, 1),
            spotlighted_person(2, 2),
            person(3, true),
            person(4, true),
        ];
        let mut model = meeting(model_entries);
        model.toggle_pin("8:orgid:p3");
        model.apply(CallUpdate::ScreenShare(Some("8:orgid:p0".into())));

        let before: Vec<String> = strip_split(&model, STAGE)
            .others
            .into_iter()
            .map(|tile| tile.mri.clone())
            .collect();
        assert_eq!(
            before,
            vec![
                "8:orgid:p3",
                "8:orgid:p1",
                "8:orgid:p2",
                "8:orgid:p0",
                "8:orgid:p4",
            ]
        );

        model.apply(CallUpdate::Speakers(vec![
            "8:orgid:p0".into(),
            "8:orgid:p4".into(),
        ]));
        model.refresh_layout(Instant::now());
        let after: Vec<String> = strip_split(&model, STAGE)
            .others
            .into_iter()
            .map(|tile| tile.mri.clone())
            .collect();
        assert_eq!(after, before);
    }

    #[test]
    fn next_to_shared_content_everybody_in_the_strip_is_small_and_content_focus_wants_nobody() {
        let mut model = crowd(3);
        model.apply(CallUpdate::ScreenShare(Some("8:orgid:p1".into())));
        let wants = video_wants(&model, STAGE, Some(1.), &[]);
        assert_eq!(wants.len(), 3);
        assert!(
            details(&wants)
                .iter()
                .all(|detail| *detail == TileDetail::Small)
        );
        model.view.choose(CallLayout::Content);
        assert!(video_wants(&model, STAGE, Some(1.), &[]).is_empty());
    }

    #[test]
    fn the_share_strip_on_top_wants_video_for_every_shown_tile_and_none_behind_the_plus_tile() {
        let mut model = crowd(9);
        model.view.gallery_on_top = true;
        model.apply(CallUpdate::ScreenShare(Some("8:orgid:p1".into())));
        let fitting = filmstrip(
            9,
            1,
            1400. - 2. * GRID_PADDING,
            STRIP_GAP,
            FILMSTRIP_TILE_MAX,
        )
        .overflow
        .shown;
        assert!(fitting < 9);
        assert_eq!(
            video_wants(&model, (1400., 800.), Some(1.), &[]).len(),
            fitting
        );
    }

    #[test]
    fn a_wide_stage_shows_everybody_right_of_the_shared_content() {
        let mut model = crowd(8);
        model.apply(CallUpdate::ScreenShare(Some("8:orgid:p1".into())));
        let wide = strip_split(&model, (1885., 940.));
        assert_eq!(wide.side_columns, Some(2));
        assert_eq!(wide.plan.overflow.hidden, 0);
        assert_eq!(video_wants(&model, (1885., 940.), Some(1.), &[]).len(), 8);
        assert_eq!(strip_split(&model, (700., 940.)).side_columns, None);

        let mut large = crowd(15);
        large.apply(CallUpdate::ScreenShare(Some("8:orgid:p1".into())));
        assert!(video_wants(&large, (1885., 940.), Some(1.), &[]).len() <= GALLERY_MAX);

        model.view.gallery_on_top = true;
        let on_top = strip_split(&model, (1885., 940.));
        assert_eq!(on_top.side_columns, None);
        assert!(on_top.plan.overflow.hidden > 0);
    }

    #[test]
    fn people_that_do_not_fit_beside_the_content_are_behind_a_plus_tile() {
        let mut model = crowd(30);
        model.apply(CallUpdate::ScreenShare(Some("8:orgid:p1".into())));
        let stage = (1200., 640.);
        let split = strip_split(&model, stage);
        let columns = split.side_columns.unwrap();
        let cells = split.plan.overflow.shown + 2;
        let rows = cells.div_ceil(columns) as f32;
        assert_eq!(split.plan.overflow.shown + split.plan.overflow.hidden, 30);
        assert!(split.plan.tile_width >= 160.);
        let height = rows * (split.plan.tile_height + STRIP_GAP) - STRIP_GAP;
        assert!(height <= stage.1 - 2. * GRID_PADDING, "{height}");
    }
}
