use app_ui_kit::spoken::read_news;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::title_bar::{TITLE_BAR_HEIGHT, app_icon_image};
use crate::appearance::AppIcon;
use crate::backend::ConnectionState;
use crate::browser_sign_in::BrowserSignInState;
use crate::i18n::tr;
use crate::theme;

const MIN_VISIBLE: Duration = Duration::from_millis(400);
const STARTING_FOR: Duration = Duration::from_millis(300);
const HINT_AFTER: Duration = Duration::from_secs(8);
const GIVE_UP_AFTER: Duration = Duration::from_secs(30);
const FADE_OUT: Duration = Duration::from_millis(220);
pub const CONTENT_RISE: Duration = Duration::from_millis(260);
pub const CONTENT_RISE_OFFSET: f32 = 8.;
const LOGO_SIZE: f32 = 76.;
const LOGO_BREATH: f32 = 0.04;
/// Sizes drawn between the smallest and the largest logo.
const BREATH_STEPS: usize = 32;
const BREATH_PERIOD: Duration = Duration::from_millis(2400);
const BAR_WIDTH: f32 = 168.;
const BAR_HEIGHT: f32 = 3.;
const BAR_TOP_GAP: f32 = 32.;
const SWEEP_SHARE: f32 = 0.4;
const SWEEP_PERIOD: Duration = Duration::from_millis(1300);
const STATUS_TOP_GAP: f32 = 14.;
const STATUS_SIZE: f32 = 13.;
const STATUS_SWAP: Duration = Duration::from_millis(180);
const STATUS_SWAP_OFFSET: f32 = 4.;
const HINT_SIZE: f32 = 12.;
pub const STILL_RECHECK: Duration = Duration::from_millis(250);

pub struct StartupFacts<'a> {
    pub elapsed: Duration,
    pub connection: &'a ConnectionState,
    pub browser_sign_in: &'a BrowserSignInState,
    pub has_chats: bool,
    pub synced: bool,
    pub demo: bool,
    pub opening: Option<String>,
    /// The host the sign-in window shows, while it is open.
    pub sign_in_host: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Loading {
        status: String,
        running: bool,
        hint: Option<String>,
    },
    Ready,
}

pub fn phase(facts: &StartupFacts) -> Phase {
    // Personal MSA refusal wins over a still-open managed browser (AwaitingSignIn
    // after the user signed in with a consumer account) and over GIVE_UP_AFTER.
    if matches!(facts.connection, ConnectionState::UnsupportedAccount) {
        return Phase::Loading {
            status: tr("auth.splash.personal_account_unsupported"),
            running: false,
            hint: None,
        };
    }
    // Managed-browser phases must win over a warm cache, or re-auth would
    // skip the splash and never show opening/awaiting/finishing/failed copy.
    if let Some(phase) = browser_phase(facts) {
        return phase;
    }
    let content_ready = facts.has_chats || facts.synced || facts.demo;
    if facts.elapsed >= MIN_VISIBLE && content_ready && facts.opening.is_none() {
        return Phase::Ready;
    }
    let signing_in = matches!(facts.connection, ConnectionState::LoginRequired);
    if facts.elapsed >= GIVE_UP_AFTER && !(signing_in && !content_ready) {
        return Phase::Ready;
    }
    let late_hint =
        (facts.elapsed >= HINT_AFTER && !content_ready).then(|| tr("auth.splash.first_start_hint"));
    let loading = |status: String| Phase::Loading {
        status,
        running: true,
        hint: late_hint.clone(),
    };
    if matches!(facts.connection, ConnectionState::LoginRequired) {
        return Phase::Loading {
            status: tr("auth.splash.awaiting_browser"),
            running: false,
            hint: None,
        };
    }
    if facts.elapsed < STARTING_FOR {
        return loading(tr("auth.splash.starting"));
    }
    if content_ready {
        return loading(facts.opening.as_ref().map_or_else(
            || tr("auth.splash.syncing"),
            |title| tr("auth.splash.opening").replace("%{title}", title),
        ));
    }
    match facts.connection {
        ConnectionState::Connecting => loading(tr("auth.splash.signing_in")),
        ConnectionState::Online => loading(tr("auth.splash.loading_chats")),
        _ => loading(tr("auth.splash.cannot_reach")),
    }
}

