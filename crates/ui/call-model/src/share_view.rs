use std::cell::Cell;
use std::rc::Rc;

pub const ZOOM_MIN: f32 = 1.;
pub const ZOOM_MAX: f32 = 4.;
const ZOOM_STEP: f32 = 1.25;
const WHEEL_ZOOM_PER_PIXEL: f32 = 0.0015;
pub const SHARE_MOTION_META_KEY: &str = "call_share_motion";
/// Older versions kept a flag for Standout here.
pub const PRESENTER_MODE_META_KEY: &str = "call_share_standout";

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShareView {
    zoom: f32,
    offset: (f32, f32),
}

impl Default for ShareView {
    fn default() -> Self {
        ShareView {
            zoom: ZOOM_MIN,
            offset: (0., 0.),
        }
    }
}

fn clamp_axis(offset: f32, extent: f32, zoom: f32) -> f32 {
    offset.clamp(extent - extent * zoom, 0.)
}

impl ShareView {
    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    pub fn is_zoomed(&self) -> bool {
        self.zoom > ZOOM_MIN
    }

    pub fn percent(&self) -> u32 {
        (self.zoom * 100.).round() as u32
    }

    pub fn offset(&self, stage: (f32, f32)) -> (f32, f32) {
        (
            clamp_axis(self.offset.0, stage.0, self.zoom),
            clamp_axis(self.offset.1, stage.1, self.zoom),
        )
    }

    pub fn reset(&mut self) {
        *self = ShareView::default();
    }

    pub fn zoom_around(&mut self, factor: f32, pointer: (f32, f32), stage: (f32, f32)) {
        let target = (self.zoom * factor).clamp(ZOOM_MIN, ZOOM_MAX);
        if target <= ZOOM_MIN {
            self.reset();
            return;
        }
        let (offset_x, offset_y) = self.offset(stage);
        let ratio = target / self.zoom;
        self.zoom = target;
        self.offset = (
            pointer.0 - (pointer.0 - offset_x) * ratio,
            pointer.1 - (pointer.1 - offset_y) * ratio,
        );
        self.offset = self.offset(stage);
    }

    pub fn zoom_wheel(&mut self, scroll_pixels: f32, pointer: (f32, f32), stage: (f32, f32)) {
        self.zoom_around((scroll_pixels * WHEEL_ZOOM_PER_PIXEL).exp(), pointer, stage);
    }

    pub fn step_in(&mut self, stage: (f32, f32)) {
        self.zoom_around(ZOOM_STEP, (stage.0 / 2., stage.1 / 2.), stage);
    }

    pub fn step_out(&mut self, stage: (f32, f32)) {
        self.zoom_around(1. / ZOOM_STEP, (stage.0 / 2., stage.1 / 2.), stage);
    }

    pub fn pan_by(&mut self, delta: (f32, f32), stage: (f32, f32)) {
        if !self.is_zoomed() {
            return;
        }
        let (offset_x, offset_y) = self.offset(stage);
        self.offset = (offset_x + delta.0, offset_y + delta.1);
        self.offset = self.offset(stage);
    }
}

pub fn load_presenter_mode(store: &store::Store) -> calling::PresenterMode {
    match store
        .meta(PRESENTER_MODE_META_KEY)
        .ok()
        .flatten()
        .as_deref()
    {
        Some("1") => calling::PresenterMode::Standout,
        Some(name) => calling::PresenterMode::from_name(name).unwrap_or_default(),
        None => calling::PresenterMode::default(),
    }
}

pub fn load_flag(store: &store::Store, key: &str) -> bool {
    store.meta(key).ok().flatten().as_deref() == Some("1")
}

#[derive(Default)]
pub struct ShareStage {
    pub view: ShareView,
    pub pan_from: Option<(f32, f32)>,
    pub popped: bool,
    pub bounds: Rc<Cell<(f32, f32, f32, f32)>>,
}

impl ShareStage {
    pub fn size(&self) -> (f32, f32) {
        let (_, _, width, height) = self.bounds.get();
        (width, height)
    }

