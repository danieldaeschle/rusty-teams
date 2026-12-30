use std::rc::Rc;

#[cfg(not(target_os = "linux"))]
use crate::Icon;
use crate::{
    ActiveTheme, IconName, InteractiveElementExt as _, StyledExt, h_flex,
};
use gpui::{
    AnyElement, App, Background, ClickEvent, Context, Decorations, Hsla, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Pixels, Render, RenderOnce, Rgba,
    StatefulInteractiveElement as _, StyleRefinement, Styled, TitlebarOptions, Window,
    WindowControlArea, WindowOptions, div, linear_color_stop, linear_gradient,
    prelude::FluentBuilder as _, px,
};
use smallvec::SmallVec;

pub const TITLE_BAR_HEIGHT: Pixels = px(34.);
#[cfg(target_os = "macos")]
const TITLE_BAR_LEFT_PADDING: Pixels = px(80.);
#[cfg(not(target_os = "macos"))]
const TITLE_BAR_LEFT_PADDING: Pixels = px(12.);
/// Windows 11 caption button width at 100% scale.
#[cfg_attr(target_os = "linux", allow(dead_code))]
const CONTROL_BUTTON_WIDTH: Pixels = px(46.);
/// Box that renders the 16/24 window glyphs 10 px wide, like Segoe Fluent Icons at 10 px.
#[cfg_attr(target_os = "linux", allow(dead_code))]
const CONTROL_ICON_SIZE: Pixels = px(15.);
#[cfg(not(target_os = "linux"))]
const CONTROL_GLYPH_SIZE: Pixels = px(10.);
#[cfg(not(target_os = "linux"))]
const CLOSE_RED: u32 = 0xc42b1c;

/// The icon font of Windows 11, or the one of Windows 10, which has the same glyphs.
#[cfg(not(target_os = "linux"))]
fn caption_font(window: &Window) -> Option<gpui::Font> {
    ["Segoe Fluent Icons", "Segoe MDL2 Assets"]
        .into_iter()
        .map(gpui::font)
        .find(|font| {
            let text_system = window.text_system();
            // A missing font resolves to another family.
            text_system
                .get_font_for_id(text_system.resolve_font(font))
                .is_some_and(|found| found.family == font.family)
        })
}

/// libadwaita 1.9 `windowcontrols`: a 16 px icon with 4 px padding drawn as a 24 px circle,
/// in a button with 5 px padding, 3 px apart (`border-spacing`).
#[cfg(target_os = "linux")]
const LINUX_CONTROL_CIRCLE: Pixels = px(24.);
#[cfg(target_os = "linux")]
const LINUX_CONTROL_ICON: Pixels = px(16.);
#[cfg(target_os = "linux")]
const LINUX_CONTROL_PADDING: Pixels = px(5.);
#[cfg(target_os = "linux")]
const LINUX_CONTROL_SPACING: Pixels = px(3.);
/// Room between buttons on the left and the bar's own content.
#[cfg(target_os = "linux")]
const LINUX_LEFT_CONTROLS_GAP: Pixels = px(6.);
/// The circle fill, as libadwaita's `currentColor` mix: idle, hovered, pressed.
#[cfg(target_os = "linux")]
const ADWAITA_FILL: [f32; 3] = [0.10, 0.15, 0.30];

/// The stroke of the window glyphs on a 16 px grid, 0 until known.
#[cfg(target_os = "linux")]
static GLYPH_WEIGHT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Reads the desktop's icon theme off the UI thread, once, so the window buttons can draw
/// their glyphs at its weight. An app may call this at startup; the first title bar does too.
#[cfg(target_os = "linux")]
pub fn preload_window_controls() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("window-glyphs".into())
            .spawn(|| {
                let theme = std::process::Command::new("gsettings")
                    .args(["get", "org.gnome.desktop.interface", "icon-theme"])
                    .output()
                    .ok()
                    .map(|output| String::from_utf8_lossy(&output.stdout).into_owned());
                let weight = match LinuxControlStyle::current() {
                    LinuxControlStyle::Breeze => 1.,
                    LinuxControlStyle::Adwaita => glyph_weight_for(theme.as_deref()),
                };
                GLYPH_WEIGHT.store(weight as u8, std::sync::atomic::Ordering::Relaxed);
            });
    });
}

