use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use crate::i18n::{tr, tr_with};
use app_base::format::Zone;
use app_ui_kit::list_cursor::{RING_WIDTH, TabStop as _};
use app_ui_kit::render::SelectableRichText;
use app_ui_kit::spoken::{
    SpokenControl as _, announcement, counted, joined, open_words, read_news,
};
use chrono::Utc;
use gpui_kit::assets::IconName;
use gpui_kit::base::{ElementExt as _, SelectableText, TextSelectionScopeId};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{
    NameDetails, OrgPerson, PROFILE_LINK_PREFIX, PersonProfile, WorkLocationKind, note_parts,
};

use super::avatar::{person_avatar, with_presence};
use super::contact_dialog::open_contact_form;
use super::name_dialogs::{open_pronouns_form, open_recorded_name_form};
use super::name_voice::NameVoice;
use super::new_chat::Pick;
use super::new_meeting_dialog::open_new_meeting_with;
use super::widgets::icon;
use crate::app_state::{AppEvent, AppHandle, AppState};
use crate::contacts::contact_of_profile;
use crate::data::{Presence, PresenceKind, presence_kind_of};
use crate::people::resolve_names;
use crate::presence_follow::{notify_when_available, turn_off_notifications};
use crate::profile_model::{
    ContactKind, ContactRow, StatusBox, contact_rows, has_organization, local_time_label,
    mailto_url, next_available_label, overlay_own_status, status_box, status_line,
    work_hours_label, work_location_label,
};
use crate::theme::{self, ElevatedSurface as _};

const CARD_WIDTH: f32 = 340.;
const CARD_RADIUS: f32 = 10.;
const CARD_PADDING: f32 = 16.;
const CARD_GAP: f32 = 12.;
const CARD_MARGIN: f32 = 8.;
const CLICK_OFFSET: f32 = 4.;
const PHOTO_SIZE: f32 = 56.;
const PERSON_ROW_AVATAR: f32 = 22.;
const STATUS_LINES: usize = 3;
const REPORTS_MAX_HEIGHT: f32 = 168.;
const ACTION_HEIGHT: f32 = 30.;
const HINT_GAP: f32 = 4.;
const SKELETON_HEIGHT: f32 = 10.;
const SAY_NAME: &str = "profile-say-name";
const RECORD_NAME: &str = "profile-record-name";
const PRONOUNS: &str = "profile-pronouns";
const NAME_BUTTON_SIZE: f32 = 20.;
/// Teams' tag for the pronouns, and where it cuts long ones off.
const PRONOUNS_HEIGHT: f32 = 20.;
const PRONOUNS_WIDTH: f32 = 163.;
const PRONOUNS_PADDING: f32 = 5.;
/// Reading order of the first contact row among the card's selectable text.
const CONTACT_ORDER: u64 = 10;
/// How long a copied contact row shows its check mark.
const COPIED_MARK: std::time::Duration = std::time::Duration::from_millis(1500);

const CONTACT_HEADER: &str = "profile-contact-header";

pub fn contact_selector(index: usize) -> String {
    format!("profile-contact-{index}")
}

pub enum ProfileCardEvent {
    Close,
}

pub struct ProfileCard {
    app: Entity<AppState>,
    user_id: String,
    history: Vec<String>,
    anchor: Option<Point<Pixels>>,
    dismissed: bool,
    /// The button of a preview under the mouse, whose name is shown.
    hint: Option<&'static str>,
    /// Where the name and the pronouns were drawn: a long name pushes them to a second line.
    name_top: Rc<Cell<Pixels>>,
    pronouns_top: Rc<Cell<Pixels>>,
    contact_open: bool,
    organization_open: bool,
    reports_open: bool,
    focus_handle: FocusHandle,
    /// Text selection stays inside the card while it is open.
    selection_scope: TextSelectionScopeId,
    /// The contact row copied last, shown with a check mark for a moment.
    copied: Option<usize>,
    voice: Entity<NameVoice>,
    _voice_changes: Subscription,
    _observation: Subscription,
    _profile_opened: Option<Subscription>,
    _preview_escape: Option<Subscription>,
}

impl EventEmitter<ProfileCardEvent> for ProfileCard {}

pub fn open_profile(user_id: &str, position: Point<Pixels>, cx: &mut App) {
    let Some(handle) = cx.try_global::<AppHandle>() else {
        return;
    };
    let (app, user_id) = (handle.0.clone(), user_id.to_owned());
    app.update(cx, |state, cx| {
        state.open_profile_card(&user_id, position, cx)
    });
}

/// `true` when the link was a profile link and has been handled.
pub fn open_profile_link(url: &str, position: Point<Pixels>, cx: &mut App) -> bool {
    match url.strip_prefix(PROFILE_LINK_PREFIX) {
        Some(user_id) => {
            open_profile(user_id, position, cx);
            true
        }
        None => false,
    }
}

pub fn opens_profile(element: Stateful<Div>, user_id: Option<&str>) -> Stateful<Div> {
    match user_id {
        Some(user_id) => {
            let user_id = user_id.to_owned();
            element.cursor_pointer().on_click(move |event, _, cx| {
                cx.stop_propagation();
                open_profile(&user_id, event.position(), cx)
            })
        }
        None => element,
    }
}

/// Like `opens_profile`, for the name next to a picture: a screen reader finds it as a button.
pub fn opens_profile_by_name(
    element: Stateful<Div>,
    name: &str,
    user_id: Option<&str>,
) -> Stateful<Div> {
    let Some(id) = user_id.map(str::to_owned) else {
        return element;
    };
    let place = Rc::new(Cell::new(Point::default()));
    let anchor = place.clone();
    opens_profile(element, user_id)
        .button_named(joined([tr("org_view.view_profile"), name.to_owned()]))
        .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
            open_profile(&id, anchor.get(), cx)
        })
        .on_prepaint(move |area, window, _| {
            // The message can be partly scrolled away.
            let shown = window.content_mask().bounds;
            place.set(area.center().clamp(&shown.origin, &shown.bottom_right()));
        })
}

