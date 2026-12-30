use app_ui_kit::render::elements::emoji_text;
use app_ui_kit::spoken::{SpokenControl as _, joined};
use chrono::{Local, Offset, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::MessageRecord;
use teams_core::FileKind;

use super::channel_about::SHOWN_FACES;
use super::thread_pane::MIN_TIMELINE_WIDTH;
use super::{ChannelPane, ConversationView};
use crate::app_state::Selection;
use crate::channel_files::{SharedContent, SharedItem};
use crate::chat_members::{MemberRow, member_rows};
use crate::data::is_one_on_one;
use crate::format;
use crate::i18n::{tr, tr_with};
use crate::rows::reply_excerpt;
use crate::theme;
use crate::views::avatar::{person_avatar, with_presence};
use crate::views::file_badge::file_badge;
use crate::views::profile_card::opens_profile;
use crate::views::scroll_edge::with_top_edge;

pub const CHANNEL_DETAILS_TAG: &str = "shell/islands/main/channel-details";
pub const CHANNEL_DETAILS_BUTTON: &str = "shell/islands/main/channel-details-button";
pub const CHANNEL_DETAILS_PINNED_TAG: &str = "shell/islands/main/channel-details/pinned";
pub const CHANNEL_DETAILS_SHARED_TAG: &str = "shell/islands/main/channel-details/shared";
pub const CHANNEL_DETAILS_PEOPLE_TAG: &str = "shell/islands/main/channel-details/people";
const CHANNEL_DETAILS_SCROLL_DIVIDER: &str = "shell/islands/main/channel-details/divider-scroll";
const PANE_WIDTH: f32 = 320.;
const PANE_PADDING: f32 = 16.;
const HEADER_HEIGHT: f32 = 48.;
const BUTTON_SIZE: f32 = 32.;
const ITEM_AVATAR: f32 = 24.;
const COLLAPSED_PIN_COUNT: usize = 3;
const SHARED_FILE_COUNT: usize = 3;
/// Teams' chat details list up to seven people before See all.
const COLLAPSED_PEOPLE_COUNT: usize = 7;

pub(super) struct PinnedPostItem {
    pub message_id: String,
    pub author_id: Option<String>,
    pub title: String,
    pub byline: String,
}

/// Teams' info pane item: post subject or text, then "author, date".
pub(super) fn pinned_post_item(message_id: &str, record: Option<&MessageRecord>) -> PinnedPostItem {
    let Some(record) = record else {
        return PinnedPostItem {
            message_id: message_id.to_owned(),
            author_id: None,
            title: tr("conversation.details.pinned_post"),
            byline: String::new(),
        };
    };
    let today = Local::now().date_naive();
    let date = format::list_time_label(record.created_at, today, app_base::format::Zone::Local);
    let author = record.sender_name.clone().unwrap_or_default();
    let byline = match (author.is_empty(), date.is_empty()) {
        (false, false) => format!("{author}, {date}"),
        (false, true) => author,
        _ => date,
    };
    PinnedPostItem {
        message_id: message_id.to_owned(),
        author_id: record.sender_id.clone(),
        title: record
            .subject
            .clone()
            .filter(|subject| !subject.trim().is_empty())
            .unwrap_or_else(|| reply_excerpt(record)),
        byline,
    }
}

pub(super) struct SharedFileRow {
    pub message_id: String,
    pub name: String,
    pub kind: FileKind,
    pub byline: String,
}

pub(super) fn shared_file_rows(items: &[SharedItem]) -> (Vec<SharedFileRow>, bool) {
    let offset = Local::now().offset().fix();
    let today = Utc::now().with_timezone(&offset).date_naive();
    let mut files = items.iter().filter_map(|item| match &item.content {
        SharedContent::File(card) => Some((item, card)),
        SharedContent::Link(_) => None,
    });
    let rows = files
        .by_ref()
        .take(SHARED_FILE_COUNT)
        .map(|(item, card)| {
            let date = format::list_time_label(item.created_at, today, offset);
            SharedFileRow {
                message_id: item.message_id.clone(),
                name: card.name.clone(),
                kind: card.kind,
                byline: [item.author.as_str(), date.as_str()]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(", "),
            }
        })
        .collect();
    (rows, files.next().is_some())
}

pub(super) fn shown_pin_count(total: usize, expanded: bool) -> usize {
    if expanded {
        total
    } else {
        total.min(COLLAPSED_PIN_COUNT)
    }
}

impl ConversationView {
    pub(super) fn details_channel_id(&self) -> Option<String> {
        match &self.current.as_ref()?.selection {
            Selection::Channel(channel_id) => Some(channel_id.clone()),
            Selection::Chat(_) => None,
        }
    }

    fn details_conversation_id(&self) -> Option<String> {
        match &self.current.as_ref()?.selection {
            Selection::Channel(channel_id) => Some(channel_id.clone()),
            Selection::Chat(chat_id) if !self.draft_active && !self.pinned => Some(chat_id.clone()),
            Selection::Chat(_) => None,
        }
    }

    pub(super) fn details_labels(&self) -> (String, String) {
        if self.details_channel_id().is_some() {
            (
                tr("conversation.details.open_channel"),
                tr("conversation.details.close_channel"),
            )
        } else {
            (
                tr("conversation.details.open_chat"),
                tr("conversation.details.close_chat"),
            )
        }
    }

    pub(super) fn details_label(&self) -> String {
        let (open, close) = self.details_labels();
        if self.channel_details_open {
            close
        } else {
            open
        }
    }

    pub(super) fn channel_find_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.details_channel_id()?;
        Some(
            Button::new("channel-find")
                .icon(IconName::Search)
                .ghost()
                .size(px(BUTTON_SIZE))
                .rounded(px(8.))
                .tooltip(self.find_label(cx))
                .on_click(cx.listener(|this, _, window, cx| this.open_find(window, cx)))
                .into_any_element(),
        )
    }

    pub(super) fn channel_details_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.details_conversation_id()?;
        let open = self.channel_details_open;
        Some(
            Button::new("channel-details-toggle")
                .debug_selector(|| CHANNEL_DETAILS_BUTTON.into())
                .icon(if open {
                    IconName::PanelRightClose
                } else {
                    IconName::PanelRight
                })
                .ghost()
                .size(px(BUTTON_SIZE))
                .rounded(px(8.))
                .tooltip(self.details_label())
                .on_click(cx.listener(|this, _, _, cx| this.toggle_details(cx)))
                .into_any_element(),
        )
    }

    pub fn toggle_details_pane(&mut self, cx: &mut Context<Self>) {
        if self.details_conversation_id().is_some() {
            self.toggle_details(cx);
        }
    }

    pub(super) fn toggle_details(&mut self, cx: &mut Context<Self>) {
        self.channel_details_open = !self.channel_details_open;
        self.pinned_posts_expanded = false;
        self.details_people_expanded = false;
        self.details_updates_expanded = false;
        if self.channel_details_open {
            self.close_thread_pane(None, cx);
            self.find_panel = None;
            self.find_subscription = None;
            self.refresh_shared_items(cx);
            self.load_channel_about(cx);
        }
        cx.notify();
    }

    pub(super) fn render_channel_details(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.channel_details_open {
            return None;
        }
        let channel_id = self.details_conversation_id()?;
        let (_, close_label) = self.details_labels();
        let is_chat = self.details_channel_id().is_none();
        let state = self.app.read(cx);
        let ids: Vec<String> = state
            .pinned_messages(&channel_id)
            .iter()
            .map(|pin| pin.message_id.clone())
            .collect();
        let records = state
            .store
            .messages_by_id(&channel_id, &ids)
            .unwrap_or_default();
        let items: Vec<PinnedPostItem> = ids
            .iter()
            .map(|id| pinned_post_item(id, records.get(id)))
            .collect();
        let expanded = self.pinned_posts_expanded;
        let shown = shown_pin_count(items.len(), expanded);
        let has_more = items.len() > shown;
        let title = if is_chat {
            tr("conversation.details.in_this_chat")
        } else {
            self.current
                .as_ref()
                .map(|current| current.title.clone())
                .unwrap_or_default()
        };
        let directory = &state.directory;
        let mut body = v_flex()
            .w_full()
            .px(px(PANE_PADDING))
            .pb(px(PANE_PADDING))
            .gap(px(4.));
        let people = if expanded {
            Vec::new()
        } else if let Some(about) = state.channel_about(&channel_id).filter(|_| !is_chat) {
            about.people.clone()
        } else {
            state
                .sidebar
                .chats
                .iter()
                .find(|chat| chat.id == channel_id)
                .map(|chat| member_rows(chat, directory.me.as_ref()))
                .unwrap_or_default()
        };
        // The other side of a chat with a bot counts as a person, as in the header.
        let one_on_one =
            (state.sidebar.chats.iter()).any(|chat| chat.id == channel_id && is_one_on_one(chat));
        let mut wanted_people: Vec<String> = Vec::new();
        if !people.is_empty() {
            let faces = !is_chat && !self.details_people_expanded;
            let shown_people = if faces {
                people.len().min(SHOWN_FACES)
            } else {
                shown_people_count(people.len(), self.details_people_expanded)
            };
            // Status and photos of the listed people, asked for once the pane is drawn.
            wanted_people = people
                .iter()
                .take(shown_people)
                .filter_map(|person| person.user_id.clone())
                .collect();
            let mut section = v_flex()
                .w_full()
                .gap(px(4.))
                .debug_selector(|| CHANNEL_DETAILS_PEOPLE_TAG.into())
                .child(section_title(people_title(&people, one_on_one)));
            if faces {
                section = section.child(self.channel_faces(&channel_id, &people, directory, cx));
            } else {
                for (index, person) in people.iter().take(shown_people).enumerate() {
                    section = section.child(self.person_row(index, person, directory));
                }
            }
            if faces || people.len() > shown_people {
                section = section.child(
                    Button::new("channel-details-see-all-people")
                        .ghost()
                        .label(tr("conversation.details.see_all"))
                        .tooltip(tr(if is_chat {
                            "conversation.details.see_all_people"
                        } else {
                            "conversation.details.see_all_channel_people"
                        }))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.details_people_expanded = true;
                            cx.notify();
                        })),
                );
            }
            body = body.child(section);
        }
        let about_channel = !is_chat && !expanded;
        if about_channel {
            body = body.children(self.channel_description_section(&channel_id, cx));
        }
        if !items.is_empty() {
            let mut section = v_flex()
                .w_full()
                .gap(px(4.))
                .debug_selector(|| CHANNEL_DETAILS_PINNED_TAG.into());
            if !expanded {
                section = section.child(section_title(tr("conversation.details.pinned")));
            }
            for item in items.iter().take(shown) {
                section = section.child(self.pinned_post_row(&channel_id, item, directory, cx));
            }
            if has_more {
                section = section.child(
                    Button::new("channel-details-see-all-pins")
                        .ghost()
                        .label(tr("conversation.details.see_all"))
                        .tooltip(tr("conversation.details.see_all_pinned"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pinned_posts_expanded = true;
                            cx.notify();
                        })),
                );
            }
            body = body.child(section);
        }
        if about_channel {
            body = body
                .child(self.channel_options_section(&channel_id, cx))
                .children(self.channel_updates_section(&channel_id, cx));
        }
        let (shared_rows, more_shared) = shared_file_rows(self.initial_shared_items(cx));
        if !expanded && !shared_rows.is_empty() {
            let mut section = v_flex()
                .w_full()
                .gap(px(4.))
                .debug_selector(|| CHANNEL_DETAILS_SHARED_TAG.into())
                .child(section_title(tr("conversation.tab.shared")));
            for row in &shared_rows {
                section = section.child(self.shared_file_row(&channel_id, row, cx));
            }
            if more_shared {
                section = section.child(
                    Button::new("channel-details-see-all-shared")
                        .ghost()
                        .label(tr("conversation.details.see_all"))
                        .tooltip(tr("conversation.details.see_all_shared"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.select_pane(ChannelPane::Shared, cx);
                        })),
                );
            }
            body = body.child(section);
        }
        if !wanted_people.is_empty() {
            let app = self.app.clone();
            cx.defer(move |cx| {
                app.update(cx, |state, cx| {
                    state.request_avatars(wanted_people.clone(), cx);
                    state.request_presence(wanted_people, cx);
                });
            });
        }
        let overlays = self.header_width(window, cx) < PANE_WIDTH + MIN_TIMELINE_WIDTH;
        let header = if expanded {
            h_flex()
                .gap(px(8.))
                .child(
                    Button::new("channel-details-back")
                        .icon(IconName::ChevronLeft)
                        .ghost()
                        .size(px(BUTTON_SIZE))
                        .rounded(px(8.))
                        .tooltip(tr("conversation.details.back"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pinned_posts_expanded = false;
                            cx.notify();
                        })),
                )
                .child(header_title(tr("conversation.details.pinned")))
        } else {
            h_flex().child(header_title(title))
        };
        Some(
            h_flex()
                .h_full()
                .flex_none()
                .when(overlays, |pane| {
                    pane.absolute()
                        .top_0()
                        .right_0()
                        .bottom_0()
                        .max_w_full()
                        .occlude()
                })
                .child(div().w(px(1.)).h_full().flex_none().bg(theme::border()))
                .child(
                    v_flex()
                        .debug_selector(|| CHANNEL_DETAILS_TAG.into())
                        .w(px(PANE_WIDTH))
                        .h_full()
                        .bg(theme::surface())
                        .child(
                            h_flex()
                                .h(px(HEADER_HEIGHT))
                                .flex_none()
                                .px(px(PANE_PADDING))
                                .items_center()
                                .justify_between()
                                .child(header.flex_1().min_w_0().items_center())
                                .child(
                                    Button::new("channel-details-close")
                                        .icon(IconName::X)
                                        .ghost()
                                        .size(px(BUTTON_SIZE))
                                        .rounded(px(8.))
                                        .tooltip(close_label)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.channel_details_open = false;
                                            this.pinned_posts_expanded = false;
                                            this.details_people_expanded = false;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(with_top_edge(
                            div()
                                .id("channel-details-body")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scrollbar()
                                .track_scroll(&self.channel_details_scroll)
                                .child(body),
                            &self.channel_details_scroll,
                            CHANNEL_DETAILS_SCROLL_DIVIDER,
                        )),
                )
                .into_any_element(),
        )
    }

    fn pinned_post_row(
        &self,
        channel_id: &str,
        item: &PinnedPostItem,
        directory: &crate::data::Directory,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (channel_id, message_id) = (channel_id.to_owned(), item.message_id.clone());
        let author_name = item.byline.split(',').next().unwrap_or_default().to_owned();
        h_flex()
            .id(SharedString::from(format!(
                "pinned-post-{}",
                item.message_id
            )))
            .w_full()
            .p(px(8.))
            .gap(px(10.))
            .items_start()
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|row| row.bg(theme::row_hover()))
            .child(person_avatar(
                directory,
                item.author_id.as_deref(),
                &author_name,
                ITEM_AVATAR,
            ))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::text_label())
                            .text_color(theme::text())
                            .child(emoji_text(item.title.clone())),
                    )
                    .when(!item.byline.is_empty(), |column| {
                        column.child(
                            div()
                                .truncate()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted())
                                .child(item.byline.clone()),
                        )
                    }),
            )
            .button_named(joined([item.title.clone(), item.byline.clone()]))
            .on_press(cx.listener(move |this, _, _, cx| {
                this.jump_to_message(&channel_id, &message_id, cx);
            }))
            .into_any_element()
    }
}

