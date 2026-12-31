//! The Images tab of the search: found pictures as cards, newest first.

use std::collections::{HashMap, HashSet};

use app_base::format::Zone;
use chrono::{DateTime, NaiveDate, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use teams_core::substrate_search::{SearchFile, SearchMessage, SearchPicture};
use teams_core::{ImageRef, sharepoint_thumbnail_url};

use super::avatar::person_avatar;
use super::search_page::SearchPageView;
use super::switcher::SwitcherEvent;
use super::switcher_server::user_id_of;
use super::widgets::icon;
use crate::app_state::{AppState, MessageJump, Selection};
use crate::format;
use crate::i18n::tr;
use crate::theme;
use app_ui_kit::image_memory::preview;
use app_ui_kit::spoken::{SpokenControl as _, joined};
use state::image_view_gallery::{GalleryItem, ViewerRequest};

pub const IMAGE_CARD_TAG: &str = "search-image-card";
pub const CARD_WIDTH: f32 = 236.;
pub const CARD_GAP: f32 = 15.;
const PICTURE_HEIGHT: f32 = CARD_WIDTH * 5. / 9.;
const AVATAR_SIZE: f32 = 20.;

#[derive(Clone, Debug, PartialEq)]
pub struct FoundPicture {
    pub image: ImageRef,
    pub author_id: Option<String>,
    pub author: String,
    pub sent_at: Option<DateTime<Utc>>,
    /// The chat or channel it was sent in.
    pub place: String,
    /// The message, or the name of the file.
    pub text: String,
    pub jump: Option<MessageJump>,
    /// Where a file opens in the browser.
    pub open_url: Option<String>,
}

fn image(url: String) -> ImageRef {
    ImageRef {
        id: url.clone(),
        url,
        width: None,
        height: None,
        alt: None,
    }
}

/// Teams finds a sent file twice, in its message and as a file: the message says more.
pub fn found_pictures(
    messages: &[SearchMessage],
    files: &[SearchFile],
    conversations: &HashMap<String, (String, Selection)>,
) -> Vec<FoundPicture> {
    let of_messages = messages.iter().flat_map(|message| {
        let known = conversations.get(&message.conversation_id);
        message.pictures.iter().filter_map(move |picture| {
            let (url, open_url) = match picture {
                SearchPicture::Inline { url } => (url.clone(), None),
                SearchPicture::File { url, .. } => {
                    (sharepoint_thumbnail_url(url)?, Some(url.clone()))
                }
            };
            let text = message.preview.split_whitespace().collect::<Vec<_>>();
            Some(FoundPicture {
                image: image(url),
                author_id: message.sender_mri.as_deref().map(user_id_of),
                author: message
                    .sender_name
                    .clone()
                    .unwrap_or_else(|| tr("switcher.unknown_sender")),
                sent_at: message.sent_at,
                place: known.map_or_else(String::new, |(title, _)| title.clone()),
                text: match picture {
                    SearchPicture::File { name, .. } if text.is_empty() => name.clone(),
                    _ => text.join(" "),
                },
                jump: known.map(|(_, selection)| MessageJump {
                    selection: selection.clone(),
                    message_id: message.message_id.clone(),
                    root_message_id: message.root_message_id.clone(),
                }),
                open_url,
            })
        })
    });
    let of_files = files.iter().filter_map(|file| {
        let url = file.url.clone()?;
        Some(FoundPicture {
            image: image(sharepoint_thumbnail_url(&url)?),
            author_id: None,
            author: file.author.clone().unwrap_or_default(),
            sent_at: file.shared_at.or(file.modified_at),
            place: String::new(),
            text: file.name.clone(),
            jump: None,
            open_url: Some(url),
        })
    });
    let mut seen = HashSet::new();
    let mut found: Vec<FoundPicture> = of_messages
        .chain(of_files)
        .filter(|picture| seen.insert(picture.image.url.clone()))
        .collect();
    found.sort_by_key(|picture| std::cmp::Reverse(picture.sent_at));
    found
}

fn open_viewer(app: &Entity<AppState>, picture: &FoundPicture, window: &mut Window, cx: &mut App) {
    let jump = picture.jump.as_ref();
    let request = ViewerRequest {
        conversation_id: jump.map_or_else(String::new, |jump| {
            jump.selection.conversation_id().to_owned()
        }),
        conversation_title: picture.place.clone(),
        items: vec![GalleryItem {
            message_key: jump.map_or_else(String::new, |jump| jump.message_id.clone()),
            image: picture.image.clone(),
            sender_id: picture.author_id.clone(),
            author: picture.author.clone(),
            time: picture
                .sent_at
                .map(|time| format::post_time_label(time, today(), Zone::Local))
                .unwrap_or_default(),
            caption: picture.text.clone(),
        }],
        index: 0,
        file: None,
    };
    let window_id = window.window_handle().window_id();
    app.update(cx, |state, cx| {
        state.request_image_viewer(window_id, request, cx)
    });
}

fn today() -> NaiveDate {
    chrono::Local::now().date_naive()
}

pub fn picture_card(
    picture: &FoundPicture,
    app: &Entity<AppState>,
    cx: &Context<SearchPageView>,
) -> AnyElement {
    let directory = &app.read(cx).directory;
    let frame = div()
        .w_full()
        .h(px(PICTURE_HEIGHT))
        .flex()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .bg(theme::background());
    let frame = match directory.image(&picture.image.url) {
        Some(entry) => frame.child(
            img(preview(entry.path.clone()))
                .size_full()
                .object_fit(ObjectFit::Cover),
        ),
        None => frame.child(icon(IconName::Image, 24., theme::text_muted())),
    };
    let line = |text: &str| {
        div()
            .w_full()
            .truncate()
            .text_size(theme::text_small())
            .child(text.to_owned())
    };
    let date = picture
        .sent_at
        .map(|time| format::list_time_label(time, today(), Zone::Local));
    let (view, open_app, opened) = (cx.weak_entity(), app.clone(), picture.clone());
    let (jump, open_url) = (picture.jump.clone(), picture.open_url.clone());
    v_flex()
        .id(ElementId::Name(
            format!("search-image-{}", picture.image.url).into(),
        ))
        .debug_selector(|| IMAGE_CARD_TAG.into())
        .w(px(CARD_WIDTH))
        .flex_none()
        .rounded(px(8.))
        .overflow_hidden()
        .bg(theme::surface_raised())
        .cursor_pointer()
        .hover(|card| card.bg(theme::popup_hover()))
        .button_named(joined([
            tr("state.notify.image"),
            picture.author.clone(),
            date.clone().unwrap_or_default(),
            picture.place.clone(),
            picture.text.clone(),
        ]))
        .on_press(move |_, window, cx| open_viewer(&open_app, &opened, window, cx))
        .child(frame)
        .child(
            v_flex()
                .w_full()
                .p(px(8.))
                .gap(px(2.))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(6.))
                        .items_center()
                        .child(person_avatar(
                            directory,
                            picture.author_id.as_deref(),
                            &picture.author,
                            AVATAR_SIZE,
                        ))
                        .child(line(&picture.author).flex_1().text_color(theme::text()))
                        .children(date.map(|date| {
                            div()
                                .flex_none()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted())
                                .child(date)
                        })),
                )
                .child(line(&picture.place).text_color(theme::text_muted()))
                .child(line(&picture.text).text_color(theme::text())),
        )
        .context_menu(move |mut menu, _, _| {
            if let Some(jump) = jump.clone() {
                let view = view.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr("search_page.go_to_message")).on_click(
                        move |_, _, cx| {
                            view.update(cx, |_, cx| {
                                cx.emit(SwitcherEvent::PickMessage(jump.clone()))
                            })
                            .ok();
                        },
                    ),
                );
            }
            if let Some(url) = open_url.clone() {
                menu = menu.item(
                    PopupMenuItem::new(tr("common.open_in_browser"))
                        .on_click(move |_, _, cx| app_base::open_link::open_url(cx, &url)),
                );
            }
            menu
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use chrono::{TimeZone as _, Utc};
    use teams_core::substrate_search::{SearchFile, SearchMessage, SearchPicture};

    use super::found_pictures;
    use crate::app_state::Selection;

    #[test]
    fn pictures_of_messages_and_files_are_listed_once_newest_first() {
        let at = |hour| Utc.with_ymd_and_hms(2026, 12, 1, hour, 0, 0).single();
        let logo = "https://contoso.sharepoint.com/logo.png";
        let messages = [SearchMessage {
            conversation_id: "group".into(),
            message_id: "1".into(),
            sent_at: at(9),
            pictures: vec![
                SearchPicture::Inline {
                    url: "https://x.example/pasted".into(),
                },
                SearchPicture::File {
                    name: "logo.png".into(),
                    url: logo.into(),
                },
            ],
            ..Default::default()
        }];
        let file = |url: &str, hour| SearchFile {
            name: "a.png".into(),
            url: Some(url.into()),
            shared_at: at(hour),
            ..Default::default()
        };
        let files = [
            file(logo, 12),
            file("https://contoso.sharepoint.com/new.png", 11),
            file("https://elsewhere.example/a.png", 10),
        ];
        let place = ("Design".to_owned(), Selection::Chat("group".into()));
        let known = HashMap::from([("group".to_owned(), place)]);
        let found = found_pictures(&messages, &files, &known);
        let texts: Vec<&str> = found.iter().map(|picture| picture.text.as_str()).collect();
        assert_eq!(texts, ["a.png", "", "logo.png"]);
        assert!(found[0].jump.is_none());
        assert_eq!(found[1].place, "Design");
        assert_eq!(found[2].open_url.as_deref(), Some(logo));
        assert!(found[2].image.url.contains("/thumbnails/"));
    }
}
