//! macOS visible embed: a WKWebView subview of the GPUI window's content
//! view, behind the same API the WebView2 embed implements on Windows
//! (ADR 0039 P3, used by inline video).
//!
//! Everything here runs on the calling thread, which must be the main
//! thread: GPUI owns it on macOS and WKWebView objects may only be used
//! there. `open` returns None off the main thread.
//!
//! Coordinates follow the Windows embed: physical pixels in the parent
//! view's top-left space. Converting to the superview's own coordinate
//! system needs the window backing scale and its height, so layout reads
//! both from the live view hierarchy each time.

use std::cell::RefCell;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{NSObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSColor, NSView};
use objc2_foundation::{NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURLRequest};
use objc2_web_kit::{
    WKNavigation, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate,
    WKNavigationType, WKUIDelegate, WKWebView, WKWebViewConfiguration, WKWindowFeatures,
};
use session::trusted_url::{MICROSOFT_HOSTS, is_trusted_https_url};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::embed::{EmbedEvent, EmbedSpec};
use crate::geometry::EmbedBounds;
use crate::host_macos::SAFARI_UA;

struct EmbedDelegateIvars {
    events: UnboundedSender<EmbedEvent>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = EmbedDelegateIvars]
    struct EmbedDelegate;

    unsafe impl NSObjectProtocol for EmbedDelegate {}

    unsafe impl WKNavigationDelegate for EmbedDelegate {
        #[unsafe(method(webView:didCommitNavigation:))]
        fn webView_did_commit_navigation(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
        ) {
            self.report(web_view, false);
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn webView_did_finish_navigation(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
        ) {
            self.report(web_view, true);
        }

        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn webView_decidePolicyForNavigationAction_decisionHandler(
            &self,
            _web_view: &WKWebView,
            navigation_action: &WKNavigationAction,
            decision_handler: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            let request = unsafe { navigation_action.request() };
            let policy = if navigation_allowed(&request_url(&request)) {
                WKNavigationActionPolicy::Allow
            } else {
                WKNavigationActionPolicy::Cancel
            };
            decision_handler.call((policy,));
        }
    }

    unsafe impl WKUIDelegate for EmbedDelegate {
        // Returning a raw pointer sidesteps the missing Encode impl for
        // Retained<WKWebView> in objc2-web-kit 0.3.2: null means no new
        // web view is created, and link-activated popups are reported as
        // NewWindow instead (the app opens them externally).
        #[unsafe(method(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn webView_createWebViewWithConfiguration_forNavigationAction_windowFeatures(
            &self,
            _web_view: &WKWebView,
            _configuration: &WKWebViewConfiguration,
            navigation_action: &WKNavigationAction,
            _window_features: &WKWindowFeatures,
        ) -> *mut WKWebView {
            if unsafe { navigation_action.navigationType() } == WKNavigationType::LinkActivated {
                let request = unsafe { navigation_action.request() };
                let url = request_url(&request);
                if !url.is_empty() {
                    let _ = self.ivars().events.send(EmbedEvent::NewWindow(url));
                }
            }
            std::ptr::null_mut()
        }

        #[unsafe(method(webViewDidClose:))]
        fn webViewDidClose(&self, _web_view: &WKWebView) {
            let _ = self.ivars().events.send(EmbedEvent::Closed);
        }
    }
);

impl EmbedDelegate {
    fn new(mtm: MainThreadMarker, events: UnboundedSender<EmbedEvent>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(EmbedDelegateIvars { events });
        unsafe { msg_send![super(this), init] }
    }

    fn report(&self, web_view: &WKWebView, loaded: bool) {
        if loaded {
            let _ = self.ivars().events.send(EmbedEvent::Loaded);
        }
        let _ = self
            .ivars()
            .events
            .send(EmbedEvent::Navigated(webview_url(web_view)));
    }
}

fn webview_url(web_view: &WKWebView) -> String {
    unsafe { web_view.URL() }
        .map(|url| {
            url.absoluteString()
                .map(|text| text.to_string())
                .unwrap_or_default()
        })
        .unwrap_or_default()
}

fn request_url(request: &NSURLRequest) -> String {
    request
        .URL()
        .map(|url| {
            url.absoluteString()
                .map(|text| text.to_string())
                .unwrap_or_default()
        })
        .unwrap_or_default()
}

/// The embed shares the sign-in profile and its single sign-on, so it may
/// only show Microsoft pages (mirrors the WebView2 embed). Non-web schemes
/// that never leave the web view stay allowed.
fn navigation_allowed(url: &str) -> bool {
    if url.starts_with("about:") || url.starts_with("data:") || url.starts_with("blob:") {
        return true;
    }
    is_trusted_https_url(url, &MICROSOFT_HOSTS)
}

fn url_request(url: &str) -> Option<Retained<NSURLRequest>> {
    let ns_url = objc2_foundation::NSURL::URLWithString(&NSString::from_str(url))?;
    Some(NSURLRequest::requestWithURL(&ns_url))
}

