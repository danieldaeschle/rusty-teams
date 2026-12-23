//! The organization drawn as an office seen from above: the manager's desk at the front, one
//! desk for everyone on the team. This is our addition; Teams lists the same people as a chart.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::OrgPerson;

use super::avatar::{person_avatar, with_presence};
use super::profile_card::open_profile;
use super::widgets::{icon, symbol};
use crate::app_state::AppState;
use crate::data::PresenceKind;
use crate::i18n::{tr, tr_with};
use crate::org_office::{OrgOffice, OrgRoom, count_label};
use crate::theme::{self, ElevatedSurface as _};

const DIALOG_WIDTH: f32 = 980.;
const DIALOG_HEIGHT: f32 = 620.;
const DIALOG_MARGIN: f32 = 32.;
const DIALOG_PADDING: f32 = 16.;
const DIALOG_RADIUS: f32 = 10.;
const BACKDROP_OPACITY: f32 = 0.55;
const BUTTON_HEIGHT: f32 = 28.;
const DESK_CELL: f32 = 112.;
const DESK_CELL_HEIGHT: f32 = 104.;
const DESK_WIDTH: f32 = 84.;
const DESK_DEPTH: f32 = 28.;
/// The person sits this far below the back edge of the desk, clear of the screen.
const SEAT_TOP: f32 = 15.;
const SCREEN_WIDTH: f32 = 34.;
const HEAD_CELL: f32 = 200.;
const HOVER_OPACITY: f32 = 0.06;
const SELECTED_OPACITY: f32 = 0.22;
const DESK_AVATAR: f32 = 40.;
const HEAD_AVATAR: f32 = 52.;
const DOOR_AVATAR: f32 = 28.;
/// Frames to wait for the desks to be laid out before giving up on scrolling to one.
const REVEAL_FRAMES: u8 = 10;
/// Below this window height (a small window or a high zoom) the desks get the room of the
/// margin and the legend, and the head's desk scrolls with them.
const SHORT_WINDOW: f32 = 440.;
const SHORT_MARGIN: f32 = 8.;
const COFFEE: u32 = 0x6b4226;
const GONE_OPACITY: f32 = 0.5;
const ENTER_TIME: Duration = Duration::from_millis(180);

pub const DIALOG_TAG: &str = "org-office";
pub const DOOR_TAG: &str = "org-office-door";
pub const DESKS_TAG: &str = "org-office-desks";
pub const HEAD_TAG: &str = "org-office-head";

pub fn desk_tag(index: usize) -> String {
    format!("org-office-desk-{index}")
}

pub enum OrgOfficeEvent {
    Close,
}

/// What lies on the desk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sign {
    Screen,
    Cup,
    Gone,
    Nothing,
}

fn sign_of(kind: PresenceKind) -> Sign {
    match kind {
        PresenceKind::Available | PresenceKind::Busy | PresenceKind::DoNotDisturb => Sign::Screen,
        PresenceKind::Away => Sign::Cup,
        PresenceKind::Offline | PresenceKind::OutOfOffice => Sign::Gone,
        PresenceKind::Unknown => Sign::Nothing,
    }
}

pub struct OrgOfficeView {
    app: Entity<AppState>,
    focus: String,
    history: Vec<String>,
    /// The room last shown stays while the next one loads.
    room: Option<OrgRoom>,
    scroll: ScrollHandle,
    /// Whose desk was last scrolled into view.
    revealed: Option<String>,
    /// The desk still to scroll into view.
    reveal: Option<usize>,
    reveal_frames: u8,
    short: bool,
    focus_handle: FocusHandle,
    _observation: Subscription,
}

impl EventEmitter<OrgOfficeEvent> for OrgOfficeView {}