/// The stroke of the `window-*-symbolic` icons on a 16 px grid: 1 px in Ubuntu's Yaru icon
/// theme and in Breeze, 2 px in Adwaita's, which is also the answer until the theme is read.
#[cfg(target_os = "linux")]
fn glyph_weight() -> f32 {
    preload_window_controls();
    match GLYPH_WEIGHT.load(std::sync::atomic::Ordering::Relaxed) {
        1 => 1.,
        _ => 2.,
    }
}

#[cfg(any(target_os = "linux", test))]
fn glyph_weight_for(icon_theme: Option<&str>) -> f32 {
    let yaru = icon_theme.is_some_and(|theme| theme.trim().trim_matches('\'').starts_with("Yaru"));
    if yaru { 1. } else { 2. }
}

/// Paints a window button's glyph on a 16 px grid in the current text color, the way GTK
/// recolors the symbolic icons: minimize a bar at y 10, maximize a square from 4 to 12,
/// restore a smaller square, close an X from 4 to 12.
#[cfg(target_os = "linux")]
fn linux_glyph(button: gpui::WindowButton, restore: bool) -> impl IntoElement {
    use gpui::{PathBuilder, canvas, point};
    let weight = glyph_weight();
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let color = window.text_style().color;
            let origin = bounds.origin;
            let at = |x: f32, y: f32| point(origin.x + px(x), origin.y + px(y));
            // Paths, not quads: GTK antialiases the icons at fractional scales, where a quad's
            // 1 px edge would snap to 2 device pixels.
            let mut rects = |rects: &[(f32, f32, f32, f32)], color: Hsla| {
                let mut path = PathBuilder::fill();
                for &(x, y, w, h) in rects {
                    path.move_to(at(x, y));
                    path.line_to(at(x + w, y));
                    path.line_to(at(x + w, y + h));
                    path.line_to(at(x, y + h));
                    path.close();
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, color);
                }
            };
            let square = |x: f32, y: f32, side: f32| {
                [
                    (x, y, side, weight),
                    (x, y + side - weight, side, weight),
                    (x, y + weight, weight, side - 2. * weight),
                    (x + side - weight, y + weight, weight, side - 2. * weight),
                ]
            };
            match button {
                gpui::WindowButton::Minimize => rects(&[(4., 10., 8., weight)], color),
                gpui::WindowButton::Maximize if !restore => rects(&square(4., 4., 8.), color),
                gpui::WindowButton::Maximize if weight < 2. => {
                    // Yaru: a 6 px square in front, the corner of the one behind at half strength.
                    rects(&square(4., 6., 6.), color);
                    rects(&[(6., 4., 6., 1.), (11., 5., 1., 5.)], color.opacity(0.5));
                }
                gpui::WindowButton::Maximize => rects(&square(5., 5., 6.), color),
                gpui::WindowButton::Close => {
                    // Yaru's X is 1.25 px across its arms (0.883 px each side of the diagonal).
                    let (from, to) = if weight < 2. { (4.35, 11.65) } else { (4.5, 11.5) };
                    let mut path = PathBuilder::stroke(px(weight * 1.25));
                    path.move_to(at(from, from));
                    path.line_to(at(to, to));
                    path.move_to(at(to, from));
                    path.line_to(at(from, to));
                    if let Ok(path) = path.build() {
                        window.paint_path(path, color);
                    }
                }
            }
        },
    )
    .size(LINUX_CONTROL_ICON)
}

/// Window buttons follow the desktop: GNOME's circles, or on KDE the same glyphs bare,
/// with a circle (red for close) only under the pointer, as Breeze does.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinuxControlStyle {
    Adwaita,
    Breeze,
}

