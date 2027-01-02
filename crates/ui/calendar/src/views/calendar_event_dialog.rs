pub(crate) mod actions;

use std::collections::HashMap;
use std::sync::Arc;

use app_base::format::Zone;
use app_ui_kit::layout::{COMFY_RUNWAY_WIDTH, SIDEBAR_WIDTH};
use app_ui_kit::render::hooks::open_link;
use app_ui_kit::render::{
    Block, blocks_words, layout_blocks, render_blocks, strip_image_placeholders,
};
use app_ui_kit::spoken::{SpokenControl as _, joined, open_words, read_heading, read_text};
use chatsvc::{
    CalendarEvent, CalendarSource, DialIn, EventAttendee, Reply, ResponseType, join_info_text,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{CalendarBodyPart, ImageRef};

use super::shortcuts::{EVENT_DIALOG_CONTEXT, JoinEvent, Scope, bind_scopes};
use crate::app_state::{AppEvent, AppState};
use crate::call::week_grid::{all_day_dates, is_effective_all_day};
use crate::events::answerable_series;
use crate::i18n::{tr, tr_args};
use crate::theme::{self, ElevatedSurface as _};
use crate::views::avatar::person_avatar;
use crate::views::calendar_view::copy_join_info_entry;
use crate::views::image_memory::bounded;
use crate::views::meeting_options_dialog::open_meeting_options;
use crate::views::new_meeting_dialog::open_edit_meeting;
use crate::window_corners::WindowCorners as _;
use crate::{CalendarState, calendar};

pub(super) const EVENT_TOOLTIP_TAG: &str = "calendar-event-tooltip";
const TOOLTIP_MAX_WIDTH: f32 = 360.;
const CARD_WIDTH: f32 = 440.;
const CARD_RADIUS: f32 = 10.;
const CARD_PADDING: f32 = 16.;
const CARD_MARGIN: f32 = 32.;
const SECTION_GAP: f32 = 12.;
const ROW_GAP: f32 = 8.;
const ICON_SIZE: f32 = 16.;
const AVATAR_SIZE: f32 = 28.;
const SMALL_AVATAR_SIZE: f32 = 20.;
const ACCENT_STRIP: f32 = 4.;
/// Names in the attendee line before "and N more".
const NAMES_SHOWN: usize = 4;
const REPLIES: [(Reply, ResponseType); 3] = [
    (Reply::Accept, ResponseType::Accepted),
    (Reply::Tentative, ResponseType::Tentative),
    (Reply::Decline, ResponseType::Declined),
];
const BACKDROP_OPACITY: f32 = 0.55;
const EXPANDED_WIDTH: f32 = 0.92;
const EXPANDED_HEIGHT: f32 = 0.88;
const TRACKING_GROUPS: [ResponseType; 4] = [
    ResponseType::Accepted,
    ResponseType::Tentative,
    ResponseType::Declined,
    ResponseType::NotResponded,
];

pub enum EventPeekEvent {
    Close,
    /// Closes the card for the breakout rooms of its meeting, which the call crate shows.
    BreakoutRooms,
}

enum AgendaPart {
    Text {
        blocks: Vec<Block>,
        spoken: SharedString,
    },
    Image {
        url: String,
        link: Option<String>,
        alt: Option<String>,
        width: Option<u32>,
        height: Option<u32>,
        source: Option<ImageSource>,
    },
}

pub struct EventPeek {
    state: Entity<AppState>,
    calendar: Entity<CalendarState>,
    event: CalendarEvent,
    expanded: bool,
    /// Parsed `body_html`, keyed by the HTML it came from.
    agenda: Option<(String, Vec<AgendaPart>)>,
    collapsed: Vec<ResponseType>,
    message: Entity<InputState>,
    focus_handle: FocusHandle,
    /// The people's addresses last asked for, so a notify that changes none of them asks nothing.
    asked_addresses: Vec<String>,
    _observation: Subscription,
    _calendar_observation: Subscription,
    _images: Subscription,
}

impl EventEmitter<EventPeekEvent> for EventPeek {}

impl Focusable for EventPeek {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventPeek {
    pub fn new(
        state: Entity<AppState>,
        event: CalendarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        bind_scopes(cx, &[Scope::EventDialog]);
        let event_key = event.object_id.clone();
        let opening_preview = event
            .body_preview
            .as_ref()
            .map(|value| value.chars().count())
            .unwrap_or(0);
        state.read(cx).diagnostics.record(format!(
            "calendar peek: open {event_key} preview_chars={opening_preview}"
        ));
        if event.sensitivity_label.is_some() {
            state.update(cx, |state, cx| state.load_sensitivity_labels(cx));
        }
        let calendar = calendar(&state, cx);
        calendar
            .update(cx, |calendar, cx| {
                calendar.enrich_calendar_event(&event_key, cx)
            })
            .detach();
        let message = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("calendar.peek.message_placeholder"))
        });
        // Settings › Calendar may open the full details first; collapse still shows the card.
        let expanded = calendar.read(cx).calendar_prefs.open_expanded;
        let watched = state.clone();
        // The grid holds the details, `AppState` the agenda and the people.
        let calendar_observation = cx.observe(&calendar, |this, calendar, cx| {
            // The card has its own copy of what the person changed or no longer shares.
            if calendar.read(cx).people_calendars.outdated(&this.event) {
                this.close(cx);
                return;
            }
            this.pull_event(cx);
            this.request_avatars(cx);
            cx.notify();
        });
        let observation = cx.observe(&watched, |this, _, cx| {
            this.pull_event(cx);
            this.request_avatars(cx);
            cx.notify();
        });
        let images = cx.subscribe(&watched, |_, _, event: &AppEvent, cx| {
            if matches!(event, AppEvent::Images(_)) {
                cx.notify();
            }
        });
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let mut peek = EventPeek {
            state,
            calendar,
            event,
            expanded,
            agenda: None,
            collapsed: Vec::new(),
            message,
            focus_handle,
            asked_addresses: Vec::new(),
            _observation: observation,
            _calendar_observation: calendar_observation,
            _images: images,
        };
        // The clicked calendar block can be a stale clone. If details are already
        // cached, enrich_calendar_event() emits no notify, so pull once now.
        peek.pull_event(cx);
        peek.request_avatars(cx);
        let pulled = peek
            .event
            .body_preview
            .as_ref()
            .map(|value| value.chars().count())
            .unwrap_or(0);
        if pulled != opening_preview {
            peek.state.read(cx).diagnostics.record(format!(
                "calendar peek: pulled preview_chars={pulled} for {event_key}"
            ));
        }
        peek
    }

    /// The organizer's and attendees' photos: the event only carries their email addresses.
    fn request_avatars(&mut self, cx: &mut Context<Self>) {
        let addresses: Vec<String> = self
            .event
            .organizer_address
            .iter()
            .chain(
                self.event
                    .attendees
                    .iter()
                    .filter_map(|attendee| attendee.address.as_ref()),
            )
            .cloned()
            .collect();
        if addresses.is_empty() || addresses == self.asked_addresses {
            return;
        }
        self.asked_addresses = addresses.clone();
        self.state
            .update(cx, |state, cx| state.request_address_avatars(addresses, cx));
    }

    /// The person's photo when their address led to one, else their initials.
    fn face(&self, name: &str, address: Option<&str>, cx: &App) -> AnyElement {
        self.face_sized(name, address, AVATAR_SIZE, cx)
    }

    fn face_sized(&self, name: &str, address: Option<&str>, size: f32, cx: &App) -> AnyElement {
        let directory = &self.state.read(cx).directory;
        match address.and_then(|address| directory.user_id_for_address(address)) {
            Some(user_id) => person_avatar(directory, Some(user_id), name, size),
            None => avatar(app_base::format::initials(name), size).into_any_element(),
        }
    }

    fn pull_event(&mut self, cx: &mut Context<Self>) {
        let labelled = self.event.sensitivity_label.is_some();
        self.event = known_details(&self.event, &self.calendar, &self.state, cx);
        if !labelled && self.event.sensitivity_label.is_some() {
            // `AppState` is still being updated when its own notify brings the label.
            let state = self.state.clone();
            cx.defer(move |cx| state.update(cx, |state, cx| state.load_sensitivity_labels(cx)));
        }
        self.refresh_agenda(cx);
    }

    fn refresh_agenda(&mut self, cx: &mut Context<Self>) {
        let Some(html) = self.event.body_html.clone() else {
            self.agenda = None;
            return;
        };
        if self
            .agenda
            .as_ref()
            .is_some_and(|(source, _)| *source == html)
        {
            return;
        }
        let mut parts = Vec::new();
        let mut image_count = 0;
        for part in teams_core::calendar_body_parts(&html) {
            match part {
                CalendarBodyPart::Content(spans) => {
                    let blocks = strip_image_placeholders(layout_blocks(&spans));
                    if !blocks.is_empty() {
                        let spoken = without_drawn_lines(&blocks_words(&blocks)).into();
                        parts.push(AgendaPart::Text { blocks, spoken });
                    }
                }
                CalendarBodyPart::Image {
                    url,
                    link,
                    alt,
                    width,
                    height,
                } => {
                    if image_count >= MAX_CALENDAR_IMAGES {
                        continue;
                    }
                    image_count += 1;
                    let source = data_url_source(&url);
                    parts.push(AgendaPart::Image {
                        url,
                        link,
                        alt,
                        width,
                        height,
                        source,
                    });
                }
            }
        }
        let images: Vec<ImageRef> = parts
            .iter()
            .filter_map(|part| match part {
                AgendaPart::Image {
                    url,
                    alt,
                    source: None,
                    ..
                } => Some(ImageRef {
                    id: url.clone(),
                    url: url.clone(),
                    width: None,
                    height: None,
                    alt: alt.clone(),
                }),
                _ => None,
            })
            .collect();
        self.state
            .update(cx, |state, cx| state.request_invite_images(images, cx));
        self.agenda = Some((html, parts));
    }

    fn agenda_element(&self, cx: &App) -> Option<AnyElement> {
        if let Some((_, parts)) = self.agenda.as_ref().filter(|(_, parts)| !parts.is_empty()) {
            let children = parts
                .iter()
                .enumerate()
                .map(|(index, part)| match part {
                    AgendaPart::Text { blocks, spoken } => {
                        let id = format!("calendar-peek-agenda-{index}");
                        div()
                            .id(SharedString::from(format!("{id}-text")))
                            .when(!spoken.is_empty(), |text| text.text_reading(spoken.clone()))
                            .child(render_blocks(blocks, &id, false, cx))
                            .into_any_element()
                    }
                    AgendaPart::Image {
                        url,
                        link,
                        alt,
                        width,
                        height,
                        source,
                    } => self.agenda_image(
                        url,
                        link.as_deref(),
                        alt.as_deref(),
                        *width,
                        *height,
                        source.as_ref(),
                        index,
                        cx,
                    ),
                })
                .collect::<Vec<_>>();
            return Some(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .text_size(theme::text_body())
                    .text_color(theme::text())
                    .child(v_flex().w_full().gap(px(6.)).children(children))
                    .into_any_element(),
            );
        }
        let preview = self
            .event
            .body_preview
            .clone()
            .filter(|value| !value.is_empty())?;
        let spoken = without_drawn_lines(&preview);
        Some(
            div()
                .id("calendar-peek-preview")
                .when(!spoken.is_empty(), |text| text.text_reading(spoken))
                .w_full()
                .min_w(px(0.))
                .whitespace_normal()
                .text_size(theme::text_label())
                .text_color(theme::text_soft())
                .child(preview)
                .into_any_element(),
        )
    }

    fn agenda_image(
        &self,
        url: &str,
        link: Option<&str>,
        alt: Option<&str>,
        declared_width: Option<u32>,
        declared_height: Option<u32>,
        prepared: Option<&ImageSource>,
        index: usize,
        cx: &App,
    ) -> AnyElement {
        let state = self.state.read(cx);
        let directory = &state.directory;
        let cached = directory.image(url).cloned();
        let failed = directory.image_failed(url);
        let loads = teams_core::is_account_image_url(url)
            || state.loads_public_images() && teams_core::is_remote_image_url(url);
        let (source, natural) = if let Some(entry) = cached {
            (ImageSource::from(entry.path), entry.size)
        } else if let Some(source) = prepared {
            (source.clone(), None)
        } else if loads && !failed {
            let loading = agenda_image_loading(index);
            return image_control(loading, link, alt).into_any_element();
        } else {
            return missing_agenda_image(link, alt, index);
        };
        let (width, height) = agenda_image_size(declared_width, declared_height, natural);
        let words = picture_words(link, alt);
        let has_link = link.is_some();
        let image = img(bounded(source))
            .size_full()
            .object_fit(ObjectFit::Contain)
            .with_loading(move || agenda_image_loading(index).into_any_element())
            .with_fallback(move || picture_caption(words.clone(), has_link).into_any_element());
        let frame = div()
            .id(ElementId::Name(
                format!("calendar-agenda-image-{index}").into(),
            ))
            .w(px(width))
            .h(px(height))
            .max_w(relative(1.))
            .flex_none()
            .rounded(px(6.))
            .overflow_hidden()
            .bg(theme::code_surface())
            .child(image);
        image_control(frame, link, alt).into_any_element()
    }

    fn toggle_expand(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.expanded = !self.expanded;
        // The button that was pressed is drawn anew, and would lose the keyboard.
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn toggle_group(&mut self, group: ResponseType, cx: &mut Context<Self>) {
        if let Some(index) = self.collapsed.iter().position(|kind| *kind == group) {
            self.collapsed.remove(index);
        } else {
            self.collapsed.push(group);
        }
        cx.notify();
    }

    fn toggle_email_organizer(&mut self, cx: &mut Context<Self>) {
        self.calendar
            .update(cx, |state, cx| state.toggle_rsvp_send_response(cx));
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(EventPeekEvent::Close);
    }

    fn respond(&mut self, reply: Reply, cx: &mut Context<Self>) {
        let key = self.event.object_id.clone();
        let comment = self.reply_comment(cx);
        self.calendar.update(cx, |state, cx| {
            state.respond_to_event(&key, reply, &comment, cx)
        });
        self.close(cx);
    }

    /// The message box shows only in the full view, so the card's menu replies without one.
    fn reply_comment(&self, cx: &App) -> String {
        let send = self.calendar.read(cx).rsvp_send_response;
        if self.expanded && send && self.event.source == CalendarSource::Outlook {
            self.message.read(cx).value().to_string()
        } else {
            String::new()
        }
    }

    fn respond_series_master(&mut self, reply: Reply, cx: &mut Context<Self>) {
        let occurrence = self.event.clone();
        let comment = self.reply_comment(cx);
        self.calendar.update(cx, |state, cx| {
            state.respond_to_series(&occurrence, reply, &comment, cx)
        });
        self.close(cx);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key.as_str() == "escape" {
            self.close(cx);
            cx.stop_propagation();
        }
    }

    fn subject_label(&self) -> String {
        subject_label(&self.event)
    }

    fn organizer_label(&self) -> String {
        organizer_label(&self.event)
    }

    fn expand_button(&self, cx: &mut Context<Self>) -> Button {
        Button::new("calendar-peek-expand")
            .ghost()
            .small()
            .icon(if self.expanded {
                IconName::Minimize2
            } else {
                IconName::Expand
            })
            .accessibility_label(tr("settings.calendar.open_expanded"))
            .toggled(self.expanded)
            .on_click(cx.listener(|this, _, window, cx| this.toggle_expand(window, cx)))
    }

    /// Google and the other Outlook calendars: which calendar owns the event.
    fn calendar_row(&self) -> Option<Div> {
        if !matches!(
            self.event.source,
            CalendarSource::Google | CalendarSource::OutlookOther
        ) {
            return None;
        }
        let name = self
            .event
            .calendar_name
            .clone()
            .filter(|value| !value.is_empty())?;
        Some(
            h_flex()
                .gap(px(ROW_GAP))
                .items_center()
                .child(icon(IconName::Calendar, theme::text_muted()))
                .child(
                    read_text("calendar-peek-calendar", name)
                        .text_size(theme::text_body())
                        .text_color(theme::text()),
                ),
        )
    }

    fn reminder_row(&self) -> Option<Div> {
        if self.event.reminders.is_empty() {
            return None;
        }
        Some(
            h_flex()
                .gap(px(ROW_GAP))
                .items_start()
                .child(icon(IconName::Bell, theme::text_muted()))
                .child(
                    v_flex()
                        .gap(px(2.))
                        .children(self.event.reminders.iter().enumerate().map(
                            |(index, minutes)| {
                                let label = reminder_label(*minutes);
                                let spoken = [tr("calendar.actions.reminder"), label.clone()];
                                div()
                                    .id(("calendar-peek-reminder-set", index))
                                    .text_reading(joined(spoken))
                                    .text_size(theme::text_body())
                                    .text_color(theme::text())
                                    .child(label)
                            },
                        )),
                ),
        )
    }

    fn source_row(&self, _cx: &mut Context<Self>) -> Option<AnyElement> {
        let (title, url) = self.event.source_link.clone()?;
        let view = tr("calendar.peek.view_source");
        let spoken = joined([view.clone(), title.clone()]);
        Some(
            h_flex()
                .gap(px(ROW_GAP))
                .items_start()
                .child(icon(IconName::Link, theme::text_muted()))
                .child(
                    v_flex()
                        .gap(px(2.))
                        .min_w(px(0.))
                        .child(
                            read_text("calendar-peek-source", title)
                                .text_size(theme::text_body())
                                .text_color(theme::text())
                                .whitespace_normal(),
                        )
                        .child(
                            div()
                                .id("calendar-peek-view-source")
                                .role(Role::Link)
                                .aria_label(spoken)
                                .text_size(theme::text_small())
                                .text_color(theme::accent_text())
                                .cursor_pointer()
                                .child(view)
                                .on_press(move |_, _, cx| open_link(&url, cx)),
                        ),
                )
                .into_any_element(),
        )
    }

    fn google_meta_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        if let Some(row) = self.calendar_row() {
            rows.push(row.into_any_element());
        }
        if let Some(row) = self.reminder_row() {
            rows.push(row.into_any_element());
        }
        if let Some(row) = self.source_row(cx) {
            rows.push(row);
        }
        rows
    }

    /// The compact card, as Teams shows it on a single click: calendar, subject, time, place,
    /// organizer with the accepted count, then Join, Chat and the reply. A cancelled event has no
    /// place and no count, and Remove event instead of these buttons.
    fn render_header(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let event = &self.event;
        let organizer = self.organizer_label();
        let calendar = event
            .calendar_name
            .clone()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| tr("calendar.view.title"));

        let title_row = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                read_text("calendar-peek-calendar", calendar)
                    .text_size(theme::text_small())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_muted()),
            )
            .child(self.expand_button(cx));

        let mut header = v_flex()
            .id("calendar-peek-header")
            .w_full()
            .flex_none()
            .gap(px(6.))
            .child(title_row)
            .child(
                read_heading("calendar-peek-subject", self.subject_label())
                    .w_full()
                    .whitespace_normal()
                    .text_size(theme::text_title())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text()),
            )
            .child(self.when_line())
            .children(self.location_line())
            .children(self.sensitivity_line(cx));

        if !organizer.is_empty() {
            let face = self.small_face(&organizer, event.organizer_address.as_deref(), cx);
            header = header.child(
                h_flex().gap(px(6.)).items_center().child(face).child(
                    read_text("calendar-peek-organizer", self.organizer_line())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::text_body())
                        .text_color(theme::text_soft()),
                ),
            );
        }

        header.child(
            h_flex()
                .w_full()
                .pt(px(8.))
                .gap(px(8.))
                .flex_wrap()
                .items_center()
                .children(self.edit_button(cx))
                .children(if event.cancelled {
                    self.remove_button(cx).into_iter().collect()
                } else {
                    self.join_chat_buttons(cx)
                })
                .children(self.rsvp_menu(cx))
                .children(self.google_action_buttons()),
        )
    }

    fn organizer_line(&self) -> String {
        joined([
            self.organizer_label(),
            self.accepted_of().unwrap_or_default(),
        ])
    }

    fn spoken_series(&self) -> Option<String> {
        self.event.series.then(|| tr("calendar.peek.series"))
    }

    /// What a screen reader says after the subject when the card opens.
    fn spoken_summary(&self) -> String {
        let shared = self.event.source == CalendarSource::OutlookOther;
        let whose = shared.then(|| self.event.calendar_name.clone()).flatten();
        joined([
            whose.unwrap_or_default(),
            with_pauses(&peek_when_label(&self.event)),
            self.spoken_series().unwrap_or_default(),
            self.card_location(),
            self.organizer_line(),
        ])
    }

    /// "3 of 5 accepted", as Teams shows under the subject.
    fn accepted_of(&self) -> Option<String> {
        if self.event.cancelled {
            return None;
        }
        let (accepted, total) = accepted_count(&self.event)?;
        let mut args = HashMap::new();
        args.insert("accepted".to_owned(), accepted.to_string());
        args.insert("total".to_owned(), total.to_string());
        Some(tr_args("calendar.peek.accepted_of", &args))
    }

    fn small_face(&self, name: &str, address: Option<&str>, cx: &App) -> AnyElement {
        self.face_sized(name, address, SMALL_AVATAR_SIZE, cx)
    }

    fn when_line(&self) -> Stateful<Div> {
        let spoken = [
            with_pauses(&peek_when_label(&self.event)),
            self.spoken_series().unwrap_or_default(),
        ];
        h_flex()
            .id("calendar-peek-when")
            .text_reading(joined(spoken))
            .gap(px(8.))
            .items_center()
            .child(
                div()
                    .text_size(theme::text_body())
                    .text_color(theme::text_soft())
                    .child(peek_when_label(&self.event)),
            )
            .when(self.event.series, |row| {
                row.child(
                    h_flex()
                        .gap(px(4.))
                        .items_center()
                        .child(icon(IconName::Repeat, theme::text_muted()))
                        .child(
                            div()
                                .text_size(theme::text_label())
                                .text_color(theme::text_soft())
                                .child(tr("calendar.peek.series")),
                        ),
                )
            })
    }

    fn card_location(&self) -> String {
        if self.event.cancelled {
            return String::new();
        }
        location_label(&self.event)
    }

    fn location_line(&self) -> Option<Stateful<Div>> {
        let location = self.card_location();
        (!location.is_empty()).then(|| {
            read_text("calendar-peek-location", location)
                .w_full()
                .whitespace_normal()
                .text_size(theme::text_body())
                .text_color(theme::text_soft())
        })
    }

    /// The label of the organization, once its name is known.
    fn sensitivity_line(&self, cx: &App) -> Option<Stateful<Div>> {
        let state = self.state.read(cx);
        let label = state
            .sensitivity_labels
            .get(self.event.sensitivity_label?)?;
        let name = match &label.parent {
            Some(parent) => format!("{parent} / {}", label.name),
            None => label.name.clone(),
        };
        let line = format!("{}: {name}", tr("calendar.peek.sensitivity"));
        Some(
            read_text("calendar-peek-sensitivity", line)
                .w_full()
                .whitespace_normal()
                .text_size(theme::text_body())
                .text_color(theme::text_soft()),
        )
    }

    /// Teams' reply button: "RSVP" until you answer, then your answer; the menu has the three
    /// replies, for this occurrence or the whole series.
    fn rsvp_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.can_rsvp() {
            return None;
        }
        let response = self.event.response;
        let answered = matches!(
            response,
            ResponseType::Accepted | ResponseType::Tentative | ResponseType::Declined
        );
        let rsvp = tr("calendar.peek.rsvp");
        let (label, spoken) = if answered {
            let answer = group_label(response);
            (answer.clone(), joined([rsvp, answer]))
        } else {
            (rsvp.clone(), rsvp)
        };
        let series = self.event.series;
        let has_master = answerable_series(&self.event).is_some();
        // The card has no "Email organizer" box, so its menu shows that setting.
        let send_response = (!self.expanded).then(|| self.calendar.read(cx).rsvp_send_response);
        let peek = cx.entity();
        // Beside Accept and Decline, Teams has only an arrow for the other answers.
        let button = Button::new("calendar-peek-rsvp").accessibility_label(spoken);
        let button = if self.expanded && self.has_quick_replies() {
            button.ghost().icon(IconName::ChevronDown).tooltip(label)
        } else {
            button.outline().label(label).dropdown_caret(true)
        };
        Some(
            button
                .dropdown_menu(move |menu, _, _| {
                    let mut menu = menu;
                    let occurrence = series.then(|| tr("calendar.peek.this_occurrence"));
                    if let Some(occurrence) = &occurrence {
                        menu = menu.item(PopupMenuItem::label(occurrence.clone()));
                    }
                    for (reply, chosen) in REPLIES {
                        let peek = peek.clone();
                        let item =
                            reply_item(reply, occurrence.clone()).checked(response == chosen);
                        // The answer already given is not sent again.
                        menu = menu.item(if response == chosen {
                            item
                        } else {
                            item.on_click(move |_, _, cx| {
                                peek.update(cx, |peek, cx| peek.respond(reply, cx));
                            })
                        });
                    }
                    if series && has_master {
                        let entire_series = tr("calendar.peek.entire_series");
                        menu = menu
                            .separator()
                            .item(PopupMenuItem::label(entire_series.clone()));
                        // The whole series takes accept or decline, as the buttons did.
                        for (reply, _) in REPLIES
                            .into_iter()
                            .filter(|(reply, _)| *reply != Reply::Tentative)
                        {
                            let peek = peek.clone();
                            menu =
                                menu.item(reply_item(reply, Some(entire_series.clone())).on_click(
                                    move |_, _, cx| {
                                        peek.update(cx, |peek, cx| {
                                            peek.respond_series_master(reply, cx)
                                        });
                                    },
                                ));
                        }
                    }
                    if let Some(send_response) = send_response {
                        let peek = peek.clone();
                        menu = menu.separator().item(
                            PopupMenuItem::new(tr("calendar.peek.email_organizer"))
                                .checked(send_response)
                                .on_click(move |_, _, cx| {
                                    peek.update(cx, |peek, cx| peek.toggle_email_organizer(cx));
                                }),
                        );
                    }
                    menu
                })
                .into_any_element(),
        )
    }

    /// Google-only: Open in Google Calendar + Email guests.
    fn google_action_buttons(&self) -> Vec<AnyElement> {
        if self.event.source != CalendarSource::Google {
            return Vec::new();
        }
        let mut buttons = Vec::new();
        if let Some(url) = self.event.web_link.clone() {
            buttons.push(
                Button::new("calendar-peek-open-google")
                    .outline()
                    .icon(IconName::ExternalLink)
                    .label(tr("calendar.peek.open_in_google"))
                    .on_click(move |_, _, cx| open_link(&url, cx))
                    .into_any_element(),
            );
        }
        let addresses: Vec<String> = self
            .event
            .attendees
            .iter()
            .filter_map(|attendee| attendee.address.clone())
            .filter(|address| !address.is_empty())
            .collect();
        if !addresses.is_empty() {
            let mut mailto = format!("mailto:{}", addresses.join(","));
            if !self.event.subject.is_empty() {
                mailto = format!(
                    "{mailto}?subject={}",
                    percent_encode_query(&self.event.subject)
                );
            }
            buttons.push(
                Button::new("calendar-peek-email-guests")
                    .outline()
                    .icon(IconName::Mail)
                    .label(tr("calendar.peek.email_guests"))
                    .on_click(move |_, _, cx| open_link(&mailto, cx))
                    .into_any_element(),
            );
        }
        buttons
    }

    fn edit_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.state.read(cx).mode.read_only || !crate::call::can_edit(&self.event) {
            return None;
        }
        let state = self.state.clone();
        let event = self.event.clone();
        Some(
            Button::new("calendar-peek-edit")
                .outline()
                .label(tr("calendar.peek.edit"))
                .icon(IconName::Pencil)
                .on_click(cx.listener(move |_, _, window, cx| {
                    let loaded = state.update(cx, |state, cx| {
                        state.load_meeting_for_edit(event.clone(), cx)
                    });
                    let state = state.clone();
                    cx.spawn_in(window, async move |this, cx| {
                        let outcome = loaded.await.unwrap_or_else(|_| {
                            Err(app_base::ui_locale::tr("calls.meeting.err_cancelled"))
                        });
                        this.update_in(cx, |peek, window, cx| match outcome {
                            Ok(event) => {
                                // First, because closing gives the focus back to the shell.
                                peek.close(cx);
                                open_edit_meeting(state.clone(), &event, window, cx);
                            }
                            Err(message) => {
                                state.update(cx, |state, cx| state.raise_notice(message, None, cx))
                            }
                        })
                        .ok();
                    })
                    .detach();
                }))
                .into_any_element(),
        )
    }

    fn options_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.state.read(cx).mode.read_only {
            return None;
        }
        let target = crate::call::schedule::options_target(&self.event)?;
        let state = self.state.clone();
        Some(
            Button::new("calendar-peek-options")
                .outline()
                .label(tr("calls.options.title"))
                .icon(IconName::Settings)
                .on_click(cx.listener(move |this, _, window, cx| {
                    // First, because closing gives the focus back to the shell.
                    this.close(cx);
                    open_meeting_options(state.clone(), target.clone(), window, cx);
                }))
                .into_any_element(),
        )
    }

    fn rooms_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.state.read(cx).mode.read_only {
            return None;
        }
        crate::call::planned_rooms_target(&self.event, chrono::Utc::now())?;
        Some(
            Button::new("calendar-peek-rooms")
                .outline()
                .label(tr("calls.breakout.title"))
                .icon(IconName::DoorOpen)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(EventPeekEvent::BreakoutRooms)))
                .into_any_element(),
        )
    }

    pub fn event(&self) -> &CalendarEvent {
        &self.event
    }

    fn can_join(&self) -> bool {
        self.event.online && !self.event.cancelled && self.event.join_url.is_some()
    }

    pub fn join(&mut self, cx: &mut Context<Self>) {
        if !self.can_join() {
            return;
        }
        let (url, title) = (self.event.join_url.clone(), self.event.subject.clone());
        self.state.update(cx, |state, cx| {
            state.join_calendar_meeting(url.as_deref(), &title, cx)
        });
        self.close(cx);
    }

    fn join_chat_buttons(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let event = &self.event;
        let can_join = self.can_join();
        let join_url = event.join_url.clone();
        let dial_in = event.dial_in.clone();
        let thread_id = event.thread_id.clone();
        let meeting_title = event.subject.clone();
        let mut buttons = Vec::new();
        if can_join {
            let clipboard = join_url
                .as_deref()
                .map(|url| copy_join_clipboard(url, dial_in.as_ref()));
            buttons.push(
                Button::new("calendar-peek-join")
                    .outline()
                    .label(tr("common.join"))
                    .icon(IconName::Video)
                    .on_click(cx.listener(|this, _, _, cx| this.join(cx)))
                    .into_any_element(),
            );
            if let Some(info) = clipboard {
                let app = self.state.clone();
                buttons.push(
                    Button::new("calendar-peek-join-menu")
                        .accessibility_label(joined([tr("card.more_actions"), tr("common.join")]))
                        .outline()
                        .icon(IconName::ChevronDown)
                        .dropdown_menu(move |menu, _, _| {
                            menu.item(copy_join_info_entry(app.clone(), info.clone()))
                        })
                        .into_any_element(),
                );
            }
        }
        if thread_id.is_some() {
            let chat_state = self.state.clone();
            let chat_thread = thread_id.clone();
            buttons.push(
                Button::new("calendar-peek-chat")
                    .outline()
                    .label(tr("common.chat"))
                    .icon(IconName::MessageSquare)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        chat_state.update(cx, |state, cx| {
                            state.open_meeting_chat(chat_thread.as_deref(), cx)
                        });
                        this.close(cx);
                    }))
                    .into_any_element(),
            );
        }
        buttons
    }

    /// The full view, laid out as Teams' meeting details: a toolbar, a card with the facts, a
    /// card with the description, and the tracking panel on the right.
    fn render_expanded(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let toolbar = section_card(h_flex().id("calendar-peek-toolbar"))
            .w_full()
            .flex_none()
            .py(px(8.))
            .gap(px(8.))
            .items_center()
            .flex_wrap()
            .children(self.toolbar_actions(cx))
            .child(div().flex_1())
            .children(self.google_action_buttons())
            .children(self.edit_button(cx))
            .children(self.options_button(cx))
            .children(self.rooms_button(cx))
            .children(self.join_chat_buttons(cx))
            .child(self.expand_button(cx))
            .child(
                Button::new("calendar-peek-close")
                    .ghost()
                    .small()
                    .icon(IconName::X)
                    .accessibility_label(tr("common.close"))
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            );

        let mut facts = section_card(v_flex().id("calendar-peek-facts"))
            .w_full()
            .flex_none()
            .gap(px(SECTION_GAP))
            .child(fact_row(
                IconName::Calendar,
                read_heading("calendar-peek-subject", self.subject_label())
                    .text_size(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text()),
            ))
            .children(self.attendee_names_line().map(|names| {
                fact_row(
                    IconName::Users,
                    div()
                        .id("calendar-peek-names")
                        .text_reading(joined([tr("calendar.peek.attendees"), names.clone()]))
                        .text_size(theme::text_body())
                        .text_color(theme::text())
                        .child(names),
                )
            }))
            .child(fact_row(IconName::Clock, self.when_line()))
            .children(
                self.location_chip()
                    .map(|chip| fact_row(IconName::MapPin, chip)),
            )
            .children(
                self.sensitivity_line(cx)
                    .map(|line| fact_row(IconName::Shield, line)),
            )
            .children(self.google_meta_rows(cx));
        let controls = self.rsvp_message_controls(cx);
        if !controls.is_empty() {
            facts = facts.child(v_flex().gap(px(ROW_GAP)).children(controls));
        }

        let mut details = v_flex()
            .id("calendar-peek-expanded-details")
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .gap(px(SECTION_GAP))
            .child(facts);
        if let Some(agenda) = self.agenda_element(cx) {
            details = details.child(
                section_card(h_flex().id("calendar-peek-description"))
                    .w_full()
                    .gap(px(ROW_GAP))
                    .items_start()
                    .child(icon(IconName::List, theme::text_muted()))
                    .child(div().flex_1().min_w(px(0.)).child(agenda)),
            );
        }

        let body = h_flex()
            .w_full()
            .flex_1()
            .min_h(px(0.))
            .gap(px(SECTION_GAP))
            .items_start()
            .child(details.overflow_y_scrollbar())
            .child(self.render_tracking(cx));

        v_flex()
            .size_full()
            .gap(px(SECTION_GAP))
            .child(toolbar)
            .child(body)
    }

    fn location_chip(&self) -> Option<Div> {
        let location = location_label(&self.event);
        (!location.is_empty()).then(|| {
            h_flex().min_w(px(0.)).child(
                read_text("calendar-peek-location", location)
                    .min_w(px(0.))
                    .max_w_full()
                    .truncate()
                    .px(px(12.))
                    .py(px(4.))
                    .rounded_full()
                    .bg(theme::surface_raised())
                    .text_size(theme::text_label())
                    .text_color(theme::text()),
            )
        })
    }

    /// Teams lists the first names, then "and 2 more".
    fn attendee_names_line(&self) -> Option<String> {
        let invited: Vec<EventAttendee> = self
            .event
            .attendees
            .iter()
            .filter(|attendee| !self.event.is_organizer(attendee))
            .cloned()
            .collect();
        let (shown, hidden) = attendee_names(&self.organizer_label(), &invited)?;
        let mut line = shown.join("; ");
        if hidden > 0 {
            let mut args = HashMap::new();
            args.insert("count".to_owned(), hidden.to_string());
            line = format!("{line}; {}", tr_args("calendar.peek.more_people", &args));
        }
        Some(line)
    }

    fn render_tracking(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let organizer = self.organizer_label();
        let mut panel = section_card(v_flex().id("calendar-peek-tracking"))
            .w(px(SIDEBAR_WIDTH))
            .flex_none()
            .h_full()
            .gap(px(SECTION_GAP))
            .child(
                read_heading("calendar-peek-tracking-title", tr("calendar.peek.tracking"))
                    .text_size(theme::text_heading())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text()),
            );
        if !organizer.is_empty() {
            let face = self.face(&organizer, self.event.organizer_address.as_deref(), cx);
            panel = panel
                .child(section_heading("organizer", tr("calendar.peek.organizer")))
                .child(person_row("organizer-row", face, &organizer, None));
        }

        let roster: Vec<&EventAttendee> = self
            .event
            .attendees
            .iter()
            .filter(|attendee| !self.event.is_organizer(attendee))
            .collect();
        panel = panel.child(section_heading("attendees", tr("calendar.peek.attendees")));
        if let Some(reply) = self.your_reply() {
            panel = panel.child(
                read_text("calendar-peek-your-reply", reply)
                    .text_size(theme::text_label())
                    .text_color(theme::text_muted()),
            );
        }
        if roster.is_empty() {
            let note = response_summary(&self.event)
                .unwrap_or_else(|| tr("calendar.peek.attendees_unknown"));
            return panel
                .child(
                    read_text("calendar-peek-attendees-note", note)
                        .text_size(theme::text_label())
                        .text_color(theme::text_muted()),
                )
                .overflow_y_scrollbar();
        }

        for (index, group) in TRACKING_GROUPS.into_iter().enumerate() {
            let members: Vec<&&EventAttendee> = roster
                .iter()
                .filter(|attendee| attendee.response == group)
                .collect();
            if members.is_empty() {
                continue;
            }
            let collapsed = self.collapsed.contains(&group);
            let title = format!("{}: {}", group_label(group), members.len());
            let peek = cx.weak_entity();
            let is_open = move |cx: &App| {
                let folded = |peek: &EventPeek, _: &App| peek.collapsed.contains(&group);
                !peek.read_with(cx, folded).unwrap_or(false)
            };
            let mut section = v_flex().gap(px(ROW_GAP)).child(
                h_flex()
                    .id(SharedString::from(format!("calendar-peek-group-{index}")))
                    .gap(px(4.))
                    .items_center()
                    .cursor_pointer()
                    .button_named(joined([title.clone(), open_words(!collapsed)]))
                    .on_fold(
                        !collapsed,
                        is_open,
                        cx.listener(move |this, _, _, cx| this.toggle_group(group, cx)),
                    )
                    .child(icon(
                        if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        },
                        theme::text_muted(),
                    ))
                    .child(
                        div()
                            .text_size(theme::text_label())
                            .text_color(theme::text_soft())
                            .child(title),
                    ),
            );
            if !collapsed {
                section =
                    section.children(members.into_iter().enumerate().map(|(row, attendee)| {
                        let role = if attendee.required {
                            tr("calendar.peek.required")
                        } else {
                            tr("calendar.peek.optional")
                        };
                        let face = self.face(&attendee.name, attendee.address.as_deref(), cx);
                        let id = format!("person-{index}-{row}");
                        person_row(id, face, &attendee.name, Some(role))
                    }));
            }
            panel = panel.child(section);
        }
        panel.overflow_y_scrollbar()
    }

    /// `You responded "Accept"`, once you have.
    fn your_reply(&self) -> Option<String> {
        let reply = match self.event.response {
            ResponseType::Accepted => Reply::Accept,
            ResponseType::Tentative => Reply::Tentative,
            ResponseType::Declined => Reply::Decline,
            _ => return None,
        };
        let mut args = HashMap::new();
        args.insert("reply".to_owned(), reply_label(reply));
        Some(tr_args("calendar.peek.you_responded", &args))
    }

    fn can_rsvp(&self) -> bool {
        can_answer(&self.event)
    }

    /// Outlook-only: Graph RSVP supports sendResponse + comment. Google does not.
    fn rsvp_message_controls(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if !self.can_rsvp() || self.event.source != CalendarSource::Outlook {
            return Vec::new();
        }
        let send_response = self.calendar.read(cx).rsvp_send_response;
        let mut controls = vec![
            Checkbox::new("calendar-peek-email-organizer")
                .label(tr("calendar.peek.email_organizer"))
                .checked(send_response)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_email_organizer(cx)))
                .into_any_element(),
        ];
        if send_response {
            controls.push(Input::new(&self.message).into_any_element());
        }
        controls
    }
}