impl Focusable for OrgOfficeView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl OrgOfficeView {
    pub fn new(
        app: Entity<AppState>,
        focus: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let observation = cx.observe(&app, |this, _, cx| this.sync(cx));
        let mut view = Self {
            app,
            focus,
            history: Vec::new(),
            room: None,
            scroll: ScrollHandle::new(),
            revealed: None,
            reveal: None,
            reveal_frames: 0,
            short: false,
            focus_handle,
            _observation: observation,
        };
        view.arrive(cx);
        view
    }

    /// Walking in asks again for what failed before.
    fn arrive(&mut self, cx: &mut Context<Self>) {
        let focus = self.focus.clone();
        self.app
            .update(cx, |state, cx| state.retry_org_office(&focus, cx));
        self.sync(cx);
    }

    /// Asks for what the room lacks and keeps the room when it is complete.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let focus = self.focus.clone();
        self.app
            .update(cx, |state, cx| state.load_org_office(&focus, cx));
        if let OrgOffice::Room(room) = self.app.read(cx).org_office_of(&focus) {
            if self
                .room
                .as_ref()
                .is_none_or(|old| old.head.id != room.head.id)
            {
                self.scroll.set_offset(Default::default());
            }
            // The rest of a large team moves the desks.
            let filled = self.room.as_ref().is_some_and(|old| old.more) && !room.more;
            if filled || self.revealed.as_ref() != Some(&focus) {
                self.reveal_frames = 0;
                self.reveal = room.team.iter().position(|person| person.id == focus);
                self.revealed = Some(focus);
            }
            self.room = Some(room);
        }
        cx.notify();
    }

    pub fn show(&mut self, user_id: String, cx: &mut Context<Self>) {
        if user_id == self.focus {
            return;
        }
        let previous = std::mem::replace(&mut self.focus, user_id);
        self.history.push(previous);
        self.arrive(cx);
    }

    fn go_back(&mut self, cx: &mut Context<Self>) {
        if let Some(previous) = self.history.pop() {
            self.focus = previous;
            self.arrive(cx);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            cx.stop_propagation();
            cx.emit(OrgOfficeEvent::Close);
        }
    }

    fn me(&self, cx: &App) -> Option<String> {
        let me = self.app.read(cx).directory.me.as_ref()?;
        Some(me.user_id.clone())
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        let state = self.app.read(cx);
        let profile = state
            .profiles
            .get(&self.focus)
            .and_then(|entry| entry.profile.clone());
        let known = self.room.as_ref().and_then(|room| {
            std::iter::once(&room.head)
                .chain(&room.above)
                .chain(&room.team)
                .find(|person| person.id == self.focus)
        });
        let name = profile
            .as_ref()
            .and_then(|profile| profile.display_name.clone())
            .or_else(|| known?.display_name.clone())
            .unwrap_or_else(|| tr("profile_card.unknown_person"));
        let title = profile
            .as_ref()
            .and_then(|profile| profile.job_title.clone())
            .or_else(|| known?.job_title.clone());
        let department = profile.and_then(|profile| profile.department.clone());
        let subline = [title, department]
            .into_iter()
            .flatten()
            .filter(|part| !part.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" • ");
        let me = self.me(cx);
        let is_me = me.as_deref() == Some(self.focus.as_str());
        h_flex()
            .w_full()
            .flex_none()
            .gap(px(8.))
            .items_center()
            .when(!self.history.is_empty(), |row| {
                row.child(
                    button("org-office-back", None, Some(IconName::ArrowLeft))
                        .tooltip(|window, cx| {
                            Tooltip::new(tr("conversation.details.back")).build(window, cx)
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.go_back(cx))),
                )
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name),
                    )
                    .child(muted(subline)),
            )
            .when(!is_me, |row| {
                row.child(
                    button(
                        "org-office-chat",
                        Some(tr("common.chat")),
                        Some(IconName::MessageSquare),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        let user_id = this.focus.clone();
                        this.app
                            .update(cx, |state, cx| state.open_chat_with(&user_id, cx));
                    })),
                )
            })
            .child(
                button("org-office-profile", Some(tr("org_office.profile")), None).on_click(
                    cx.listener(|this, event: &ClickEvent, _, cx| {
                        open_profile(&this.focus, event.position(), cx)
                    }),
                ),
            )
            .children(me.filter(|_| !is_me).map(|me| {
                button("org-office-me", Some(tr("org_office.find_me")), None)
                    .on_click(cx.listener(move |this, _, _, cx| this.show(me.clone(), cx)))
            }))
            .child(
                div()
                    .id("org-office-close")
                    .size(px(BUTTON_HEIGHT))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::popup_hover()))
                    .tooltip(|window, cx| Tooltip::new(tr("common.close")).build(window, cx))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(OrgOfficeEvent::Close)))
                    .child(symbol("close", 16., theme::text_muted())),
            )
    }

    /// The manager's corner: the door to the next room up, the desk, the size of the team.
    fn front(&self, room: &OrgRoom, cx: &mut Context<Self>) -> Div {
        let door = room.above.as_ref().map(|above| {
            let (name, target) = (name_of(above), above.id.clone());
            let directory = &self.app.read(cx).directory;
            h_flex()
                .id("org-office-door")
                .debug_selector(|| DOOR_TAG.into())
                .max_w_full()
                .gap(px(6.))
                .p(px(6.))
                .items_center()
                .rounded(px(8.))
                .cursor_pointer()
                .bg(theme::popup_hover())
                .hover(|door| door.opacity(0.85))
                .child(icon(IconName::ArrowLeft, 14., theme::text_muted()))
                .child(person_avatar(
                    directory,
                    Some(&above.id),
                    &name,
                    DOOR_AVATAR,
                ))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.5))
                        .child(name.clone()),
                )
                .tooltip(move |window, cx| {
                    Tooltip::new(tr_with("org_office.door", &[("name", &name)])).build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _, cx| this.show(target.clone(), cx)))
        });
        let count = match room.team.len() {
            1 if !room.more => tr("profile_card.one_direct_report"),
            count => tr_with(
                "profile_card.direct_reports",
                &[("count", &count_label(count, room.more))],
            ),
        };
        h_flex()
            .w_full()
            .flex_none()
            .gap(px(8.))
            .items_start()
            .child(h_flex().flex_1().min_w_0().children(door))
            .child(
                div()
                    .flex_none()
                    .px(px(20.))
                    .py(px(8.))
                    .rounded(px(10.))
                    .bg(theme::amber().opacity(0.12))
                    .child(self.desk(&room.head, None, cx)),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .justify_end()
                    .child(muted(count)),
            )
    }

    /// `seat` is the place in the team; the head of the room has none.
    fn desk(
        &self,
        person: &OrgPerson,
        seat: Option<usize>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let state = self.app.read(cx);
        let directory = &state.directory;
        let presence = state.person_presence(&person.id);
        let sign = sign_of(presence.kind());
        let size = if seat.is_some() {
            DESK_AVATAR
        } else {
            HEAD_AVATAR
        };
        let name = name_of(person);
        let selected = person.id == self.focus;
        let team = seat.and_then(|_| state.team_size(&person.id));
        let details = [
            Some(name.clone()),
            person.job_title.clone(),
            Some(directory.status_label(&person.id, presence)),
        ]
        .into_iter()
        .flatten()
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
        let avatar = with_presence(
            person_avatar(directory, Some(&person.id), &name, size),
            directory.mask_offline_badge(&person.id, presence),
            size,
            theme::popup(),
        );
        let wood = theme::text().opacity(if sign == Sign::Screen { 0.16 } else { 0.08 });
        let on_desk = match sign {
            Sign::Screen => Some(
                div()
                    .absolute()
                    .top(px(5.))
                    .left(px((DESK_WIDTH - SCREEN_WIDTH) / 2.))
                    .w(px(SCREEN_WIDTH))
                    .h(px(5.))
                    .rounded(px(2.))
                    .bg(theme::accent_text()),
            ),
            Sign::Cup => Some(cup().absolute().top(px(6.)).right(px(5.))),
            Sign::Gone | Sign::Nothing => None,
        };
        let head_title = person.job_title.clone().filter(|_| seat.is_none());
        let target = person.id.clone();
        let tag = seat.map_or_else(|| HEAD_TAG.to_owned(), desk_tag);
        v_flex()
            .id(ElementId::Name(
                format!("org-office-person-{}", person.id).into(),
            ))
            .debug_selector(move || tag)
            .w(px(if seat.is_some() { DESK_CELL } else { HEAD_CELL }))
            .when(seat.is_some(), |desk| desk.min_h(px(DESK_CELL_HEIGHT)))
            .px(px(4.))
            .py(px(8.))
            .gap(px(4.))
            .items_center()
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|desk| desk.bg(theme::text().opacity(HOVER_OPACITY)))
            .when(selected, |desk| {
                desk.bg(theme::accent().opacity(SELECTED_OPACITY))
            })
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w(px(DESK_WIDTH))
                    .h(px(size + SEAT_TOP))
                    .when(sign == Sign::Gone && !selected, |seat| {
                        seat.opacity(GONE_OPACITY)
                    })
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .w_full()
                            .h(px(DESK_DEPTH))
                            .rounded(px(6.))
                            .bg(wood),
                    )
                    .children(on_desk)
                    .child(
                        div()
                            .absolute()
                            .top(px(SEAT_TOP))
                            .left(px((DESK_WIDTH - size) / 2.))
                            .child(avatar),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_center()
                    .text_size(px(12.))
                    .when(selected, |name| name.font_weight(FontWeight::SEMIBOLD))
                    .child(name),
            )
            .children(head_title.map(|title| muted(title).max_w_full()))
            .when_some(team, |desk, team| {
                desk.child(
                    div()
                        .flex_none()
                        .px(px(8.))
                        .rounded_full()
                        .bg(theme::popup_hover())
                        .text_size(px(11.))
                        .text_color(theme::text_soft())
                        .child(tr_with(
                            "org_office.team_of",
                            &[("count", &count_label(team.count, team.more))],
                        )),
                )
            })
            .tooltip(move |window, cx| Tooltip::new(details.clone()).build(window, cx))
            .on_click(cx.listener(move |this, _, _, cx| this.show(target.clone(), cx)))
    }

    fn floor(&self, room: &OrgRoom, cx: &mut Context<Self>) -> AnyElement {
        let desks: Vec<_> = room
            .team
            .iter()
            .enumerate()
            .map(|(index, person)| self.desk(person, Some(index), cx))
            .collect();
        let front = self.front(room, cx);
        // In a short window the manager scrolls away with the team.
        let (front, scrolled_front) = if self.short {
            (None, Some(front))
        } else {
            (Some(front), None)
        };
        let floor = v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .gap(px(12.))
            .p(px(12.))
            .rounded(px(10.))
            .bg(theme::surface())
            .children(front)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        h_flex()
                            .id("org-office-desks")
                            .debug_selector(|| DESKS_TAG.into())
                            .size_full()
                            .flex_wrap()
                            .items_start()
                            .content_start()
                            .justify_center()
                            .gap(px(8.))
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .children(scrolled_front)
                            .children(desks),
                    )
                    .vertical_scrollbar(&self.scroll),
            );
        if cx.reduce_motion() {
            return floor.into_any_element();
        }
        floor
            .with_animation(
                ElementId::Name(format!("org-office-room-{}", room.head.id).into()),
                Animation::new(ENTER_TIME),
                |floor, progress| floor.opacity(progress),
            )
            .into_any_element()
    }

    fn body(&self, cx: &mut Context<Self>) -> AnyElement {
        let message = |text: String| {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(muted(text))
        };
        match self.app.read(cx).org_office_of(&self.focus) {
            OrgOffice::Room(room) => self.floor(&room, cx),
            OrgOffice::Alone => message(tr("org_office.alone")).into_any_element(),
            OrgOffice::Failed => message(tr("profile_card.load_failed"))
                .child(
                    button("org-office-retry", Some(tr("common.retry")), None)
                        .on_click(cx.listener(|this, _, _, cx| this.arrive(cx))),
                )
                .into_any_element(),
            OrgOffice::Loading => match self.room.clone().filter(|room| room.holds(&self.focus)) {
                Some(room) => self.floor(&room, cx),
                None => message(tr("org_office.loading")).into_any_element(),
            },
        }
    }
}