#[cfg(any(target_os = "linux", test))]
impl LinuxControlStyle {
    #[cfg(target_os = "linux")]
    fn current() -> Self {
        static STYLE: std::sync::OnceLock<LinuxControlStyle> = std::sync::OnceLock::new();
        *STYLE.get_or_init(|| {
            Self::for_desktop(std::env::var("XDG_CURRENT_DESKTOP").ok().as_deref())
        })
    }

    fn for_desktop(desktop: Option<&str>) -> Self {
        let kde = desktop.is_some_and(|desktop| {
            desktop
                .split(':')
                .any(|name| name.eq_ignore_ascii_case("KDE"))
        });
        if kde { Self::Breeze } else { Self::Adwaita }
    }
}

fn default_title_bar_background(title_bar: Hsla, background: Hsla) -> Background {
    let title_bar_rgb = title_bar.to_rgb();
    let background_rgb = background.to_rgb();
    let mixed = Hsla::from(Rgba {
        r: title_bar_rgb.r * 0.55 + background_rgb.r * 0.45,
        g: title_bar_rgb.g * 0.55 + background_rgb.g * 0.45,
        b: title_bar_rgb.b * 0.55 + background_rgb.b * 0.45,
        a: title_bar_rgb.a * 0.55 + background_rgb.a * 0.45,
    });

    linear_gradient(
        180.,
        linear_color_stop(mixed, 0.),
        linear_color_stop(title_bar, 1.),
    )
}

/// TitleBar used to customize the appearance of the title bar.
///
/// We can put some elements inside the title bar.
#[derive(IntoElement)]
pub struct TitleBar {
    style: StyleRefinement,
    children: SmallVec<[AnyElement; 1]>,
    on_close_window: Option<Rc<Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>>>,
}

impl TitleBar {
    /// Create a new TitleBar.
    pub fn new() -> Self {
        Self {
            style: StyleRefinement::default(),
            children: SmallVec::new(),
            on_close_window: None,
        }
    }

    /// Returns the default title bar options for compatible with the [`crate::TitleBar`].
    pub fn title_bar_options() -> TitlebarOptions {
        TitlebarOptions {
            title: None,
            appears_transparent: true,
            traffic_light_position: Some(gpui::point(px(9.0), px(9.0))),
        }
    }

    /// Returns the default window options for compatible with the [`crate::TitleBar`].
    ///
    /// Use this as the base of the [`WindowOptions`] of any window that renders a
    /// [`crate::TitleBar`], so the title bar owns dragging and double clicking itself:
    ///
    /// ```no_run
    /// # mod gpui_kit { pub use gpui::*; pub extern crate gpui_component as component; }
    /// # use gpui_kit::WindowOptions;
    /// # use gpui_kit::component::TitleBar;
    /// let options = WindowOptions {
    ///     window_min_size: None,
    ///     ..TitleBar::window_options()
    /// };
    /// ```
    pub fn window_options() -> WindowOptions {
        WindowOptions {
            titlebar: Some(Self::title_bar_options()),
            // The title bar draws itself and moves the window via `start_window_move`,
            // so AppKit must not treat it as a system window-move region. Otherwise macOS
            // handles title bar double clicks on its own (in addition to `on_double_click`
            // below) and delays title bar clicks while disambiguating double clicks.
            app_owns_titlebar_drag: true,
            ..Default::default()
        }
    }

    /// Add custom for close window event, default is None, then click X button will call `window.remove_window()`.
    /// Linux only, this will do nothing on other platforms.
    pub fn on_close_window(
        mut self,
        f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        if cfg!(target_os = "linux") {
            self.on_close_window = Some(Rc::new(Box::new(f)));
        }
        self
    }
}

// We don't need implementation the click event for the control buttons.
// If user clicked in the bounds, the window event will be triggered.
#[derive(IntoElement, Clone)]
enum ControlIcon {
    Minimize,
    Restore,
    Maximize,
    Close {
        #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
        on_close_window: Option<Rc<Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>>>,
    },
}

