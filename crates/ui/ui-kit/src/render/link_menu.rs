use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::POPUP_PRIORITY;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::*;

use app_base::ui_locale::tr;

use super::hooks::{copy_link, is_openable_link, open_link};
use crate::list_cursor::TabStop as _;
use crate::widgets::menu_icon;

const WINDOW_MARGIN: f32 = 8.;

/// The entries for a link: where to open it, and Copy link.
pub fn fill_link_menu(
    popup: PopupMenu,
    url: String,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let popup = match document_app_url(&url) {
        Some(app_url) => open_in_submenu(popup, url.clone(), app_url, window, cx),
        None => {
            let open_url = url.clone();
            popup.item(
                PopupMenuItem::new(tr("common.open_link"))
                    .icon(menu_icon(IconName::ExternalLink))
                    .on_click(move |_, _, cx| open_link(&open_url, cx)),
            )
        }
    };
    popup.item(
        PopupMenuItem::new(tr("common.copy_link"))
            .icon(menu_icon(IconName::Link))
            .on_click(move |_, _, cx| copy_link(&url, cx)),
    )
}

/// Teams has "Open in" for these links on Windows and macOS.
fn document_app_url(url: &str) -> Option<String> {
    app_base::open_link::office_app_url(url)
        .filter(|_| app_base::open_link::desktop_app_opens_links() || cfg!(test))
}

/// Opens a document link inside the app. Installed where the app can show documents.
#[derive(Clone, Copy)]
pub struct DocumentOpener(pub fn(&str, &mut App));

impl Global for DocumentOpener {}

/// What each row of "Open in" opens.
fn open_in_choices(url: &str, app_url: &str) -> [(String, String); 2] {
    [
        (tr("common.open_in_app"), app_url.to_owned()),
        (tr("common.open_in_browser"), url.to_owned()),
    ]
}

/// "Open in" on a document link, as in Teams.
fn open_in_submenu(
    popup: PopupMenu,
    url: String,
    app_url: String,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    popup.submenu_with_icon(
        Some(menu_icon(IconName::ExternalLink)),
        tr("common.open_in"),
        window,
        cx,
        move |submenu, _, cx| {
            let submenu = match cx.try_global::<DocumentOpener>().copied() {
                Some(DocumentOpener(open)) => {
                    let url = url.clone();
                    submenu.item(
                        PopupMenuItem::new(tr("common.open_in_this_app"))
                            .on_click(move |_, _, cx| open(&url, cx)),
                    )
                }
                None => submenu,
            };
            let choices = open_in_choices(&url, &app_url);
            choices
                .into_iter()
                .fold(submenu, |submenu, (label, target)| {
                    submenu.item(
                        PopupMenuItem::new(label).on_click(move |_, _, cx| open_link(&target, cx)),
                    )
                })
        },
    )
}

/// Gives an element that stands for one link, such as a link preview card, the link menu on
/// right-click instead of the menu of the message around it.
pub fn with_link_menu(element: Stateful<Div>, url: String) -> AnyElement {
    if !is_openable_link(&url) {
        return element.into_any_element();
    }
    element
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .menu_key_as_right_click()
        .context_menu(move |popup, window, cx| fill_link_menu(popup, url.clone(), window, cx))
        .into_any_element()
}

#[derive(Default)]
struct MenuState {
    menu: Option<Entity<PopupMenu>>,
    open: bool,
    position: Point<Pixels>,
    _dismissed: Option<Subscription>,
}

#[derive(Clone, Default)]
struct LinkContextMenuState {
    menu: Rc<RefCell<MenuState>>,
    left_pressed: Rc<Cell<bool>>,
}

pub struct LinkContextMenu {
    state: LinkContextMenuState,
    overlay: Option<AnyElement>,
}