pub fn opens_profile_on_avatar(
    element: Stateful<Div>,
    app: &Entity<AppState>,
    user_id: Option<&str>,
) -> Stateful<Div> {
    let Some(user_id) = user_id else {
        return element;
    };
    opens_profile(previews_profile(element, app, user_id), Some(user_id))
}

pub fn previews_profile(
    element: Stateful<Div>,
    app: &Entity<AppState>,
    user_id: &str,
) -> Stateful<Div> {
    let (app, user_id) = (app.clone(), user_id.to_owned());
    element.hoverable_tooltip(move |window, cx| {
        let app = app.clone();
        app.update(cx, |state, cx| {
            state.request_profile(&user_id, false, cx);
            state.request_name_details(&user_id, cx);
            state.request_avatars(vec![user_id.clone()], cx);
        });
        cx.new(|cx| ProfileCard::build(app, user_id.clone(), None, window, cx))
            .into()
    })
}

impl ProfileCard {
    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn new(
        app: Entity<AppState>,
        user_id: String,
        anchor: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(app, user_id, Some(anchor), window, cx)
    }

    fn build(
        app: Entity<AppState>,
        user_id: String,
        anchor: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        app.update(cx, |state, cx| state.load_contacts_once(cx));
        let focus_handle = cx.focus_handle();
        let observation = cx.observe(&app, |_, _, cx| cx.notify());
        let profile_opened = anchor.is_none().then(|| {
            cx.subscribe(&app, |this, _, event: &AppEvent, cx| {
                if matches!(event, AppEvent::Profile) {
                    this.close(cx);
                }
            })
        });
        let window_id = window.window_handle().window_id();
        let preview_escape = anchor.is_none().then(|| {
            cx.observe_keystrokes(move |this, event, window, cx| {
                if window.window_handle().window_id() == window_id
                    && event.keystroke.key == "escape"
                    && !this.dismissed
                {
                    this.close(cx);
                }
            })
        });
        let selection_scope = TextSelectionScopeId::new();
        if anchor.is_some() {
            window.focus(&focus_handle, cx);
            gpui_kit::component::set_overlay_text_selection_scope(
                Some(selection_scope),
                window,
                cx,
            );
        }
        let voice = cx.new(|_| NameVoice::new(app.clone()));
        let voice_changes = cx.observe(&voice, |_, _, cx| cx.notify());
        ProfileCard {
            app,
            user_id,
            history: Vec::new(),
            anchor,
            dismissed: false,
            hint: None,
            name_top: Rc::default(),
            pronouns_top: Rc::default(),
            contact_open: true,
            organization_open: true,
            reports_open: false,
            focus_handle,
            selection_scope,
            copied: None,
            voice,
            _voice_changes: voice_changes,
            _observation: observation,
            _profile_opened: profile_opened,
            _preview_escape: preview_escape,
        }
    }

    pub fn move_to(
        &mut self,
        user_id: String,
        anchor: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.history.clear();
        self.anchor = Some(anchor);
        self.show(user_id, false, window, cx);
    }

    fn show(
        &mut self,
        user_id: String,
        remember: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The selection belongs to the person shown; the next person's text reuses its places.
        gpui_kit::base::TextSelection::clear(window, cx);
        self.copied = None;
        self.voice.update(cx, |voice, _| voice.stop());
        if remember {
            self.history
                .push(std::mem::replace(&mut self.user_id, user_id));
        } else {
            self.user_id = user_id;
        }
        self.reports_open = false;
        let id = self.user_id.clone();
        self.app.update(cx, |state, cx| {
            state.request_profile(&id, false, cx);
            state.request_name_details(&id, cx);
            state.request_avatars(vec![id.clone()], cx);
            state.load_contacts_once(cx);
        });
        cx.notify();
    }

    fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(previous) = self.history.pop() {
            self.show(previous, false, window, cx);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            self.close(cx);
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if self.anchor.is_some() {
            cx.emit(ProfileCardEvent::Close);
        } else {
            self.dismissed = true;
            self.voice.update(cx, |voice, _| voice.stop());
            cx.notify();
        }
    }

    fn is_me(&self, cx: &App) -> bool {
        let me = self.app.read(cx).directory.me.as_ref();
        me.is_some_and(|me| me.user_id == self.user_id)
    }