fn browser_phase(facts: &StartupFacts) -> Option<Phase> {
    let late_browser_hint =
        (facts.elapsed >= HINT_AFTER).then(|| tr("auth.splash.browser_still_loading_hint"));
    match facts.browser_sign_in {
        BrowserSignInState::Idle => None,
        BrowserSignInState::Opening => Some(Phase::Loading {
            status: tr("auth.splash.opening_browser"),
            running: true,
            hint: late_browser_hint,
        }),
        BrowserSignInState::AwaitingSignIn => Some(Phase::Loading {
            status: tr("auth.splash.awaiting_browser"),
            running: false,
            hint: facts
                .sign_in_host
                .map(crate::connection_banner::sign_in_page_text)
                .or(late_browser_hint),
        }),
        BrowserSignInState::Finishing => Some(Phase::Loading {
            status: tr("auth.splash.finishing"),
            running: true,
            hint: None,
        }),
        BrowserSignInState::Failed(detail) => Some(Phase::Loading {
            status: tr("auth.splash.browser_failed"),
            running: false,
            hint: Some(detail.clone()),
        }),
    }
}

pub struct Splash {
    started: Instant,
    hidden_at: Option<Instant>,
    pub recheck_scheduled: bool,
    logo: Option<LogoSource>,
}

impl Default for Splash {
    fn default() -> Self {
        Splash {
            started: Instant::now(),
            hidden_at: None,
            recheck_scheduled: false,
            logo: None,
        }
    }
}

impl Splash {
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    pub fn is_up(&self) -> bool {
        self.hidden_at.is_none()
    }

    /// The splash still covers the window while it fades out.
    pub fn covers_window(&self) -> bool {
        self.hidden_at
            .is_none_or(|hidden_at| hidden_at.elapsed() < FADE_OUT)
    }

    pub fn hide(&mut self) {
        self.hidden_at.get_or_insert_with(Instant::now);
    }

    pub fn content_rising(&self) -> Option<Duration> {
        self.hidden_at
            .map(|hidden_at| hidden_at.elapsed())
            .filter(|since| *since < CONTENT_RISE)
    }