impl ControlIcon {
    fn minimize() -> Self {
        Self::Minimize
    }

    fn restore() -> Self {
        Self::Restore
    }

    fn maximize() -> Self {
        Self::Maximize
    }

    fn close(on_close_window: Option<Rc<Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>>>) -> Self {
        Self::Close { on_close_window }
    }

    fn id(&self) -> &'static str {
        match self {
            Self::Minimize => "minimize",
            Self::Restore => "restore",
            Self::Maximize => "maximize",
            Self::Close { .. } => "close",
        }
    }

    #[cfg_attr(target_os = "linux", allow(dead_code))]
    fn icon(&self) -> IconName {
        match self {
            Self::Minimize => IconName::WindowMinimize,
            Self::Restore => IconName::WindowRestore,
            Self::Maximize => IconName::WindowMaximize,
            Self::Close { .. } => IconName::WindowClose,
        }
    }

    #[cfg_attr(target_os = "linux", allow(dead_code))]
    fn window_control_area(&self) -> WindowControlArea {
        match self {
            Self::Minimize => WindowControlArea::Min,
            Self::Restore | Self::Maximize => WindowControlArea::Max,
            Self::Close { .. } => WindowControlArea::Close,
        }
    }

    fn is_close(&self) -> bool {
        matches!(self, Self::Close { .. })
    }
}

impl RenderOnce for ControlIcon {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        #[cfg(target_os = "linux")]
        {
            let _ = window;
            self.render_linux(cx).into_any_element()
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.render_caption(window, cx).into_any_element()
        }
    }
}

impl ControlIcon {
    /// Windows' caption buttons: its own glyphs, and the colors WinUI's title bar gives them.
    #[cfg(not(target_os = "linux"))]
    fn render_caption(self, window: &Window, cx: &App) -> impl IntoElement {
        let is_windows = cfg!(target_os = "windows");
        let foreground = cx.theme().foreground;
        let idle_fg = if window.is_window_active() {
            foreground
        } else {
            foreground.opacity(0.36)
        };
        let (hover_fg, hover_bg, active_fg, active_bg) = if self.is_close() {
            let red: Hsla = gpui::rgb(CLOSE_RED).into();
            let white = gpui::white();
            (white, red, white.opacity(0.7), red.opacity(0.9))
        } else {
            (
                foreground,
                foreground.opacity(0.06),
                foreground.opacity(0.79),
                foreground.opacity(0.04),
            )
        };
        let glyph = match caption_font(window) {
            Some(font) => div()
                .font(font)
                .text_size(CONTROL_GLYPH_SIZE)
                .line_height(CONTROL_GLYPH_SIZE)
                .child(self.glyph())
                .into_any_element(),
            None => Icon::new(self.icon())
                .size(CONTROL_ICON_SIZE)
                .into_any_element(),
        };
        div()
            .id(self.id())
            .flex()
            .w(CONTROL_BUTTON_WIDTH)
            .h_full()
            .flex_shrink_0()
            .justify_center()
            .content_center()
            .items_center()
            .text_color(idle_fg)
            .hover(|style| style.bg(hover_bg).text_color(hover_fg))
            .active(|style| style.bg(active_bg).text_color(active_fg))
            .when(is_windows, |this| {
                this.window_control_area(self.window_control_area())
            })
            .child(glyph)
    }

    /// ChromeMinimize, ChromeRestore, ChromeMaximize and ChromeClose of the Windows icon fonts.
    #[cfg(not(target_os = "linux"))]
    fn glyph(&self) -> &'static str {
        match self {
            Self::Minimize => "\u{e921}",
            Self::Restore => "\u{e923}",
            Self::Maximize => "\u{e922}",
            Self::Close { .. } => "\u{e8bb}",
        }
    }
}