    /// As in Teams: the name, the loudspeaker that says it and the pronouns. On the own card both
    /// can be changed, when the organization allows them.
    fn name_line(&self, name: String, details: &NameDetails, cx: &mut Context<Self>) -> Div {
        let mine = self.is_me(cx) && !self.app.read(cx).mode.read_only;
        let progress = self.voice.read(cx).progress();
        let say = details.recording.clone().map(|recording| {
            let color = match progress {
                Some(_) => theme::accent_text(),
                None => theme::text_soft(),
            };
            self.name_button(SAY_NAME, IconName::Volume2, color, details, cx)
                .on_press(cx.listener(move |this, _, _, cx| {
                    (this.voice).update(cx, |voice, cx| voice.play(recording.clone(), cx))
                }))
        });
        let record = (mine && details.allowed.recording).then(|| {
            let recording = details.recording.clone();
            let glyph = match recording {
                Some(_) => IconName::Pencil,
                None => IconName::Mic,
            };
            self.name_button(RECORD_NAME, glyph, theme::text_soft(), details, cx)
                .on_press(cx.listener(move |this, _, window, cx| {
                    this.close(cx);
                    open_recorded_name_form(&this.app, recording.clone(), window, cx);
                }))
        });
        // One kind of text for both, so a selection stays when the sound starts or ends.
        let said = progress.map_or_else(Vec::new, |progress| said_letters(&name, progress));
        let name = div()
            .min_w_0()
            .truncate()
            .text_size(px(15.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text())
            .child(SelectableRichText::new("profile-text-name", name, said));
        let top = self.name_top.clone();
        h_flex()
            .on_prepaint(move |area, _, _| top.set(area.top()))
            .flex_wrap()
            .gap_x(px(6.))
            .gap_y(px(2.))
            .child(
                h_flex()
                    .max_w_full()
                    .gap(px(4.))
                    .child(name)
                    .children(say)
                    .children(record),
            )
            .children(self.pronouns_tag(mine && details.allowed.pronouns, details, cx))
    }

    fn pronouns_tag(
        &self,
        editable: bool,
        details: &NameDetails,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let pronouns = details.pronouns.clone();
        if pronouns.is_none() && !editable {
            return None;
        }
        let tag = pronouns_box()
            .id(PRONOUNS)
            .debug_selector(|| PRONOUNS.into());
        if !editable {
            let text = self.text("pronouns", 2, pronouns?);
            return Some(tag.truncate().child(text));
        }
        let label = name_hint(PRONOUNS, details);
        let shown = match &pronouns {
            Some(pronouns) => pronouns.clone(),
            None => format!("+ {}", tr("profile_card.pronouns")),
        };
        let top = self.pronouns_top.clone();
        let tag = tag
            // Before the text: what measures sits where the next child would.
            .on_prepaint(move |area, _, _| top.set(area.top()))
            .cursor_pointer()
            .hover(|tag| tag.underline())
            .child(div().truncate().child(shown))
            .button_named(joined([
                label.clone(),
                pronouns.clone().unwrap_or_default(),
            ]));
        let tag = match self.anchor {
            Some(_) => tag
                .px(px(PRONOUNS_PADDING - RING_WIDTH))
                .line_height(px(PRONOUNS_HEIGHT - 2. * RING_WIDTH))
                .tab_stop_with_ring(),
            None => tag,
        };
        let tag = self.named_under_mouse(tag, PRONOUNS, label, cx);
        Some(tag.on_press(cx.listener(move |this, _, window, cx| {
            this.close(cx);
            open_pronouns_form(&this.app, pronouns.clone(), window, cx);
        })))
    }

    fn name_button(
        &self,
        id: &'static str,
        glyph: IconName,
        color: Hsla,
        details: &NameDetails,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let label = name_hint(id, details);
        let button = div()
            .id(id)
            .debug_selector(move || id.into())
            .size(px(NAME_BUTTON_SIZE))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .cursor_pointer()
            .hover(|button| button.bg(theme::popup_hover()))
            .child(icon(glyph, 16., color))
            .button_named(label.clone());
        // The card under the mouse never has the keyboard.
        let button = match self.anchor {
            Some(_) => button.tab_stop_with_ring(),
            None => button,
        };
        self.named_under_mouse(button, id, label, cx)
    }

    /// Card text the user can select and copy. Each run has its own handle, because runs sharing
    /// one overwrite each other's registration, so a drag stays inside the run it started in.
    /// `order` is the run's place in reading order.
    fn text(&self, id: &str, order: u64, text: impl Into<SharedString>) -> SelectableText {
        SelectableText::new(ElementId::Name(format!("profile-text-{id}").into()), text)
            .document_order(order)
    }

    fn display_name(&self, profile: Option<&PersonProfile>, cx: &App) -> String {
        profile
            .and_then(|profile| profile.display_name.clone())
            .or_else(|| {
                resolve_names(self.app.read(cx), std::slice::from_ref(&self.user_id))
                    .remove(&self.user_id)
            })
            .unwrap_or_else(|| tr("profile_card.unknown_person"))
    }

    fn presence(&self, profile: Option<&PersonProfile>, cx: &App) -> Presence {
        let directory = self.app.read(cx).directory.presence_of(&self.user_id);
        match (directory, profile.and_then(|profile| profile.availability)) {
            (Presence::Live(kind), _) if kind != PresenceKind::Unknown => directory,
            (_, Some(availability)) => {
                let kind = presence_kind_of(availability);
                let out_of_office = profile
                    .and_then(|profile| profile.out_of_office.as_deref())
                    .is_some();
                Presence::Live(kind.with_out_of_office(out_of_office))
            }
            _ => directory,
        }
    }

    /// Left out when the status beside it says the opposite.
    fn next_available(&self, profile: Option<&PersonProfile>, cx: &App) -> Option<String> {
        use PresenceKind::{Away, Busy, DoNotDisturb, Offline, Unknown};
        match self.presence(profile, cx).kind() {
            Busy | DoNotDisturb | Away | Offline | Unknown => {
                next_available_label(profile?, Utc::now(), Zone::Local)
            }
            _ => None,
        }
    }

    /// Short, because a screen reader says it again when the status changes.
    fn spoken_name(&self, profile: Option<&PersonProfile>, cx: &App) -> String {
        let directory = &self.app.read(cx).directory;
        let status = directory.status_label(&self.user_id, self.presence(profile, cx));
        joined([self.display_name(profile, cx), status])
    }

    fn header(
        &self,
        profile: Option<&PersonProfile>,
        name_details: NameDetails,
        failed: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let name = self.display_name(profile, cx);
        let name_line = self.name_line(name.clone(), &name_details, cx);
        let presence = self.presence(profile, cx);
        let directory = &self.app.read(cx).directory;
        let photo = with_presence(
            person_avatar(directory, Some(&self.user_id), &name, PHOTO_SIZE),
            directory.mask_offline_badge(&self.user_id, presence),
            PHOTO_SIZE,
            theme::surface_raised(),
        );
        let availability = directory.status_label(&self.user_id, presence);
        let local_time = profile.and_then(|profile| local_time_label(profile, Utc::now()));
        let subline = status_line(&availability, local_time.as_deref());
        let details = v_flex()
            .gap(px(1.))
            .children(profile.into_iter().flat_map(|profile| {
                [
                    ("job", 7, &profile.job_title),
                    ("department", 8, &profile.department),
                ]
                .into_iter()
                .filter_map(|(id, order, text)| Some((id, order, text.as_ref()?)))
                .filter(|(_, _, text)| !text.trim().is_empty())
                .map(|(id, order, text)| muted_line(self.text(id, order, text.clone())))
                .collect::<Vec<_>>()
            }));
        let work_location = profile
            .and_then(|profile| profile.work_location)
            .map(|location| {
                let glyph = match location.kind {
                    WorkLocationKind::Office => IconName::Building2,
                    WorkLocationKind::Remote => IconName::House,
                };
                h_flex()
                    .gap(px(5.))
                    .items_center()
                    .child(icon(glyph, 13., theme::text_muted()))
                    .child(muted_line(self.text(
                        "location",
                        4,
                        work_location_label(location),
                    )))
            });
        let reachable = [
            ("next-available", 5, self.next_available(profile, cx)),
            ("work-hours", 6, profile.and_then(work_hours_label)),
        ]
        .into_iter()
        .filter_map(|(id, order, text)| Some(muted_text(self.text(id, order, text?))));
        let loading = profile.is_none() && !failed;
        h_flex().gap(px(12.)).items_center().child(photo).child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(name_line)
                .when(!subline.is_empty(), |column| {
                    column.child(muted_line(self.text("status", 3, subline)))
                })
                .children(work_location)
                .children(reachable)
                .child(details)
                .when(loading, |column| column.child(skeleton(0.6)))
                // Last, so the lines under the name are not drawn over it.
                .when_some(self.hint.filter(|id| is_in_name_line(id)), |column, id| {
                    let down = match id {
                        PRONOUNS => self.pronouns_top.get() - self.name_top.get(),
                        _ => px(0.),
                    };
                    let hint = action_hint(id, name_hint(id, &name_details));
                    column
                        .relative()
                        .child(hint.top(px(NAME_BUTTON_SIZE + HINT_GAP) + down))
                }),
        )
    }