/// A rounded panel on the dialog, as Teams groups the meeting details.
fn section_card<E: Styled + ParentElement>(element: E) -> E {
    element
        .p(px(CARD_PADDING))
        .rounded(px(CARD_RADIUS))
        .bg(theme::surface())
}

fn fact_row(name: IconName, content: impl IntoElement) -> Div {
    h_flex()
        .w_full()
        .gap(px(SECTION_GAP))
        .items_center()
        .child(icon(name, theme::text_muted()))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .whitespace_normal()
                .child(content),
        )
}

fn section_heading(id: &'static str, text: String) -> Stateful<Div> {
    read_heading(id, text)
        .text_size(theme::text_body())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_soft())
}

fn reply_label(reply: Reply) -> String {
    match reply {
        Reply::Accept => tr("calendar.peek.accept"),
        Reply::Tentative => tr("calendar.peek.tentative_action"),
        Reply::Decline => tr("calendar.peek.decline"),
    }
}

/// A series lists the same answers twice, so each says what it answers.
fn reply_item(reply: Reply, scope: Option<String>) -> PopupMenuItem {
    let label = reply_label(reply);
    let Some(scope) = scope else {
        return PopupMenuItem::new(label);
    };
    let spoken = joined([label.clone(), scope]);
    PopupMenuItem::element(move |_, _| label.clone()).aria_label(spoken)
}

