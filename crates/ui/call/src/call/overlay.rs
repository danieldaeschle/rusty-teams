use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use calling::{ShareKind, ShareSource};
use gpui_kit::*;

use super::model::format_elapsed;
use super::overlay_layout::{
    BorderVisibility, MINI_POSITION_KEY, bar_collapsed, bar_rect, border_rects, border_thickness,
    border_visibility, format_position, mini_rect, mini_work_area, parse_position,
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
    CALL_WINDOW_MIN_SIZE, CALL_WINDOW_SIZE, CallWindowView, MeetingPreviewWindow, call_window_title,
};
use crate::views::share_bar::{ShareBarView, ShareBorderView};

const TICK: Duration = Duration::from_millis(100);
const IDLE_TICK: Duration = Duration::from_millis(250);
const SLOW_TICK_EVERY: u32 = 5;
const BORDER_SIDES: usize = 4;
const BAR_FOCUS_WAIT: Duration = Duration::from_secs(1);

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
    #[cfg(windows)]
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

/// Whether the keyboard is in the share bar.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum BarFocus {
    #[default]
    Elsewhere,
    /// Asked for, and the window is not active yet. On Linux it may never be.
    Wanted(Instant),
    /// The bar stays open.
    Held,
}

struct ShareSession {
    started: Instant,
    source: Option<ShareSource>,
    geometry: Option<ShareGeometry>,
    minimize_checked: bool,
}

struct PreviewOwner {
    app: Entity<AppState>,
    id: u64,
}

impl PreviewOwner {
    fn pending(&self, cx: &App) -> bool {
        self.app
            .read(cx)
            .prejoin
            .as_ref()
            .is_some_and(|join| join.separate_window && join.id == self.id)
    }
}

pub struct CallWindows {
    app: Entity<AppState>,
    main_native: Option<NativeHandle>,
    stage: Option<AnyWindowHandle>,
    preview: Option<(PreviewOwner, AnyWindowHandle)>,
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
    bar_focus: BarFocus,
    /// Escape in the bar leads back there.
    bar_came_from: Option<AnyWindowHandle>,
    shown_second: u64,
    mini_saved: Option<(i32, i32)>,
    mini_seen: Option<(i32, i32)>,
    gallery_saved: Option<(i32, i32)>,
    gallery_seen: Option<(i32, i32)>,
    gallery_layout: GalleryLayout,
    speaker_only: bool,
    mini_hidden_call: Option<u64>,
    minimized_for_share: bool,
    ticks: u32,
}