    fn status_box(&self, status: &StatusBox) -> AnyElement {
        let (background, foreground) = if status.out_of_office {
            (theme::out_of_office().opacity(0.12), theme::out_of_office())
        } else {
            (theme::surface(), theme::text_soft())
        };
        let full_text = status.text.clone();
        div()
            .id("profile-status")
            .debug_selector(|| "profile-status".into())
            .w_full()
            .px(px(10.))
            .py(px(8.))
            .rounded(px(6.))
            .bg(background)
            .text_color(foreground)
            .text_size(theme::text_small())
            .line_height(relative(1.4))
            .child(self.status_text(status))
            .tooltip(move |window, cx| Tooltip::new(full_text.clone()).build(window, cx))
            .into_any_element()
    }

    /// The note text with mentioned names as links to their profile, as in Teams.
    fn status_text(&self, status: &StatusBox) -> Div {
        if status.mentions.is_empty() {
            return div()
                .line_clamp(STATUS_LINES)
                .text_ellipsis()
                .child(self.text("note", 9, status.text.clone()));
        }
        // line_clamp does not apply across the wrapped segments, so cap the
        // height at the same STATUS_LINES of small text instead.
        let mut row = h_flex()
            .flex_wrap()
            .items_center()
            .max_h(px(STATUS_LINES as f32 * theme::TEXT_SMALL * 1.4))
            .overflow_hidden();
        let (parts, rest) = note_parts(&status.text, &status.mentions);
        for (index, (before, mention)) in parts.into_iter().enumerate() {
            row = Self::status_words(row, before);
            row = row.child(opens_profile(
                div()
                    .id(ElementId::Name(
                        format!("profile-status-mention-{index}").into(),
                    ))
                    .debug_selector(move || format!("profile-status-mention-{index}"))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::accent_text())
                    .child(mention.name.clone()),
                Some(&mention.user_id),
            ));
        }
        Self::status_words(row, rest)
    }

    /// Plain note text as wrapped segments; whitespace runs become
    /// non-breaking spaces so the spaces around a mention survive.
    fn status_words(mut row: Div, text: &str) -> Div {
        let mut word = String::new();
        for character in text.chars() {
            if character.is_whitespace() {
                if !word.is_empty() {
                    row = row.child(div().child(std::mem::take(&mut word)));
                }
                row = row.child(div().child("\u{a0}".to_owned()));
            } else {
                word.push(character);
            }
        }
        if !word.is_empty() {
            row = row.child(div().child(word));
        }
        row
    }

    fn actions(&self, email: Option<String>, cx: &mut Context<Self>) -> Div {
        let is_me = self.is_me(cx);
        let profile = self
            .app
            .read(cx)
            .profiles
            .get(&self.user_id)
            .and_then(|entry| entry.profile.clone());
        let name = self.display_name(profile.as_deref(), cx);
        let user_id = self.user_id.clone();
        let (mail_email, copy_email) = (email.clone(), email.clone());
        let invitee = Pick {
            user_id: user_id.clone(),
            name: name.clone(),
            mail: email,
            aliases: Vec::new(),
            organization: None,
        };
        let chat_id = user_id.clone();
        let (video_id, audio_id) = (user_id.clone(), user_id.clone());
        let followed = self.app.read(cx).is_presence_followed(&user_id);
        let (follow_id, follow_name) = (user_id.clone(), name.clone());
        let org_id = user_id.clone();
        let organization_action = self.app.read(cx).supports_organization().then(|| {
            self.icon_action(
                "profile-organization",
                IconName::Network,
                tr("profile_card.organization"),
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                let org_id = org_id.clone();
                this.app
                    .update(cx, |state, cx| state.open_organization(&org_id, cx));
                this.close(cx);
            }))
        });
        h_flex()
            .flex_wrap()
            .gap(px(4.))
            .when(!is_me, |row| {
                row.child(
                    action_button(
                        "profile-chat",
                        tr("common.chat"),
                        IconName::MessageSquare,
                        true,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let user_id = chat_id.clone();
                        this.app
                            .update(cx, |state, cx| state.open_chat_with(&user_id, cx));
                        this.close(cx);
                    })),
                )
            })
            .when_some(organization_action, |row, organization_action| {
                row.child(organization_action)
            })
            .when(!is_me, |row| {
                row.child(
                    self.icon_action(
                        "profile-video-call",
                        IconName::Video,
                        video_call_tooltip(&name),
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let user_id = video_id.clone();
                        this.app
                            .update(cx, |state, cx| state.call_person(&user_id, true, cx));
                        this.close(cx);
                    })),
                )
                .child(
                    self.icon_action(
                        "profile-audio-call",
                        IconName::Phone,
                        audio_call_tooltip(&name),
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let user_id = audio_id.clone();
                        this.app
                            .update(cx, |state, cx| state.call_person(&user_id, false, cx));
                        this.close(cx);
                    })),
                )
                .child(
                    self.icon_action(
                        "profile-schedule-meeting",
                        IconName::Calendar,
                        tr("profile_card.schedule_meeting"),
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        open_new_meeting_with(this.app.clone(), vec![invitee.clone()], window, cx);
                        this.close(cx);
                    })),
                )
                .child(
                    self.icon_action(
                        "profile-follow-presence",
                        if followed {
                            IconName::BellOff
                        } else {
                            IconName::BellRing
                        },
                        if followed {
                            turn_off_notifications()
                        } else {
                            notify_when_available()
                        },
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let (user_id, name) = (follow_id.clone(), follow_name.clone());
                        this.app.update(cx, |state, cx| {
                            state.set_presence_followed(&user_id, &name, !followed, cx)
                        });
                    })),
                )
            })
            .when_some(mail_email, |row, address| {
                row.child(
                    self.icon_action(
                        "profile-email",
                        IconName::Mail,
                        tr("profile_card.email"),
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        app_base::open_link::open_url(cx, &mailto_url(&address));
                        this.close(cx);
                    })),
                )
            })
            .when_some(copy_email, |row, address| {
                row.child(
                    self.icon_action(
                        "profile-copy-email",
                        IconName::Copy,
                        tr("profile_card.copy_email"),
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.app
                            .update(cx, |state, cx| state.copy_profile_email(&address, cx));
                        this.close(cx);
                    })),
                )
            })
    }

    /// "Add to contacts", or "Edit contact" for somebody who is saved already. It stands beside
    /// "Contact": the line of buttons is full.
    fn contact_action(
        &self,
        profile: &PersonProfile,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let state = self.app.read(cx);
        let me = state.directory.me.as_ref();
        if me.is_some_and(|me| me.user_id == self.user_id) {
            return None;
        }
        let email = profile.email.as_deref()?;
        if !state.supports_contacts() || !state.contacts.loaded {
            return None;
        }
        let saved = state.contacts.saved_as(&profile.user_id, email).cloned();
        let start = (saved.clone())
            .unwrap_or_else(|| contact_of_profile(profile, &self.display_name(Some(profile), cx)));
        let label = tr(match &saved {
            Some(_) => "contacts.edit_contact",
            None => "contacts.add_to_contacts",
        });
        let button = div()
            .id("profile-save-contact")
            .debug_selector(|| "profile-save-contact".into())
            .button_named(label.clone())
            .cursor_pointer()
            .truncate()
            .text_size(theme::text_small())
            .text_color(theme::accent_text())
            .hover(|button| button.underline())
            .child(label)
            .on_press(cx.listener(move |this, _, window, cx| {
                // The page gets the keyboard when the card closes, and the form takes it after that.
                this.close(cx);
                open_contact_form(&this.app, saved.clone(), start.clone(), window, cx);
            }));
        Some(button)
    }

    fn icon_action(
        &self,
        id: &'static str,
        glyph: IconName,
        label: String,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.named_under_mouse(icon_action(id, glyph, label.clone()), id, label, cx)
    }

    fn named_under_mouse(
        &self,
        button: Stateful<Div>,
        id: &'static str,
        label: String,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        if self.anchor.is_some() {
            return button.tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx));
        }
        // The card under the mouse is a tooltip itself, and only one is drawn at a time.
        let card = cx.entity();
        button
            .relative()
            .on_hover(move |hovered, _, cx| {
                card.update(cx, |card, cx| {
                    if *hovered {
                        card.hint = Some(id);
                    } else if card.hint == Some(id) {
                        card.hint = None;
                    }
                    cx.notify();
                })
            })
            .when(self.hint == Some(id) && !is_in_name_line(id), |button| {
                button.child(action_hint(id, label))
            })
    }

    fn is_section_open(&self, header: &str) -> bool {
        match header {
            CONTACT_HEADER => self.contact_open,
            _ => self.organization_open,
        }
    }

    fn section_header(
        &self,
        id: &'static str,
        label: String,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let open = self.is_section_open(id);
        let card = cx.entity();
        h_flex()
            .id(id)
            .gap(px(4.))
            .items_center()
            .cursor_pointer()
            .text_size(theme::text_small())
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text_muted())
            .child(icon(
                if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                14.,
                theme::text_muted(),
            ))
            .button_named(joined([label.clone(), open_words(open)]))
            .child(label)
            .on_fold(
                open,
                move |cx| card.read(cx).is_section_open(id),
                cx.listener(move |this, _, _, cx| {
                    match id {
                        CONTACT_HEADER => this.contact_open = !this.contact_open,
                        _ => this.organization_open = !this.organization_open,
                    }
                    cx.notify();
                }),
            )
    }

    fn contact_section(
        &self,
        rows: Vec<ContactRow>,
        save: Option<Stateful<Div>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self.contact_open;
        v_flex()
            .gap(px(6.))
            .child(
                h_flex()
                    .justify_between()
                    .gap(px(8.))
                    .child(self.section_header(CONTACT_HEADER, tr("profile_card.contact"), cx))
                    .children(save),
            )
            .when(open, |section| {
                section.children(
                    rows.into_iter()
                        .enumerate()
                        .map(|(index, row)| self.contact_row(index, row, cx)),
                )
            })
            .when_some(self.copied, |section, index| {
                section.child(announcement(("profile-copied", index), tr("common.copied")))
            })
    }

    /// A contact detail; a click on an address or phone number copies it, with a check mark on the
    /// row for a moment. This is our addition (#394): in Teams a click on a phone number calls it.
    fn contact_row(&self, index: usize, row: ContactRow, cx: &mut Context<Self>) -> Stateful<Div> {
        let glyph = match row.kind {
            ContactKind::Email => IconName::Mail,
            ContactKind::Chat => IconName::MessageSquare,
            ContactKind::WorkPhone => IconName::Phone,
            ContactKind::MobilePhone => IconName::Smartphone,
            ContactKind::Office => IconName::MapPin,
        };
        let copyable = !matches!(row.kind, ContactKind::Office);
        let copied = copyable && self.copied == Some(index);
        let (value, pressed, card) = (row.value.clone(), row.value.clone(), cx.entity());
        let spoken = counted(&kind_words(row.kind), &row.value);
        h_flex()
            .id(ElementId::NamedInteger(
                "profile-contact".into(),
                index as u64,
            ))
            .debug_selector(move || contact_selector(index))
            .gap(px(8.))
            .px(px(4.))
            .items_center()
            .rounded(px(4.))
            .map(|element| match copyable {
                true => element
                    .button_named(spoken)
                    .aria_description(tr("common.copy")),
                false => element.role(Role::Label).aria_value(spoken),
            })
            .when(copyable, |row| {
                row.cursor_pointer()
                    .hover(|row| row.bg(theme::popup_hover()))
                    .on_click(cx.listener(move |card, _: &ClickEvent, window, cx| {
                        // A press and release in the row is a click even after a drag; a drag
                        // that selected text must not also copy the whole value.
                        if !gpui_kit::base::TextSelection::has_selection(window, cx) {
                            card.copy_contact(index, value.clone(), cx);
                        }
                    }))
                    .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                        card.update(cx, |card, cx| card.copy_contact(index, pressed.clone(), cx))
                    })
            })
            .child(icon(glyph, 14., theme::text_muted()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::text_small())
                    .text_color(theme::text())
                    .child(self.text(
                        &format!("contact-{index}"),
                        CONTACT_ORDER + index as u64,
                        row.value,
                    )),
            )
            .when(copied, |row| {
                row.child(icon(IconName::Check, 14., theme::accent_text()))
            })
    }

    fn copy_contact(&mut self, index: usize, value: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(value));
        self.copied = Some(index);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_MARK).await;
            let _ = this.update(cx, |card, cx| {
                if card.copied == Some(index) {
                    card.copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn person_row(
        &self,
        id: String,
        person: &OrgPerson,
        caption: Option<String>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let name = person.display_name.clone().unwrap_or_default();
        let subtitle = caption
            .or_else(|| person.job_title.clone())
            .filter(|text| !text.is_empty());
        let target = person.id.clone();
        let directory = &self.app.read(cx).directory;
        h_flex()
            .id(ElementId::Name(id.into()))
            .gap(px(8.))
            .px(px(4.))
            .py(px(3.))
            .items_center()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|row| row.bg(theme::row_hover()))
            .button_named(joined([name.clone(), subtitle.clone().unwrap_or_default()]))
            .child(person_avatar(
                directory,
                Some(&person.id),
                &name,
                PERSON_ROW_AVATAR,
            ))
            .child(
                div()
                    .truncate()
                    .text_size(theme::text_small())
                    .text_color(theme::text())
                    .child(name),
            )
            .children(
                subtitle.map(|text| div().flex_1().min_w_0().truncate().child(muted_text(text))),
            )
            .on_press(
                cx.listener(move |this, _, window, cx| this.show(target.clone(), true, window, cx)),
            )
    }

    fn organization_section(&self, profile: &PersonProfile, cx: &mut Context<Self>) -> Div {
        let open = self.organization_open;
        let mut section = v_flex().gap(px(4.)).child(self.section_header(
            "profile-organization-header",
            tr("profile_card.organization"),
            cx,
        ));
        if !open {
            return section;
        }
        if let Some(manager) = &profile.manager {
            section = section.child(self.person_row(
                "profile-manager".to_owned(),
                manager,
                Some(tr("profile_card.manager")),
                cx,
            ));
        }
        let count = profile.direct_reports.len();
        if count > 0 {
            let label = match count {
                1 => tr("profile_card.one_direct_report"),
                count => tr_with(
                    "profile_card.direct_reports",
                    &[("count", &count.to_string())],
                ),
            };
            let (reports_open, card) = (self.reports_open, cx.entity());
            section = section.child(
                h_flex()
                    .id("profile-reports-toggle")
                    .gap(px(4.))
                    .px(px(4.))
                    .py(px(3.))
                    .items_center()
                    .cursor_pointer()
                    .text_size(theme::text_small())
                    .text_color(theme::text_soft())
                    .button_named(joined([label.clone(), open_words(reports_open)]))
                    .child(label)
                    .child(icon(
                        if reports_open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        },
                        14.,
                        theme::text_muted(),
                    ))
                    .on_fold(
                        reports_open,
                        move |cx| card.read(cx).reports_open,
                        cx.listener(|this, _, _, cx| {
                            this.reports_open = !this.reports_open;
                            cx.notify();
                        }),
                    ),
            );
            if reports_open {
                let rows: Vec<Stateful<Div>> = profile
                    .direct_reports
                    .iter()
                    .enumerate()
                    .map(|(index, person)| {
                        self.person_row(format!("profile-report-{index}"), person, None, cx)
                    })
                    .collect();
                section = section.child(
                    v_flex()
                        .id("profile-reports")
                        .max_h(px(REPORTS_MAX_HEIGHT))
                        .overflow_y_scrollbar()
                        .children(rows),
                );
            }
        }
        section
    }

    fn loading_sections(&self) -> Div {
        v_flex()
            .gap(px(8.))
            .child(skeleton(1.))
            .child(skeleton(0.8))
            .child(skeleton(0.5))
    }

    fn failure(&self, cx: &mut Context<Self>) -> Div {
        h_flex()
            .flex_wrap()
            .gap(px(6.))
            .text_size(theme::text_small())
            .text_color(theme::red_soft())
            .child(read_news("profile-problem", tr("profile_card.load_failed")).min_w_0())
            .child(
                div()
                    .id("profile-retry")
                    .cursor_pointer()
                    .underline()
                    .text_color(theme::red_tint())
                    .child(tr("common.retry"))
                    .button_named(tr("common.retry"))
                    .on_press(cx.listener(|this, _, _, cx| {
                        let id = this.user_id.clone();
                        this.app.update(cx, |state, cx| {
                            state.request_profile(&id, true, cx);
                            state.request_name_details(&id, cx);
                        });
                    })),
            )
    }

    fn body(&self, entry_state: EntryState, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let EntryState { profile, failed } = entry_state;
        let mut parts: Vec<AnyElement> = Vec::new();
        let Some(profile) = profile else {
            parts.push(self.actions(None, cx).into_any_element());
            parts.push(if failed {
                self.failure(cx).into_any_element()
            } else {
                self.loading_sections().into_any_element()
            });
            return parts;
        };
        if let Some(status) = status_box(&profile) {
            parts.push(self.status_box(&status));
        }
        parts.push(self.actions(profile.email.clone(), cx).into_any_element());
        let rows = contact_rows(&profile);
        if !rows.is_empty() {
            let save = self.contact_action(&profile, cx);
            parts.push(self.contact_section(rows, save, cx).into_any_element());
        }
        if has_organization(&profile) {
            parts.push(self.organization_section(&profile, cx).into_any_element());
        }
        if failed {
            parts.push(self.failure(cx).into_any_element());
        }
        parts
    }
}