fn avatar(initials: String, size: f32) -> Div {
    div()
        .size(px(size))
        .flex_none()
        .rounded_full()
        .bg(theme::accent())
        .flex()
        .items_center()
        .justify_center()
        .text_size(px((size * 0.4).round()))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::on_accent())
        .child(initials)
}

fn person_row(
    id: impl Into<SharedString>,
    face: AnyElement,
    name: &str,
    role: Option<String>,
) -> Stateful<Div> {
    let spoken = joined([name.to_owned(), role.clone().unwrap_or_default()]);
    h_flex()
        .id(id.into())
        .text_reading(spoken)
        .gap(px(ROW_GAP))
        .items_center()
        .child(face)
        .child(
            v_flex()
                .flex_1()
                .min_w(px(0.))
                .child(
                    div()
                        .text_size(theme::text_body())
                        .text_color(theme::text())
                        .truncate()
                        .child(name.to_owned()),
                )
                .children(role.map(|role| {
                    div()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(role)
                })),
        )
}

fn group_label(group: ResponseType) -> String {
    match group {
        ResponseType::Accepted | ResponseType::Organizer => tr("calendar.peek.accepted"),
        ResponseType::Tentative => tr("calendar.peek.tentative"),
        ResponseType::Declined => tr("calendar.peek.declined"),
        ResponseType::NotResponded => tr("calendar.peek.no_response"),
    }
}