impl ConversationView {
    fn person_row(
        &self,
        index: usize,
        person: &MemberRow,
        directory: &crate::data::Directory,
    ) -> AnyElement {
        let user_id = person.user_id.clone();
        let avatar = person_avatar(directory, user_id.as_deref(), &person.name, ITEM_AVATAR);
        let (avatar, status) = match user_id.as_deref() {
            Some(id) => {
                let presence = directory.presence_of(id);
                let badge = directory.mask_offline_badge(id, presence);
                (
                    with_presence(avatar, badge, ITEM_AVATAR, theme::surface()).into_any_element(),
                    directory.status_label(id, presence).to_owned(),
                )
            }
            None => (avatar, String::new()),
        };
        let subline = if person.is_self {
            tr("common.you")
        } else {
            status
        };
        let opens_chat = user_id.filter(|_| !person.is_self);
        h_flex()
            .id(("channel-details-person", index))
            .w_full()
            .p(px(8.))
            .gap(px(10.))
            .items_center()
            .rounded(px(8.))
            .child(
                opens_profile(
                    div()
                        .id(("channel-details-person-avatar", index))
                        .flex_none(),
                    person.user_id.as_deref(),
                )
                .child(avatar),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::text_label())
                            .text_color(theme::text())
                            .child(person.name.clone()),
                    )
                    .when(!subline.is_empty(), |column| {
                        column.child(
                            div()
                                .truncate()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted())
                                .child(subline),
                        )
                    }),
            )
            // A click on someone else opens your chat with them; the avatar opens the profile card.
            .when_some(opens_chat, |row, user_id| {
                let app = self.app.clone();
                row.cursor_pointer()
                    .hover(|row| row.bg(theme::row_hover()))
                    .on_click(move |_, _, cx| {
                        app.update(cx, |state, cx| state.open_chat_with(&user_id, cx));
                    })
            })
            .into_any_element()
    }

    fn shared_file_row(
        &self,
        channel_id: &str,
        row: &SharedFileRow,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (channel_id, message_id) = (channel_id.to_owned(), row.message_id.clone());
        let generation = self.initial_shared_generation();
        h_flex()
            .id(SharedString::from(format!(
                "shared-file-{}-{}",
                row.message_id, row.name
            )))
            .w_full()
            .p(px(8.))
            .gap(px(10.))
            .items_start()
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|item| item.bg(theme::row_hover()))
            .child(file_badge(row.kind, ITEM_AVATAR))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::text_label())
                            .text_color(theme::text())
                            .child(row.name.clone()),
                    )
                    .when(!row.byline.is_empty(), |column| {
                        column.child(
                            div()
                                .truncate()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted())
                                .child(row.byline.clone()),
                        )
                    }),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.channel_details_open
                    && this.initial_message_cache_current(cx)
                    && this.initial_shared_generation() == generation
                    && this.details_conversation_id().as_deref() == Some(channel_id.as_str())
                {
                    this.jump_to_message(&channel_id, &message_id, cx);
                }
            }))
            .into_any_element()
    }
}