fn spoken_time(profile: Option<&PersonProfile>) -> String {
    let time = profile.and_then(|profile| local_time_label(profile, Utc::now()));
    status_line("", time.as_deref())
}

/// What stands at the top of the card, without what its spoken name says already. The times are left
/// out, because Orca reads the whole description again when one changes.
fn spoken_details(name: &str, profile: Option<&PersonProfile>, failed: bool) -> String {
    let failure = failed.then(|| tr("profile_card.load_failed"));
    let Some(profile) = profile else {
        return failure.unwrap_or_default();
    };
    let details = [
        profile.work_location.map(work_location_label),
        profile.job_title.clone(),
        profile.department.clone(),
        status_box(profile)
            .map(|status| status.text)
            .filter(|text| !name.contains(text.trim())),
        failure,
    ];
    let details = details.into_iter().flatten();
    joined(details.map(|detail| detail.trim().to_owned()))
}

fn kind_words(kind: ContactKind) -> String {
    tr(match kind {
        ContactKind::Email => "profile_card.email",
        ContactKind::Chat => "common.chat",
        ContactKind::WorkPhone => "profile_card.work_phone",
        ContactKind::MobilePhone => "profile_card.mobile_phone",
        ContactKind::Office => "profile_card.office",
    })
}

struct EntryState {
    profile: Option<Arc<PersonProfile>>,
    failed: bool,
}