/// Accepted and invited, without the organizer: from the roster when the event has one. Without a
/// roster the server's counts are used as they are; they may include the organizer as accepted.
fn accepted_count(event: &CalendarEvent) -> Option<(u32, u32)> {
    let invited: Vec<&EventAttendee> = event
        .attendees
        .iter()
        .filter(|attendee| !event.is_organizer(attendee))
        .collect();
    let (accepted, total) = if invited.is_empty() {
        let counts = event.response_counts.filter(|counts| !counts.is_empty())?;
        (
            counts.accepted,
            counts.accepted + counts.tentative + counts.declined + counts.not_responded,
        )
    } else {
        let accepted = invited
            .iter()
            .filter(|attendee| attendee.response == ResponseType::Accepted)
            .count();
        (accepted as u32, invited.len() as u32)
    };
    (total > 0).then_some((accepted, total))
}

/// The first names for the attendee line, organizer first, and how many are left out. The caller
/// leaves the organizer out of `attendees`, since the label may be an address and not the name.
fn attendee_names(organizer: &str, attendees: &[EventAttendee]) -> Option<(Vec<String>, usize)> {
    let mut names: Vec<String> = Vec::new();
    if !organizer.is_empty() {
        names.push(organizer.to_owned());
    }
    for attendee in attendees {
        if !names.contains(&attendee.name) {
            names.push(attendee.name.clone());
        }
    }
    if names.len() <= 1 {
        return None;
    }
    let hidden = names.len().saturating_sub(NAMES_SHOWN);
    names.truncate(NAMES_SHOWN);
    Some((names, hidden))
}