fn same_frame(a: &NSRect, b: &NSRect) -> bool {
    (a.origin.x - b.origin.x).abs() < 0.5
        && (a.origin.y - b.origin.y).abs() < 0.5
        && (a.size.width - b.size.width).abs() < 0.5
        && (a.size.height - b.size.height).abs() < 0.5
}

/// The part of `bounds` left after removing every cutout, largest piece
/// first. Cutouts are the GPUI-side pieces covering the slot (a dialog, a
/// toast); the web view can only occupy one rectangle, so it takes the
/// biggest uncovered piece, which for the inline-video strips is the whole
/// visible middle.
fn visible_rect(bounds: EmbedBounds, cutouts: &[EmbedBounds]) -> Option<EmbedBounds> {
    let mut pieces = vec![bounds];
    for cutout in cutouts {
        let mut next = Vec::new();
        for piece in pieces {
            subtract(piece, *cutout, &mut next);
        }
        pieces = next;
    }
    pieces
        .into_iter()
        .filter(|piece| piece.has_area())
        .max_by_key(|piece| piece.width as i64 * piece.height as i64)
}

fn subtract(piece: EmbedBounds, cutout: EmbedBounds, out: &mut Vec<EmbedBounds>) {
    let right = piece.x + piece.width;
    let bottom = piece.y + piece.height;
    let cut_right = cutout.x + cutout.width;
    let cut_bottom = cutout.y + cutout.height;
    let left = piece.x.max(cutout.x);
    let top = piece.y.max(cutout.y);
    let inner_right = right.min(cut_right);
    let inner_bottom = bottom.min(cut_bottom);
    if inner_right <= left || inner_bottom <= top {
        out.push(piece);
        return;
    }
    if left > piece.x {
        out.push(EmbedBounds {
            x: piece.x,
            y: piece.y,
            width: left - piece.x,
            height: piece.height,
        });
    }
    if inner_right < right {
        out.push(EmbedBounds {
            x: inner_right,
            y: piece.y,
            width: right - inner_right,
            height: piece.height,
        });
    }
    if top > piece.y {
        out.push(EmbedBounds {
            x: left,
            y: piece.y,
            width: inner_right - left,
            height: top - piece.y,
        });
    }
    if inner_bottom < bottom {
        out.push(EmbedBounds {
            x: left,
            y: inner_bottom,
            width: inner_right - left,
            height: bottom - inner_bottom,
        });
    }
}

struct EmbedState {
    spec: EmbedSpec,
    host_view: Retained<NSView>,
    webview: Retained<WKWebView>,
    #[allow(dead_code)]
    delegate: Retained<EmbedDelegate>,
    bounds: Option<EmbedBounds>,
    visible: bool,
    cutouts: Vec<EmbedBounds>,
    closed: bool,
    events: UnboundedSender<EmbedEvent>,
}

type SharedEmbed = Rc<RefCell<EmbedState>>;

/// Creates WKWebView embeds on the main thread (see the module docs). The
/// macOS host has no user data folder or OS SSO switch: embeds share the
/// default website data store with the sign-in pages, like the managed
/// browser profile did.
#[derive(Clone, Debug, Default)]
pub struct EmbedHost;

#[derive(Clone)]
pub struct MainEmbed {
    state: SharedEmbed,
}

impl EmbedHost {
    pub fn new() -> Self {
        EmbedHost
    }

    pub fn open(&self, spec: EmbedSpec) -> Option<(MainEmbed, UnboundedReceiver<EmbedEvent>)> {
        let mtm = MainThreadMarker::new()?;
        if spec.parent == 0 {
            return None;
        }
        // SAFETY: the parent is the GPUI window's native NSView (or any
        // live NSView the caller owns), and open runs on the main thread.
        let parent = unsafe { &*(spec.parent as *const NSView) };
        // GPUI's native view fills the window content view exactly, so when
        // the superview has the same frame the web view belongs there: one
        // level up draws over GPUI's layer-backed view. Any other superview
        // has its own geometry, and the parent itself is the frame.
        let host_view = match unsafe { parent.superview() } {
            Some(view) if same_frame(&view.bounds(), &parent.bounds()) => view,
            _ => {
                let raw: *mut NSView = unsafe { msg_send![parent, retain] };
                if raw.is_null() {
                    return None;
                }
                unsafe { Retained::from_raw(raw) }?
            }
        };
        let (events, receiver) = unbounded_channel();
        let delegate = EmbedDelegate::new(mtm, events.clone());
        let webview = unsafe {
            let config = WKWebViewConfiguration::new(mtm);
            let view = WKWebView::initWithFrame_configuration(
                mtm.alloc::<WKWebView>(),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
                &config,
            );
            view.setCustomUserAgent(Some(&NSString::from_str(SAFARI_UA)));
            view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            view.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            view.setUnderPageBackgroundColor(Some(&background_color(spec.background)));
            view
        };
        host_view.addSubview(&webview);
        webview.setHidden(true);
        if let Some(request) = url_request(&spec.url) {
            unsafe { webview.loadRequest(&request) };
        }
        let state = Rc::new(RefCell::new(EmbedState {
            spec,
            host_view,
            webview,
            delegate,
            bounds: None,
            visible: false,
            cutouts: Vec::new(),
            closed: false,
            events,
        }));
        Some((MainEmbed { state }, receiver))
    }
}