fn muted_text(text: impl IntoElement) -> Div {
    div()
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
        .child(text)
}

fn muted_line(text: impl IntoElement) -> Div {
    muted_text(text).truncate()
}

fn skeleton(width_ratio: f32) -> Div {
    div()
        .h(px(SKELETON_HEIGHT))
        .w(relative(width_ratio))
        .rounded(px(4.))
        .bg(theme::popup_hover())
}

pub fn video_call_tooltip(name: &str) -> String {
    tr_with("profile_card.video_call_with", &[("name", name)])
}

pub fn audio_call_tooltip(name: &str) -> String {
    tr_with("profile_card.audio_call_with", &[("name", name)])
}

fn icon_action(id: &'static str, glyph: IconName, label: String) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .size(px(ACTION_HEIGHT))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .cursor_pointer()
        .bg(theme::popup_hover())
        .hover(|button| button.opacity(0.9))
        .child(icon(glyph, 14., theme::text_soft()))
        .button_named(label)
}

fn is_in_name_line(id: &str) -> bool {
    [SAY_NAME, RECORD_NAME, PRONOUNS].contains(&id)
}

fn name_hint(id: &str, details: &NameDetails) -> String {
    tr(match id {
        RECORD_NAME if details.recording.is_some() => "profile_card.edit_recording",
        RECORD_NAME => "profile_card.record_name",
        PRONOUNS if details.pronouns.is_some() => "profile_card.edit_pronouns",
        PRONOUNS => "profile_card.add_pronouns",
        _ => "profile_card.say_name",
    })
}