fn percent_encode_query(value: &str) -> String {
    let mut out = String::with_capacity(value.len() * 3);
    for byte in value.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char);
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn is_teams_url(url: &str) -> bool {
    teams_core::parse_meeting_link(url).is_some()
}

fn is_google_meet_url(url: &str) -> bool {
    url.contains("meet.google.com")
}

fn copy_join_clipboard(url: &str, dial_in: Option<&DialIn>) -> String {
    if is_teams_url(url) {
        join_info_text(url, dial_in)
    } else {
        url.to_owned()
    }
}

/// The copy of an event that knows most about it. The grid's copy can lack its text and people.
pub(super) fn known_details(
    event: &CalendarEvent,
    calendar: &Entity<CalendarState>,
    app: &Entity<AppState>,
    cx: &App,
) -> CalendarEvent {
    let grid = &calendar.read(cx).calendar_week.events;
    let agenda = &app.read(cx).calendar_events;
    most_detailed(event, grid.iter().chain(agenda)).clone()
}

/// Two connected calendars can hold an event of the same id, each with its own time and text.
fn most_detailed<'a>(
    event: &'a CalendarEvent,
    known: impl Iterator<Item = &'a CalendarEvent>,
) -> &'a CalendarEvent {
    known
        .filter(|known| {
            known.object_id == event.object_id
                && known.source == event.source
                && known.account_id == event.account_id
                && known.calendar_id == event.calendar_id
        })
        .reduce(|best, candidate| {
            if event_detail_score(candidate) > event_detail_score(best) {
                candidate
            } else {
                best
            }
        })
        .unwrap_or(event)
}