    /// The steps for this window, once they are ready. Until then the logo stands still.
    fn logo_steps(
        &mut self,
        app_icon: AppIcon,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Arc<RenderImage>> {
        let source = LogoSource {
            app_icon,
            scale: window.scale_factor().to_bits(),
        };
        if self.logo != Some(source) {
            self.free_logo(Some(window), cx);
            self.logo = Some(source);
        }
        window.use_asset::<LogoSteps>(&source, cx).flatten()
    }

    /// GPUI keeps an asset and its textures until it is told otherwise.
    pub fn free_logo(&mut self, window: Option<&mut Window>, cx: &mut App) {
        let Some(source) = self.logo.take() else {
            return;
        };
        let steps = cx.fetch_asset::<LogoSteps>(&source).flatten();
        cx.remove_asset::<LogoSteps>(&source);
        if let Some(steps) = steps {
            cx.drop_image(steps, window);
        }
    }

    pub fn render(
        &mut self,
        phase: &Phase,
        action: Option<AnyElement>,
        corners: Corners<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        if !self.covers_window() {
            return None;
        }
        let fading = self.hidden_at.map(|hidden_at| hidden_at.elapsed());
        let still = cx.reduce_motion();
        let app_icon = crate::active_appearance::current(cx).app_icon;
        let steps = (!still)
            .then(|| self.logo_steps(app_icon, window, cx))
            .flatten();
        let (status, running, hint) = match phase {
            Phase::Loading {
                status,
                running,
                hint,
            } => (status.clone(), *running, hint.clone()),
            Phase::Ready => (String::new(), true, None),
        };
        let overlay = v_flex()
            .id("startup-splash")
            .debug_selector(|| "shell/splash".into())
            .occlude()
            .absolute()
            .top(px(TITLE_BAR_HEIGHT))
            .left_0()
            .right_0()
            .bottom_0()
            .items_center()
            .justify_center()
            .bg(theme::background())
            // It starts below the title bar, so only the bottom corners are the window's.
            .rounded_bl(corners.bottom_left)
            .rounded_br(corners.bottom_right)
            .child(logo(app_icon, steps))
            .child(bar(running, still))
            .child(status_line(status, still))
            .child(
                div()
                    .mt(px(6.))
                    .h(px(16.))
                    .text_size(px(HINT_SIZE))
                    .text_color(theme::text_faint())
                    .children(hint.map(|hint| read_news("splash-hint", hint))),
            )
            .children(action.map(|action| div().mt(px(12.)).child(action)));
        Some(match fading {
            Some(_) if !still => overlay
                .with_animation(
                    "startup-splash-fade",
                    Animation::new(FADE_OUT).with_easing(ease_out_quint()),
                    |overlay, delta| overlay.opacity(1. - delta),
                )
                .into_any_element(),
            _ => overlay.into_any_element(),
        })
    }
}

fn logo(app_icon: AppIcon, steps: Option<Arc<RenderImage>>) -> AnyElement {
    let frame = div()
        .size(px(LOGO_SIZE * (1. + LOGO_BREATH)))
        .flex()
        .items_center()
        .justify_center();
    let Some(steps) = steps else {
        return frame
            .child(img(app_icon_image(app_icon)).size(px(LOGO_SIZE)))
            .into_any_element();
    };
    frame
        .with_animation(
            "startup-splash-logo",
            Animation::new(BREATH_PERIOD).repeat(),
            move |frame, delta| {
                let wave = (1. - (delta * std::f32::consts::TAU).cos()) / 2.;
                let step = (wave * (BREATH_STEPS - 1) as f32).round() as usize;
                frame.child(logo_step(steps.clone(), step))
            },
        )
        .into_any_element()
}

/// One image pixel per device pixel, so nothing is scaled or snapped any more.
fn logo_step(steps: Arc<RenderImage>, step: usize) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let side = px(i32::from(steps.size(step).width) as f32 / window.scale_factor());
            let origin = bounds.center() - point(side / 2., side / 2.);
            let bounds = Bounds::new(window.pixel_snap_point(origin), size(side, side));
            let _ = window.paint_image(bounds, bounds, Corners::default(), steps, step, false);
        },
    )
    .size_full()
}

/// `scale` holds the bits of the window's scale factor: an `f32` has no hash.
#[derive(Clone, Copy, PartialEq, Hash)]
struct LogoSource {
    app_icon: AppIcon,
    scale: u32,
}

/// The logo in every size of one breath. GPUI snaps the edges of an image to device pixels, and the
/// logo grows by only a few of them in over a second, so scaling the element moves in visible steps.
struct LogoSteps;

impl Asset for LogoSteps {
    type Source = LogoSource;
    type Output = Option<Arc<RenderImage>>;

    fn load(
        source: LogoSource,
        _: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        async move { load_logo(source) }
    }
}

#[cfg(not(test))]
fn load_logo(source: LogoSource) -> Option<Arc<RenderImage>> {
    draw_logo(source)
}

/// Every test that opens the main window shows the logo first, so it is drawn once for all.
#[cfg(test)]
fn load_logo(source: LogoSource) -> Option<Arc<RenderImage>> {
    type Logos = Vec<(LogoSource, Arc<RenderImage>)>;
    static LOGOS: std::sync::Mutex<Logos> = std::sync::Mutex::new(Vec::new());
    let mut logos = LOGOS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((_, logo)) = logos.iter().find(|(known, _)| *known == source) {
        return Some(logo.clone());
    }
    let logo = draw_logo(source)?;
    logos.push((source, logo.clone()));
    Some(logo)
}

fn draw_logo(source: LogoSource) -> Option<Arc<RenderImage>> {
    let icon = image::load_from_memory(source.app_icon.png()).ok()?;
    let logo = LOGO_SIZE * f32::from_bits(source.scale);
    let steps = logo_steps(icon.to_rgba32f(), logo);
    Some(Arc::new(RenderImage::new(steps)))
}