impl ControlIcon {
    #[cfg(target_os = "linux")]
    fn on_press(&self, window: &mut Window, cx: &mut App) {
        match self {
            Self::Minimize => window.minimize_window(),
            Self::Restore | Self::Maximize => window.zoom_window(),
            Self::Close { on_close_window } => match on_close_window {
                Some(f) => f(&ClickEvent::default(), window, cx),
                None => window.remove_window(),
            },
        }
    }

    /// The desktop's look: a padded button whose circle reacts to the whole button.
    #[cfg(target_os = "linux")]
    fn render_linux(self, cx: &App) -> impl IntoElement {
        let style = LinuxControlStyle::current();
        // GTK's header bar text is 80% black (Adwaita `rgb(0 0 6 / 80%)`, Yaru `#3d3d3d`), and
        // the circle mixes that color, not the full text color.
        let foreground = cx.theme().foreground.opacity(0.8);
        let [idle, hovered, pressed] = ADWAITA_FILL.map(|alpha| foreground.opacity(alpha));
        let idle = match style {
            LinuxControlStyle::Adwaita => idle,
            LinuxControlStyle::Breeze => gpui::transparent_black(),
        };
        let breeze_close = style == LinuxControlStyle::Breeze && self.is_close();
        let (hovered, pressed, hovered_fg) = if breeze_close {
            (
                cx.theme().danger,
                cx.theme().danger_active,
                cx.theme().danger_foreground,
            )
        } else {
            (hovered, pressed, foreground)
        };
        let group = gpui::SharedString::new_static(match self {
            Self::Minimize => "window-control-minimize",
            Self::Restore => "window-control-restore",
            Self::Maximize => "window-control-maximize",
            Self::Close { .. } => "window-control-close",
        });
        let (button, restore) = match self {
            Self::Minimize => (gpui::WindowButton::Minimize, false),
            Self::Maximize => (gpui::WindowButton::Maximize, false),
            Self::Restore => (gpui::WindowButton::Maximize, true),
            Self::Close { .. } => (gpui::WindowButton::Close, false),
        };
        let control = self.clone();
        div()
            .id(self.id())
            .group(group.clone())
            .flex()
            .flex_none()
            .h_full()
            .px(LINUX_CONTROL_PADDING)
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                control.on_press(window, cx);
            })
            .child(
                div()
                    .id("circle")
                    .size(LINUX_CONTROL_CIRCLE)
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(idle)
                    .text_color(foreground)
                    .group_hover(group.clone(), |style| {
                        style.bg(hovered).text_color(hovered_fg)
                    })
                    .group_active(group, |style| style.bg(pressed).text_color(hovered_fg))
                    .child(linux_glyph(button, restore)),
            )
    }
}

#[derive(IntoElement)]
struct WindowControls {
    on_close_window: Option<Rc<Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>>>,
    /// Linux places buttons on both sides; elsewhere they are all on the right.
    left: bool,
}

/// The desktop's button order for one side (GNOME's `button-layout`, e.g.
/// `close:` or `:minimize,maximize,close`); minimize and maximize only when supported.
#[cfg(target_os = "linux")]
fn linux_buttons(
    layout: gpui::WindowButtonLayout,
    left: bool,
    supported: gpui::WindowControls,
) -> Vec<gpui::WindowButton> {
    let side = if left { layout.left } else { layout.right };
    side.into_iter()
        .flatten()
        .filter(|button| match button {
            gpui::WindowButton::Minimize => supported.minimize,
            gpui::WindowButton::Maximize => supported.maximize,
            gpui::WindowButton::Close => true,
        })
        .collect()
}

impl RenderOnce for WindowControls {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = if self.left {
            "window-controls-left"
        } else {
            "window-controls"
        };
        if cfg!(target_os = "macos") || cfg!(target_family = "wasm") {
            return div().id(id);
        }