fn said_bytes(name: &str, progress: f32) -> usize {
    let letters = name.chars().count() as f32;
    (name.char_indices().nth((letters * progress) as usize)).map_or(name.len(), |(index, _)| index)
}

pub(super) fn pronouns_box() -> Div {
    div()
        .h(px(PRONOUNS_HEIGHT))
        .max_w(px(PRONOUNS_WIDTH))
        .px(px(PRONOUNS_PADDING))
        .rounded(px(5.))
        .bg(theme::mention_background(false))
        .text_size(theme::text_small())
        .line_height(px(PRONOUNS_HEIGHT))
        .text_color(theme::mention_text())
}

/// Teams colours the letters that were said while the name plays.
fn said_letters(name: &str, progress: f32) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    let said = said_bytes(name, progress);
    let style = HighlightStyle {
        color: Some(theme::accent_text()),
        ..HighlightStyle::default()
    };
    Vec::from_iter((said > 0).then_some((0..said, style)))
}

fn action_hint(id: &'static str, label: String) -> Div {
    let starts_left = matches!(
        id,
        "profile-video-call" | "profile-audio-call" | "profile-organization"
    ) || is_in_name_line(id);
    div()
        .debug_selector(|| "profile-action-hint".into())
        .absolute()
        // Above the name there is no card any more, so its hints go below.
        .when(!is_in_name_line(id), |hint| {
            hint.bottom(px(ACTION_HEIGHT + HINT_GAP))
        })
        .map(|hint| match starts_left {
            true => hint.left_0(),
            false => hint.right_0(),
        })
        .px(px(8.))
        .py(px(4.))
        .rounded(px(6.))
        .flyout_surface()
        .whitespace_nowrap()
        .text_size(theme::text_small())
        .text_color(theme::text())
        .child(label)
}