impl Render for OrgOfficeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let short = window.viewport_size().height < px(SHORT_WINDOW);
        self.short = short;
        if let Some(seat) = self.reveal {
            // A list that was never laid out drops the request, so wait for its first frame.
            if self.scroll.bounds().size.height > px(0.) {
                self.scroll.scroll_to_item(seat + usize::from(self.short));
                self.reveal = None;
            } else if self.reveal_frames < REVEAL_FRAMES {
                self.reveal_frames += 1;
                window.request_animation_frame();
            }
        }
        let header = self.header(cx);
        let body = self.body(cx);
        div()
            .id("org-office-layer")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .p(px(if short { SHORT_MARGIN } else { DIALOG_MARGIN }))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("org-office-backdrop")
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(black().opacity(BACKDROP_OPACITY))
                    .occlude()
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(OrgOfficeEvent::Close))),
            )
            .child(
                v_flex()
                    .id("org-office-dialog")
                    .debug_selector(|| DIALOG_TAG.into())
                    .track_focus(&self.focus_handle)
                    .w(px(DIALOG_WIDTH))
                    .max_w_full()
                    .h(px(DIALOG_HEIGHT))
                    .max_h_full()
                    .p(px(DIALOG_PADDING))
                    .gap(px(12.))
                    .rounded(px(DIALOG_RADIUS))
                    .dialog_surface()
                    .text_color(theme::text())
                    .occlude()
                    .on_key_down(cx.listener(Self::on_key_down))
                    .child(header)
                    .child(body)
                    .when(!short, |dialog| {
                        dialog.child(muted(tr("org_office.legend")).flex_none())
                    }),
            )
    }
}