fn event_detail_score(event: &CalendarEvent) -> u8 {
    u8::from(event.body_html.is_some()) * 32
        + u8::from(!event.attendees.is_empty()) * 16
        + u8::from(
            event
                .body_preview
                .as_ref()
                .is_some_and(|value| !value.is_empty()),
        ) * 8
        + u8::from(
            event
                .location
                .as_ref()
                .is_some_and(|value| !value.is_empty()),
        ) * 4
        + u8::from(event.response_counts.is_some()) * 2
        + u8::from(event.series_master_id.is_some())
}

fn subject_label(event: &CalendarEvent) -> String {
    let subject = match event.subject.as_str() {
        "" => tr("calendar.peek.no_title"),
        subject => subject.to_owned(),
    };
    marked_if_cancelled(event, subject)
}

/// Exchange writes "Canceled: " into the subject itself, in the organizer's language, and Teams
/// shows that as it is. Other calendars may not, so only their events are marked here.
pub(super) fn marked_if_cancelled(event: &CalendarEvent, subject: String) -> String {
    let from_exchange = matches!(
        event.source,
        CalendarSource::Outlook | CalendarSource::OutlookOther | CalendarSource::Personal
    );
    if !event.cancelled || from_exchange {
        return subject;
    }
    let prefix = tr("calendar.peek.canceled_prefix");
    let marked = ["Canceled:", "Cancelled:", prefix.trim_end()]
        .iter()
        .any(|mark| subject.starts_with(mark));
    if marked {
        subject
    } else {
        format!("{prefix}{subject}")
    }
}

/// Nobody waits for an answer to a cancelled event, so Teams offers none.
pub(super) fn can_answer(event: &CalendarEvent) -> bool {
    !event.source.is_read_only()
        && !event.cancelled
        && event.response != ResponseType::Organizer
        && event.organizer_name.is_some()
}

fn organizer_label(event: &CalendarEvent) -> String {
    event
        .organizer_name
        .clone()
        .or_else(|| event.organizer_address.clone())
        .unwrap_or_default()
}

pub(super) fn hover_lines(event: &CalendarEvent) -> Vec<String> {
    let mut lines = vec![
        subject_label(event),
        peek_when_label(event),
        organizer_label(event),
        location_label(event),
    ];
    lines.retain(|line| !line.is_empty());
    lines
}

pub(super) fn event_tooltip(
    event: &CalendarEvent,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let event = event.clone();
    move |window, cx| {
        let lines = hover_lines(&event);
        Tooltip::element(move |_, _| {
            v_flex()
                .debug_selector(|| EVENT_TOOLTIP_TAG.into())
                .max_w(px(TOOLTIP_MAX_WIDTH))
                .children(lines.iter().enumerate().map(|(index, line)| {
                    div()
                        .when(index == 0, |title| title.font_weight(FontWeight::SEMIBOLD))
                        .child(line.clone())
                }))
        })
        .build(window, cx)
    }
}