impl LinkContextMenu {
    pub(super) fn prepaint(
        global_id: Option<&GlobalElementId>,
        has_links: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<LinkContextMenu> {
        let state =
            window.with_element_state(global_id?, |retained: Option<LinkContextMenuState>, _| {
                let state = retained.unwrap_or_default();
                (state.clone(), state)
            });
        if !has_links {
            *state.menu.borrow_mut() = MenuState::default();
            return None;
        }
        let shown = {
            let menu = state.menu.borrow();
            menu.menu
                .clone()
                .filter(|_| menu.open)
                .map(|view| (view, menu.position))
        };
        let overlay = shown.map(|(view, position)| {
            let focus = view.focus_handle(cx);
            if !focus.contains_focused(window, cx) {
                focus.focus(window, cx);
            }
            let size = window.bounds().size;
            let mut overlay = deferred(
                anchored().child(
                    div()
                        .w(size.width)
                        .h(size.height)
                        .occlude()
                        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                        .child(
                            anchored()
                                .position(position)
                                .snap_to_window_with_margin(px(WINDOW_MARGIN))
                                .anchor(Anchor::TopLeft)
                                .child(view),
                        ),
                ),
            )
            .with_priority(POPUP_PRIORITY)
            .into_any_element();
            overlay.prepaint_as_root(Point::default(), window.viewport_size().into(), window, cx);
            overlay
        });
        Some(LinkContextMenu { state, overlay })
    }

    pub(super) fn is_open(&self) -> bool {
        self.state.menu.borrow().open
    }

    pub(super) fn left_pressed(&self) -> Rc<Cell<bool>> {
        self.state.left_pressed.clone()
    }

    pub(super) fn paint(
        &mut self,
        hitbox: &Hitbox,
        url_at: impl Fn(Point<Pixels>) -> Option<String> + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(overlay) = &mut self.overlay {
            overlay.paint(window, cx);
        }
        let (hitbox, state, left_pressed) = (
            hitbox.clone(),
            self.state.menu.clone(),
            self.state.left_pressed.clone(),
        );
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if !phase.bubble() || !hitbox.is_hovered(window) {
                return;
            }
            if event.button == MouseButton::Left {
                left_pressed.set(true);
                return;
            }
            if event.button != MouseButton::Right {
                return;
            }
            let Some(url) = url_at(event.position).filter(|url| is_openable_link(url)) else {
                return;
            };
            cx.stop_propagation();
            let previous_focus = window.focused(cx).filter(|focused| {
                state
                    .borrow()
                    .menu
                    .as_ref()
                    .is_none_or(|menu| menu.focus_handle(cx) != *focused)
            });
            *state.borrow_mut() = MenuState {
                open: true,
                position: event.position,
                ..MenuState::default()
            };
            let state = state.clone();
            window.defer(cx, move |window, cx| {
                if !state.borrow().open {
                    return;
                }
                let view = PopupMenu::build(window, cx, |popup, window, cx| {
                    let popup = fill_link_menu(popup, url, window, cx);
                    match &previous_focus {
                        Some(focus) => popup.action_context(focus.clone()),
                        None => popup,
                    }
                });
                if let Some(focus) = previous_focus {
                    // Removing the text drops the popup without a DismissEvent.
                    window
                        .observe_release(&view, cx, move |popup, window, cx| {
                            if popup.focus_handle(cx).is_focused(window) {
                                focus.focus(window, cx);
                            }
                        })
                        .detach();
                }
                let weak = Rc::downgrade(&state);
                let dismissed =
                    window.subscribe(&view, cx, move |_, _: &DismissEvent, window, _| {
                        if let Some(state) = weak.upgrade() {
                            *state.borrow_mut() = MenuState::default();
                            window.refresh();
                        }
                    });
                let mut menu = state.borrow_mut();
                if !menu.open {
                    return;
                }
                menu.menu = Some(view);
                menu._dismissed = Some(dismissed);
                window.refresh();
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use app_base::ui_locale::tr;
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyElement, AppContext as _, Bounds, Context, HighlightStyle, InputEvent as _,
        InteractiveElement as _, IntoElement, Modifiers, MouseButton, MouseDownEvent,
        MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point, Render, Styled as _,
        TestAppContext, VisualTestContext, Window, WindowBounds, WindowOptions, div, px, size,
    };

    use super::super::flow_text::{FlowSegment, FlowText};
    use super::super::selectable::SelectableRichText;
    use super::with_link_menu;

    const URL: &str = "https://example.com";
    const MENTION: &str = "teams-profile:8:orgid:x";
    const FIRST_WORD: Point<Pixels> = Point {
        x: px(8.),
        y: px(8.),
    };

    struct MessageRow {
        right_clicks: Rc<Cell<usize>>,
        content: Box<dyn Fn() -> AnyElement>,
    }

    impl Render for MessageRow {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let right_clicks = self.right_clicks.clone();
            div()
                .id("row")
                .size_full()
                .text_size(px(14.))
                .on_mouse_down(MouseButton::Right, move |_, _, _| {
                    right_clicks.set(right_clicks.get() + 1)
                })
                .child(div().w(px(400.)).child((self.content)()))
        }
    }

    fn selectable(text: &'static str, link: Option<(usize, &str)>) -> AnyElement {
        let links = link.map(|(start, url)| (start..text.len(), url.to_owned()));
        SelectableRichText::new("text", text, vec![])
            .links(links.into_iter().collect())
            .into_any_element()
    }

    fn flow(text: &'static str, link: Option<(usize, &str)>) -> AnyElement {
        let segment = FlowSegment {
            range: 0..text.len(),
            highlight: HighlightStyle::default(),
            family: None,
            scale: 1.,
            raise: 0.,
        };
        let links = link.map(|(start, url)| (start..text.len(), url.to_owned()));
        FlowText::new("text", text, vec![segment])
            .links(links.into_iter().collect())
            .into_any_element()
    }

    fn open(
        cx: &mut TestAppContext,
        content: impl Fn() -> AnyElement + 'static,
    ) -> (VisualTestContext, Rc<Cell<usize>>) {
        cx.update(gpui_kit::init);
        let right_clicks = Rc::new(Cell::new(0));
        let row_clicks = right_clicks.clone();
        let handle = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: Point::default(),
                    size: size(px(400.), px(100.)),
                })),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |_, cx| {
                cx.new(|_| MessageRow {
                    right_clicks: row_clicks,
                    content: Box::new(content),
                })
            })
            .expect("open test window")
            .0
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| window.render_frame(cx));
        (visual, right_clicks)
    }

    fn right_click(visual: &mut VisualTestContext, position: Point<Pixels>) {
        visual.update(|window, cx| {
            window.render_frame(cx);
            let events = [
                MouseMoveEvent {
                    position,
                    pressed_button: None,
                    modifiers: Modifiers::none(),
                }
                .to_platform_input(),
                MouseDownEvent {
                    button: MouseButton::Right,
                    position,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                }
                .to_platform_input(),
                MouseUpEvent {
                    button: MouseButton::Right,
                    position,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                }
                .to_platform_input(),
            ];
            for event in events {
                window.dispatch_event(event, cx);
                window.render_frame(cx);
            }
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.render_frame(cx));
    }

    fn menu_labels(visual: &mut VisualTestContext) -> Vec<String> {
        visual.update(|window, _| {
            if window.try_find("popup-menu").is_none() {
                return Vec::new();
            }
            let menu = window.within("popup-menu");
            (0..4usize)
                .map_while(|index| menu.try_find(index))
                .filter_map(|item| item.label().map(str::to_owned))
                .collect()
        })
    }

    fn click_item(visual: &mut VisualTestContext, index: usize) {
        visual.update(|window, cx| window.within("popup-menu").click(index, cx));
        visual.run_until_parked();
        visual.update(|window, cx| window.render_frame(cx));
    }

    fn link_menu_opens_and_acts(cx: &mut TestAppContext, content: fn() -> AnyElement) {
        let (mut visual, row_right_clicks) = open(cx, content);
        right_click(&mut visual, FIRST_WORD);
        assert_eq!(
            menu_labels(&mut visual),
            [tr("common.open_link"), tr("common.copy_link")]
        );
        assert_eq!(row_right_clicks.get(), 0);
        click_item(&mut visual, 1);
        assert!(menu_labels(&mut visual).is_empty());
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some(URL)
        );
        assert_eq!(cx.opened_url(), None);
        right_click(&mut visual, FIRST_WORD);
        click_item(&mut visual, 0);
        assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/"));
        assert_eq!(row_right_clicks.get(), 0);
    }

    fn right_click_reaches_the_row(cx: &mut TestAppContext, content: fn() -> AnyElement) {
        let (mut visual, row_right_clicks) = open(cx, content);
        right_click(&mut visual, FIRST_WORD);
        assert!(menu_labels(&mut visual).is_empty());
        assert_eq!(row_right_clicks.get(), 1);
    }

    #[gpui_kit::test]
    fn removing_link_text_restores_focus_unless_it_moved(cx: &mut TestAppContext) {
        let visible = Rc::new(Cell::new(true));
        let show_link = visible.clone();
        let (mut visual, _) = open(cx, move || {
            if show_link.get() {
                selectable("example link", Some((0, URL)))
            } else {
                div().into_any_element()
            }
        });
        for move_focus in [false, true] {
            visible.set(true);
            let previous = visual.update(|window, cx| {
                let focus = cx.focus_handle();
                focus.focus(window, cx);
                focus
            });
            right_click(&mut visual, FIRST_WORD);
            assert!(!menu_labels(&mut visual).is_empty());
            let expected = visual.update(|window, cx| {
                assert!(!previous.is_focused(window));
                let expected = if move_focus {
                    let other = cx.focus_handle();
                    other.focus(window, cx);
                    other
                } else {
                    previous
                };
                visible.set(false);
                window.render_frame(cx);
                expected
            });
            visual.run_until_parked();
            assert!(menu_labels(&mut visual).is_empty());
            visual.update(|window, _| assert!(expected.is_focused(window)));
        }
    }

    #[gpui_kit::test]
    fn a_text_link_has_a_link_menu(cx: &mut TestAppContext) {
        link_menu_opens_and_acts(cx, || selectable("example link", Some((0, URL))));
    }

    #[gpui_kit::test]
    fn a_document_link_has_open_in_instead_of_open_link(cx: &mut TestAppContext) {
        const DOCUMENT: &str = "https://contoso.sharepoint.com/sites/team/plan.docx";
        let (mut visual, _) = open(cx, || selectable("plan", Some((0, DOCUMENT))));
        right_click(&mut visual, FIRST_WORD);
        assert_eq!(
            menu_labels(&mut visual),
            [tr("common.open_in"), tr("common.copy_link")]
        );
        let app_url = super::document_app_url(DOCUMENT).unwrap();
        let sep = if cfg!(target_os = "macos") {
            "%7C"
        } else {
            "|"
        };
        assert_eq!(
            super::open_in_choices(DOCUMENT, &app_url),
            [
                (
                    tr("common.open_in_app"),
                    format!("ms-word:ofe{sep}u{sep}{DOCUMENT}")
                ),
                (tr("common.open_in_browser"), DOCUMENT.to_owned()),
            ]
        );
    }

    #[gpui_kit::test]
    fn a_flow_text_link_has_a_link_menu(cx: &mut TestAppContext) {
        link_menu_opens_and_acts(cx, || flow("example link", Some((0, URL))));
    }

    #[gpui_kit::test]
    fn a_link_card_has_a_link_menu(cx: &mut TestAppContext) {
        link_menu_opens_and_acts(cx, || {
            with_link_menu(div().id("card").w(px(200.)).h(px(40.)), URL.to_owned())
        });
    }

    #[gpui_kit::test]
    fn plain_text_beside_a_link_leaves_the_right_click_to_the_message(cx: &mut TestAppContext) {
        right_click_reaches_the_row(cx, || selectable("plain words then link", Some((17, URL))));
    }

    #[gpui_kit::test]
    fn a_mention_leaves_the_right_click_to_the_message(cx: &mut TestAppContext) {
        right_click_reaches_the_row(cx, || selectable("@Ada Lovelace", Some((0, MENTION))));
    }

    #[gpui_kit::test]
    fn plain_flow_text_leaves_the_right_click_to_the_message(cx: &mut TestAppContext) {
        right_click_reaches_the_row(cx, || flow("plain words then link", Some((17, URL))));
    }

    #[gpui_kit::test]
    fn left_clicking_outside_closes_the_menu_without_opening_the_link(cx: &mut TestAppContext) {
        let (mut visual, _) = open(cx, || {
            selectable(
                "example link text wide enough to reach past the popup menu",
                Some((0, URL)),
            )
        });
        right_click(&mut visual, FIRST_WORD);
        assert_eq!(
            menu_labels(&mut visual),
            [tr("common.open_link"), tr("common.copy_link")]
        );
        let outside_on_link = Point {
            x: px(280.),
            y: px(8.),
        };
        visual.update(|window, cx| {
            window.dispatch_event(
                MouseMoveEvent {
                    position: outside_on_link,
                    pressed_button: None,
                    modifiers: Modifiers::none(),
                }
                .to_platform_input(),
                cx,
            );
            window.dispatch_event(
                MouseDownEvent {
                    button: MouseButton::Left,
                    position: outside_on_link,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                }
                .to_platform_input(),
                cx,
            );
            window.render_frame(cx);
            window.dispatch_event(
                MouseUpEvent {
                    button: MouseButton::Left,
                    position: outside_on_link,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                }
                .to_platform_input(),
                cx,
            );
            window.render_frame(cx);
        });
        visual.run_until_parked();
        assert!(menu_labels(&mut visual).is_empty());
        assert_eq!(cx.opened_url(), None);
    }

    #[gpui_kit::test]
    fn copy_link_trims_surrounding_whitespace(cx: &mut TestAppContext) {
        let (mut visual, _) = open(cx, || {
            selectable("example link", Some((0, "  https://example.com  ")))
        });
        right_click(&mut visual, FIRST_WORD);
        click_item(&mut visual, 1);
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some(URL)
        );
    }
}