fn action_button(id: &'static str, label: String, glyph: IconName, filled: bool) -> Stateful<Div> {
    let (foreground, background) = if filled {
        (theme::on_accent(), theme::accent())
    } else {
        (theme::text_soft(), theme::popup_hover())
    };
    h_flex()
        .id(id)
        .debug_selector(move || id.into())
        .h(px(ACTION_HEIGHT))
        .px(px(10.))
        .gap(px(6.))
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .cursor_pointer()
        .bg(background)
        .text_color(foreground)
        .text_size(theme::text_small())
        .font_weight(FontWeight::SEMIBOLD)
        .hover(|button| button.opacity(0.9))
        .child(icon(glyph, 14., foreground))
        .button_named(label.clone())
        .child(label)
}

impl Render for ProfileCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.dismissed {
            return div().into_any_element();
        }
        let state = self.app.read(cx);
        let is_me = state
            .directory
            .me
            .as_ref()
            .is_some_and(|me| me.user_id == self.user_id);
        let name_details = (state.profiles.get(&self.user_id))
            .map(|entry| entry.name.clone())
            .unwrap_or_default();
        let pronouns = name_details.pronouns.clone().unwrap_or_default();
        let mut entry_state = state
            .profiles
            .get(&self.user_id)
            .map(|entry| EntryState {
                profile: entry.profile.clone(),
                failed: entry.failed,
            })
            .unwrap_or(EntryState {
                profile: None,
                failed: false,
            });
        if is_me
            && let Some(profile) = entry_state.profile.as_deref()
            && (state.mode.demo || !state.own_status.availability.is_empty())
        {
            entry_state.profile = Some(Arc::new(overlay_own_status(profile, &state.own_status)));
        }
        let profile = entry_state.profile.clone();
        // The card under the mouse is a tooltip of the picture, not a dialog.
        let spoken = (self.anchor.is_some() && window.is_a11y_active()).then(|| {
            let name = self.spoken_name(profile.as_deref(), cx);
            let details = spoken_details(&name, profile.as_deref(), entry_state.failed);
            (name, joined([pronouns.clone(), details.clone()]), details)
        });
        let read = spoken
            .as_ref()
            .map(|(_, _, details)| {
                let profile = profile.as_deref();
                joined([
                    pronouns.clone(),
                    spoken_time(profile),
                    self.next_available(profile, cx).unwrap_or_default(),
                    profile.and_then(work_hours_label).unwrap_or_default(),
                    details.clone(),
                ])
            })
            .filter(|words| !words.is_empty());
        let header = self
            .header(profile.as_deref(), name_details, entry_state.failed, cx)
            .id("profile-header")
            .when_some(read, |header, words| {
                header.role(Role::Label).aria_value(words)
            });
        let body = self.body(entry_state, cx);
        let back = (!self.history.is_empty()).then(|| {
            h_flex()
                .id("profile-back")
                .gap(px(4.))
                .items_center()
                .cursor_pointer()
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .hover(|button| button.text_color(theme::text()))
                .child(icon(IconName::ArrowLeft, 14., theme::text_muted()))
                .child(tr("conversation.details.back"))
                .button_named(tr("conversation.details.back"))
                .on_press(cx.listener(|this, _, window, cx| this.go_back(window, cx)))
        });
        let card = v_flex()
            .id("profile-card")
            .debug_selector(|| "profile-card".into())
            .when(self.anchor.is_some(), |card| {
                card.track_focus(&self.focus_handle)
            })
            .when_some(spoken, |card, (name, details, _)| {
                card.role(Role::Dialog)
                    .aria_label(name)
                    .aria_description(details)
            })
            .when(self.anchor.is_none(), |card| {
                // A tooltip is drawn outside the window's root and takes no font from it.
                card.font_family(theme::font_family())
                    .capture_any_mouse_down(|_, window, _| window.prevent_default())
            })
            .w(px(CARD_WIDTH))
            .p(px(CARD_PADDING))
            .gap(px(CARD_GAP))
            .rounded(px(CARD_RADIUS))
            .flyout_surface()
            .text_color(theme::text())
            .occlude()
            .on_key_down(cx.listener(Self::on_key_down))
            // No stop on a left press: the window's text selection handles it, and the card
            // occludes the layer that closes it.
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .children(back)
            .child(header)
            .children(body)
            .text_selection_scope(self.selection_scope);
        let Some(anchor) = self.anchor else {
            return card.into_any_element();
        };
        let offset = point(px(CLICK_OFFSET), px(CLICK_OFFSET));
        div()
            .id("profile-layer")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.emit(ProfileCardEvent::Close)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|_, _, _, cx| cx.emit(ProfileCardEvent::Close)),
            )
            .child(
                deferred(
                    anchored()
                        .position(anchor + offset)
                        .anchor(Anchor::TopLeft)
                        .snap_to_window_with_margin(px(CARD_MARGIN))
                        .child(card),
                )
                .with_priority(2),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{audio_call_tooltip, video_call_tooltip};

    #[test]
    fn a_name_is_said_letter_by_letter() {
        let said = |progress| &"Zoë Ł"[..super::said_bytes("Zoë Ł", progress)];
        assert_eq!([said(0.), said(0.6), said(1.)], ["", "Zoë", "Zoë Ł"]);
    }

    #[test]
    fn call_tooltips_use_the_teams_wording() {
        assert_eq!(video_call_tooltip("Ann"), "Start a video call with Ann");
        assert_eq!(audio_call_tooltip("Ann"), "Start an audio call with Ann");
    }
}