/// A drawn dot between two parts is a pause.
pub(super) fn with_pauses(line: &str) -> String {
    line.replace(" · ", ", ")
}

fn peek_when_label(event: &CalendarEvent) -> String {
    let start = Zone::Local.at(event.start);
    let end = Zone::Local.at(event.end);
    // Each end in its own offset, as the grid: a block across a daylight saving switch
    // is all day there too.
    if is_effective_all_day(event, chrono::Local) {
        let day_label = app_base::format::weekday_date_year_label;
        let (start, end) = all_day_dates(event, chrono::Local);
        if end > start + chrono::Duration::days(1) {
            return format!(
                "{} · {} - {}",
                tr("calendar.peek.all_day"),
                day_label(start),
                day_label(end - chrono::Duration::days(1))
            );
        }
        return format!("{} · {}", tr("calendar.peek.all_day"), day_label(start));
    }
    let date = app_base::format::weekday_date_year_label(start.date_naive());
    if start.date_naive() == end.date_naive() {
        format!(
            "{date} {} - {}",
            app_base::format::clock_label(&start),
            app_base::format::clock_label(&end)
        )
    } else {
        // Multi-day timed (Google-style): date + time on both sides.
        format!(
            "{date}, {} – {}, {}",
            app_base::format::clock_label(&start),
            app_base::format::date_label(end.date_naive()),
            app_base::format::clock_label(&end)
        )
    }
}

fn reminder_label(minutes: u32) -> String {
    if minutes == 0 {
        return tr("calendar.peek.when_starts");
    }
    let mut args = HashMap::new();
    if minutes % 1440 == 0 {
        let days = minutes / 1440;
        args.insert("count".to_owned(), days.to_string());
        return tr_args(
            if days == 1 {
                "calendar.peek.day_before"
            } else {
                "calendar.peek.days_before"
            },
            &args,
        );
    }
    if minutes % 60 == 0 {
        let hours = minutes / 60;
        args.insert("count".to_owned(), hours.to_string());
        return tr_args(
            if hours == 1 {
                "calendar.peek.hour_before"
            } else {
                "calendar.peek.hours_before"
            },
            &args,
        );
    }
    args.insert("count".to_owned(), minutes.to_string());
    tr_args(
        if minutes == 1 {
            "calendar.peek.minute_before"
        } else {
            "calendar.peek.minutes_before"
        },
        &args,
    )
}

fn location_label(event: &CalendarEvent) -> String {
    if let Some(location) = event.location.clone().filter(|value| !value.is_empty()) {
        return location;
    }
    if !event.online {
        return String::new();
    }
    match event.join_url.as_deref() {
        Some(url) if is_google_meet_url(url) => tr("calendar.peek.google_meet"),
        Some(url) if is_teams_url(url) => tr("calendar.peek.teams_meeting"),
        _ if event.source == CalendarSource::Google => tr("calendar.peek.google_meet"),
        _ => tr("calendar.peek.teams_meeting"),
    }
}

fn response_summary(event: &CalendarEvent) -> Option<String> {
    let counts = event.response_counts?;
    if counts.is_empty() {
        return None;
    }
    let mut parts = vec![
        format!("{} {}", tr("calendar.peek.accepted"), counts.accepted),
        format!("{} {}", tr("calendar.peek.declined"), counts.declined),
    ];
    if counts.tentative > 0 {
        parts.insert(
            1,
            format!("{} {}", tr("calendar.peek.tentative"), counts.tentative),
        );
    }
    parts.push(format!(
        "{} {}",
        tr("calendar.peek.no_response"),
        counts.not_responded
    ));
    Some(parts.join(", "))
}

fn icon(name: IconName, color: Hsla) -> Icon {
    Icon::new(name).size(px(ICON_SIZE)).text_color(color)
}

const AGENDA_IMAGE_MAX_WIDTH: f32 = 360.;
const AGENDA_IMAGE_MAX_HEIGHT: f32 = 240.;
const MAX_CALENDAR_IMAGES: usize = 16;
const MAX_DATA_URL_LENGTH: usize = 512 * 1024;
const MAX_DATA_IMAGE_SIDE: u32 = 4096;
const MAX_DATA_IMAGE_PIXELS: u64 = 4_000_000;

/// Invites draw lines with signs, as the underscores above the join block of Teams. They would be
/// read one by one.
fn without_drawn_lines(text: &str) -> String {
    let is_sign = |sign: char| "_-=*~:.#•・—―─━═＝＿".contains(sign);
    let is_drawn = |line: &str| line.chars().count() > 2 && line.chars().all(is_sign);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !is_drawn(line))
        .collect();
    lines.join("\n")
}

fn agenda_image_size(
    width: Option<u32>,
    height: Option<u32>,
    natural: Option<(u32, u32)>,
) -> (f32, f32) {
    let natural = natural.filter(|(width, height)| *width > 0 && *height > 0);
    let (width, height) = match (
        width.filter(|value| *value > 0),
        height.filter(|value| *value > 0),
    ) {
        (Some(width), Some(height)) => (width as f32, height as f32),
        (Some(width), None) => {
            let ratio = natural
                .map(|(natural_width, natural_height)| natural_height as f32 / natural_width as f32)
                .unwrap_or(0.5);
            (width as f32, (width as f32 * ratio).max(1.))
        }
        (None, Some(height)) => {
            let ratio = natural
                .map(|(natural_width, natural_height)| natural_width as f32 / natural_height as f32)
                .unwrap_or(2.0);
            ((height as f32 * ratio).max(1.), height as f32)
        }
        (None, None) => natural
            .map(|(width, height)| (width as f32, height as f32))
            .unwrap_or((240., 160.)),
    };
    let scale = (AGENDA_IMAGE_MAX_WIDTH / width)
        .min(AGENDA_IMAGE_MAX_HEIGHT / height)
        .min(1.);
    (
        (width * scale).round().max(48.),
        (height * scale).round().max(32.),
    )
}

fn data_url_source(url: &str) -> Option<ImageSource> {
    let data_url = url
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"));
    if !data_url || url.len() > MAX_DATA_URL_LENGTH {
        return None;
    }
    let bytes = teams_core::data_url_image(url)?;
    let format = match image::guess_format(&bytes).ok()? {
        image::ImageFormat::Png => ImageFormat::Png,
        image::ImageFormat::Jpeg => ImageFormat::Jpeg,
        image::ImageFormat::WebP => ImageFormat::Webp,
        image::ImageFormat::Bmp => ImageFormat::Bmp,
        image::ImageFormat::Ico => ImageFormat::Ico,
        image::ImageFormat::Tiff => ImageFormat::Tiff,
        image::ImageFormat::Pnm => ImageFormat::Pnm,
        _ => return None,
    };
    let reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?;
    let (width, height) = reader.into_dimensions().ok()?;
    if width == 0
        || height == 0
        || width > MAX_DATA_IMAGE_SIDE
        || height > MAX_DATA_IMAGE_SIDE
        || u64::from(width) * u64::from(height) > MAX_DATA_IMAGE_PIXELS
    {
        return None;
    }
    Some(ImageSource::from(Arc::new(Image::from_bytes(
        format, bytes,
    ))))
}

fn agenda_image_loading(index: usize) -> Stateful<Div> {
    div()
        .id(ElementId::Name(
            format!("calendar-agenda-loading-{index}").into(),
        ))
        .size_full()
        .bg(theme::surface_raised())
}

/// The description of a picture, or the address that it opens.
fn picture_words(link: Option<&str>, alt: Option<&str>) -> String {
    let alt = alt.filter(|value| !value.is_empty());
    alt.or(link).unwrap_or_default().to_owned()
}

fn picture_caption(words: String, has_link: bool) -> Div {
    let drawn = div().w_full().text_size(theme::text_label());
    if has_link {
        return drawn
            .text_color(theme::accent_text())
            .child(div().underline().child(words));
    }
    drawn.text_color(theme::text_muted()).child(words)
}

/// Links in invites can be hundreds of signs long, so a picture without words says its site.
fn spoken_picture(link: Option<&str>, alt: Option<&str>) -> String {
    if let Some(alt) = alt.filter(|alt| !alt.is_empty()) {
        return alt.to_owned();
    }
    let site = link
        .and_then(|link| url::Url::parse(link).ok())
        .and_then(|link| link.host_str().map(str::to_owned));
    joined([tr("attachments.kind_image"), site.unwrap_or_default()])
}