/// `logo` is the smallest edge length in device pixels.
fn logo_steps(mut icon: image::Rgba32FImage, logo: f32) -> Vec<image::Frame> {
    let side = (logo * (1. + LOGO_BREATH)).ceil() as u32;
    // Premultiplied, or the clear corners would bleed their color into the edge.
    for pixel in icon.pixels_mut() {
        let alpha = pixel[3];
        for channel in 0..3 {
            pixel[channel] *= alpha;
        }
    }
    (0..BREATH_STEPS)
        .map(|step| {
            let grown = LOGO_BREATH * step as f32 / (BREATH_STEPS - 1) as f32;
            image::Frame::new(centered_logo(&icon, side, logo * (1. + grown)))
        })
        .collect()
}

/// `icon` with an edge length of `shown` pixels, which need not be whole, in the middle of a clear
/// square. The colors are in the order GPUI draws, BGRA.
fn centered_logo(icon: &image::Rgba32FImage, side: u32, shown: f32) -> image::RgbaImage {
    let detail = icon.width();
    let ratio = detail as f32 / shown;
    let margin = (side as f32 - shown) / 2.;
    // For each target pixel the source pixels under it, with the share of the target they cover.
    let covered: Vec<Vec<(u32, f32)>> = (0..side)
        .map(|target| {
            let from = (target as f32 - margin) * ratio;
            let to = from + ratio;
            let first = from.floor().max(0.) as u32;
            let last = (to.ceil().max(0.) as u32).min(detail);
            (first..last)
                .map(|source| {
                    let start = from.max(source as f32);
                    let end = to.min(source as f32 + 1.);
                    (source, (end - start).max(0.) / ratio)
                })
                .collect()
        })
        .collect();
    fn mix(weights: &[(u32, f32)], pixel: impl Fn(u32) -> [f32; 4]) -> [f32; 4] {
        let mut sum = [0.; 4];
        for &(source, weight) in weights {
            for (total, value) in sum.iter_mut().zip(pixel(source)) {
                *total += value * weight;
            }
        }
        sum
    }
    let narrowed = image::Rgba32FImage::from_fn(side, detail, |x, y| {
        image::Rgba(mix(&covered[x as usize], |source| {
            icon.get_pixel(source, y).0
        }))
    });
    image::RgbaImage::from_fn(side, side, |x, y| {
        let [red, green, blue, alpha] = mix(&covered[y as usize], |source| {
            narrowed.get_pixel(x, source).0
        });
        let byte = |value: f32| (value.clamp(0., 1.) * 255.).round() as u8;
        let plain = |value: f32| byte(if alpha > 0. { value / alpha } else { 0. });
        image::Rgba([plain(blue), plain(green), plain(red), byte(alpha)])
    })
}

fn bar(running: bool, still: bool) -> Div {
    let sweep_width = BAR_WIDTH * SWEEP_SHARE;
    let sweep = || {
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .w(px(sweep_width))
            .rounded(px(BAR_HEIGHT))
            .bg(theme::accent())
    };
    div()
        .relative()
        .mt(px(BAR_TOP_GAP))
        .w(px(BAR_WIDTH))
        .h(px(BAR_HEIGHT))
        .rounded(px(BAR_HEIGHT))
        .overflow_hidden()
        .bg(theme::border_strong())
        .when(!running, |bar| bar.invisible())
        .when(running && still, |bar| {
            bar.child(sweep().left(px((BAR_WIDTH - sweep_width) / 2.)))
        })
        .when(running && !still, |bar| {
            bar.child(
                sweep().with_animation(
                    "startup-splash-sweep",
                    Animation::new(SWEEP_PERIOD)
                        .repeat()
                        .with_easing(ease_in_out),
                    move |sweep, delta| {
                        let head = (BAR_WIDTH + sweep_width) * delta;
                        let start = (head - sweep_width).max(0.);
                        sweep.left(px(start)).w(px(head.min(BAR_WIDTH) - start))
                    },
                ),
            )
        })
}

