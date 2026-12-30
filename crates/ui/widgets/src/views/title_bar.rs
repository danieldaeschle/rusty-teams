use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use app_ui_kit::spoken::{SpokenControl as _, joined};
use gpui_kit::assets::IconName;
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::component::{TitleBar, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::widgets::icon;
use crate::app_state::Mode;
use crate::appearance::AppIcon;
use crate::i18n::{platform_keys, tr};
use crate::nav_history::Direction;
use crate::theme::{self, ElevatedSurface as _};
use crate::updater::UpdateStatus;

pub const TITLE_BAR_HEIGHT: f32 = 48.;
const SEARCH_WIDTH: f32 = 470.;
const SEARCH_MIN_WIDTH: f32 = 240.;
const SEARCH_MIN_VISIBLE_WIDTH: f32 = 36.;
const SEARCH_HEIGHT: f32 = 32.;
const SEARCH_GAP: f32 = 8.;
const SHORTCUT_MIN_WIDTH: f32 = 200.;
const SHORTCUT_HINT: &str = "Ctrl K";
const SEARCH_LABEL: &str = "Search and switch chats";
const APP_ICON_SIZE: f32 = 18.;
const NAV_BUTTON_SIZE: f32 = 28.;
const NAV_ICON_SIZE: f32 = 16.;
const NAV_BUTTONS_GAP: f32 = 2.;
const NAV_MENU_MARGIN: f32 = 4.;
const NAV_BUTTONS_WIDTH: f32 = 2. * NAV_BUTTON_SIZE + NAV_BUTTONS_GAP;
/// Room between the Forward arrow and the search field, as in Teams.
const NAV_SEARCH_GAP: f32 = 8.;
/// Frame of one macOS traffic light button (14 x 14 since macOS 26).
const TRAFFIC_LIGHT_SIZE: f32 = 14.;
const TRAFFIC_LIGHT_LEFT: f32 = 9.;
/// Left inset that clears the macOS traffic lights in a window opened with [`window_options`].
/// The same 80 px the title bar keeps free on macOS (`TITLE_BAR_LEFT_PADDING` in gpui-component).
pub const TRAFFIC_LIGHTS_INSET: f32 = 80.;

/// Base options for a window that renders a [`TitleBar`] of [`TITLE_BAR_HEIGHT`], with the macOS traffic lights centered in it.
pub fn window_options() -> WindowOptions {
    let mut options = TitleBar::window_options();
    if let Some(titlebar) = options.titlebar.as_mut() {
        titlebar.traffic_light_position = Some(point(
            px(TRAFFIC_LIGHT_LEFT),
            px((TITLE_BAR_HEIGHT - TRAFFIC_LIGHT_SIZE) / 2.),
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

fn account_pill(account: SharedString) -> Div {
    title_pill(account, theme::accent_text())
        .debug_selector(|| "shell/title-bar/account-pill".into())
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
        .text_size(theme::text_caption())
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
    let label = if installing {
        tr("shell.restarting")
    } else {
        tr("shell.restart_to_update")
    };
    Some(
        div()
            .id("title-update-restart")
            .button_named(label.clone())
            .aria_disabled(installing)
            .debug_selector(|| "shell/title-bar/update".into())
            .flex_none()
            .h(px(24.))
            .px(px(10.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .bg(theme::accent())
            .text_color(theme::on_accent())
            .text_size(theme::text_small())
            .font_weight(FontWeight::SEMIBOLD)
            .when(!installing, |button| {
                button
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::accent_text()))
                    .on_click(on_restart)
            })
            .when(installing, |button| button.opacity(0.7))
            .child(label)
            .into_any_element(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct SearchSpan {
    left: f32,
    width: f32,
}

/// The search field, centered on the window, with the Back and Forward arrows on its left.
fn search_span(window_width: f32, leading_end: f32, trailing_start: f32) -> Option<SearchSpan> {
    let start = nav_left(leading_end) + NAV_BUTTONS_WIDTH + NAV_SEARCH_GAP;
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

/// The search field and where the arrows start. The search wins the room: when both do not fit,
/// the arrows hide and the search takes their place, as before the arrows existed.
fn title_layout(
    window_width: f32,
    leading_end: f32,
    trailing_start: f32,
) -> (Option<SearchSpan>, Option<f32>) {
    if let Some(span) = search_span(window_width, leading_end, trailing_start) {
        return (
            Some(span),
            nav_span_left(Some(span), leading_end, trailing_start),
        );
    }
    let without_arrows = leading_end - NAV_BUTTONS_WIDTH - NAV_SEARCH_GAP;
    match search_span(window_width, without_arrows, trailing_start) {
        Some(span) => (Some(span), None),
        None => (None, nav_span_left(None, leading_end, trailing_start)),
    }
}

fn nav_left(leading_end: f32) -> f32 {
    leading_end + SEARCH_GAP
}

/// Where the arrows start: just left of the search field, or right after the leading items
/// when the window has no room for the field. None when they would reach the trailing controls.
fn nav_span_left(span: Option<SearchSpan>, leading_end: f32, trailing_start: f32) -> Option<f32> {
    match span {
        Some(span) => Some(span.left - NAV_SEARCH_GAP - NAV_BUTTONS_WIDTH),
        None => {
            let left = nav_left(leading_end);
            (left + NAV_BUTTONS_WIDTH <= trailing_start - SEARCH_GAP).then_some(left)
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Reserved {
    leading_end: f32,
    trailing_from_right: f32,
}

/// The search field: the text its results page shows, and what a click does.
pub struct TitleSearch {
    pub query: Option<String>,
    pub on_open: Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>,
}

#[derive(IntoElement)]
struct TitleBarRow {
    menu: Option<AnyElement>,
    app_icon: AppIcon,
    account: Option<SharedString>,
    mode_label: Option<String>,
    navigation: TitleNav,
    controls: Vec<AnyElement>,
    search: TitleSearch,
    on_close: Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>,
}

/// What a click on Back or Forward does.
pub type NavStep = Rc<dyn Fn(Direction, &mut Window, &mut App)>;

/// The Back and Forward arrows: which of them has a place to go, and what a click does.
pub struct TitleNav {
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub on_step: NavStep,
    /// Opens the list of places in that direction.
    pub on_menu: NavStep,
    pub menu: Option<(Direction, Entity<PopupMenu>)>,
}

fn nav_button(direction: Direction, enabled: bool, navigation: &TitleNav) -> AnyElement {
    let (on_step, on_menu) = (navigation.on_step.clone(), navigation.on_menu.clone());
    let menu = navigation
        .menu
        .as_ref()
        .filter(|(open, _)| *open == direction)
        .map(|(_, menu)| menu.clone());
    let (id, selector, glyph, tooltip) = match direction {
        Direction::Back => (
            "title-back",
            "shell/title-bar/back",
            IconName::ChevronLeft,
            tr("title_bar.back"),
        ),
        Direction::Forward => (
            "title-forward",
            "shell/title-bar/forward",
            IconName::ChevronRight,
            tr("title_bar.forward"),
        ),
    };
    let color = if enabled {
        theme::text()
    } else {
        theme::text_muted().opacity(0.5)
    };
    let button = div()
        .id(id)
        .debug_selector(move || selector.into())
        .button_named(tooltip.clone())
        .aria_disabled(!enabled)
        .size(px(NAV_BUTTON_SIZE))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .child(icon(glyph, NAV_ICON_SIZE, color))
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
        })
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|button| button.bg(theme::row_hover()))
                .on_click(move |_, window, cx| on_step(direction, window, cx))
                .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                    cx.stop_propagation();
                    on_menu(direction, window, cx)
                })
        });
    div()
        .relative()
        .child(button)
        .children(menu.map(history_menu))
        .into_any_element()
}

fn history_menu(menu: Entity<PopupMenu>) -> Div {
    div().absolute().top_full().left_0().child(deferred(
        anchored()
            .snap_to_window_with_margin(px(NAV_MENU_MARGIN))
            .child(
                div()
                    .debug_selector(|| "shell/title-bar/history-menu".into())
                    .occlude()
                    .mt(px(NAV_MENU_MARGIN))
                    .child(menu),
            ),
    ))
}

fn nav_buttons(navigation: TitleNav, left: f32) -> AnyElement {
    h_flex()
        .debug_selector(|| "shell/title-bar/navigation".into())
        .occlude()
        .absolute()
        .top(px((TITLE_BAR_HEIGHT - NAV_BUTTON_SIZE) / 2.))
        .left(px(left))
        .gap(px(NAV_BUTTONS_GAP))
        .child(nav_button(
            Direction::Back,
            navigation.can_go_back,
            &navigation,
        ))
        .child(nav_button(
            Direction::Forward,
            navigation.can_go_forward,
            &navigation,
        ))
        .into_any_element()
}

/// `on_close` runs for the close button the app draws itself on Linux with client-side
/// decorations. Every other close (the window manager's button, and on Windows the drawn button,
/// which is a native caption control) goes through `on_window_should_close`.
/// `menu` leads the row, left of the app icon: the button that opens the folded rail.
#[allow(clippy::too_many_arguments)]
pub fn render_title_bar(
    menu: Option<AnyElement>,
    app_icon: AppIcon,
    account: Option<SharedString>,
    mode_label: Option<String>,
    navigation: TitleNav,
    controls: impl IntoIterator<Item = AnyElement>,
    search: TitleSearch,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    TitleBarRow {
        menu,
        app_icon,
        account,
        mode_label,
        navigation,
        controls: controls.into_iter().collect(),
        search,
        on_close: Rc::new(on_close),
    }
}

// The Windows caption hit-test takes every point the Drag area reaches, so a control without occlusion never gets its click.
fn outside_caption(control: AnyElement) -> Div {
    div().flex_none().occlude().child(control)
}

fn search_box(span: SearchSpan, search: TitleSearch) -> impl IntoElement {
    let TitleSearch { query, on_open } = search;
    let color = match query {
        Some(_) => theme::text(),
        None => theme::text_muted(),
    };
    h_flex()
        .id("title-search")
        .button_named(joined([
            tr("shell.search_hint"),
            query.clone().unwrap_or_default(),
        ]))
        .debug_selector(|| "shell/title-bar/search".into())
        .occlude()
        .absolute()
        .top(px((TITLE_BAR_HEIGHT - SEARCH_HEIGHT) / 2.))
        .left(px(span.left))
        .w(px(span.width))
        .h(px(SEARCH_HEIGHT))
        .px(px(10.))
        .gap(px(8.))
        .items_center()
        .overflow_hidden()
        .rounded(px(6.))
        .bg(theme::surface())
        .contrast_outline()
        .cursor_pointer()
        .text_size(theme::text_small())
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
                .text_color(color)
                .child(query.unwrap_or_else(|| tr("shell.search_hint"))),
        )
        .when(span.width >= SHORTCUT_MIN_WIDTH, |search| {
            search.child(
                div()
                    .flex_none()
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(4.))
                    .bg(theme::surface_raised())
                    .text_size(theme::text_caption())
                    .child(shortcut_hint()),
            )
        })
        .on_click(move |event, window, cx| on_open(event, window, cx))
}

impl RenderOnce for TitleBarRow {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let reserved = window.use_keyed_state("title-bar-reserved", cx, |_, _| None::<Reserved>);
        let window_width = f32::from(window.viewport_size().width);
        let measured = *reserved.read(cx);
        let (span, nav_left) = measured
            .map(|reserved| {
                title_layout(
                    window_width,
                    reserved.leading_end,
                    window_width - reserved.trailing_from_right,
                )
            })
            .unwrap_or((None, None));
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
                        .text_size(theme::text_label())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child(app_base::APP_NAME),
                )
            })
            .children(self.account.map(account_pill))
            .children(self.mode_label.map(mode_pill));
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
            .gap(px(12.))
            .items_center()
            .child(leading)
            .child(div().flex_1())
            .child(trailing)
            .on_children_prepainted(move |children, window, cx| {
                let [leading, _, trailing] = children[..] else {
                    return;
                };
                let window_width = window.viewport_size().width;
                let (leading_end, trailing_start) = if mirrored() {
                    (
                        window_width - leading.left(),
                        window_width - trailing.right(),
                    )
                } else {
                    (leading.right(), trailing.left())
                };
                let measured = Reserved {
                    leading_end: f32::from(leading_end),
                    trailing_from_right: f32::from(window_width - trailing_start),
                };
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
        let bar = TitleBar::new()
            .on_close_window(move |event, window, cx| on_close(event, window, cx))
            .h(px(TITLE_BAR_HEIGHT))
            .border_b_0()
            .bg(theme::background())
            .child(row);
        let search = self.search;
        let navigation = self.navigation;
        div()
            .debug_selector(|| "shell/title-bar".into())
            .relative()
            .flex_none()
            .w_full()
            .child(bar)
            // A narrow window has no arrows to hang the list on.
            .children(
                navigation
                    .menu
                    .clone()
                    .filter(|_| nav_left.is_none())
                    .map(|(_, menu)| history_menu(menu)),
            )
            .children(nav_left.map(|left| nav_buttons(navigation, left)))
            .children(span.map(|span| search_box(span, search)))
    }
}

fn shortcut_hint() -> String {
    if super::custom_keys::is_custom(SEARCH_LABEL) {
        super::shortcuts::keys_for_label(SEARCH_LABEL).unwrap_or_default()
    } else {
        platform_keys(SHORTCUT_HINT)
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
        AppIcon, NAV_BUTTONS_WIDTH, NAV_SEARCH_GAP, SEARCH_GAP, SEARCH_MIN_WIDTH, SEARCH_WIDTH,
        UpdateStatus, nav_span_left, render_title_bar, search_span, title_layout, update_button,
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
                    Some("work".into()),
                    Some(tr("title_bar.demo")),
                    super::TitleNav {
                        can_go_back: true,
                        can_go_forward: false,
                        on_step: Rc::new(|_, _, _| {}),
                        on_menu: Rc::new(|_, _, _| {}),
                        menu: None,
                    },
                    [
                        update_button(&UpdateStatus::Ready, move |_, _, _| {
                            restarts.set(restarts.get() + 1)
                        }),
                        Some(own),
                    ]
                    .into_iter()
                    .flatten(),
                    super::TitleSearch {
                        query: None,
                        on_open: Box::new(|_, _, _| {}),
                    },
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
            ("shell/title-bar/back", false),
            ("shell/title-bar/forward", false),
            ("shell/title-bar/leading", true),
            ("shell/title-bar/account-pill", true),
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

    /// The leading end that leaves the search the same room as `leading` did before the arrows.
    fn before_arrows(leading: f32) -> f32 {
        leading - NAV_BUTTONS_WIDTH - NAV_SEARCH_GAP
    }

    #[test]
    fn search_stays_centered_while_it_fits() {
        let span = search_span(1280., before_arrows(200.), 1080.).expect("visible");
        assert_eq!(span.width, SEARCH_WIDTH);
        assert_eq!(span.left + span.width / 2., 640.);
    }

    #[test]
    fn search_shrinks_centered_before_it_shifts() {
        let span = search_span(800., before_arrows(200.), 580.).expect("visible");
        assert_eq!(span.left + span.width / 2., 400.);
        assert_eq!(span.width, 344.);
        let shifted = search_span(800., before_arrows(200.), 500.).expect("visible");
        assert_eq!(shifted.width, SEARCH_MIN_WIDTH);
        assert_eq!(shifted.left + shifted.width, 492.);
    }

    #[test]
    fn search_takes_the_room_left_and_hides_without_any() {
        let span = search_span(640., before_arrows(200.), 400.).expect("visible");
        assert_eq!((span.left, span.width), (208., 184.));
        assert_eq!(search_span(640., before_arrows(300.), 340.), None);
    }

    #[test]
    fn the_arrows_sit_left_of_the_search_like_teams() {
        let span = search_span(1280., 200., 1080.).expect("visible");
        let left = nav_span_left(Some(span), 200., 1080.).expect("arrows shown");
        assert_eq!(left + NAV_BUTTONS_WIDTH + NAV_SEARCH_GAP, span.left);
        assert!(left >= 200. + SEARCH_GAP);
        // A narrow window shrinks the search toward the arrows; they never cover the leading items.
        let narrow = search_span(640., 200., 400.).expect("visible");
        assert_eq!(
            nav_span_left(Some(narrow), 200., 400.),
            Some(200. + SEARCH_GAP)
        );
        // Without the search the arrows follow the leading items while they fit, and hide
        // rather than cover the trailing controls.
        assert_eq!(nav_span_left(None, 300., 400.), Some(300. + SEARCH_GAP));
        assert_eq!(nav_span_left(None, 300., 360.), None);
    }

    #[test]
    fn a_tight_title_bar_hides_the_arrows_before_the_search() {
        // Room for the search alone, not for the arrows next to it.
        let (span, arrows) = title_layout(640., 300., 380.);
        let span = span.expect("search kept");
        assert_eq!(arrows, None);
        // The search starts right after the leading items, where the arrows would have gone.
        assert_eq!(span.left, 300. + SEARCH_GAP);
        // With room for both, both show.
        let (span, arrows) = title_layout(1280., 200., 1080.);
        assert!(span.is_some() && arrows.is_some());
    }
}