    pub fn fit(&mut self) -> bool {
        let changed = self.view.is_zoomed() || self.pan_from.is_some();
        self.view.reset();
        self.pan_from = None;
        changed
    }

    pub fn pointer(&self, position: (f32, f32)) -> (f32, f32) {
        let (left, top, _, _) = self.bounds.get();
        (position.0 - left, position.1 - top)
    }

    pub fn end(&mut self) {
        self.fit();
        self.popped = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAGE: (f32, f32) = (800., 450.);

    #[test]
    fn zooming_keeps_the_point_under_the_pointer_still() {
        let mut view = ShareView::default();
        let pointer = (600., 100.);
        view.zoom_around(2., pointer, STAGE);
        let (offset_x, offset_y) = view.offset(STAGE);
        let content = (
            (pointer.0 - offset_x) / view.zoom(),
            (pointer.1 - offset_y) / view.zoom(),
        );
        assert!((content.0 - 600.).abs() < 0.01 && (content.1 - 100.).abs() < 0.01);
    }

    #[test]
    fn zoom_stays_between_one_and_four_times() {
        let mut view = ShareView::default();
        view.zoom_around(100., (400., 225.), STAGE);
        assert_eq!(view.zoom(), ZOOM_MAX);
        view.zoom_around(0.0001, (400., 225.), STAGE);
        assert!(!view.is_zoomed());
        assert_eq!(view.offset(STAGE), (0., 0.));
    }

    #[test]
    fn panning_never_leaves_the_content() {
        let mut view = ShareView::default();
        view.pan_by((50., 50.), STAGE);
        assert_eq!(view.offset(STAGE), (0., 0.));
        view.zoom_around(2., (0., 0.), STAGE);
        view.pan_by((-5000., -5000.), STAGE);
        assert_eq!(view.offset(STAGE), (-800., -450.));
        view.pan_by((5000., 5000.), STAGE);
        assert_eq!(view.offset(STAGE), (0., 0.));
    }

    #[test]
    fn keyboard_steps_zoom_around_the_center_and_zero_resets() {
        let mut view = ShareView::default();
        view.step_in(STAGE);
        view.step_in(STAGE);
        assert_eq!(view.percent(), 156);
        view.step_out(STAGE);
        assert_eq!(view.percent(), 125);
        view.reset();
        assert_eq!(view.percent(), 100);
    }

    #[test]
    fn the_presenter_mode_is_kept_and_an_old_standout_flag_still_counts() {
        use calling::PresenterMode;
        let store = store::Store::open_in_memory().unwrap();
        assert_eq!(load_presenter_mode(&store), PresenterMode::ContentOnly);
        let cases = [
            ("1", PresenterMode::Standout),
            ("0", PresenterMode::ContentOnly),
            (PresenterMode::Reporter.name(), PresenterMode::Reporter),
            ("from a newer version", PresenterMode::ContentOnly),
        ];
        for (text, mode) in cases {
            store.set_meta(PRESENTER_MODE_META_KEY, text).unwrap();
            assert_eq!(load_presenter_mode(&store), mode, "{text}");
        }
    }

    #[test]
    fn stage_fit_resets_zoom_and_active_pan() {
        let mut stage = ShareStage::default();
        stage.view.zoom_around(2., (400., 225.), STAGE);
        stage.pan_from = Some((120., 80.));

        assert!(stage.fit());
        assert_eq!(stage.view.zoom(), ZOOM_MIN);
        assert_eq!(stage.view.offset(STAGE), (0., 0.));
        assert_eq!(stage.pan_from, None);
        assert!(!stage.fit());
    }

    #[test]
    fn wheel_up_zooms_in_and_down_zooms_out() {
        let mut view = ShareView::default();
        view.zoom_wheel(120., (400., 225.), STAGE);
        assert!(view.zoom() > 1.);
        let zoomed = view.zoom();
        view.zoom_wheel(-60., (400., 225.), STAGE);
        assert!(view.zoom() < zoomed);
    }
}
