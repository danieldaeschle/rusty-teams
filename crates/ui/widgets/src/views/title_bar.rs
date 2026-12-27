use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use gpui_kit::assets::IconName;
use gpui_kit::component::{TitleBar, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::widgets::icon;
use crate::app_state::Mode;
use crate::appearance::AppIcon;
use crate::i18n::tr;
use crate::loaded_accounts::{account_tabs_on, expanded_tabs_on, rows};
use crate::theme;
use crate::updater::UpdateStatus;

pub const TITLE_BAR_HEIGHT: f32 = 48.;
/// The chrome with the expanded account tabs: the slim 48 px row and the module icon row under
/// the account names.
pub const EXPANDED_TITLE_BAR_HEIGHT: f32 = 96.;

/// The height of the main window's top chrome: the double height while the expanded account
/// tabs show for more than one loaded account — the tab bar itself only renders then — else
/// the Teams 48 px. Every other window keeps [`TITLE_BAR_HEIGHT`].
pub fn title_bar_height(cx: &App) -> f32 {
    if expanded_tabs_on(cx) && account_tabs_on(cx) && rows(cx).len() > 1 {
        EXPANDED_TITLE_BAR_HEIGHT
    } else {
        TITLE_BAR_HEIGHT
    }
}

/// Moves the macOS traffic lights to the center of the live chrome height: they otherwise keep
/// the position the window was created with, which the expanded account tabs change while the
/// window stays open. Nothing to move where the app draws its own controls.
pub fn update_traffic_light_position(window: &mut Window, cx: &App) {
    #[cfg(target_os = "macos")]
    window.set_traffic_light_position(point(
        px(TRAFFIC_LIGHT_LEFT),
        px((title_bar_height(cx) - TRAFFIC_LIGHT_SIZE) / 2.),
    ));
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, cx);
    }
}
const SEARCH_WIDTH: f32 = 470.;
const SEARCH_MIN_WIDTH: f32 = 240.;
const SEARCH_MIN_VISIBLE_WIDTH: f32 = 36.;
const SEARCH_HEIGHT: f32 = 32.;
const SEARCH_GAP: f32 = 8.;
const SHORTCUT_MIN_WIDTH: f32 = 200.;
const SHORTCUT_HINT: &str = "Ctrl K";
const APP_ICON_SIZE: f32 = 18.;
/// Frame of one macOS traffic light button (14 x 14 since macOS 26).
const TRAFFIC_LIGHT_SIZE: f32 = 14.;
const TRAFFIC_LIGHT_LEFT: f32 = 9.;
/// Left inset that clears the macOS traffic lights in a window opened with [`window_options`].
/// The same 80 px the title bar keeps free on macOS (`TITLE_BAR_LEFT_PADDING` in gpui-component).
pub const TRAFFIC_LIGHTS_INSET: f32 = 80.;

/// Base options for a window that renders a [`TitleBar`] of `height`, with the macOS traffic
/// lights centered in it. The main window passes [`title_bar_height`], every other window
/// [`TITLE_BAR_HEIGHT`].
pub fn window_options(height: f32) -> WindowOptions {
    let mut options = TitleBar::window_options();
    if let Some(titlebar) = options.titlebar.as_mut() {
        titlebar.traffic_light_position = Some(point(
            px(TRAFFIC_LIGHT_LEFT),
            px((height - TRAFFIC_LIGHT_SIZE) / 2.),
        ));
    }
    // GPUI asks for server decorations by default. GNOME has none and falls back to the
    // client side, but KWin grants them and stacks its own title bar above ours.
    #[cfg(target_os = "linux")]
    {
        options.window_decorations = Some(WindowDecorations::Client);
    }
    options
}

pub fn app_icon_image(app_icon: AppIcon) -> Arc<Image> {
    static IMAGES: [OnceLock<Arc<Image>>; AppIcon::ALL.len()] =
        [const { OnceLock::new() }; AppIcon::ALL.len()];
    let index = AppIcon::ALL
        .iter()
        .position(|candidate| *candidate == app_icon)
        .unwrap_or(0);
    IMAGES[index]
        .get_or_init(|| Arc::new(Image::from_bytes(ImageFormat::Png, app_icon.png().to_vec())))
        .clone()
}

fn mode_pill(label: String) -> Div {
    title_pill(label, theme::amber()).debug_selector(|| "shell/title-bar/mode-pill".into())
}