        // Under server-side decorations the window manager already renders
        // its own title bar, complete with min/max/close; drawing ours as
        // well stacks a duplicate set of controls on top of it (most
        // visibly two close buttons). gpui falls back to server-side
        // decorations on X11 sessions without a compositor, and a Wayland
        // compositor may grant server mode even when client mode was
        // requested. Skip ours unless this window is actually client-side
        // decorated, mirroring the `is_client_decorated` gating of the
        // title bar's window-menu overlay.
        #[cfg(target_os = "linux")]
        if !matches!(window.window_decorations(), Decorations::Client { .. }) {
            return div().id(id);
        }

        // The window manager declares which controls it can honor; a tiling
        // compositor may support neither minimize nor maximize. Close is
        // always ours to offer.
        let supported = window.window_controls();

        #[cfg(target_os = "linux")]
        {
            let layout = cx
                .button_layout()
                .unwrap_or_else(gpui::WindowButtonLayout::linux_default);
            let on_close_window = self.on_close_window;
            let maximized = window.is_maximized();
            let buttons = linux_buttons(layout, self.left, supported);
            return h_flex()
                .id(id)
                .items_center()
                .flex_shrink_0()
                .h_full()
                .gap(LINUX_CONTROL_SPACING)
                .when(self.left && !buttons.is_empty(), |this| {
                    this.mr(LINUX_LEFT_CONTROLS_GAP)
                })
                .children(
                    buttons
                        .into_iter()
                        .map(|button| match button {
                            gpui::WindowButton::Minimize => ControlIcon::minimize(),
                            gpui::WindowButton::Maximize if maximized => ControlIcon::restore(),
                            gpui::WindowButton::Maximize => ControlIcon::maximize(),
                            gpui::WindowButton::Close => {
                                ControlIcon::close(on_close_window.clone())
                            }
                        }),
                );
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = cx;
            if self.left {
                return div().id("window-controls-left");
            }
            return h_flex()
                .id("window-controls")
                .items_center()
                .flex_shrink_0()
                .h_full()
                .when(supported.minimize, |this| {
                    this.child(ControlIcon::minimize())
                })
                .when(supported.maximize, |this| {
                    this.child(if window.is_maximized() {
                        ControlIcon::restore()
                    } else {
                        ControlIcon::maximize()
                    })
                })
                .child(ControlIcon::close(self.on_close_window));
        }
    }
}

impl Styled for TitleBar {
    fn style(&mut self) -> &mut gpui::StyleRefinement {
        &mut self.style
    }
}

impl ParentElement for TitleBar {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

struct TitleBarState {
    should_move: bool,
}

// TODO: Remove this when GPUI has released v0.2.3
impl Render for TitleBarState {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl RenderOnce for TitleBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let is_client_decorated = matches!(window.window_decorations(), Decorations::Client { .. });
        let is_web = cfg!(target_family = "wasm");
        let is_linux = cfg!(target_os = "linux");
        let is_macos = cfg!(target_os = "macos");

        let state = window.use_state(cx, |_, _| TitleBarState { should_move: false });
        let radii = crate::window_border::window_corner_radii(window, cx);