fn name_of(person: &OrgPerson) -> String {
    person
        .display_name
        .clone()
        .unwrap_or_else(|| tr("profile_card.unknown_person"))
}

/// A coffee cup seen from above.
fn cup() -> Div {
    div()
        .size(px(14.))
        .p(px(3.))
        .rounded_full()
        .bg(theme::text_muted())
        .child(div().size_full().rounded_full().bg(rgb(COFFEE)))
}

fn muted(text: String) -> Div {
    div()
        .truncate()
        .text_size(px(12.))
        .text_color(theme::text_muted())
        .child(text)
}

fn button(id: &'static str, label: Option<String>, glyph: Option<IconName>) -> Stateful<Div> {
    h_flex()
        .id(id)
        .debug_selector(move || id.into())
        .flex_none()
        .h(px(BUTTON_HEIGHT))
        .px(px(if label.is_some() { 10. } else { 7. }))
        .gap(px(6.))
        .items_center()
        .rounded(px(6.))
        .cursor_pointer()
        .bg(theme::popup_hover())
        .hover(|button| button.opacity(0.85))
        .text_size(px(12.5))
        .text_color(theme::text_soft())
        .children(glyph.map(|glyph| icon(glyph, 14., theme::text_soft())))
        .children(label)
}

#[cfg(test)]
mod tests {
    use super::{Sign, sign_of};
    use crate::data::PresenceKind;

    #[test]
    fn the_desk_shows_who_is_there() {
        assert_eq!(sign_of(PresenceKind::DoNotDisturb), Sign::Screen);
        assert_eq!(sign_of(PresenceKind::Away), Sign::Cup);
        assert_eq!(sign_of(PresenceKind::OutOfOffice), Sign::Gone);
        assert_eq!(sign_of(PresenceKind::Unknown), Sign::Nothing);
    }
}