/// A picture that is read, and opens its link.
fn image_control(frame: Stateful<Div>, link: Option<&str>, alt: Option<&str>) -> Stateful<Div> {
    let frame = frame.aria_label(spoken_picture(link, alt));
    let Some(link) = link.map(str::to_owned) else {
        return frame.role(Role::Image);
    };
    frame
        .role(Role::Link)
        .cursor_pointer()
        .on_press(move |_, _, cx| open_link(&link, cx))
}

fn missing_agenda_image(link: Option<&str>, alt: Option<&str>, index: usize) -> AnyElement {
    let words = picture_words(link, alt);
    if words.is_empty() {
        return div().into_any_element();
    }
    let id = ElementId::Name(format!("calendar-agenda-link-{index}").into());
    image_control(div().id(id).w_full(), link, alt)
        .child(picture_caption(words, link.is_some()))
        .into_any_element()
}

impl Render for EventPeek {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let card = if self.expanded {
            v_flex()
                .id("calendar-peek-card")
                .w(relative(EXPANDED_WIDTH))
                .max_w(px(COMFY_RUNWAY_WIDTH))
                .h(relative(EXPANDED_HEIGHT))
                .child(self.render_expanded(cx))
        } else {
            // Teams' compact card: a colored strip on top, no description (the full view has it).
            v_flex()
                .id("calendar-peek-card")
                .relative()
                .w(px(CARD_WIDTH))
                .max_w(relative(1.))
                .max_h(relative(1.))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(ACCENT_STRIP))
                        .bg(theme::accent()),
                )
                .child(self.render_header(cx))
        };

        div()
            .id("calendar-peek-layer")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("calendar-peek-backdrop")
                    .window_corners(window, cx)
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(black().opacity(BACKDROP_OPACITY))
                    .occlude()
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            )
            .child(
                card.role(Role::Dialog)
                    .aria_label(self.subject_label())
                    .aria_description(self.spoken_summary())
                    .m(px(CARD_MARGIN))
                    .p(px(CARD_PADDING))
                    .gap(px(SECTION_GAP))
                    .rounded(px(CARD_RADIUS))
                    .dialog_surface()
                    .text_color(theme::text())
                    .occlude()
                    .overflow_hidden()
                    .key_context(EVENT_DIALOG_CONTEXT)
                    .on_action(cx.listener(|this, _: &JoinEvent, _, cx| this.join(cx)))
                    .track_focus(&self.focus_handle)
                    .capture_key_down(cx.listener(Self::on_key_down)),
            )
    }
}

pub fn open_calendar_event(
    state: Entity<CalendarState>,
    mut event: CalendarEvent,
    _: &mut Window,
    cx: &mut App,
) {
    state.update(cx, |state, cx| {
        // Side by side a colleague's entry carries no name; its card has to say whose it is.
        if event.calendar_name.is_none() {
            let people = &state.people_calendars.list.people;
            event.calendar_name = people
                .iter()
                .find(|person| event.calendar_id.as_deref() == Some(&person.id))
                .map(|person| person.name.clone());
        }
        state.request_calendar_event_peek(event, cx)
    });
}

#[cfg(test)]
mod tests {
    use app_base::format::{clock_label, weekday_date_year_label};
    use chatsvc::{AttendeeResponseCounts, CalendarEvent, EventAttendee, ResponseType};
    use chrono::{Local, NaiveDate, NaiveTime, TimeZone as _, Utc};

    use super::{accepted_count, attendee_names, data_url_source, hover_lines, most_detailed};

    #[test]
    fn a_picture_on_a_server_is_never_loaded_from_there() {
        assert!(data_url_source("https://sender.example/pixel.png").is_none());
        assert!(data_url_source("http://10.0.0.1/admin").is_none());
    }

    #[test]
    fn details_come_from_the_same_calendar_only() {
        let copy = |calendar: &str, text: Option<&str>| CalendarEvent {
            object_id: "event".into(),
            calendar_id: Some(calendar.into()),
            body_html: text.map(str::to_owned),
            ..Default::default()
        };
        let shown = copy("work", None);
        let private = copy("private", Some("private"));
        assert_eq!(most_detailed(&shown, [&private].into_iter()), &shown);
        let full = copy("work", Some("work"));
        assert_eq!(most_detailed(&shown, [&private, &full].into_iter()), &full);
    }

    fn person(name: &str, response: ResponseType) -> EventAttendee {
        EventAttendee {
            name: name.to_owned(),
            address: Some(format!("{}@example.com", name.to_lowercase())),
            response,
            required: true,
        }
    }

    #[test]
    fn the_hover_lines_skip_what_an_event_does_not_have() {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let at = |day, hour| {
            let local = Local.with_ymd_and_hms(2026, 11, day, hour, 0, 0);
            local.unwrap().with_timezone(&Utc)
        };
        let date = weekday_date_year_label(NaiveDate::from_ymd_opt(2026, 11, 9).unwrap());
        let timed = CalendarEvent {
            subject: "Planning".to_owned(),
            organizer_name: Some("Mara".to_owned()),
            location: Some("Room 2".to_owned()),
            start: at(9, 10),
            end: at(9, 11),
            ..Default::default()
        };
        let clock = |hour| clock_label(&NaiveTime::from_hms_opt(hour, 0, 0).unwrap());
        let time = format!("{date} {} - {}", clock(10), clock(11));
        assert_eq!(
            hover_lines(&timed),
            ["Planning", time.as_str(), "Mara", "Room 2"]
        );

        let all_day = CalendarEvent {
            subject: "Offsite".to_owned(),
            all_day: true,
            start: at(9, 0),
            end: at(10, 0),
            ..Default::default()
        };
        let time = format!("All day · {date}");
        assert_eq!(hover_lines(&all_day), ["Offsite", time.as_str()]);
    }

    #[test]
    fn a_cancelled_event_is_marked_once() {
        use super::{CalendarSource, subject_label};

        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("vi");
        let shown = |source, subject: &str| {
            subject_label(&CalendarEvent {
                subject: subject.to_owned(),
                cancelled: true,
                source,
                ..Default::default()
            })
        };
        let outlook = shown(CalendarSource::Outlook, "Canceled: Standup");
        let german = shown(CalendarSource::Outlook, "Abgesagt: Standup");
        let google = shown(CalendarSource::Google, "Standup");
        let feed = shown(CalendarSource::Ics, "Canceled: Standup");
        app_base::ui_locale::apply_locale("en");
        assert_eq!(outlook, "Canceled: Standup");
        assert_eq!(german, "Abgesagt: Standup");
        assert_eq!(google, "Đã hủy: Standup");
        assert_eq!(feed, "Canceled: Standup");
    }

    #[test]
    fn the_accepted_count_leaves_the_organizer_out() {
        let mut event = CalendarEvent {
            organizer_address: Some("Mara@Example.com".to_owned()),
            attendees: vec![
                person("Mara", ResponseType::NotResponded),
                person("Jonas", ResponseType::Accepted),
                person("Priya", ResponseType::NotResponded),
                person("Lea", ResponseType::Declined),
            ],
            ..Default::default()
        };
        assert_eq!(accepted_count(&event), Some((1, 3)));
        event.attendees.clear();
        event.response_counts = Some(AttendeeResponseCounts {
            accepted: 2,
            declined: 0,
            tentative: 1,
            not_responded: 2,
        });
        assert_eq!(accepted_count(&event), Some((2, 5)));
        event.response_counts = None;
        assert_eq!(accepted_count(&event), None);
    }

    #[test]
    fn the_attendee_line_names_four_then_counts_the_rest() {
        let attendees: Vec<_> = ["Mara", "Jonas", "Priya", "Lea", "Lena", "Tobias"]
            .into_iter()
            .map(|name| person(name, ResponseType::Accepted))
            .collect();
        let (shown, hidden) = attendee_names("Mara", &attendees).unwrap();
        assert_eq!(shown, ["Mara", "Jonas", "Priya", "Lea"]);
        assert_eq!(hidden, 2);
        assert_eq!(attendee_names("Mara", &attendees[..1]), None);
    }
}
