use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use calling::{ShareKind, ShareSource};
use gpui_kit::*;

use super::model::format_elapsed;
#[cfg(target_os = "linux")]
use super::overlay_layout::logical_work;
use super::overlay_layout::{
    BAR_POSITION_KEY, BorderVisibility, MINI_POSITION_KEY, bar_collapsed, bar_rect, border_rects,
    border_thickness, border_visibility, dropped_bar_offset, format_position, mini_rect,
    mini_work_area, parse_position,
};
use super::share_overlay::{
    GALLERY_POSITION_KEY, GalleryLayout, LocalShare, Monitor, Surface, excluded_from_capture,
    gallery_available_height, gallery_candidates, gallery_layout, gallery_rect,
    minimize_on_share_start, overlay_plan,
};
use crate::app_state::AppState;
use crate::notify::platform::{self, NativeHandle, ScreenRect, ShareGeometry, WorkArea};
use crate::views::call_mini_window::MiniWindowView;
use crate::views::call_pop_out::{POP_OUT_SIZE, SharePopOutView, pop_out_title};
use crate::views::call_share_gallery::ShareGalleryView;
use crate::views::call_window::{
    CALL_WINDOW_MIN_SIZE, CALL_WINDOW_SIZE, CallWindowView, call_window_title,
};
use crate::views::share_bar::{ShareBarView, ShareBorderView};

const TICK: Duration = Duration::from_millis(100);
const IDLE_TICK: Duration = Duration::from_millis(250);
const SLOW_TICK_EVERY: u32 = 5;
const BORDER_SIDES: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Role {
    Bar,
    Mini,
    Gallery,
    Border(usize),
}

impl Role {
    fn surface(self) -> Surface {
        match self {
            Role::Bar => Surface::ShareBar,
            Role::Mini => Surface::Mini,
            Role::Gallery => Surface::Gallery,
            Role::Border(_) => Surface::Border,
        }
    }
}

struct Placed {
    handle: AnyWindowHandle,
    native: Option<NativeHandle>,
    rect: Option<ScreenRect>,
    retry: Option<ScreenRect>,
    anchor: Option<NativeHandle>,
    visible: bool,
}

impl Placed {
    fn place(&mut self, rect: ScreenRect, cx: &mut App) {
        if self.rect == Some(rect) {
            return;
        }
        let Some(native) = self.native else {
            return;
        };
        match self.anchor {
            Some(_) => {
                platform::place_rect(native, rect.left, rect.top, rect.width(), rect.height())
            }
            None => platform::place(native, rect.left, rect.top, rect.width(), rect.height()),
        }
        // A mixed-DPI monitor transition can resize the native window during SetWindowPos.
        // Allow one correction per target, even if Windows permanently rounds its bounds.
        #[cfg(windows)]
        {
            if self.retry != Some(rect)
                && platform::window_rect(native).is_some_and(|actual| actual != rect)
            {
                self.retry = Some(rect);
                self.rect = None;
            } else {
                self.retry = None;
                self.rect = Some(rect);
            }
        }
        #[cfg(not(windows))]
        {
            self.rect = Some(rect);
        }
        // WM_SIZE arrives while the app is borrowed, so GPUI drops its own resize report.
        self.handle
            .update(cx, |_, window, cx| window.bounds_changed(cx))
            .ok();
    }