fn people_title(rows: &[MemberRow], one_on_one: bool) -> String {
    let agents = match one_on_one {
        true => 0,
        false => rows.iter().filter(|row| row.is_agent).count(),
    };
    let people = format!(
        "{} ({})",
        tr("conversation.details.people"),
        rows.len() - agents
    );
    if agents == 0 {
        return people;
    }
    let agents = tr_with("members.agents_count", &[("count", &agents.to_string())]);
    format!("{people}, {agents}")
}

fn shown_people_count(total: usize, expanded: bool) -> usize {
    if expanded {
        total
    } else {
        total.min(COLLAPSED_PEOPLE_COUNT)
    }
}

pub(super) fn section_title(text: String) -> Div {
    div()
        .py(px(8.))
        .text_size(theme::text_body())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text())
        .child(text)
}

fn header_title(text: String) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .text_size(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text())
        .child(text)
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use store::MessageRecord;

    use teams_core::{FileCard, FileKind};

    use super::{MemberRow, people_title, pinned_post_item, shared_file_rows, shown_pin_count};
    use crate::channel_files::{SharedContent, SharedItem};

    fn record(subject: Option<&str>) -> MessageRecord {
        MessageRecord {
            conversation_id: "19:channel".into(),
            message_id: "1".into(),
            sender_id: Some("user-ada".into()),
            sender_name: Some("Ada Lovelace".into()),
            created_at: Utc.with_ymd_and_hms(2024, 3, 4, 9, 30, 0).unwrap(),
            body_html: "<p>Release notes are up</p>".into(),
            subject: subject.map(str::to_owned),
            attachments_json: "[]".into(),
            reactions_json: "[]".into(),
            mentions_json: "[]".into(),
            links_json: "[]".into(),
            ..MessageRecord::default()
        }
    }

    #[test]
    fn the_item_prefers_the_subject_and_names_author_and_date() {
        let item = pinned_post_item("1", Some(&record(Some("Release 4.2"))));
        assert_eq!(item.title, "Release 4.2");
        assert!(item.byline.starts_with("Ada Lovelace, "), "{}", item.byline);
        assert_eq!(item.author_id.as_deref(), Some("user-ada"));
        let plain = pinned_post_item("1", Some(&record(None)));
        assert_eq!(plain.title, "Release notes are up");
    }

    #[test]
    fn an_uncached_post_keeps_its_place_with_a_fallback() {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let item = pinned_post_item("9", None);
        assert_eq!(item.message_id, "9");
        assert_eq!(item.title, "Pinned post");
        assert!(item.byline.is_empty());
    }

    #[test]
    fn agents_are_counted_apart_from_people() {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let row = |is_agent| MemberRow {
            user_id: None,
            name: "Ada".into(),
            is_self: false,
            is_agent,
            removable: false,
        };
        let rows = [row(false), row(true), row(false)];
        assert_eq!(people_title(&rows, false), "People (2), Agents (1)");
        assert_eq!(people_title(&rows, true), "People (3)");
        assert_eq!(people_title(&rows[..1], false), "People (1)");
    }

    #[test]
    fn seven_people_show_until_see_all() {
        assert_eq!(super::shown_people_count(3, false), 3);
        assert_eq!(super::shown_people_count(12, false), 7);
        assert_eq!(super::shown_people_count(12, true), 12);
    }

    #[test]
    fn three_pins_show_until_see_all() {
        assert_eq!(shown_pin_count(5, false), 3);
        assert_eq!(shown_pin_count(2, false), 2);
        assert_eq!(shown_pin_count(5, true), 5);
    }

    fn shared(content: SharedContent, message_id: &str) -> SharedItem {
        SharedItem {
            content,
            author: "Ada Lovelace".into(),
            post_label: String::new(),
            message_id: message_id.into(),
            created_at: Utc.with_ymd_and_hms(2024, 3, 4, 9, 30, 0).unwrap(),
        }
    }

    fn file(name: &str) -> SharedContent {
        SharedContent::File(FileCard {
            name: name.into(),
            kind: FileKind::from_name(name),
            content_type: None,
            size: None,
            open_url: format!("https://example.invalid/{name}"),
        })
    }

    #[test]
    fn shared_section_lists_the_newest_files_and_skips_links() {
        let items = vec![
            shared(SharedContent::Link("https://example.invalid".into()), "1"),
            shared(file("plan.docx"), "2"),
            shared(file("budget.xlsx"), "3"),
        ];
        let (rows, more) = shared_file_rows(&items);
        let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["plan.docx", "budget.xlsx"]);
        assert!(!more);
        assert_eq!(rows[0].message_id, "2");
        assert!(
            rows[0].byline.starts_with("Ada Lovelace, "),
            "{}",
            rows[0].byline
        );
    }

    #[test]
    fn shared_section_offers_see_all_after_three_files() {
        let items: Vec<SharedItem> = (0..4)
            .map(|index| shared(file(&format!("file-{index}.pdf")), &index.to_string()))
            .collect();
        let (rows, more) = shared_file_rows(&items);
        assert_eq!(rows.len(), 3);
        assert!(more);
    }
}