pub(crate) fn background_color(background: u32) -> Retained<NSColor> {
    NSColor::colorWithRed_green_blue_alpha(
        ((background >> 16) & 0xff) as f64 / 255.0,
        ((background >> 8) & 0xff) as f64 / 255.0,
        (background & 0xff) as f64 / 255.0,
        1.0,
    )
}

impl MainEmbed {
    pub fn place(&self, bounds: EmbedBounds, visible: bool) {
        {
            let mut state = self.state.borrow_mut();
            state.bounds = Some(bounds);
            state.visible = visible;
        }
        layout(&self.state);
    }

    pub fn set_cutouts(&self, cutouts: Vec<EmbedBounds>) {
        self.state.borrow_mut().cutouts = cutouts;
        layout(&self.state);
    }

    pub fn navigate(&self, url: String) {
        let request = {
            let mut state = self.state.borrow_mut();
            if state.closed {
                return;
            }
            state.spec.url = url.clone();
            url_request(&url)
        };
        if let Some(request) = request {
            let webview = self.state.borrow().webview.clone();
            unsafe { webview.loadRequest(&request) };
        }
    }

    pub fn close(&self) {
        let mut state = self.state.borrow_mut();
        if state.closed {
            return;
        }
        state.closed = true;
        state.webview.removeFromSuperview();
    }
}

fn layout(embed: &SharedEmbed) {
    let (host_view, webview, frame, shown) = {
        let state = embed.borrow();
        if state.closed {
            return;
        }
        let rect = state
            .bounds
            .filter(|bounds| bounds.has_area())
            .and_then(|bounds| visible_rect(bounds, &state.cutouts));
        let shown = state.visible && rect.is_some();
        let frame = rect.map(|rect| view_frame(&state.host_view, rect));
        (state.host_view.clone(), state.webview.clone(), frame, shown)
    };
    if shown {
        if let Some(frame) = frame {
            webview.setFrame(frame);
        }
        webview.setHidden(false);
        // Keep the web view above everything GPUI draws in the window.
        // addSubview on an existing subview only reorders it.
        #[allow(clippy::unit_arg)]
        let _ = ();
        host_view.addSubview(&webview);
    } else {
        webview.setHidden(true);
    }
}

/// Physical top-left rect in the parent to a frame in the host view.
fn view_frame(host_view: &NSView, rect: EmbedBounds) -> NSRect {
    let scale = host_view
        .window()
        .map(|window| window.backingScaleFactor())
        .filter(|scale| *scale > 0.0)
        .unwrap_or(2.0);
    let x = rect.x as f64 / scale;
    let y = rect.y as f64 / scale;
    let width = rect.width as f64 / scale;
    let height = rect.height as f64 / scale;
    let origin_y = if host_view.isFlipped() {
        y
    } else {
        host_view.bounds().size.height - (y + height)
    };
    NSRect::new(NSPoint::new(x, origin_y), NSSize::new(width, height))
}

#[cfg(test)]
mod tests {
    use super::{navigation_allowed, visible_rect};
    use crate::geometry::EmbedBounds;

    fn bounds(x: i32, y: i32, width: i32, height: i32) -> EmbedBounds {
        EmbedBounds {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn no_cutouts_keeps_the_whole_rect() {
        assert_eq!(
            visible_rect(bounds(0, 0, 100, 80), &[]),
            Some(bounds(0, 0, 100, 80))
        );
    }

    #[test]
    fn top_and_bottom_strips_leave_the_middle() {
        let shown = visible_rect(
            bounds(10, 10, 100, 100),
            &[bounds(10, 10, 100, 30), bounds(10, 80, 100, 30)],
        );
        assert_eq!(shown, Some(bounds(10, 40, 100, 40)));
    }

    #[test]
    fn a_covering_cutout_hides_everything() {
        assert_eq!(
            visible_rect(bounds(0, 0, 50, 50), &[bounds(0, 0, 50, 50)]),
            None
        );
        assert_eq!(
            visible_rect(bounds(0, 0, 50, 50), &[bounds(-10, -10, 100, 100)]),
            None
        );
    }

    #[test]
    fn disjoint_cutouts_outside_do_not_chip_the_rect() {
        assert_eq!(
            visible_rect(bounds(0, 0, 50, 50), &[bounds(100, 100, 10, 10)]),
            Some(bounds(0, 0, 50, 50))
        );
    }

    #[test]
    fn only_microsoft_https_may_load() {
        assert!(navigation_allowed(
            "https://contoso-my.sharepoint.com/personal/a/clip.mp4"
        ));
        assert!(navigation_allowed(
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize"
        ));
        assert!(navigation_allowed("about:blank"));
        assert!(!navigation_allowed("https://example.com/player"));
        assert!(!navigation_allowed("http://contoso-my.sharepoint.com/x"));
        assert!(!navigation_allowed("msteams://open"));
        assert!(!navigation_allowed(""));
    }
}