/// The main display, or on Wayland, which names none, the top-left one: without a work
/// area the share bar never opens. The compositor places it there, so only the size counts.
fn display_work_area(cx: &App) -> Option<WorkArea> {
    let bounds = match cx.primary_display() {
        Some(display) => display.bounds(),
        None => top_left(cx.displays().iter().map(|display| display.bounds()))?,
    };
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

/// The display nearest the top-left corner, so the choice does not depend on list order.
fn top_left(displays: impl Iterator<Item = Bounds<Pixels>>) -> Option<Bounds<Pixels>> {
    displays.min_by(|a, b| {
        (f32::from(a.origin.y), f32::from(a.origin.x))
            .partial_cmp(&(f32::from(b.origin.y), f32::from(b.origin.x)))
            .unwrap_or(std::cmp::Ordering::Equal)
    })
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
        is_movable: matches!(role, Role::Mini | Role::Gallery),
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
        self.main_native = platform::call_window_handle(window);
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
        let windows = CallWindows {
            app,
            main_native: platform::call_window_handle(window),
            stage: None,
            preview: None,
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
            bar_focus: BarFocus::default(),
            bar_came_from: None,
            shown_second: 0,
            mini_saved,
            mini_seen: None,
            gallery_saved,
            gallery_seen: None,
            gallery_layout: gallery_layout(0, true, f32::MAX),
            speaker_only: false,
            mini_hidden_call: None,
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
        if self.app.entity_id() != app.entity_id() {
            self.mini_hidden_call = None;
        }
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
        if self.speaker_only {
            self.mini_hidden_call = None;
        }
        cx.notify();
    }

    pub fn hide_mini(
        &mut self,
        expected_app: EntityId,
        expected_call: u64,
        cx: &mut Context<Self>,
    ) {
        if self.app.entity_id() != expected_app {
            return;
        }
        let current_call = self.app.read(cx).call.as_ref().map(|call| call.id);
        if current_call != Some(expected_call) {
            return;
        }
        if self.mini_hidden_call != Some(expected_call) {
            self.mini_hidden_call = Some(expected_call);
            let controller = cx.entity();
            // Defer closing until GPUI returns the mini window to App::windows after click dispatch.
            cx.defer(move |cx| {
                controller.update(cx, |this, cx| this.sync_monitor(cx));
            });
            cx.notify();
        }
    }

    pub fn share_text(&self) -> String {
        let Some(session) = &self.share else {
            return String::new();
        };
        let what = match session.source.as_ref().map(|source| source.kind) {
            Some(ShareKind::Window) => "window",
            Some(ShareKind::Camera) => "camera",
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

    fn sync_bar_focus(&mut self, cx: &mut Context<Self>) {
        let wanted = self
            .app
            .update(cx, |state, _| std::mem::take(&mut state.focus_share_bar));
        if matches!(self.bar_focus, BarFocus::Wanted(since) if since.elapsed() > BAR_FOCUS_WAIT) {
            self.bar_left(cx);
        }
        let Some(bar) = self.windows.get(&Role::Bar).filter(|_| wanted) else {
            return;
        };
        let (handle, native) = (bar.handle, bar.native);
        if self.bar_focus != BarFocus::Held {
            self.bar_came_from = cx.active_window().filter(|window| *window != handle);
            self.bar_focus = BarFocus::Wanted(Instant::now());
        }
        self.wake_bar(cx);
        if let Some(native) = native {
            platform::set_activatable(native, true);
        }
        handle
            .update(cx, |_, window, _| window.activate_window())
            .ok();
        cx.notify();
    }

    /// Whether the bar should take the keyboard now that its window is active.
    pub fn take_bar_focus(&mut self) -> bool {
        let wanted = matches!(self.bar_focus, BarFocus::Wanted(_));
        if wanted {
            self.bar_focus = BarFocus::Held;
        }
        wanted
    }

    pub fn bar_focused(&self) -> bool {
        self.bar_focus == BarFocus::Held
    }

    /// The window of the bar is no longer active, or never became it.
    pub fn bar_left(&mut self, cx: &mut Context<Self>) {
        self.bar_focus = BarFocus::Elsewhere;
        self.bar_came_from = None;
        self.bar_idle_since = Instant::now();
        if let Some(native) = self.windows.get(&Role::Bar).and_then(|bar| bar.native) {
            platform::set_activatable(native, false);
        }
        cx.notify();
    }

    /// Back to the window the keyboard came from, or to the call when that is gone.
    pub fn leave_bar(&mut self, cx: &mut Context<Self>) {
        if !self.bar_focused() {
            return;
        }
        let returned = self.bar_came_from.is_some_and(|window| {
            window
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        });
        if !returned {
            self.raise_stage(cx);
        }
    }

    pub fn return_to_call(&mut self, cx: &mut Context<Self>) {
        self.mini_hidden_call = None;
        if self.stage.is_none() && self.call_goes_on(cx) {
            self.stage_closed_by_user = false;
            self.sync_stage(cx);
        }
        self.raise_stage(cx);
        self.app.update(cx, |state, cx| state.show_call(true, cx));
    }

    fn take_raise_request(&self, cx: &mut Context<Self>) -> bool {
        self.app
            .update(cx, |state, _| std::mem::take(&mut state.raise_call_window))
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
        state.call.is_some()
            || state.call_end.is_some()
            || state
                .prejoin
                .as_ref()
                .is_some_and(|pending| !pending.separate_window)
    }

    fn sync_stage(&mut self, cx: &mut Context<Self>) {
        let wanted = self.stage_wanted(cx);
        let current_call = self.app.read(cx).call.as_ref().map(|call| call.id);
        let another_call = current_call.is_some() && current_call != self.stage_closed_call;
        // Closing a preview cancels its pending join synchronously. Any
        // preview still requested at the next tick belongs to a new join.
        if self.stage_closed_by_user && !another_call && self.app.read(cx).prejoin.is_none() {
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
                // Checking `windows()` instead of `stage.update(...)` avoids treating a
                // temporarily borrowed window as closed.
                if !cx.windows().contains(&stage) {
                    self.forget_stage();
                    // Closing the window leaves the call. A window that went away by itself comes
                    // back: the call goes on without a way to hang up.
                    if self.call_goes_on(cx) {
                        self.app
                            .read(cx)
                            .diagnostics
                            .record("calls: the call window was gone, opening it again");
                        self.open_stage(cx);
                        return;
                    }
                    self.stage_closed_by_user = true;
                    self.stage_closed_call = current_call;
                }
            }
            (false, None) => {}
        }
    }

    fn call_goes_on(&self, cx: &App) -> bool {
        (self.app.read(cx).call.as_ref()).is_some_and(|call| !call.pending_leave)
    }

    fn forget_stage(&mut self) {
        self.stage = None;
        self.stage_native = None;
        self.minimized = false;
        self.mini_hidden_call = None;
        self.minimized_for_share = false;
        self.seen_viewing = None;
    }

    fn stage_options(title: String, cx: &App) -> WindowOptions {
        let mut options = crate::views::title_bar::window_options();
        options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(CALL_WINDOW_SIZE.0), px(CALL_WINDOW_SIZE.1)),
            cx,
        )));
        options.window_min_size =
            Some(size(px(CALL_WINDOW_MIN_SIZE.0), px(CALL_WINDOW_MIN_SIZE.1)));
        if let Some(titlebar) = options.titlebar.as_mut() {
            titlebar.title = Some(title.into());
        }
        options
    }

    fn sync_preview(&mut self, cx: &mut Context<Self>) {
        // The stage follows the home org again when a guest call ends.
        // Its preview still belongs to the guest until Join or Cancel.
        if self.stage_opening
            || self
                .preview
                .as_ref()
                .is_some_and(|(owner, _)| owner.pending(cx))
        {
            return;
        }
        if let Some((_, handle)) = self.preview.take() {
            handle
                .update(cx, |_, window, _| window.remove_window())
                .ok();
        }
        let Some(pending) = self
            .app
            .read(cx)
            .prejoin
            .as_ref()
            .filter(|pending| pending.separate_window)
            .cloned()
        else {
            return;
        };
        let options = Self::stage_options(pending.join.title.clone(), cx);
        let app = self.app.clone();
        let id = pending.id;
        match gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| MeetingPreviewWindow::new(app, &pending, window, cx))
        }) {
            Ok((handle, _)) => {
                self.preview = Some((
                    PreviewOwner {
                        app: self.app.clone(),
                        id,
                    },
                    handle,
                ))
            }
            Err(error) => {
                self.app
                    .read(cx)
                    .diagnostics
                    .record(format!("meeting preview window: {error}"));
                self.app.update(cx, |state, cx| {
                    state.cancel_prejoin(id, cx);
                    let text = app_base::ui_locale::tr("calls.notice.meeting_unavailable");
                    state.raise_notice(text, None, cx);
                });
            }
        }
    }

    fn open_stage(&mut self, cx: &mut Context<Self>) {
        if self.stage_opening {
            return;
        }
        self.stage_opening = true;
        let controller = cx.entity();
        let app = self.app.clone();
        let options = Self::stage_options(call_window_title(self.app.read(cx)), cx);
        // open_window draws right away, and the view reads the app entity while rendering.
        cx.defer(move |cx| {
            let opened = gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| CallWindowView::new(app, window, cx))
            });
            let stage = opened.ok().map(|(handle, _)| handle);
            let native = stage.and_then(|stage| {
                stage
                    .update(cx, |_, window, _| platform::call_window_handle(window))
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
        // Taken first, so that a request never outlives its call.
        let raise = self.take_raise_request(cx);
        let Some(viewing) = self.app.read(cx).call.as_ref().map(|call| call.viewing) else {
            return;
        };
        let Some(stage) = self.stage else {
            return;
        };
        if raise {
            self.seen_viewing = Some(viewing);
            self.raise_stage(cx);
            return;
        }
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
            && self.preview.is_none()
            && self.app.read(cx).prejoin.is_none()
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
        self.sync_preview(cx);
        self.refresh_stage_window();
        self.sync_viewing(cx);
        self.sync_share(slow, cx);
        self.sync_bar_focus(cx);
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
        if !minimized {
            self.mini_hidden_call = None;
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
                minimize_checked: false,
            });
            refresh_geometry = true;
        }
        let Some(session) = self.share.as_mut() else {
            return;
        };
        refresh_geometry |= session.source.as_ref() != Some(&source);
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
        let geometry = session.geometry;
        let elapsed_seconds = session.started.elapsed().as_secs();
        let check_minimize = !std::mem::replace(&mut session.minimize_checked, true);
        if check_minimize {
            self.minimize_for_share(geometry.map(|geometry| geometry.target), cx);
        }
        let Some(work) = geometry
            .map(|geometry| geometry.work)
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
            && self.bar_focus != BarFocus::Held
            && bar_collapsed(self.pinned, self.bar_idle_since.elapsed());
        if collapsed != self.bar_collapsed || elapsed_seconds != self.shown_second {
            self.bar_collapsed = collapsed;
            self.shown_second = elapsed_seconds;
            cx.notify();
        }
        self.ensure_window(Role::Bar, bar_rect(work, collapsed), work.scale, true, cx);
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
        self.bar_focus = BarFocus::default();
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
                if !cx.windows().contains(&handle) {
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
        let current_call = self.app.read(cx).call.as_ref().map(|call| call.id);
        let in_call = current_call.is_some();
        let mini_hidden = current_call.is_some() && self.mini_hidden_call == current_call;
        if !mini_hidden {
            self.mini_hidden_call = None;
        }
        let plan = overlay_plan(
            in_call,
            self.local_share_mode(),
            self.minimized,
            self.speaker_only,
            mini_hidden,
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
        // Wayland makes the bar an ordinary window the user can close; open it again.
        if self
            .windows
            .get(&role)
            .is_some_and(|placed| placed.handle.update(cx, |_, _, _| ()).is_err())
        {
            self.windows.remove(&role);
        }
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
                    Role::Bar => cx
                        .new(|cx| ShareBarView::new(view_controller, window, cx))
                        .into(),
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
                    .update(cx, |_, window, _| platform::call_window_handle(window))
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
                    #[cfg(windows)]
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

#[cfg(test)]
mod tests {
    use super::{AppState, CallWindows, PreviewOwner, Role, top_left};
    use crate::call::{Tile, TileState};
    use crate::views::call_mini_window::{MINI_HIDE_TAG, MiniWindowView};
    use crate::views::hand_badge::{HAND_BADGE, HAND_OUTLINE};
    use gpui_kit::{App, AppContext as _, Bounds, Pixels, TestAppContext, point, px, size};

    #[gpui_kit::test]
    fn a_replacement_preview_reopens_the_stage_after_a_close(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let visual = cx.add_empty_window();
        visual.update(|window, cx| {
            let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
            let app = cx.new(|_| {
                AppState::new(
                    store,
                    crate::app_state::Mode {
                        demo: true,
                        ..Default::default()
                    },
                )
            });
            let windows = cx.new(|cx| CallWindows::new(app.clone(), window, cx));
            app.update(cx, |state, cx| {
                state.demo_live_meetings();
                state.join_meeting_call("demo-chat-meeting-standup", cx);
                let id = state.prejoin.as_ref().unwrap().id;
                assert!(state.cancel_prejoin(id, cx));
                state.join_meeting_call("demo-chat-meeting-standup", cx);
                assert_ne!(state.prejoin.as_ref().unwrap().id, id);
            });
            windows.update(cx, |windows, cx| {
                windows.stage_closed_by_user = true;
                windows.sync_stage(cx);
                assert!(windows.stage_opening);
            });
        });
    }

    #[gpui_kit::test]
    fn a_call_window_that_went_away_by_itself_comes_back(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        // The test call answers from its own network thread.
        cx.executor().allow_parking();
        let visual = cx.add_empty_window();
        let (app, windows) = visual.update(|window, cx| {
            let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
            let mode = crate::app_state::Mode {
                demo: true,
                ..Default::default()
            };
            let app = cx.new(|_| AppState::new(store, mode));
            app.update(cx, |state, cx| state.start_test_call(cx));
            let windows = cx.new(|cx| CallWindows::new(app.clone(), window, cx));
            (app, windows)
        });
        let sync = |cx: &mut gpui_kit::VisualTestContext| {
            windows.update(cx, |windows, cx| windows.sync_stage(cx));
            windows.read_with(cx, |windows, _| windows.stage)
        };
        sync(visual);
        let first = sync(visual).expect("the call window");
        let close = |stage: gpui_kit::AnyWindowHandle, cx: &mut gpui_kit::VisualTestContext| {
            stage
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        };
        close(first, visual);
        sync(visual);
        let second = sync(visual).expect("it opens again");
        assert_ne!(first, second);
        app.update(visual, |state, _| {
            state.call.as_mut().unwrap().pending_leave = true
        });
        close(second, visual);
        sync(visual);
        assert_eq!(sync(visual), None, "the user hung up with the X");
    }

    #[gpui_kit::test]
    fn a_temporarily_borrowed_call_window_is_not_recreated(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let visual = cx.add_empty_window();
        let (_app, windows) = visual.update(|window, cx| {
            let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
            let mode = crate::app_state::Mode {
                demo: true,
                ..Default::default()
            };
            let app = cx.new(|_| AppState::new(store, mode));
            app.update(cx, |state, cx| state.start_test_call(cx));
            let windows = cx.new(|cx| CallWindows::new(app.clone(), window, cx));
            (app, windows)
        });
        let sync = |cx: &mut gpui_kit::VisualTestContext| {
            windows.update(cx, |windows, cx| windows.sync_stage(cx));
            windows.read_with(cx, |windows, _| windows.stage)
        };
        sync(visual);
        let first = sync(visual).expect("the call window");

        first
            .update(visual, |_, _, cx| {
                windows.update(cx, |windows, cx| {
                    windows.sync_stage(cx);
                    assert_eq!(windows.stage, Some(first));
                    assert!(!windows.stage_opening);
                });
            })
            .unwrap();
        assert_eq!(sync(visual), Some(first));
    }

    #[gpui_kit::test]
    fn incoming_screen_share_keeps_the_call_window_and_recovers_if_lost(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let visual = cx.add_empty_window();
        let (app, windows) = visual.update(|window, cx| {
            let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
            let mode = crate::app_state::Mode {
                demo: true,
                ..Default::default()
            };
            let app = cx.new(|_| AppState::new(store, mode));
            app.update(cx, |state, cx| state.start_test_call(cx));
            let windows = cx.new(|cx| CallWindows::new(app.clone(), window, cx));
            (app, windows)
        });
        let sync = |cx: &mut gpui_kit::VisualTestContext| {
            windows.update(cx, |windows, cx| windows.sync_stage(cx));
            windows.read_with(cx, |windows, _| windows.stage)
        };
        sync(visual);
        let first = sync(visual).expect("the call window");
        let call_id = app.read_with(visual, |state, _| state.call.as_ref().unwrap().id);

        app.update(visual, |state, cx| {
            state
                .call
                .as_mut()
                .unwrap()
                .model
                .apply(calling::CallUpdate::ScreenShare(Some(
                    "8:orgid:peer".into(),
                )));
            cx.notify();
        });
        visual.run_until_parked();
        assert_eq!(sync(visual), Some(first));
        app.read_with(visual, |state, _| {
            let call = state.call.as_ref().unwrap();
            assert_eq!(call.id, call_id);
            assert_eq!(call.model.screen_sharer.as_deref(), Some("8:orgid:peer"));
        });

        first
            .update(visual, |_, window, _| window.remove_window())
            .unwrap();
        sync(visual);
        let second = sync(visual).expect("replacement call window");
        assert_ne!(first, second);
        app.read_with(visual, |state, _| {
            let call = state.call.as_ref().unwrap();
            assert_eq!(call.id, call_id);
            assert_eq!(call.model.screen_sharer.as_deref(), Some("8:orgid:peer"));
        });

        app.update(visual, |state, cx| {
            state
                .call
                .as_mut()
                .unwrap()
                .model
                .apply(calling::CallUpdate::ScreenShare(None));
            cx.notify();
        });
        visual.run_until_parked();
        assert_eq!(sync(visual), Some(second));
        app.read_with(visual, |state, _| {
            let call = state.call.as_ref().unwrap();
            assert_eq!(call.id, call_id);
            assert_eq!(call.model.screen_sharer, None);
        });
    }

    #[gpui_kit::test]
    fn the_keyboard_goes_to_the_share_bar_and_back(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        // The test call answers from its own network thread.
        cx.executor().allow_parking();
        let visual = cx.add_empty_window();
        let (app, windows) = visual.update(|window, cx| {
            window.activate_window();
            let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
            let mode = crate::app_state::Mode {
                demo: true,
                ..Default::default()
            };
            let app = cx.new(|_| AppState::new(store, mode));
            app.update(cx, |state, cx| {
                state.start_test_call(cx);
                state.go_to_share_bar(cx);
                assert!(!state.focus_share_bar, "nothing is shared");
                let call = state.call.as_mut().unwrap();
                call.model.local_share_source = Some(calling::ShareSource {
                    id: 1,
                    kind: calling::ShareKind::Screen,
                    title: String::new(),
                    camera: None,
                });
            });
            let windows = cx.new(|cx| CallWindows::new(app.clone(), window, cx));
            (app, windows)
        });
        let main = visual.update(|window, _| window.window_handle());
        windows.update(visual, |windows, cx| windows.sync_share(true, cx));
        visual.run_until_parked();
        let bar = windows.read_with(visual, |windows, _| windows.windows[&Role::Bar].handle);
        let active = |cx: &mut gpui_kit::VisualTestContext| cx.update(|_, cx| cx.active_window());
        assert_eq!(active(visual), Some(main));

        app.update(visual, |state, cx| state.go_to_share_bar(cx));
        windows.update(visual, |windows, cx| windows.sync_bar_focus(cx));
        visual.run_until_parked();
        assert_eq!(active(visual), Some(bar));
        assert!(windows.read_with(visual, |windows, _| windows.bar_focused()));
        let focused = |cx: &mut gpui_kit::VisualTestContext| {
            bar.update(cx, |_, window, cx| window.focused(cx).is_some())
                .unwrap()
        };
        assert!(focused(visual));

        let mut in_bar = gpui_kit::VisualTestContext::from_window(bar, visual);
        in_bar.simulate_keystrokes("escape");
        visual.run_until_parked();
        assert_eq!(active(visual), Some(main));
        assert!(!windows.read_with(visual, |windows, _| windows.bar_focused()));
        assert!(!focused(visual));
    }

    #[gpui_kit::test]
    fn the_x_hides_the_mini_window_until_you_return_to_the_call(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        // The test call answers from its own network thread.
        cx.executor().allow_parking();
        let app = cx.new(|_| {
            AppState::new(
                std::sync::Arc::new(store::Store::open_in_memory().unwrap()),
                crate::app_state::Mode {
                    demo: true,
                    ..Default::default()
                },
            )
        });
        app.update(cx, |state, cx| state.start_test_call(cx));
        let call = app.read_with(cx, |state, _| state.call.as_ref().unwrap().id);
        let mut windows = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let created = cx.new(|cx| CallWindows::new(app.clone(), window, cx));
            windows = Some(created.clone());
            MiniWindowView::new(created, cx)
        });
        let windows = windows.unwrap();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let hide = cx.debug_bounds(MINI_HIDE_TAG).expect("the X").center();
        cx.simulate_mouse_move(hide, None, Default::default());
        cx.simulate_click(hide, Default::default());
        windows.read_with(cx, |windows, _| {
            assert_eq!(windows.mini_hidden_call, Some(call));
        });
        app.read_with(cx, |state, _| {
            assert!(state.call.is_some(), "still in the call")
        });
        windows.update(cx, |windows, cx| windows.return_to_call(cx));
        windows.read_with(cx, |windows, _| assert_eq!(windows.mini_hidden_call, None));
        let other = app.entity_id();
        windows.update(cx, |windows, cx| windows.hide_mini(other, call + 1, cx));
        windows.read_with(cx, |windows, _| {
            assert_eq!(
                windows.mini_hidden_call, None,
                "a click meant for an earlier call"
            );
        });
    }

    #[gpui_kit::test]
    fn the_mini_window_shows_a_raised_hand(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        // The test call answers from its own network thread.
        cx.executor().allow_parking();
        for hand in [Some(3), None] {
            let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
            let mode = crate::app_state::Mode {
                demo: true,
                ..Default::default()
            };
            let app = cx.new(|_| AppState::new(store, mode));
            app.update(cx, |state, cx| {
                state.start_test_call(cx);
                let mut ada = Tile::invited("8:orgid:ada", "Ada");
                (ada.state, ada.hand) = (TileState::Present, hand);
                state.call.as_mut().unwrap().model.tiles = vec![ada];
            });
            let (_, cx) = cx.add_window_view(|window, cx| {
                let windows = cx.new(|cx| CallWindows::new(app.clone(), window, cx));
                MiniWindowView::new(windows, cx)
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
            for part in [HAND_BADGE, HAND_OUTLINE] {
                assert_eq!(cx.debug_bounds(part).is_some(), hand.is_some(), "{part}");
            }
        }
    }

    #[gpui_kit::test]
    fn preview_lifetime_follows_the_guest_even_with_matching_home_join_id(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            let org = |cx: &mut App| {
                let app = cx.new(|_| {
                    AppState::new(
                        std::sync::Arc::new(store::Store::open_in_memory().unwrap()),
                        crate::app_state::Mode {
                            demo: true,
                            ..Default::default()
                        },
                    )
                });
                app.update(cx, |state, cx| {
                    state.demo_live_meetings();
                    state.join_meeting_call("demo-chat-meeting-standup", cx);
                    state.prejoin.as_mut().unwrap().separate_window = true;
                });
                app
            };
            let guest = org(cx);
            let home = org(cx);
            let id = guest.read(cx).prejoin.as_ref().unwrap().id;
            let owner = PreviewOwner {
                app: guest.clone(),
                id,
            };
            home.update(cx, |state, cx| assert!(state.cancel_prejoin(id, cx)));
            assert!(owner.pending(cx));
            guest.update(cx, |state, cx| assert!(state.cancel_prejoin(id, cx)));
            assert!(!owner.pending(cx));
        });
    }

    fn display(x: f32, y: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(1920.), px(1080.)))
    }

    #[test]
    fn top_left_picks_the_display_at_the_origin_whatever_the_order() {
        let right = display(1920., 0.);
        let left = display(0., 0.);
        assert_eq!(top_left([right, left].into_iter()), Some(left));
        assert_eq!(top_left([left, right].into_iter()), Some(left));
    }

    #[test]
    fn top_left_prefers_the_upper_display() {
        let lower = display(0., 1080.);
        let upper = display(1920., 0.);
        assert_eq!(top_left([lower, upper].into_iter()), Some(upper));
    }

    #[test]
    fn top_left_without_displays_is_none() {
        assert_eq!(top_left(std::iter::empty()), None);
    }
}