fn status_line(status: String, still: bool) -> AnyElement {
    let line = read_news("splash-status", status.clone())
        .text_size(px(STATUS_SIZE))
        .text_color(theme::text_muted());
    let slot = div()
        .mt(px(STATUS_TOP_GAP))
        .h(px(STATUS_SIZE * 1.4))
        .relative();
    if still {
        return slot.child(line).into_any_element();
    }
    slot.child(line.relative().with_animation(
        ElementId::Name(format!("startup-splash-status-{status}").into()),
        Animation::new(STATUS_SWAP).with_easing(ease_out_quint()),
        |line, delta| {
            line.top(px(STATUS_SWAP_OFFSET * (1. - delta)))
                .opacity(delta)
        },
    ))
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        BREATH_STEPS, ConnectionState, LOGO_BREATH, Phase, StartupFacts, logo_steps, phase,
    };
    use crate::browser_sign_in::BrowserSignInState;

    fn facts(elapsed_ms: u64, connection: &ConnectionState) -> StartupFacts<'_> {
        facts_with(elapsed_ms, connection, &BrowserSignInState::Idle)
    }

    fn facts_with<'a>(
        elapsed_ms: u64,
        connection: &'a ConnectionState,
        browser_sign_in: &'a BrowserSignInState,
    ) -> StartupFacts<'a> {
        StartupFacts {
            elapsed: Duration::from_millis(elapsed_ms),
            connection,
            browser_sign_in,
            has_chats: false,
            synced: false,
            demo: false,
            opening: None,
            sign_in_host: None,
        }
    }

    fn status(phase: Phase) -> String {
        match phase {
            Phase::Loading { status, .. } => status,
            Phase::Ready => "ready".to_owned(),
        }
    }

    #[test]
    fn every_step_of_the_breathing_logo_is_a_little_larger() {
        let icon = image::Rgba32FImage::from_pixel(64, 64, image::Rgba([1., 0.5, 0., 1.]));
        for logo in [22.5, 23.] {
            let steps = logo_steps(icon.clone(), logo);
            assert_eq!(steps.len(), BREATH_STEPS);
            let area = |frame: &image::Frame| -> f32 {
                let alpha = |pixel: &image::Rgba<u8>| f32::from(pixel[3]) / 255.;
                frame.buffer().pixels().map(alpha).sum()
            };
            let areas: Vec<f32> = steps.iter().map(area).collect();
            assert!(areas.windows(2).all(|pair| pair[0] < pair[1]), "{areas:?}");
            let largest = logo * (1. + LOGO_BREATH);
            assert!((areas[0] - logo * logo).abs() < 1., "{areas:?}");
            assert!(
                (areas[BREATH_STEPS - 1] - largest * largest).abs() < 1.,
                "{areas:?}"
            );
            let first = steps[0].buffer();
            assert_eq!(first.get_pixel(12, 12).0, [0, 128, 255, 255]);
            assert_eq!(
                first.get_pixel(0, 12),
                first.get_pixel(first.width() - 1, 12)
            );
        }
    }

    #[test]
    fn clear_pixels_do_not_color_the_edge_of_the_logo() {
        let icon = image::Rgba32FImage::from_fn(64, 64, |x, _| {
            image::Rgba(if x < 31 {
                [0., 1., 0., 0.]
            } else {
                [1., 0., 0., 1.]
            })
        });
        let steps = logo_steps(icon, 20.);
        let mixed: Vec<_> = steps[0]
            .buffer()
            .pixels()
            .filter(|pixel| (1..255).contains(&pixel[3]))
            .collect();
        assert!(!mixed.is_empty());
        assert!(
            mixed.iter().all(|pixel| pixel.0[..3] == [0, 0, 255]),
            "{mixed:?}"
        );
    }

    #[test]
    fn a_warm_cache_shows_the_app_after_the_minimum() {
        let online = ConnectionState::Connecting;
        let warm = StartupFacts {
            has_chats: true,
            ..facts(100, &online)
        };
        assert_translated(&status(phase(&warm)));
        let warm = StartupFacts {
            has_chats: true,
            ..facts(450, &online)
        };
        assert_eq!(phase(&warm), Phase::Ready);
    }

    #[test]
    fn the_open_chat_holds_the_splash_until_its_messages_show() {
        let online = ConnectionState::Online;
        let opening = StartupFacts {
            has_chats: true,
            opening: Some("Release planning".to_owned()),
            ..facts(900, &online)
        };
        assert!(status(phase(&opening)).contains("Release planning"));
    }

    fn assert_translated(status: &str) {
        assert!(!status.is_empty());
        assert!(
            !status.starts_with("auth.splash."),
            "raw i18n key leaked: {status}"
        );
    }

    #[test]
    fn a_first_start_walks_through_sign_in_and_chats_with_a_late_hint() {
        let connecting = ConnectionState::Connecting;
        assert_translated(&status(phase(&facts(500, &connecting))));
        let online = ConnectionState::Online;
        assert_translated(&status(phase(&facts(2000, &online))));
        let Phase::Loading { hint, .. } = phase(&facts(9000, &online)) else {
            panic!("still loading")
        };
        assert!(hint.is_some());
        let synced = StartupFacts {
            synced: true,
            ..facts(9000, &online)
        };
        assert_eq!(phase(&synced), Phase::Ready);
    }

    #[test]
    fn sign_in_stops_the_bar_and_never_gives_up_without_content() {
        let login = ConnectionState::LoginRequired;
        let Phase::Loading { running, .. } = phase(&facts(60_000, &login)) else {
            panic!("still loading")
        };
        assert!(!running);
        let offline = ConnectionState::Failed("down".to_owned());
        assert_eq!(phase(&facts(31_000, &offline)), Phase::Ready);
    }

    #[test]
    fn a_personal_account_shows_a_clear_stop_without_reprompting() {
        let unsupported = ConnectionState::UnsupportedAccount;
        let Phase::Loading {
            running, status, ..
        } = phase(&facts(2_000, &unsupported))
        else {
            panic!("still loading")
        };
        assert!(!running);
        assert_translated(&status);
        assert!(!status.to_ascii_lowercase().contains("browser"));
        let Phase::Loading { running: still, .. } = phase(&facts(60_000, &unsupported)) else {
            panic!("unsupported account must not give up after 30s")
        };
        assert!(!still);
        // Stale AwaitingSignIn after the MSA signed in must not keep «awaiting browser».
        let awaiting = BrowserSignInState::AwaitingSignIn;
        let Phase::Loading {
            status: over_browser,
            ..
        } = phase(&facts_with(2_000, &unsupported, &awaiting))
        else {
            panic!("unsupported account must win over managed browser state")
        };
        assert!(!over_browser.to_ascii_lowercase().contains("browser"));
        assert_translated(&over_browser);
    }

    #[test]
    fn browser_awaiting_sign_in_stops_the_bar() {
        let connecting = ConnectionState::Connecting;
        let awaiting = BrowserSignInState::AwaitingSignIn;
        let Phase::Loading {
            running, status, ..
        } = phase(&facts_with(2_000, &connecting, &awaiting))
        else {
            panic!("still loading")
        };
        assert!(!running);
        assert_translated(&status);
    }

    #[test]
    fn browser_awaiting_sign_in_names_the_host_of_the_sign_in_page() {
        let connecting = ConnectionState::Connecting;
        let awaiting = BrowserSignInState::AwaitingSignIn;
        let mut facts = facts_with(2_000, &connecting, &awaiting);
        facts.sign_in_host = Some("idp.example.org");
        let Phase::Loading { hint, .. } = phase(&facts) else {
            panic!("still loading")
        };
        assert!(hint.is_some_and(|hint| hint.contains("idp.example.org")));
    }

    #[test]
    fn browser_opening_keeps_the_bar_running() {
        let connecting = ConnectionState::Connecting;
        let opening = BrowserSignInState::Opening;
        let Phase::Loading {
            running, status, ..
        } = phase(&facts_with(2_000, &connecting, &opening))
        else {
            panic!("still loading")
        };
        assert!(running);
        assert_translated(&status);
    }

    #[test]
    fn warm_cache_still_shows_managed_browser_phases() {
        let online = ConnectionState::Online;
        let awaiting = BrowserSignInState::AwaitingSignIn;
        let warm = StartupFacts {
            has_chats: true,
            ..facts_with(450, &online, &awaiting)
        };
        let Phase::Loading {
            running, status, ..
        } = phase(&warm)
        else {
            panic!("managed browser must keep splash over warm cache")
        };
        assert!(!running);
        assert_translated(&status);
    }
}