    fn set_visible(&mut self, visible: bool) {
        let Some(native) = self.native else {
            return;
        };
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if visible {
            platform::show_window_inactive(native);
        } else {
            platform::hide_window(native);
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct BarDrag {
    generation: u64,
    /// The app moves the bar itself (X11): the drag ends only on `end_bar_drag`, at mouse-up.
    pointer_driven: bool,
    ended: bool,
    start: Option<(i32, i32)>,
    seen: Option<(i32, i32)>,
    still_ticks: u32,
}

/// Where the platform moves the bar (a Windows caption drag), the drag has ended once the bar
/// moved and then stood still this long. A pause shorter than this keeps it going.
const BAR_DRAG_STILL_TICKS: u32 = 20;

struct ShareSession {
    started: Instant,
    source: Option<ShareSource>,
    geometry: Option<ShareGeometry>,
    /// Where the bar goes when the platform has no share geometry: the shared X11 monitor.
    /// Kept apart from `geometry` so Linux draws no share border it cannot keep out of capture.
    bar_work: Option<WorkArea>,
    minimize_checked: bool,
}

pub struct CallWindows {
    app: Entity<AppState>,
    main_native: Option<NativeHandle>,
    stage: Option<AnyWindowHandle>,
    stage_native: Option<NativeHandle>,
    stage_opening: bool,
    stage_closed_by_user: bool,
    stage_closed_call: Option<u64>,
    seen_viewing: Option<bool>,
    work_area: Option<WorkArea>,
    minimized: bool,
    windows: HashMap<Role, Placed>,
    opening: HashSet<Role>,
    share: Option<ShareSession>,
    pop_out: Option<AnyWindowHandle>,
    pop_out_opening: bool,
    pinned: bool,
    bar_idle_since: Instant,
    bar_collapsed: bool,
    shown_second: u64,
    /// Where the user dropped the bar: its centre from the work area's top centre, logical px.
    bar_offset: Option<(i32, i32)>,
    /// A drag of the bar is under way: started on its grip, ended by `end_bar_drag` or, where
    /// the platform moves the window itself, by the bar standing still.
    bar_drag: Option<BarDrag>,
    bar_drag_generation: u64,
    /// Where the bar's content starts inside its window: the client frame GPUI draws around it
    /// on Linux. Positions are those of the visible bar, so it is centred and kept on screen.
    bar_inset: (i32, i32),
    /// GPUI draws on X11, so RandR knows the monitors (not under Wayland or XWayland).
    on_x11: bool,
    /// GPUI's scale on the main window, to turn X11 pixels into logical ones.
    display_scale: f32,
    mini_saved: Option<(i32, i32)>,
    mini_seen: Option<(i32, i32)>,
    gallery_saved: Option<(i32, i32)>,
    gallery_seen: Option<(i32, i32)>,
    gallery_layout: GalleryLayout,
    speaker_only: bool,
    minimized_for_share: bool,
    ticks: u32,
}

fn display_work_area(cx: &App) -> Option<WorkArea> {
    let bounds = cx.primary_display()?.bounds();
    let left = f32::from(bounds.origin.x) as i32;
    let top = f32::from(bounds.origin.y) as i32;
    Some(WorkArea {
        left,
        top,
        right: left + f32::from(bounds.size.width) as i32,
        bottom: top + f32::from(bounds.size.height) as i32,
        scale: 1.,
    })
}

/// The monitor a share shows, in GPUI's logical units, where the platform has no share
/// geometry of its own: X11, whose single GPUI display spans every monitor.
#[cfg(target_os = "linux")]
fn monitor_work_area(kind: ShareKind, id: u64, scale: f32) -> Option<WorkArea> {
    let geometry = platform::x11_share_geometry(kind, id)?;
    Some(logical_work(geometry.work, scale))
}

#[cfg(not(target_os = "linux"))]
fn monitor_work_area(_kind: ShareKind, _id: u64, _scale: f32) -> Option<WorkArea> {
    None
}

#[cfg(target_os = "linux")]
fn on_x11(window: &Window) -> bool {
    platform::is_x11_window(window)
}

#[cfg(not(target_os = "linux"))]
fn on_x11(_window: &Window) -> bool {
    false
}

/// The bar window's rect for a visible bar at `bar`: the window starts `inset` earlier, by the
/// client frame drawn around the content.
fn window_rect_for_bar(bar: ScreenRect, inset: (i32, i32)) -> ScreenRect {
    ScreenRect {
        left: bar.left - inset.0,
        top: bar.top - inset.1,
        right: bar.right - inset.0,
        bottom: bar.bottom - inset.1,
    }
}

fn overlay_options(role: Role, rect: ScreenRect, scale: f32) -> WindowOptions {
    let bounds = Bounds::new(
        point(px(rect.left as f32 / scale), px(rect.top as f32 / scale)),
        size(
            px(rect.width() as f32 / scale),
            px(rect.height() as f32 / scale),
        ),
    );
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        // Linux: asked for server decorations (GPUI's default), KWin puts a title bar on the
        // popup. The window grows by the client frame instead (`Root::content_sized`).
        window_decorations: Some(WindowDecorations::Client),
        is_movable: matches!(role, Role::Bar | Role::Mini | Role::Gallery),
        is_resizable: false,
        is_minimizable: false,
        window_background: match role {
            Role::Border(_) => WindowBackgroundAppearance::Opaque,
            Role::Bar | Role::Mini | Role::Gallery => WindowBackgroundAppearance::Transparent,
        },
        ..Default::default()
    }
}

impl CallWindows {
    /// Points at a main window reopened from the tray.
    pub fn attach_main_window(&mut self, window: &Window) {
        self.main_native = platform::native_handle(window);
        self.display_scale = window.scale_factor();
        self.on_x11 = on_x11(window);
    }

    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let saved_position = |key: &str, cx: &App| {
            app.read(cx)
                .store
                .meta(key)
                .ok()
                .flatten()
                .and_then(|text| parse_position(&text))
        };
        let mini_saved = saved_position(MINI_POSITION_KEY, cx);
        let gallery_saved = saved_position(GALLERY_POSITION_KEY, cx);
        let bar_saved = saved_position(BAR_POSITION_KEY, cx);
        let windows = CallWindows {
            app,
            main_native: platform::native_handle(window),
            stage: None,
            stage_native: None,
            stage_opening: false,
            stage_closed_by_user: false,
            stage_closed_call: None,
            seen_viewing: None,
            work_area: None,
            minimized: false,
            windows: HashMap::new(),
            opening: HashSet::new(),
            share: None,
            pop_out: None,
            pop_out_opening: false,
            pinned: false,
            bar_idle_since: Instant::now(),
            bar_collapsed: false,
            shown_second: 0,
            bar_offset: bar_saved,
            bar_drag: None,
            bar_drag_generation: 0,
            bar_inset: (0, 0),
            on_x11: on_x11(window),
            display_scale: window.scale_factor(),
            mini_saved,
            mini_seen: None,
            gallery_saved,
            gallery_seen: None,
            gallery_layout: gallery_layout(0, true, f32::MAX),
            speaker_only: false,
            minimized_for_share: false,
            ticks: 0,
        };
        cx.spawn(async move |this, cx| {
            let mut pause = TICK;
            loop {
                cx.background_executor().timer(pause).await;
                match this.update(cx, |windows, cx| windows.tick(cx)) {
                    Ok(next_pause) => pause = next_pause,
                    Err(_) => break,
                }
            }
        })
        .detach();
        windows
    }

    pub fn app(&self) -> &Entity<AppState> {
        &self.app
    }

    /// The call windows show the call of the org that holds it.
    pub fn follow(&mut self, app: &Entity<AppState>) {
        self.app = app.clone();
    }

    pub fn pinned(&self) -> bool {
        self.pinned
    }

    pub fn bar_collapsed(&self) -> bool {
        self.bar_collapsed
    }

    pub fn gallery_layout(&self) -> GalleryLayout {
        self.gallery_layout
    }

    pub fn sharing(&self) -> bool {
        self.share.is_some()
    }

    pub fn toggle_speaker_only(&mut self, cx: &mut Context<Self>) {
        self.speaker_only = !self.speaker_only;
        cx.notify();
    }

    pub fn share_text(&self) -> String {
        let Some(session) = &self.share else {
            return String::new();
        };
        let what = match session.source.as_ref().map(|source| source.kind) {
            Some(ShareKind::Window) => "window",
            _ => "screen",
        };
        format!(
            "Sharing {what} {}",
            format_elapsed(session.started.elapsed())
        )
    }

    pub fn toggle_pin(&mut self, cx: &mut Context<Self>) {
        self.pinned = !self.pinned;
        self.bar_idle_since = Instant::now();
        cx.notify();
    }

    pub fn wake_bar(&mut self, cx: &mut Context<Self>) {
        self.bar_idle_since = Instant::now();
        if self.bar_collapsed {
            self.bar_collapsed = false;
            cx.notify();
        }
    }

    pub fn return_to_call(&mut self, cx: &mut Context<Self>) {
        self.raise_stage(cx);
        self.app.update(cx, |state, cx| state.show_call(true, cx));
    }

    fn raise_stage(&mut self, cx: &mut Context<Self>) {
        if let Some(native) = self.stage_native {
            platform::restore_and_raise(native);
        }
        if let Some(stage) = self.stage {
            stage
                .update(cx, |_, window, _| window.activate_window())
                .ok();
        }
    }

    fn stage_wanted(&self, cx: &App) -> bool {
        let state = self.app.read(cx);
        state.call.is_some() || state.call_end.is_some() || state.prejoin.is_some()
    }

    fn sync_stage(&mut self, cx: &mut Context<Self>) {
        let wanted = self.stage_wanted(cx);
        let current_call = self.app.read(cx).call.as_ref().map(|call| call.id);
        let another_call = current_call.is_some() && current_call != self.stage_closed_call;
        if self.stage_closed_by_user && !another_call {
            if !wanted {
                self.stage_closed_by_user = false;
            } else if current_call.is_none() {
                self.app.update(cx, |state, cx| state.dismiss_call_end(cx));
            }
            return;
        }
        self.stage_closed_by_user = false;
        match (wanted, self.stage) {
            (true, None) => self.open_stage(cx),
            (false, Some(stage)) => {
                self.forget_stage();
                stage.update(cx, |_, window, _| window.remove_window()).ok();
            }
            (true, Some(stage)) => {
                if stage.update(cx, |_, _, _| ()).is_err() {
                    self.forget_stage();
                    self.stage_closed_by_user = true;
                    self.stage_closed_call = current_call;
                }
            }
            (false, None) => {}
        }
    }

    fn forget_stage(&mut self) {
        self.stage = None;
        self.stage_native = None;
        self.minimized = false;
        self.minimized_for_share = false;
        self.seen_viewing = None;
    }

    fn open_stage(&mut self, cx: &mut Context<Self>) {
        if self.stage_opening {
            return;
        }
        self.stage_opening = true;
        let controller = cx.entity();
        let app = self.app.clone();
        let mut options = crate::views::title_bar::window_options();
        options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(CALL_WINDOW_SIZE.0), px(CALL_WINDOW_SIZE.1)),
            cx,
        )));
        options.window_min_size =
            Some(size(px(CALL_WINDOW_MIN_SIZE.0), px(CALL_WINDOW_MIN_SIZE.1)));
        if let Some(titlebar) = options.titlebar.as_mut() {
            titlebar.title = Some(call_window_title(self.app.read(cx)).into());
        }
        // open_window draws right away, and the view reads the app entity while rendering.
        cx.defer(move |cx| {
            let opened = gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| CallWindowView::new(app, window, cx))
            });
            let stage = opened.ok().map(|(handle, _)| handle);
            let native = stage.and_then(|stage| {
                stage
                    .update(cx, |_, window, _| platform::native_handle(window))
                    .ok()
                    .flatten()
            });
            controller.update(cx, |this, _| {
                this.stage_opening = false;
                this.stage = stage;
                this.stage_native = native;
            });
        });
    }

    fn sync_viewing(&mut self, cx: &mut Context<Self>) {
        let Some(viewing) = self.app.read(cx).call.as_ref().map(|call| call.viewing) else {
            return;
        };
        let Some(stage) = self.stage else {
            return;
        };
        match self.seen_viewing {
            Some(seen) if seen == viewing => {
                if self.stage_native.is_some() && viewing == self.minimized {
                    self.seen_viewing = Some(!viewing);
                    self.app
                        .update(cx, |state, cx| state.show_call(!viewing, cx));
                }
            }
            _ => {
                self.seen_viewing = Some(viewing);
                if viewing && self.minimized {
                    self.raise_stage(cx);
                } else if !viewing && !self.minimized {
                    stage
                        .update(cx, |_, window, _| window.minimize_window())
                        .ok();
                }
            }
        }
    }

    fn idle(&self, cx: &App) -> bool {
        !self.stage_wanted(cx)
            && self.stage.is_none()
            && !self.stage_opening
            && !self.stage_closed_by_user
            && self.share.is_none()
            && self.windows.is_empty()
            && self.opening.is_empty()
    }

    fn tick(&mut self, cx: &mut Context<Self>) -> Duration {
        if self.idle(cx) {
            return IDLE_TICK;
        }
        self.ticks = self.ticks.wrapping_add(1);
        let slow = self.ticks % SLOW_TICK_EVERY == 0;
        self.sync_stage(cx);
        self.refresh_stage_window();
        self.sync_viewing(cx);
        self.sync_share(slow, cx);
        self.sync_pop_out(cx);
        self.sync_monitor(cx);
        if slow {
            self.track_position(Role::Mini, cx);
            self.track_position(Role::Gallery, cx);
        }
        TICK
    }

    fn refresh_stage_window(&mut self) {
        let Some(native) = self.stage_native.or(self.main_native) else {
            return;
        };
        let minimized = self.stage_native.is_some_and(platform::window_minimized);
        if self.minimized && !minimized {
            self.minimized_for_share = false;
        }
        self.minimized = minimized;
        if !self.minimized {
            self.work_area = platform::work_area(native).or(self.work_area);
        }
    }

    fn portal_picker(&self, cx: &App) -> bool {
        self.app
            .read(cx)
            .call
            .as_ref()
            .is_some_and(|call| call.model.uses_portal_picker())
    }

    fn sync_share(&mut self, refresh_geometry: bool, cx: &mut Context<Self>) {
        let Some(source) = self
            .app
            .read(cx)
            .call
            .as_ref()
            .and_then(|call| call.model.local_share_source.clone())
        else {
            self.end_share(cx);
            return;
        };
        let mut refresh_geometry = refresh_geometry;
        if self.share.is_none() {
            self.bar_idle_since = Instant::now();
            self.share = Some(ShareSession {
                started: Instant::now(),
                source: None,
                geometry: None,
                bar_work: None,
                minimize_checked: false,
            });
            refresh_geometry = true;
        }
        let Some(session) = self.share.as_mut() else {
            return;
        };
        let new_source = session.source.as_ref() != Some(&source);
        refresh_geometry |= new_source;
        session.source = Some(source);
        let shared_window = session
            .source
            .as_ref()
            .filter(|source| source.kind == ShareKind::Window)
            .map(|source| source.id as NativeHandle);
        if refresh_geometry || shared_window.is_some() {
            session.geometry = session
                .source
                .as_ref()
                .and_then(|source| platform::share_geometry(source.kind, source.id));
        }
        // Once per source: an open bar does not follow on Linux, where this is used.
        if new_source && session.geometry.is_none() && self.on_x11 {
            let scale = self.display_scale;
            session.bar_work = session
                .source
                .as_ref()
                .and_then(|source| monitor_work_area(source.kind, source.id, scale));
        }
        let geometry = session.geometry;
        let bar_work = session.bar_work;
        let elapsed_seconds = session.started.elapsed().as_secs();
        let check_minimize = !std::mem::replace(&mut session.minimize_checked, true);
        if check_minimize {
            self.minimize_for_share(geometry.map(|geometry| geometry.target), cx);
        }
        let Some(work) = geometry
            .map(|geometry| geometry.work)
            .or(bar_work)
            .or(self.work_area)
            .or_else(|| display_work_area(cx))
        else {
            return;
        };
        let can_collapse = self
            .windows
            .get(&Role::Bar)
            .is_some_and(|placed| placed.native.is_some());
        let collapsed = can_collapse
            && self.bar_drag.is_none()
            && bar_collapsed(self.pinned, self.bar_idle_since.elapsed());
        if collapsed != self.bar_collapsed || elapsed_seconds != self.shown_second {
            self.bar_collapsed = collapsed;
            self.shown_second = elapsed_seconds;
            cx.notify();
        }
        // While the user drags the bar nothing places it; the drop decides where it stays.
        if !self.follow_bar_drag(work, cx) {
            let rect =
                window_rect_for_bar(bar_rect(work, collapsed, self.bar_offset), self.bar_inset);
            self.ensure_window(Role::Bar, rect, work.scale, true, cx);
        }
        match border_visibility(shared_window.is_some(), geometry.is_some()) {
            BorderVisibility::Show => {
                let thickness = border_thickness(work.scale);
                let rects = geometry.map(|geometry| border_rects(geometry.target, thickness));
                for (side, rect) in rects.into_iter().flatten().enumerate() {
                    if let Some(placed) = self.windows.get_mut(&Role::Border(side)) {
                        placed.anchor = shared_window;
                        placed.set_visible(true);
                    }
                    self.ensure_window(Role::Border(side), rect, work.scale, true, cx);
                }
                self.restack_borders(shared_window);
            }
            BorderVisibility::Hide => {
                for side in 0..BORDER_SIDES {
                    if let Some(placed) = self.windows.get_mut(&Role::Border(side)) {
                        placed.set_visible(false);
                    }
                }
            }
            BorderVisibility::Close => self.close_borders(cx),
        }
    }

    /// The grip of the bar was pressed: a drag starts, and the bar stays expanded during it.
    /// `pointer_driven` when the app moves the bar itself until mouse-up (X11). The returned
    /// generation ends exactly this drag.
    pub fn begin_bar_drag(&mut self, pointer_driven: bool, cx: &mut Context<Self>) -> u64 {
        self.bar_drag_generation = self.bar_drag_generation.wrapping_add(1);
        self.bar_drag = Some(BarDrag {
            generation: self.bar_drag_generation,
            pointer_driven,
            ..BarDrag::default()
        });
        self.wake_bar(cx);
        self.bar_drag_generation
    }

    /// Whether drag `generation` is still the one under way (the share or bar may be gone).
    pub fn bar_drag_current(&self, generation: u64) -> bool {
        self.bar_drag
            .is_some_and(|drag| drag.generation == generation)
    }

    /// The mouse button is up after a drag the app moved itself: the next tick takes the drop.
    pub fn end_bar_drag(&mut self, generation: u64) {
        if let Some(drag) = self.bar_drag.as_mut()
            && drag.generation == generation
        {
            drag.ended = true;
        }
    }

    /// The bar view measured where its content starts inside the window, in logical px.
    pub fn set_bar_inset(&mut self, inset: (i32, i32)) {
        self.bar_inset = inset;
    }

    /// The visible bar's top-left as the platform sees it, in the units of `work`.
    fn bar_position(&self, work: WorkArea, cx: &mut Context<Self>) -> Option<(i32, i32)> {
        let placed = self.windows.get(&Role::Bar)?;
        let (left, top) = match placed.native.and_then(platform::window_rect) {
            Some(rect) => (rect.left, rect.top),
            None => {
                let origin = placed
                    .handle
                    .update(cx, |_, window, _| window.bounds().origin)
                    .ok()?;
                (
                    (f32::from(origin.x) * work.scale).round() as i32,
                    (f32::from(origin.y) * work.scale).round() as i32,
                )
            }
        };
        Some((left + self.bar_inset.0, top + self.bar_inset.1))
    }

    /// `true` while a drag of the bar is under way. A drop where the bar really moved becomes
    /// the offset of later placements (kept on the monitor) and is saved for the next share.
    /// A press without a move, or a position the platform does not report (Wayland), keeps
    /// the old place.
    fn follow_bar_drag(&mut self, work: WorkArea, cx: &mut Context<Self>) -> bool {
        let Some(mut drag) = self.bar_drag else {
            return false;
        };
        let position = self.bar_position(work, cx);
        if drag.start.is_none() {
            drag.start = position;
        }
        let still = position.is_some() && drag.seen == position;
        drag.seen = position;
        drag.still_ticks = if still { drag.still_ticks + 1 } else { 0 };
        let done = if drag.pointer_driven {
            drag.ended
        } else {
            drag.still_ticks >= BAR_DRAG_STILL_TICKS
        };
        if !done {
            self.bar_drag = Some(drag);
            return true;
        }
        self.bar_drag = None;
        let Some(position) = position.filter(|position| drag.start != Some(*position)) else {
            return false;
        };
        let offset = dropped_bar_offset(work, position);
        if self.bar_offset != Some(offset) {
            self.bar_offset = Some(offset);
            let _ = self
                .app
                .read(cx)
                .store
                .set_meta(BAR_POSITION_KEY, &format_position(offset.0, offset.1));
        }
        false
    }

    fn local_share_mode(&self) -> LocalShare {
        let kind = self
            .share
            .as_ref()
            .and_then(|session| session.source.as_ref())
            .map(|source| source.kind);
        LocalShare::of(kind, self.share.is_some())
    }

    fn minimize_for_share(&mut self, shared: Option<ScreenRect>, cx: &mut Context<Self>) {
        let Some(native) = self.stage_native.filter(|_| !self.minimized) else {
            return;
        };
        if !minimize_on_share_start(
            self.local_share_mode(),
            platform::window_rect(native),
            shared,
            self.portal_picker(cx),
        ) {
            return;
        }
        self.minimized_for_share = true;
        if let Some(stage) = self.stage {
            stage
                .update(cx, |_, window, _| window.minimize_window())
                .ok();
        }
    }

    fn end_share(&mut self, cx: &mut Context<Self>) {
        if self.share.take().is_none() {
            return;
        }
        if std::mem::take(&mut self.minimized_for_share) && self.minimized {
            // Screen share auto-minimized the call window; restore it fully.
            self.return_to_call(cx);
        } else {
            // Window share (or screen share with no overlap): window was never
            // minimized, but still needs to come to the front.
            self.raise_stage(cx);
        }
        self.bar_collapsed = false;
        self.bar_drag = None;
        self.close(Role::Bar, cx);
        self.close_borders(cx);
    }

    fn close_borders(&mut self, cx: &mut Context<Self>) {
        for side in 0..BORDER_SIDES {
            self.close(Role::Border(side), cx);
        }
    }

    fn sync_pop_out(&mut self, cx: &mut Context<Self>) {
        let wanted = self
            .app
            .read(cx)
            .call
            .as_ref()
            .is_some_and(|call| call.share_stage.popped && call.model.screen_sharer.is_some());
        match (wanted, self.pop_out) {
            (true, None) => self.open_pop_out(cx),
            (false, Some(handle)) => {
                self.pop_out = None;
                handle
                    .update(cx, |_, window, _| window.remove_window())
                    .ok();
            }
            (true, Some(handle)) => {
                if handle.update(cx, |_, _, _| ()).is_err() {
                    self.pop_out = None;
                    self.app
                        .update(cx, |state, cx| state.return_stage_from_pop_out(cx));
                }
            }
            (false, None) => {}
        }
    }

    fn open_pop_out(&mut self, cx: &mut Context<Self>) {
        if self.pop_out_opening {
            return;
        }
        self.pop_out_opening = true;
        let controller = cx.entity();
        let app = self.app.clone();
        let source_size = app
            .read(cx)
            .call
            .as_ref()
            .and_then(|call| {
                call.pictures
                    .live(&calling::VideoKey::Screen, Instant::now())
            })
            .map(|image| {
                let pixels = image.size(0);
                (pixels.width.0 as f32, pixels.height.0 as f32)
            });
        let limit = display_work_area(cx)
            .map(|work| {
                (
                    POP_OUT_SIZE
                        .0
                        .min((work.right - work.left) as f32 / work.scale * 0.9),
                    POP_OUT_SIZE
                        .1
                        .min((work.bottom - work.top) as f32 / work.scale * 0.9),
                )
            })
            .unwrap_or(POP_OUT_SIZE);
        let (width, height) = crate::call::contain_size(limit, source_size.unwrap_or((16., 9.)));
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(width), px(height)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some(pop_out_title().into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        // open_window draws right away, and the view reads the app entity while rendering.
        cx.defer(move |cx| {
            let opened = gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    SharePopOutView::new(app, source_size.is_none().then_some(limit), window, cx)
                })
            });
            controller.update(cx, |this, _| {
                this.pop_out_opening = false;
                this.pop_out = opened.ok().map(|(handle, _)| handle);
            });
        });
    }

    fn sync_monitor(&mut self, cx: &mut Context<Self>) {
        let in_call = self.app.read(cx).call.is_some();
        let plan = overlay_plan(
            in_call,
            self.local_share_mode(),
            self.minimized,
            self.speaker_only,
        );
        let work = self.work_area.or_else(|| display_work_area(cx));
        match (plan.monitor, work) {
            (Monitor::Mini, Some(main_work)) => {
                self.close(Role::Gallery, cx);
                let work = mini_work_area(main_work, self.mini_saved, platform::work_area_at);
                let rect = mini_rect(work, self.mini_saved);
                self.ensure_window(Role::Mini, rect, work.scale, false, cx);
            }
            (Monitor::Gallery, Some(main_work)) => {
                self.close(Role::Mini, cx);
                self.place_gallery(main_work, cx);
            }
            _ => {
                self.close(Role::Mini, cx);
                self.close(Role::Gallery, cx);
            }
        }
    }

    fn place_gallery(&mut self, main_work: WorkArea, cx: &mut Context<Self>) {
        let work = mini_work_area(main_work, self.gallery_saved, platform::work_area_at);
        let (others, self_tile) = self.app.read(cx).call.as_ref().map_or((0, true), |call| {
            (
                gallery_candidates(&call.model).len(),
                !call.model.view.hide_me,
            )
        });
        let layout = gallery_layout(others, self_tile, gallery_available_height(work));
        if layout != self.gallery_layout {
            self.gallery_layout = layout;
            cx.notify();
        }
        let origin = self
            .windows
            .get(&Role::Gallery)
            .and_then(|placed| placed.native)
            .and_then(platform::window_rect)
            .map(|rect| (rect.left, rect.top))
            .or(self.gallery_saved);
        let rect = gallery_rect(work, layout, origin);
        match self.windows.get_mut(&Role::Gallery) {
            Some(placed) => {
                let size = |rect: ScreenRect| (rect.width(), rect.height());
                if placed.rect.map(size) != Some(size(rect)) {
                    placed.place(rect, cx);
                }
            }
            None => self.open(Role::Gallery, rect, work.scale, cx),
        }
    }

    fn track_position(&mut self, role: Role, cx: &mut Context<Self>) {
        let Some(native) = self.windows.get(&role).and_then(|placed| placed.native) else {
            return;
        };
        let Some(rect) = platform::window_rect(native) else {
            return;
        };
        let (key, saved, seen) = match role {
            Role::Mini => (MINI_POSITION_KEY, &mut self.mini_saved, &mut self.mini_seen),
            Role::Gallery => (
                GALLERY_POSITION_KEY,
                &mut self.gallery_saved,
                &mut self.gallery_seen,
            ),
            Role::Bar | Role::Border(_) => return,
        };
        let position = (rect.left, rect.top);
        let settled = *seen == Some(position);
        *seen = Some(position);
        if settled && *saved != Some(position) {
            *saved = Some(position);
            let _ = self
                .app
                .read(cx)
                .store
                .set_meta(key, &format_position(position.0, position.1));
        }
    }

    fn restack_borders(&self, shared_window: Option<NativeHandle>) {
        let Some(shared) = shared_window else {
            return;
        };
        let group: Vec<NativeHandle> = (0..BORDER_SIDES)
            .filter_map(|side| self.windows.get(&Role::Border(side))?.native)
            .collect();
        platform::stack_group_above(shared, &group);
    }

    fn ensure_window(
        &mut self,
        role: Role,
        rect: ScreenRect,
        scale: f32,
        follow: bool,
        cx: &mut Context<Self>,
    ) {
        match self.windows.get_mut(&role) {
            Some(placed) => {
                if placed.rect.is_none() || follow && placed.rect != Some(rect) {
                    placed.place(rect, cx);
                }
            }
            None => self.open(role, rect, scale, cx),
        }
    }

    fn close(&mut self, role: Role, cx: &mut Context<Self>) {
        if let Some(placed) = self.windows.remove(&role) {
            placed
                .handle
                .update(cx, |_, window, _| window.remove_window())
                .ok();
        }
    }

    fn open(&mut self, role: Role, rect: ScreenRect, scale: f32, cx: &mut Context<Self>) {
        if !self.opening.insert(role) {
            return;
        }
        let controller = cx.entity();
        let options = overlay_options(role, rect, scale);
        // open_window draws right away, and the views read this entity while rendering.
        cx.defer(move |cx| {
            let view_controller = controller.clone();
            let opened = cx.open_window(options, move |window, cx| {
                let view: AnyView = match role {
                    Role::Bar => cx.new(|cx| ShareBarView::new(view_controller, cx)).into(),
                    Role::Mini => cx.new(|cx| MiniWindowView::new(view_controller, cx)).into(),
                    Role::Gallery => cx
                        .new(|cx| ShareGalleryView::new(view_controller, cx))
                        .into(),
                    Role::Border(_) => cx.new(|_| ShareBorderView).into(),
                };
                cx.new(|cx| {
                    base::Root::new(view, window, cx)
                        .content_sized()
                        .bg(transparent_black())
                })
            });
            let placed = opened.ok().map(|handle| {
                let handle = AnyWindowHandle::from(handle);
                let native = handle
                    .update(cx, |_, window, _| platform::native_handle(window))
                    .ok()
                    .flatten();
                if let Some(native) = native {
                    platform::prepare_toast_window(native);
                    if excluded_from_capture(role.surface()) {
                        platform::exclude_from_capture(native);
                    }
                }
                if matches!(role, Role::Border(_)) {
                    handle
                        .update(cx, |_, window, _| {
                            platform::make_window_click_through(window)
                        })
                        .ok();
                }
                Placed {
                    handle,
                    native,
                    rect: None,
                    retry: None,
                    anchor: None,
                    visible: true,
                }
            });
            controller.update(cx, |this, _| {
                this.opening.remove(&role);
                if let Some(placed) = placed {
                    this.windows.insert(role, placed);
                }
            });
        });
    }
}