fn title_pill(label: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .flex_none()
        .px(px(8.))
        .h(px(18.))
        .flex()
        .items_center()
        .rounded_full()
        .bg(color.opacity(0.14))
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .child(label.into())
}

pub fn mode_label(mode: Mode) -> Option<String> {
    if mode.demo {
        Some(tr("title_bar.demo"))
    } else if mode.read_only {
        Some(tr("title_bar.read_only"))
    } else {
        None
    }
}

pub fn update_button(
    update: &UpdateStatus,
    on_restart: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Option<AnyElement> {
    let installing = match update {
        UpdateStatus::Ready => false,
        UpdateStatus::Installing => true,
        UpdateStatus::UpToDate | UpdateStatus::Failed(_) => return None,
    };
    Some(
        div()
            .id("title-update-restart")
            .debug_selector(|| "shell/title-bar/update".into())
            .flex_none()
            .h(px(24.))
            .px(px(10.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .bg(theme::accent())
            .text_color(theme::on_accent())
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .when(!installing, |button| {
                button
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::accent_text()))
                    .on_click(on_restart)
            })
            .when(installing, |button| button.opacity(0.7))
            .child(if installing {
                tr("shell.restarting")
            } else {
                tr("shell.restart_to_update")
            })
            .into_any_element(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct SearchSpan {
    left: f32,
    width: f32,
}

fn search_span(window_width: f32, leading_end: f32, trailing_start: f32) -> Option<SearchSpan> {
    let start = leading_end + SEARCH_GAP;
    let end = trailing_start - SEARCH_GAP;
    let room = end - start;
    if room < SEARCH_MIN_VISIBLE_WIDTH {
        return None;
    }
    let center = window_width / 2.;
    let centered_width = (2. * (center - start).min(end - center)).min(SEARCH_WIDTH);
    let width = centered_width.max(SEARCH_MIN_WIDTH).min(room);
    let left = (center - width / 2.).clamp(start, end - width);
    Some(SearchSpan { left, width })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reserved {
    /// Where the leading row ends, the account tabs included.
    pub leading_end: f32,
    /// How far the trailing controls start from the window's right edge.
    pub trailing_from_right: f32,
}

/// The title bar's chrome bounds as the last paint measured them, shared with the account
/// tab bar: it folds its tabs within the room the fixed chrome leaves.
pub type BarMetrics = std::rc::Rc<std::cell::Cell<Option<Reserved>>>;

/// The gap between the leading row, the spacer and the trailing controls. When the spacer is
/// gone the two gaps are all that is left between them.
pub const ROW_GAP: f32 = 12.;

#[derive(IntoElement)]
struct TitleBarRow {
    menu: Option<AnyElement>,
    app_icon: AppIcon,
    mode_label: Option<String>,
    /// The experimental account tabs, mounted even while they show nothing.
    tabs: Option<AnyElement>,
    /// Where the paint measured the chrome, shared with the account tab bar.
    metrics: BarMetrics,
    controls: Vec<AnyElement>,
    on_search: Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>,
    on_close: Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>,
}

/// `on_close` runs for the close button the app draws itself on Linux with client-side
/// decorations. Every other close (the window manager's button, and on Windows the drawn button,
/// which is a native caption control) goes through `on_window_should_close`.
/// `menu` leads the row, left of the app icon: the button that opens the folded rail.
pub fn render_title_bar(
    menu: Option<AnyElement>,
    app_icon: AppIcon,
    mode_label: Option<String>,
    tabs: Option<AnyElement>,
    metrics: BarMetrics,
    controls: impl IntoIterator<Item = AnyElement>,
    on_search: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    TitleBarRow {
        menu,
        app_icon,
        mode_label,
        tabs,
        metrics,
        controls: controls.into_iter().collect(),
        on_search: Box::new(on_search),
        on_close: Rc::new(on_close),
    }
}

// The Windows caption hit-test takes every point the Drag area reaches, so a control without occlusion never gets its click.
fn outside_caption(control: AnyElement) -> Div {
    div().flex_none().occlude().child(control)
}

fn search_box(
    span: SearchSpan,
    bar_height: f32,
    on_search: Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>,
) -> impl IntoElement {
    h_flex()
        .id("title-search")
        .debug_selector(|| "shell/title-bar/search".into())
        .occlude()
        .absolute()
        .top(px((bar_height - SEARCH_HEIGHT) / 2.))
        .left(px(span.left))
        .w(px(span.width))
        .h(px(SEARCH_HEIGHT))
        .px(px(10.))
        .gap(px(8.))
        .items_center()
        .overflow_hidden()
        .rounded(px(6.))
        .bg(theme::surface())
        .cursor_pointer()
        .text_size(px(12.))
        .text_color(theme::text_muted())
        .child(
            div()
                .flex_none()
                .child(icon(IconName::Search, 14., theme::text_muted())),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(tr("shell.search_hint")),
        )
        .when(span.width >= SHORTCUT_MIN_WIDTH, |search| {
            search.child(
                div()
                    .flex_none()
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(4.))
                    .bg(theme::surface_raised())
                    .text_size(px(11.))
                    .child(SHORTCUT_HINT),
            )
        })
        .on_click(move |event, window, cx| on_search(event, window, cx))
}

impl RenderOnce for TitleBarRow {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let metrics = self.metrics.clone();
        let reserved = window.use_keyed_state("title-bar-reserved", cx, |_, _| None::<Reserved>);
        let window_width = f32::from(window.viewport_size().width);
        let span = (*reserved.read(cx)).and_then(|reserved| {
            search_span(
                window_width,
                reserved.leading_end,
                window_width - reserved.trailing_from_right,
            )
        });
        // The menu button only shows in a narrow window, where the search needs the name's room.
        let show_name = self.menu.is_none();
        let leading = h_flex()
            .debug_selector(|| "shell/title-bar/leading".into())
            .flex_none()
            .h_full()
            .gap(px(12.))
            .items_center()
            .children(self.menu.map(outside_caption))
            .child(
                img(app_icon_image(self.app_icon))
                    .size(px(APP_ICON_SIZE))
                    .flex_none(),
            )
            .when(show_name, |leading| {
                leading.child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child(app_base::APP_NAME),
                )
            })
            .children(self.mode_label.map(mode_pill))
            .children(self.tabs.map(outside_caption));
        let trailing = h_flex()
            .debug_selector(|| "shell/title-bar/trailing".into())
            .flex_none()
            .h_full()
            .gap(px(12.))
            .items_center()
            .children(self.controls.into_iter().map(outside_caption))
            .child(div().w(px(4.)));
        let row = h_flex()
            .flex_1()
            .h_full()
            .gap(px(ROW_GAP))
            .items_center()
            .child(leading)
            .child(div().flex_1())
            .child(trailing)
            .on_children_prepainted(move |children, window, cx| {
                let [leading, _, trailing] = children[..] else {
                    return;
                };
                let measured = Reserved {
                    leading_end: f32::from(leading.right()),
                    trailing_from_right: f32::from(window.viewport_size().width - trailing.left()),
                };
                // Shares the measurement only while the row is healthy: when the tabs run the
                // row over, the spacer is gone and the trailing controls are pushed out of the
                // window, so the measurement would tell the tab bar the row still fits.
                if measured.trailing_from_right >= 0. {
                    metrics.set(Some(measured));
                }
                reserved.update(cx, |current, cx| {
                    let unchanged = current.is_some_and(|current| {
                        (current.leading_end - measured.leading_end).abs() < 0.5
                            && (current.trailing_from_right - measured.trailing_from_right).abs()
                                < 0.5
                    });
                    if !unchanged {
                        *current = Some(measured);
                        cx.notify();
                    }
                });
            });
        let on_close = self.on_close;
        // The expanded account tabs grow the chrome; the search and the controls stay centered
        // in it.
        let bar_height = title_bar_height(cx);
        // The macOS traffic lights follow the chrome when it changes while the window stays
        // open; `window_options` only sets the position for the creation-time height.
        let applied_height = window.use_keyed_state("title-bar-chrome-height", cx, |_, _| 0.);
        if *applied_height.read(cx) != bar_height {
            applied_height.update(cx, |height, _| *height = bar_height);
            update_traffic_light_position(window, cx);
        }
        let bar = TitleBar::new()
            .on_close_window(move |event, window, cx| on_close(event, window, cx))
            .h(px(bar_height))
            .border_b_0()
            .bg(theme::background())
            .child(row);
        let on_search = self.on_search;
        div()
            .debug_selector(|| "shell/title-bar".into())
            .relative()
            .flex_none()
            .w_full()
            .child(bar)
            .children(span.map(|span| search_box(span, bar_height, on_search)))
    }
}

#[cfg(test)]
mod tests {
    use crate::i18n::tr;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use gpui_kit::component::button::{Button, ButtonVariants as _};
    use gpui_kit::{
        Context, Hitbox, HitboxBehavior, InteractiveElement as _, IntoElement, Modifiers,
        ParentElement, Render, Styled, TestAppContext, Window, canvas, div, px, size,
    };

    use super::{
        AppIcon, SEARCH_MIN_WIDTH, SEARCH_WIDTH, UpdateStatus, render_title_bar, search_span,
        update_button,
    };

    struct CaptionHarness {
        caption: Rc<RefCell<Option<Hitbox>>>,
        restarts: Rc<Cell<usize>>,
    }

    impl Render for CaptionHarness {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let caption = self.caption.clone();
            let restarts = self.restarts.clone();
            let own = div()
                .debug_selector(|| "shell/title-bar/own-status".into())
                .child(Button::new("own").ghost().size(px(32.)).child("O"))
                .into_any_element();
            div()
                .relative()
                .size_full()
                .child(
                    canvas(
                        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                        move |_, hitbox, _, _| *caption.borrow_mut() = Some(hitbox),
                    )
                    .absolute()
                    .size_full(),
                )
                .child(render_title_bar(
                    None,
                    AppIcon::ALL[0],
                    Some(tr("title_bar.demo")),
                    None,
                    Default::default(),
                    [
                        update_button(&UpdateStatus::Ready, move |_, _, _| {
                            restarts.set(restarts.get() + 1)
                        }),
                        Some(own),
                    ]
                    .into_iter()
                    .flatten(),
                    |_, _, _| {},
                    |_, _, _| {},
                ))
        }
    }

    #[gpui_kit::test]
    fn title_bar_controls_stay_out_of_the_caption(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(crate::theme::apply);
        let caption = Rc::new(RefCell::new(None));
        let restarts = Rc::new(Cell::new(0));
        let (_, window_cx) = cx.add_window_view({
            let caption = caption.clone();
            let restarts = restarts.clone();
            move |_, _| CaptionHarness { caption, restarts }
        });
        window_cx.simulate_resize(size(px(1280.), px(800.)));
        for _ in 0..2 {
            window_cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        let mut found = Vec::new();
        for (selector, caption_expected) in [
            ("shell/title-bar/update", false),
            ("shell/title-bar/own-status", false),
            ("shell/title-bar/search", false),
            ("shell/title-bar/leading", true),
        ] {
            let Some(bounds) = window_cx.debug_bounds(selector) else {
                found.push(format!("{selector} was not rendered"));
                continue;
            };
            let center = bounds.center();
            let in_caption = window_cx.update(|window, _| {
                caption
                    .borrow()
                    .as_ref()
                    .is_some_and(|hitbox| hitbox.is_hovered_at(center, window))
            });
            if in_caption != caption_expected {
                found.push(format!("{selector} in caption: {in_caption}"));
            }
        }
        assert!(found.is_empty(), "{}", found.join("\n"));
        let update = window_cx
            .debug_bounds("shell/title-bar/update")
            .expect("update button rendered");
        window_cx.simulate_click(update.center(), Modifiers::default());
        assert_eq!(restarts.get(), 1);
    }

    #[test]
    fn search_stays_centered_while_it_fits() {
        let span = search_span(1280., 200., 1080.).expect("visible");
        assert_eq!(span.width, SEARCH_WIDTH);
        assert_eq!(span.left + span.width / 2., 640.);
    }

    #[test]
    fn search_shrinks_centered_before_it_shifts() {
        let span = search_span(800., 200., 580.).expect("visible");
        assert_eq!(span.left + span.width / 2., 400.);
        assert_eq!(span.width, 344.);
        let shifted = search_span(800., 200., 500.).expect("visible");
        assert_eq!(shifted.width, SEARCH_MIN_WIDTH);
        assert_eq!(shifted.left + shifted.width, 492.);
    }

    #[test]
    fn search_takes_the_room_left_and_hides_without_any() {
        let span = search_span(640., 200., 400.).expect("visible");
        assert_eq!((span.left, span.width), (208., 184.));
        assert_eq!(search_span(640., 300., 340.), None);
    }
}
