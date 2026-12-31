//! The files of the open chat or channel in the find pane.

use std::ops::Range;

use app_base::format::Zone;
use app_ui_kit::search_filters::file_kind_name;
use app_ui_kit::spoken::{SpokenControl as _, joined};
use chrono::{DateTime, NaiveDate, Utc};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use store::Store;
use teams_core::substrate_search::{FileFilter, FileKind, QueryRequest, QueryScope, SearchFile};

use super::{FindPanel, FindPost, Status, chip_button, spoken_time, today_and_offset};
use crate::app_state::Selection;
use crate::channel_files::{
    INITIAL_SHARED_CACHE_LIMIT, SharedContent, SharedItem, shared_cache_window, shared_items,
};
use crate::documents::open_file;
use crate::find_in_chat::{Sender, month_label};
use crate::i18n::tr;
use crate::views::file_badge::file_badge;
use crate::{format, runtime, theme};

const BADGE_SIZE: f32 = 32.;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum FindTab {
    #[default]
    Messages,
    Files,
}

impl FindTab {
    fn label(self) -> String {
        tr(match self {
            FindTab::Messages => "search_page.messages",
            FindTab::Files => "switcher.group_files",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FindFile {
    pub name: String,
    author: Option<String>,
    changed_at: Option<DateTime<Utc>>,
    url: String,
}

#[derive(Default)]
pub(super) struct FileSearch {
    pub kind: Option<FileKind>,
    pub shown: Vec<FindFile>,
    waiting: usize,
    failed: bool,
}

impl FileSearch {
    pub fn clear(&mut self) {
        *self = FileSearch {
            kind: self.kind,
            ..Default::default()
        };
    }

    /// The files of the cache and those of Teams arrive in either order.
    fn add(&mut self, found: Option<Vec<FindFile>>) {
        self.waiting -= 1;
        self.failed |= found.is_none();
        for file in found.unwrap_or_default() {
            let known = |shown: &FindFile| address(&shown.url) == address(&file.url);
            if !self.shown.iter().any(known) {
                self.shown.push(file);
            }
        }
        self.shown
            .sort_by_key(|file| std::cmp::Reverse(file.changed_at));
    }

    fn status(&self) -> Status {
        match self.waiting {
            0 if self.failed && self.shown.is_empty() => Status::Failed,
            0 => Status::Ready,
            _ => Status::Loading,
        }
    }
}

/// The same file has other parameters in its link when it was shared twice.
fn address(url: &str) -> String {
    let end = url.find(['?', '#']).unwrap_or(url.len());
    url[..end].to_lowercase()
}

struct Wanted {
    name: String,
    from: Option<Sender>,
    sent: Option<Range<DateTime<Utc>>>,
    kind: Option<FileKind>,
}

impl Wanted {
    fn admits(&self, item: &SharedItem) -> bool {
        let name = item.name();
        let extension = name.rsplit('.').next().unwrap_or_default().to_lowercase();
        let by = |sender: &Sender| sender.name == item.author;
        store::folded_name(name).contains(&self.name)
            && self.from.as_ref().is_none_or(by)
            && (self.sent.as_ref()).is_none_or(|sent| sent.contains(&item.created_at))
            && (self.kind).is_none_or(|kind| kind.extensions().contains(&extension.as_str()))
    }
}

fn cached_files(
    store: &Store,
    conversation_id: &str,
    post: Option<&FindPost>,
    wanted: &Wanted,
) -> Option<Vec<FindFile>> {
    let items = match post {
        Some(post) => shared_items(&store.thread_messages(conversation_id, &post.root_id).ok()?),
        None => {
            shared_cache_window(store, conversation_id, INITIAL_SHARED_CACHE_LIMIT)
                .ok()?
                .items
        }
    };
    let files = items.into_iter().filter(|item| wanted.admits(item));
    Some(files.filter_map(from_message).collect())
}

fn from_message(item: SharedItem) -> Option<FindFile> {
    let SharedContent::File(card) = item.content else {
        return None;
    };
    (!card.open_url.is_empty()).then(|| FindFile {
        name: card.name,
        author: Some(item.author).filter(|author| !author.is_empty()),
        changed_at: Some(item.created_at),
        url: card.open_url,
    })
}

fn from_teams(file: SearchFile) -> Option<FindFile> {
    Some(FindFile {
        name: file.name,
        author: file.author,
        changed_at: file.modified_at.or(file.shared_at),
        url: file.url?,
    })
}

impl FindPanel {
    pub(super) fn show_tab(&mut self, tab: FindTab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.schedule_search(cx);
        cx.notify();
    }

    pub(super) fn search_files(&mut self, cx: &mut Context<Self>) {
        let (today, _) = today_and_offset();
        let state = self.app.read(cx);
        let (store, engine) = (state.store.clone(), state.engine.clone());
        let wanted = Wanted {
            name: store::folded_name(&self.query),
            from: self.filters.from.clone(),
            sent: self.filters.date.map(|range| range.times(today)),
            kind: self.files.kind,
        };
        let conversation_id = self.selection.conversation_id().to_owned();
        let post = self.post.clone();
        let place = match &self.selection {
            Selection::Chat(thread_id) => FileFilter::InChat {
                thread_id: thread_id.clone(),
            },
            Selection::Channel(thread_id) => FileFilter::InChannel {
                thread_id: thread_id.clone(),
                team_id: state.channel_team_id(thread_id).unwrap_or_default(),
            },
        };
        let cached = cx.background_spawn(async move {
            cached_files(&store, &conversation_id, post.as_ref(), &wanted)
        });
        self.files.waiting = 1;
        self.status = Status::Loading;
        self.add_files_of(cached, cx);
        // Teams' answer does not tell the post a file is from.
        let Some(engine) = engine.filter(|_| self.post.is_none()) else {
            return;
        };
        self.files.waiting = 2;
        let author = (self.filters.from.as_ref()).map(|sender| FileFilter::Author {
            name: sender.name.clone(),
        });
        let date = self.filters.date.map(|range| range.file_filter(today));
        let kind = self.files.kind.map(FileFilter::Kind);
        let filters = [Some(place), author, kind, date].into_iter().flatten();
        let request =
            QueryRequest::new(self.query.clone(), QueryScope::Files).find_files(filters.collect());
        let session = self.search_session.clone();
        let answer = runtime::spawn(async move { engine.server_query(&session, &request).await });
        let found = async move {
            let results = answer.await.ok()?.ok()?;
            let files = results.files.items.into_iter();
            Some(files.filter_map(from_teams).collect())
        };
        self.add_files_of(found, cx);
    }

    fn add_files_of(
        &self,
        found: impl Future<Output = Option<Vec<FindFile>>> + 'static,
        cx: &mut Context<Self>,
    ) {
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let found = found.await;
            this.update(cx, |panel, cx| {
                if panel.generation == generation {
                    panel.files.add(found);
                    panel.status = panel.files.status();
                    panel.say_outcome(cx);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn tab_chip(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let (panel, shown) = (cx.weak_entity(), self.tab);
        chip_button("find-tab", shown.label(), None).dropdown_menu(move |menu, _, _| {
            let tabs = [FindTab::Messages, FindTab::Files].into_iter();
            tabs.fold(menu, |menu, tab| {
                let panel = panel.clone();
                menu.item(
                    PopupMenuItem::new(tab.label())
                        .checked(tab == shown)
                        .on_click(move |_, _, cx| {
                            panel.update(cx, |panel, cx| panel.show_tab(tab, cx)).ok();
                        }),
                )
            })
        })
    }

    pub(super) fn kind_chip(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let (panel, chosen) = (cx.weak_entity(), self.files.kind);
        let chip = chip_button(
            "find-file-type",
            tr("search_page.file_type"),
            chosen.map(file_kind_name),
        );
        chip.dropdown_menu(move |menu, _, _| {
            FileKind::ALL.into_iter().fold(menu, |menu, kind| {
                let (panel, checked) = (panel.clone(), chosen == Some(kind));
                menu.item(
                    PopupMenuItem::new(file_kind_name(kind))
                        .checked(checked)
                        .on_click(move |_, _, cx| {
                            panel
                                .update(cx, |panel, cx| {
                                    panel.files.kind = (!checked).then_some(kind);
                                    panel.schedule_search(cx);
                                    cx.notify();
                                })
                                .ok();
                        }),
                )
            })
        })
    }

    /// The rows with the month each one starts.
    pub(super) fn file_rows(&self) -> Vec<AnyElement> {
        let (today, zone) = today_and_offset();
        let mut month = None;
        let mut rows = Vec::new();
        for file in &self.files.shown {
            let label = (file.changed_at).map(|at| month_label(zone.at(at).date_naive(), today));
            if label != month {
                rows.extend(label.clone().map(super::month_heading));
                month = label;
            }
            rows.push(file_row(file, today, zone).into_any_element());
        }
        rows
    }
}

fn file_row(file: &FindFile, today: NaiveDate, zone: Zone) -> impl IntoElement {
    let (url, name) = (file.url.clone(), file.name.clone());
    let date = (file.changed_at).map(|at| format::list_time_label(at, today, zone));
    let spoken = [
        name.clone(),
        file.author.clone().unwrap_or_default(),
        (file.changed_at)
            .map(|at| spoken_time(at, today, zone))
            .unwrap_or_default(),
    ];
    h_flex()
        .id(format!("find-file-{}", address(&url)))
        .button_named(joined(spoken))
        .debug_selector(|| format!("find-file/{name}"))
        .mx(px(8.))
        .p(px(8.))
        .gap(px(10.))
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|row| row.bg(theme::row_hover()))
        .child(file_badge(
            teams_core::FileKind::from_name(&file.name),
            BADGE_SIZE,
        ))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_size(theme::text_label())
                        .text_color(theme::text())
                        .child(file.name.clone()),
                )
                .child(
                    h_flex()
                        .gap(px(8.))
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(file.author.clone().unwrap_or_default()),
                        )
                        .children(date.map(|date| div().flex_none().child(date))),
                ),
        )
        .on_press(move |_, _, cx| open_file(&url, &name, cx))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};
    use store::{MessageRecord, Store};
    use teams_core::substrate_search::{FileKind, SearchFile};

    use super::{FindTab, from_teams};
    use crate::app_state::{AppState, Selection};
    use crate::views::find_panel::{FindPanel, FindPost, Status};

    const CHANNEL: &str = "19:reviews@thread.tacv2";
    const FOLDER: &str = "https://contoso.sharepoint.com/sites/Dev/";

    fn message(id: &str, root: Option<&str>, file: &str, days: i64) -> MessageRecord {
        let attachments = serde_json::json!([
            {"content_type": "reference", "id": id, "name": file, "url": format!("{FOLDER}{file}")}
        ]);
        MessageRecord {
            conversation_id: CHANNEL.into(),
            message_id: id.into(),
            reply_to_id: root.map(str::to_owned),
            sender_name: Some("Lea Schneider".into()),
            created_at: chrono::Utc::now() - chrono::Duration::days(days),
            attachments_json: attachments.to_string(),
            ..Default::default()
        }
    }

    #[gpui_kit::test]
    fn the_files_tab_finds_the_files_of_the_channel_or_the_post(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        for (post, expected) in [
            (None, vec!["Budget.xlsx", "budget notes.docx"]),
            (Some("root"), vec!["budget notes.docx"]),
        ] {
            let store = Arc::new(Store::open_in_memory().unwrap());
            crate::views::attachment_tray::add_channel(&store, CHANNEL);
            let messages = [
                message("root", None, "Plan.pdf", 9),
                message("reply", Some("root"), "budget notes.docx", 8),
                message("other", None, "Budget.xlsx", 1),
            ];
            store.upsert_messages(&messages).unwrap();
            let post = post.map(|root: &str| FindPost {
                root_id: root.into(),
                is_thread: false,
            });
            let panel = cx.update(|cx| {
                let app = cx.new(|_| AppState::new(store, Default::default()));
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    let selection = Selection::Channel(CHANNEL.into());
                    cx.new(|cx| FindPanel::new(app, selection, post, window, cx))
                })
                .unwrap()
                .1
            });
            let mut search = |query: &str, kind: Option<FileKind>| {
                panel.update(cx, |panel, cx| {
                    panel.query = query.into();
                    panel.tab = FindTab::Files;
                    panel.files.kind = kind;
                    panel.run_search(cx);
                });
                cx.run_until_parked();
                panel.read_with(cx, |panel, _| {
                    let names = panel.files.shown.iter().map(|file| file.name.clone());
                    (panel.status, names.collect::<Vec<_>>())
                })
            };
            assert_eq!(search("", None), (Status::Idle, vec![]));
            let found = (
                Status::Ready,
                expected.iter().map(|name| name.to_string()).collect(),
            );
            assert_eq!(search("BUDGET", None), found);
            let word = vec!["budget notes.docx".to_owned()];
            assert_eq!(search("", Some(FileKind::Word)), (Status::Ready, word));
        }
    }

    #[test]
    fn a_file_teams_finds_too_is_listed_once() {
        let mut search = super::FileSearch {
            waiting: 3,
            ..Default::default()
        };
        let file = |url: &str| {
            from_teams(SearchFile {
                name: "Budget.xlsx".into(),
                url: Some(url.into()),
                ..Default::default()
            })
        };
        search.add(file("https://contoso.sharepoint.com/Budget.xlsx?web=1").map(|file| vec![file]));
        search.add(None);
        assert_eq!(search.status(), Status::Loading);
        search.add(file("https://contoso.sharepoint.com/budget.xlsx").map(|file| vec![file]));
        assert_eq!(search.shown.len(), 1);
        assert_eq!(search.status(), Status::Ready);
    }
}