        div().flex_shrink_0().child(
            div()
                .id("title-bar")
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .h(TITLE_BAR_HEIGHT)
                // The macOS traffic lights are hidden in fullscreen, so their inset goes too.
                .when(!(cfg!(target_os = "macos") && window.is_fullscreen()), |this| {
                    // The traffic lights stay on the left in every language.
                    if is_macos && gpui::mirrored() {
                        this.pr(TITLE_BAR_LEFT_PADDING)
                    } else {
                        this.pl(TITLE_BAR_LEFT_PADDING)
                    }
                })
                .border_b_1()
                .border_color(cx.theme().title_bar_border)
                .bg(default_title_bar_background(
                    cx.theme().title_bar,
                    cx.theme().background,
                ))
                .refine_style(&self.style)
                // The bar fills the frame's top corners; GPUI clips children square. Only
                // a rounded window overrides the caller's own corners.
                .when(radii.top_left > px(0.), |this| this.rounded_tl(radii.top_left))
                .when(radii.top_right > px(0.), |this| this.rounded_tr(radii.top_right))
                .when(is_linux, |this| {
                    this.on_double_click(|_, window, _| window.zoom_window())
                })
                .when(is_macos, |this| {
                    this.on_double_click(|_, window, _| window.titlebar_double_click())
                })
                .on_mouse_down_out(window.listener_for(&state, |state, _, _, _| {
                    state.should_move = false;
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    window.listener_for(&state, |state, _, _, _| {
                        state.should_move = true;
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    window.listener_for(&state, |state, _, _, _| {
                        state.should_move = false;
                    }),
                )
                .on_mouse_move(window.listener_for(&state, |state, _, window, _| {
                    if state.should_move {
                        state.should_move = false;
                        window.start_window_move();
                    }
                }))
                // Buttons the desktop puts on the left (GNOME's `close,minimize:`).
                .when(cfg!(target_os = "linux"), |this| {
                    this.child(WindowControls {
                        on_close_window: self.on_close_window.clone(),
                        left: true,
                    })
                })
                .child(
                    h_flex()
                        .id("bar")
                        .h_full()
                        .justify_between()
                        .flex_shrink_0()
                        .flex_1()
                        .when(!is_web, |this| {
                            this.window_control_area(WindowControlArea::Drag)
                                .when(window.is_fullscreen(), |this| this.pl_3())
                                .when(is_linux && is_client_decorated, |this| {
                                    this.child(
                                        div()
                                            .top_0()
                                            .left_0()
                                            .absolute()
                                            .size_full()
                                            .h_full()
                                            .on_mouse_down(
                                                MouseButton::Right,
                                                move |ev, window, _| {
                                                    window.show_window_menu(ev.position)
                                                },
                                            ),
                                    )
                                })
                        })
                        .children(self.children),
                )
                .child(WindowControls {
                    on_close_window: self.on_close_window,
                    left: false,
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaru_draws_thin_window_glyphs_and_adwaita_bold_ones() {
        assert_eq!(glyph_weight_for(Some("'Yaru-red'\n")), 1.);
        assert_eq!(glyph_weight_for(Some("'Adwaita'\n")), 2.);
        assert_eq!(glyph_weight_for(None), 2.);
    }

    #[test]
    fn kde_gets_breeze_buttons_and_every_other_desktop_adwaita() {
        assert_eq!(
            LinuxControlStyle::for_desktop(Some("KDE")),
            LinuxControlStyle::Breeze
        );
        assert_eq!(
            LinuxControlStyle::for_desktop(Some("ubuntu:GNOME")),
            LinuxControlStyle::Adwaita
        );
        assert_eq!(
            LinuxControlStyle::for_desktop(None),
            LinuxControlStyle::Adwaita
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn buttons_follow_the_desktop_layout_and_what_the_compositor_supports() {
        use gpui::{WindowButton, WindowButtonLayout, WindowControls};
        let layout = WindowButtonLayout::parse("close:minimize,maximize").unwrap();
        let all = WindowControls {
            fullscreen: true,
            maximize: true,
            minimize: true,
            window_menu: true,
        };
        assert_eq!(linux_buttons(layout, true, all), vec![WindowButton::Close]);
        assert_eq!(
            linux_buttons(layout, false, all),
            vec![WindowButton::Minimize, WindowButton::Maximize]
        );
        let tiling = WindowControls {
            maximize: false,
            minimize: false,
            ..all
        };
        assert!(linux_buttons(layout, false, tiling).is_empty());
    }
    use gpui::{Rgba, linear_color_stop, linear_gradient};

    #[test]
    fn test_default_title_bar_background() {
        let title_bar = Hsla::black();
        let background = Hsla::white();

        assert_eq!(
            default_title_bar_background(title_bar, background),
            linear_gradient(
                180.,
                linear_color_stop(
                    Hsla::from(Rgba {
                        r: 0.45,
                        g: 0.45,
                        b: 0.45,
                        a: 1.,
                    }),
                    0.,
                ),
                linear_color_stop(title_bar, 1.),
            )
        );
    }
}
