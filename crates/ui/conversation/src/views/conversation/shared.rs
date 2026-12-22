use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use store::ChannelTabRecord;
use teams_core::{DriveEntry, DriveFolder};

use super::ConversationView;
use crate::app_state::Selection;
use crate::channel_files::{
    Crumb, DownloadSource, LibraryPath, MessageFilter, SharedContent, SharedItem, file_card,
    library_file, shared_items, sorted_entries,
};
use crate::downloads::DownloadKey;
use crate::i18n::{tr, tr_with};
use crate::notice::short_error;
use crate::runtime;
use crate::views::attachment_tray::{display_name, read_attachment};
use crate::views::channel_tabs::{
    ChannelPane, TabAction, TabBarActions, fallback_tab_link, header_title_width, render_tab_bar,
    tab_action,
};
use crate::views::shared_tab::{
    LibraryView, Listing, MessagesView, SharedCommand, SharedRun, SharedScope, render_library,
    render_messages,
};

const LIBRARY_KEY: &str = "library";
const NEW_FOLDER_PLACEHOLDER: &str = "conversation.shared.folder_name";
const ITEM_SCAN_LIMIT: usize = 5000;

pub(super) struct SharedState {
    scope: SharedScope,
    filter: MessageFilter,
    path: Option<LibraryPath>,
    listing: Listing,
    selected: BTreeSet<usize>,
    generation: u64,
    new_folder_open: bool,
    uploads_by_folder: BTreeMap<(String, String), usize>,
    color_entry: Option<(usize, DriveEntry)>,
    color_running: bool,
    pub(super) items: Vec<SharedItem>,
    listed_at: Option<Instant>,
}

impl Default for SharedState {
    fn default() -> Self {
        SharedState {
            scope: SharedScope::Library,
            filter: MessageFilter::All,
            path: None,
            listing: Listing::Loading,
            selected: BTreeSet::new(),
            generation: 0,
            new_folder_open: false,
            uploads_by_folder: BTreeMap::new(),
            color_entry: None,
            color_running: false,
            items: Vec::new(),
            listed_at: None,
        }
    }
}

impl SharedState {
    // Submitted color writes and detached uploads outlive channel navigation.
    fn reset_for_channel(&mut self) {
        *self = Self {
            generation: self.generation + 1,
            uploads_by_folder: std::mem::take(&mut self.uploads_by_folder),
            color_running: self.color_running,
            ..Self::default()
        };
    }

    fn uploads_running(&self) -> usize {
        self.uploads_by_folder.values().sum()
    }

    fn begin_upload(&mut self, folder: &DriveFolder) {
        let key = (folder.drive_id.clone(), folder.item_id.clone());
        *self.uploads_by_folder.entry(key).or_default() += 1;
    }

    // True when the last upload for this folder has finished.
    fn finish_upload(&mut self, folder: &DriveFolder) -> bool {
        let key = (folder.drive_id.clone(), folder.item_id.clone());
        if let Some(count) = self.uploads_by_folder.get_mut(&key) {
            *count -= 1;
            if *count > 0 {
                return false;
            }
            self.uploads_by_folder.remove(&key);
        }
        true
    }

    fn begin_listing_reload(&mut self) -> u64 {
        self.generation += 1;
        self.color_entry = None;
        self.selected.clear();
        self.listing = Listing::Loading;
        self.generation
    }

    fn select_file(&mut self, index: usize, checked: bool) {
        let Listing::Ready(entries) = &self.listing else {
            return;
        };
        if checked && entries.get(index).is_some_and(|entry| !entry.is_folder()) {
            self.selected.insert(index);
        } else {
            self.selected.remove(&index);
        }
    }

    fn select_all_files(&mut self, checked: bool) {
        self.selected.clear();
        if checked && let Listing::Ready(entries) = &self.listing {
            self.selected.extend(
                entries
                    .iter()
                    .enumerate()
                    .filter_map(|(index, entry)| (!entry.is_folder()).then_some(index)),
            );
        }
    }

    pub(super) fn entry_at(&self, web_url: &str) -> Option<&DriveEntry> {
        match &self.listing {
            Listing::Ready(entries) => entries.iter().find(|entry| entry.web_url == web_url),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn listing(entries: Vec<DriveEntry>) -> Self {
        SharedState {
            listing: Listing::Ready(entries),
            ..Default::default()
        }
    }

    fn selected_links(&self) -> Option<String> {
        let Listing::Ready(entries) = &self.listing else {
            return None;
        };
        let links = self
            .selected
            .iter()
            .map(|&index| {
                let url = entries.get(index)?.web_url.trim();
                (!url.is_empty()).then_some(url)
            })
            .collect::<Option<Vec<_>>>()?;
        (!links.is_empty()).then(|| links.join("\n"))
    }
}

fn color_verification_key(status: Option<u16>) -> &'static str {
    if matches!(status, Some(401 | 403)) {
        "shared_tab.color_verification_denied"
    } else {
        "shared_tab.color_unconfirmed"
    }
}

fn color_verification_notice(status: Option<u16>) -> String {
    let key = color_verification_key(status);
    match status {
        Some(status) => format!("{} (HTTP {status})", tr(key)),
        None => tr(key),
    }
}

impl ConversationView {
    fn channel_id(&self) -> Option<String> {
        match &self.current.as_ref()?.selection {
            Selection::Channel(channel_id) => Some(channel_id.clone()),
            Selection::Chat(_) => None,
        }
    }

    pub(super) fn shared_active(&self) -> bool {
        self.pane == ChannelPane::Shared && (self.in_feed() || self.in_chat())
    }

    pub(super) fn in_chat(&self) -> bool {
        !self.draft_active
            && self
                .current
                .as_ref()
                .is_some_and(|current| matches!(current.selection, Selection::Chat(_)))
    }

    pub(super) fn reset_channel_tabs(&mut self, cx: &mut Context<Self>) {
        self.pane = ChannelPane::Posts;
        self.tab_links.clear();
        self.shared.reset_for_channel();
        if self.channel_details_open {
            self.refresh_shared_items(cx);
        }
        self.reload_channel_tabs(cx);
    }

    pub(super) fn reload_channel_tabs(&mut self, cx: &mut Context<Self>) {
        let store = self.app.read(cx).store.clone();
        let tabs = self
            .channel_id()
            .and_then(|channel_id| store.channel_tabs(&channel_id).ok())
            .unwrap_or_default();
        if tabs != self.channel_tabs {
            self.channel_tabs = tabs;
            cx.notify();
        }
    }

    pub(super) fn render_tab_bar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.channel_id().filter(|_| self.in_feed())?;
        let title = self
            .current
            .as_ref()
            .map_or("", |current| current.title.as_str());
        let row = self.header_width(window, cx) - 2. * super::HEADER_PADDING;
        let available = if self.tabs_below_title(window, cx) {
            row
        } else {
            row - super::HEADER_LEAD_SIZE - 2. * super::HEADER_GAP - header_title_width(title)
        };
        let view = cx.weak_entity();
        let select = Rc::new(move |pane, cx: &mut App| {
            view.update(cx, |this, cx| this.select_pane(pane, cx)).ok();
        });
        let open = {
            let view = cx.weak_entity();
            Rc::new(move |index: usize, _: &mut Window, cx: &mut App| {
                view.update(cx, |this, cx| this.open_channel_tab(index, cx))
                    .ok();
            })
        };
        Some(render_tab_bar(
            &self.channel_tabs,
            self.pane,
            available,
            &TabBarActions { select, open },
        ))
    }

    fn open_channel_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        let (Some(tab), Some(channel_id)) =
            (self.channel_tabs.get(index).cloned(), self.channel_id())
        else {
            return;
        };
        let resolved = self.tab_links.get(&tab.tab_id).map(String::as_str);
        match tab_action(&tab, resolved) {
            TabAction::Browser(url) => app_base::open_link::open_url(cx, &url),
            TabAction::ResolveLink => self.resolve_tab_link(tab, channel_id, cx),
        }
    }

    fn resolve_tab_link(
        &mut self,
        tab: ChannelTabRecord,
        channel_id: String,
        cx: &mut Context<Self>,
    ) {
        let fallback = fallback_tab_link(&tab, &channel_id);
        let state = self.app.read(cx);
        let engine = state.engine.clone().filter(|_| !state.mode.demo);
        let Some(engine) = engine else {
            app_base::open_link::open_url(cx, &fallback);
            return;
        };
        let tab_id = tab.tab_id;
        let lookup = {
            let tab_id = tab_id.clone();
            runtime::spawn(async move { engine.channel_tab_web_url(&channel_id, &tab_id).await })
        };
        cx.spawn(async move |this, cx| {
            let link = lookup.await.ok().and_then(Result::ok).flatten();
            this.update(cx, |this, cx| {
                let target = match link {
                    Some(link) => {
                        this.tab_links.insert(tab_id, link.clone());
                        link
                    }
                    None => fallback,
                };
                app_base::open_link::open_url(cx, &target);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn select_pane(&mut self, pane: ChannelPane, cx: &mut Context<Self>) {
        if self.pane == pane {
            return;
        }
        self.pane = pane;
        self.shared.color_entry = None;
        self.shared.selected.clear();
        if pane == ChannelPane::Shared {
            self.refresh_shared_items(cx);
            if self.in_chat() {
                self.shared.scope = SharedScope::Messages;
            } else if self.shared.path.is_none() {
                self.load_library(cx);
            }
        }
        if pane == ChannelPane::Recap {
            self.open_recap_pane(cx);
        }
        cx.notify();
    }

    pub(super) fn refresh_shared_items(&mut self, cx: &mut Context<Self>) {
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        let store = self.app.read(cx).store.clone();
        let records = store
            .messages(&conversation_id, None, ITEM_SCAN_LIMIT)
            .unwrap_or_default();
        self.shared.items = shared_items(&records);
    }

    fn download_library_entry(
        &mut self,
        conversation_id: &str,
        entry: &DriveEntry,
        cx: &mut Context<Self>,
    ) {
        let source =
            DownloadSource::Library(library_file(entry, self.shared.listed_at, Instant::now()));
        self.activate_file(conversation_id, LIBRARY_KEY, file_card(entry), source, cx);
    }

    fn library_entry(&self, index: usize) -> Option<DriveEntry> {
        match &self.shared.listing {
            Listing::Ready(entries) => entries.get(index).cloned(),
            _ => None,
        }
    }

    fn library_download_states(
        &self,
        downloads: &crate::downloads::Downloads,
    ) -> Vec<Option<crate::downloads::DownloadState>> {
        let conversation_id = self.conversation_id().unwrap_or_default();
        let Listing::Ready(entries) = &self.shared.listing else {
            return Vec::new();
        };
        entries
            .iter()
            .map(|entry| {
                let key = DownloadKey::new(&conversation_id, LIBRARY_KEY, &entry.web_url);
                downloads.state(&key).cloned()
            })
            .collect()
    }

    pub(super) fn item_download_states(
        &self,
        downloads: &crate::downloads::Downloads,
    ) -> Vec<Option<crate::downloads::DownloadState>> {
        let conversation_id = self.conversation_id().unwrap_or_default();
        self.shared
            .items
            .iter()
            .map(|item| match &item.content {
                SharedContent::File(card) => {
                    let key = DownloadKey::new(&conversation_id, &item.message_id, &card.open_url);
                    downloads.state(&key).cloned()
                }
                SharedContent::Link(_) => None,
            })
            .collect()
    }

    pub(super) fn render_shared(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.weak_entity();
        let run: SharedRun = Rc::new(move |command, window, cx| {
            view.update(cx, |this, cx| this.run_shared(command, window, cx))
                .ok();
        });
        let state = self.app.read(cx);
        let downloads = &state.downloads;
        match self.shared.scope {
            SharedScope::Library => {
                let status = (self.shared.uploads_running() > 0)
                    .then(|| {
                        crate::i18n::tr_with(
                            "conversation.notice.uploading",
                            &[("count", &self.shared.uploads_running().to_string())],
                        )
                    })
                    .or_else(|| {
                        self.shared
                            .color_running
                            .then(|| tr("shared_tab.color_changing"))
                    });
                render_library(
                    LibraryView {
                        path: self.shared.path.as_ref(),
                        listing: &self.shared.listing,
                        selected: &self.shared.selected,
                        new_folder: self
                            .new_folder_input
                            .as_ref()
                            .filter(|_| self.shared.new_folder_open),
                        status: status.as_deref(),
                        color_picker: self
                            .shared
                            .color_entry
                            .as_ref()
                            .map(|(index, entry)| (*index, entry)),
                        generation: self.shared.generation,
                        can_color: !state.mode.read_only
                            && self.channel_id().is_some()
                            && self.shared.path.is_some()
                            && !self.shared.color_running
                            && self.shared.uploads_running() == 0,
                        download_states: self.library_download_states(downloads),
                        sharepoint_folder_colors: crate::active_appearance::current(cx)
                            .sharepoint_folder_colors,
                    },
                    &run,
                )
            }
            SharedScope::Messages => render_messages(
                MessagesView {
                    items: &self.shared.items,
                    filter: self.shared.filter,
                    download_states: self.item_download_states(downloads),
                    has_library: !self.in_chat(),
                },
                &run,
            ),
        }
    }

    pub(super) fn run_shared(
        &mut self,
        command: SharedCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let conversation_id = self.conversation_id().unwrap_or_default();
        if matches!(
            command,
            SharedCommand::OpenFolderColors(..) | SharedCommand::SetFolderColor(..)
        ) && (self.app.read(cx).mode.read_only
            || !self.shared_active()
            || self.shared.scope != SharedScope::Library
            || self.channel_id().is_none()
            || self.shared.color_running
            || self.shared.uploads_running() > 0)
        {
            return;
        }
        if self.shared.color_running
            && matches!(
                command,
                SharedCommand::ToggleNewFolder | SharedCommand::Upload
            )
        {
            if matches!(command, SharedCommand::Upload) {
                self.show_notice(&tr("shared_tab.color_upload_busy"), cx);
                cx.notify();
            }
            return;
        }
        if !matches!(
            command,
            SharedCommand::OpenFolderColors(..)
                | SharedCommand::SetFolderColor(..)
                | SharedCommand::CancelFolderColors
        ) && self.shared.color_entry.take().is_some()
        {
            cx.notify();
        }
        match command {
            SharedCommand::Scope(scope) => {
                if self.shared.scope != scope {
                    self.shared.selected.clear();
                }
                self.shared.scope = scope;
                if scope == SharedScope::Messages {
                    self.refresh_shared_items(cx);
                }
                cx.notify();
            }
            SharedCommand::Filter(filter) => {
                self.shared.filter = filter;
                cx.notify();
            }
            SharedCommand::Crumb(index) => {
                if let Some(path) = self.shared.path.as_mut() {
                    path.go_to(index);
                }
                self.shared.new_folder_open = false;
                self.load_library(cx);
            }
            SharedCommand::SelectFile(index, checked) => {
                self.shared.select_file(index, checked);
                cx.notify();
            }
            SharedCommand::SelectAllFiles(checked) => {
                self.shared.select_all_files(checked);
                cx.notify();
            }
            SharedCommand::CopySelectedLinks => {
                if let Some(links) = self.shared.selected_links() {
                    cx.write_to_clipboard(ClipboardItem::new_string(links));
                    self.app.update(cx, |state, cx| {
                        state.raise_notice(tr("common.copied"), None, cx)
                    });
                }
            }
            SharedCommand::Open(index) => {
                let Some(entry) = self.library_entry(index) else {
                    return;
                };
                if entry.is_folder() {
                    if let Some(path) = self.shared.path.as_mut() {
                        path.enter(&entry);
                    }
                    self.shared.new_folder_open = false;
                    self.load_library(cx);
                } else {
                    let card = file_card(&entry);
                    let source = DownloadSource::Library(library_file(
                        &entry,
                        self.shared.listed_at,
                        Instant::now(),
                    ));
                    if !self.preview_file(card.clone(), source.clone(), LIBRARY_KEY, window, cx) {
                        self.activate_file(&conversation_id, LIBRARY_KEY, card, source, cx);
                    }
                }
            }
            SharedCommand::OpenInBrowser(index) => {
                if let Some(entry) = self.library_entry(index) {
                    app_base::open_link::open_url(cx, &entry.web_url);
                }
            }
            SharedCommand::Download(index) => {
                if let Some(entry) = self.library_entry(index) {
                    self.download_library_entry(&conversation_id, &entry, cx);
                }
            }
            SharedCommand::CopyLink(index) => {
                if let Some(entry) = self.library_entry(index) {
                    cx.write_to_clipboard(ClipboardItem::new_string(entry.web_url));
                    self.app.update(cx, |state, cx| {
                        state.raise_notice(
                            crate::i18n::tr("conversation.notice.link_copied"),
                            None,
                            cx,
                        )
                    });
                }
            }
            SharedCommand::OpenFolderColors(index, generation) => {
                if generation == self.shared.generation
                    && let Some(entry) = self.library_entry(index).filter(DriveEntry::is_folder)
                {
                    self.shared.new_folder_open = false;
                    self.shared.color_entry = Some((index, entry));
                    cx.notify();
                }
            }
            SharedCommand::CancelFolderColors => {
                self.shared.color_entry = None;
                cx.notify();
            }
            SharedCommand::SetFolderColor(index, generation, color) => {
                if generation == self.shared.generation
                    && teams_core::folder_color_name(color).is_some()
                    && let Some((selected, entry)) = self.shared.color_entry.as_ref()
                    && *selected == index
                    && let Some(folder) =
                        self.shared.path.as_ref().map(|path| path.current().clone())
                    && entry.is_folder()
                    && entry.id != folder.item_id
                    && entry.drive_id == folder.drive_id
                {
                    let entry = entry.clone();
                    self.shared.color_entry = None;
                    self.set_folder_color(folder, entry, color, cx);
                }
            }
            SharedCommand::Retry => self.load_library(cx),
            SharedCommand::ToggleNewFolder => self.toggle_new_folder(window, cx),
            SharedCommand::Upload => self.pick_upload(cx),
            SharedCommand::OpenSharePoint => {
                if let Some(path) = &self.shared.path {
                    app_base::open_link::open_url(cx, path.current_web_url());
                }
            }
            SharedCommand::OpenItem(index) => {
                let Some(item) = self.shared.items.get(index).cloned() else {
                    return;
                };
                match item.content {
                    SharedContent::File(card) => {
                        if !self.preview_file(
                            card.clone(),
                            DownloadSource::Share,
                            &item.message_id,
                            window,
                            cx,
                        ) {
                            self.activate_file(
                                &conversation_id,
                                &item.message_id,
                                card,
                                DownloadSource::Share,
                                cx,
                            )
                        }
                    }
                    SharedContent::Link(url) => app_base::open_link::open_url(cx, &url),
                }
            }
            SharedCommand::JumpToPost(index) => {
                let Some(message_id) = self
                    .shared
                    .items
                    .get(index)
                    .map(|item| item.message_id.clone())
                else {
                    return;
                };
                // jump_to_post only leaves the Shared pane for channels; a chat would scroll behind it.
                self.pane = ChannelPane::Posts;
                self.jump_to_message(&conversation_id, &message_id, cx);
            }
        }
    }

    fn load_library(&mut self, cx: &mut Context<Self>) {
        let Some(channel_id) = self.channel_id() else {
            return;
        };
        let generation = self.shared.begin_listing_reload();
        cx.notify();
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        let folder = self.shared.path.as_ref().map(|path| path.current().clone());
        if demo {
            self.load_demo_library(&channel_id, folder.is_none());
            return;
        }
        let Some(engine) = engine else {
            self.shared.listing =
                Listing::Failed(crate::i18n::tr("conversation.notice.not_connected"));
            return;
        };
        let receiver = runtime::spawn(async move {
            let (root, target) = match folder {
                Some(folder) => (None, folder),
                None => {
                    let root = engine.channel_library_root(&channel_id).await?;
                    let target = root.folder();
                    (Some(root), target)
                }
            };
            let entries = engine.library_children(&target).await?;
            Ok::<_, teams_core::Error>((root, entries))
        });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(loaded)) => Ok(loaded),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(error) => Err(short_error(&error)),
            };
            this.update(cx, |this, cx| {
                this.finish_library_load(generation, outcome, cx)
            })
            .ok();
        })
        .detach();
    }

    fn finish_library_load(
        &mut self,
        generation: u64,
        outcome: Result<(Option<DriveEntry>, Vec<DriveEntry>), String>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.shared.generation {
            return;
        }
        match outcome {
            Ok((root, entries)) => {
                if let Some(root) = root {
                    self.shared.path = Some(LibraryPath::new(Crumb {
                        name: root.name.clone(),
                        folder: root.folder(),
                        web_url: root.web_url,
                    }));
                }
                self.shared.listing = Listing::Ready(sorted_entries(entries));
                self.shared.listed_at = Some(Instant::now());
            }
            Err(reason) => self.shared.listing = Listing::Failed(reason),
        }
        cx.notify();
    }

    fn load_demo_library(&mut self, channel_id: &str, at_root: bool) {
        if at_root {
            let name = self
                .current
                .as_ref()
                .map(|current| current.title.clone())
                .unwrap_or_default();
            let root = self.demo_library.root(channel_id, &name);
            self.shared.path = Some(LibraryPath::new(Crumb {
                name: root.name.clone(),
                folder: root.folder(),
                web_url: root.web_url,
            }));
        }
        let Some(path) = &self.shared.path else {
            return;
        };
        let entries = self.demo_library.children(&path.current().item_id);
        self.shared.listing = Listing::Ready(sorted_entries(entries));
    }

    fn toggle_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shared.new_folder_open {
            self.shared.new_folder_open = false;
            cx.notify();
            return;
        }
        let input = match &self.new_folder_input {
            Some(input) => input.clone(),
            None => {
                let input = cx
                    .new(|cx| InputState::new(window, cx).placeholder(tr(NEW_FOLDER_PLACEHOLDER)));
                let subscription = cx.subscribe_in(&input, window, Self::on_new_folder_event);
                self._subscriptions.push(subscription);
                self.new_folder_input = Some(input.clone());
                input
            }
        };
        input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        self.shared.new_folder_open = true;
        cx.notify();
    }

    fn on_new_folder_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { .. }) {
            self.create_folder(cx);
        }
    }

    pub(super) fn close_new_folder(&mut self, cx: &mut Context<Self>) -> bool {
        if self.shared.color_entry.take().is_some() {
            cx.notify();
            return true;
        }
        if !self.shared.new_folder_open {
            return false;
        }
        self.shared.new_folder_open = false;
        cx.notify();
        true
    }

    fn set_folder_color(
        &mut self,
        folder: DriveFolder,
        entry: DriveEntry,
        color: u8,
        cx: &mut Context<Self>,
    ) {
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        let started = Instant::now();
        self.notice = None;
        log::info!("library action=folder-color phase=start color={color} demo={demo}");
        if demo {
            let changed = self
                .demo_library
                .set_folder_color(&folder.item_id, &entry.id, color);
            log::info!("library action=folder-color phase=verify demo=true confirmed={changed}");
            if !changed {
                self.notice = Some(tr("shared_tab.color_failed"));
            }
            self.load_library(cx);
            return;
        }
        let Some(engine) = engine else {
            log::info!("library action=folder-color phase=resolve result=not_connected");
            self.notice = Some(tr("conversation.notice.not_connected"));
            cx.notify();
            return;
        };
        self.shared.color_running = true;
        let generation = self.shared.generation;
        let target_channel = self.channel_id();
        let target_folder = folder.clone();
        let target_name = entry.name.clone();
        let receiver = runtime::spawn(async move {
            let changed = engine
                .set_library_folder_color(&folder, &entry, color, |phase, status| {
                    log::info!(
                        "library action=folder-color phase={phase} status={status:?} elapsed_ms={}",
                        started.elapsed().as_millis()
                    );
                })
                .await;
            if let Err(failure) = changed {
                log::info!(
                    "library action=folder-color phase={} result={} status={:?} elapsed_ms={}",
                    failure.phase,
                    failure.reason,
                    failure.status,
                    started.elapsed().as_millis()
                );
                return Err(failure);
            }
            log::info!("library action=folder-color phase=verify");
            let entries = engine
                .library_children_for_color_verification(&folder, &entry)
                .await;
            let verification = match &entries {
                Ok((_, Some(stored))) if *stored == color => "confirmed",
                Ok((_, Some(_))) => "color_mismatch",
                Ok((items, None))
                    if !items.iter().any(|item| {
                        item.id == entry.id && item.drive_id == entry.drive_id && item.is_folder()
                    }) =>
                {
                    "entry_missing"
                }
                Ok((_, None)) => "metadata_missing",
                Err(_) => "refresh_failed",
            };
            let confirmed = verification == "confirmed";
            match &entries {
                Ok(_) => log::info!(
                    "library action=folder-color phase=verify result={verification} elapsed_ms={}",
                    started.elapsed().as_millis()
                ),
                Err(error) => log::info!(
                    "library action=folder-color phase=verify result={verification} status={:?} elapsed_ms={}",
                    teams_core::folder_color_readback_status(error),
                    started.elapsed().as_millis()
                ),
            }
            let readback_status = entries
                .as_ref()
                .err()
                .and_then(teams_core::folder_color_readback_status);
            Ok((
                entries.ok().map(|(items, _)| items),
                confirmed,
                readback_status,
            ))
        });
        cx.spawn(async move |this, cx| {
            let outcome = receiver.await;
            this.update(cx, |this, cx| {
                this.shared.color_running = false;
                let same_channel = this.channel_id() == target_channel;
                let library_visible =
                    this.shared_active() && this.shared.scope == SharedScope::Library;
                // The cached listing survives switches to Posts or Shared > Messages.
                let same_folder = same_channel
                    && this
                        .shared
                        .path
                        .as_ref()
                        .is_some_and(|path| path.current() == &target_folder);
                let same_listing = same_folder && this.shared.generation == generation;
                // The channel root can still be resolving after a return to Shared.
                let reload_target = same_folder || (same_channel && this.shared.path.is_none());
                let notice = match outcome {
                    Ok(Ok((entries, confirmed, readback_status))) => {
                        let listing_available = entries.is_some();
                        if same_listing && let Some(entries) = entries {
                            this.shared.generation += 1;
                            this.shared.selected.clear();
                            this.shared.listing = Listing::Ready(sorted_entries(entries));
                            this.shared.listed_at = Some(Instant::now());
                        }
                        if (!same_listing || !listing_available) && reload_target {
                            // Another load might have completed before the remote write.
                            this.load_library(cx);
                        }
                        (!confirmed).then(|| color_verification_notice(readback_status))
                    }
                    Ok(Err(failure)) => {
                        let key = if matches!(
                            failure.reason,
                            "authorization" | "consent_required" | "interaction_required"
                        ) {
                            "shared_tab.color_denied"
                        } else if failure.reason == "unconfirmed" {
                            "shared_tab.color_unconfirmed"
                        } else {
                            "shared_tab.color_failed"
                        };
                        if failure.reason == "unconfirmed" && reload_target {
                            this.load_library(cx);
                        }
                        Some(match failure.status {
                            Some(status) => format!("{} (HTTP {status})", tr(key)),
                            None => tr(key),
                        })
                    }
                    Err(_) => {
                        log::info!("library action=folder-color phase=finish result=unconfirmed");
                        if reload_target {
                            this.load_library(cx);
                        }
                        Some(tr("shared_tab.color_unconfirmed"))
                    }
                };
                if let Some(notice) = notice {
                    if same_folder && library_visible {
                        this.notice = Some(notice);
                    } else {
                        // A global notice preserves the outcome after navigation without
                        // replacing the current conversation's inline error or listing.
                        this.show_notice(&format!("{target_name}: {notice}"), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn create_folder(&mut self, cx: &mut Context<Self>) {
        if self.shared.color_running {
            return;
        }
        let Some(input) = self.new_folder_input.clone() else {
            return;
        };
        let name = input.read(cx).value().trim().to_owned();
        let Some(parent) = self.shared.path.as_ref().map(|path| path.current().clone()) else {
            return;
        };
        if name.is_empty() {
            return;
        }
        self.shared.new_folder_open = false;
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        if demo {
            self.demo_library.create_folder(&parent.item_id, &name);
            self.load_library(cx);
            return;
        }
        let Some(engine) = engine else {
            return;
        };
        let target = parent.clone();
        let receiver =
            runtime::spawn(async move { engine.create_library_folder(&target, &name).await });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(error) => Err(short_error(&error)),
            };
            this.update(cx, |this, cx| {
                this.finish_change(
                    &parent,
                    outcome,
                    &crate::i18n::tr("conversation.notice.folder_not_created"),
                    cx,
                )
            })
            .ok();
        })
        .detach();
    }

    fn finish_change(
        &mut self,
        folder: &DriveFolder,
        outcome: Result<(), String>,
        failure: &str,
        cx: &mut Context<Self>,
    ) {
        if let Err(reason) = outcome {
            self.notice = Some(format!("{failure}: {reason}"));
        }
        let still_open = self
            .shared
            .path
            .as_ref()
            .is_some_and(|path| path.current() == folder);
        if still_open {
            self.load_library(cx);
        } else {
            cx.notify();
        }
    }

    fn pick_upload(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await {
                this.update(cx, |this, cx| this.upload_paths(paths, cx))
                    .ok();
            }
        })
        .detach();
    }

    pub(super) fn upload_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.shared.color_running {
            self.show_notice(&tr("shared_tab.color_upload_busy"), cx);
            cx.notify();
            return;
        }
        let Some(folder) = self.shared.path.as_ref().map(|path| path.current().clone()) else {
            return;
        };
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        for path in paths {
            self.shared.begin_upload(&folder);
            let (folder, engine) = (folder.clone(), engine.clone());
            cx.spawn(async move |this, cx| {
                let name = display_name(&path);
                let loaded = cx
                    .background_executor()
                    .spawn(async move { read_attachment(&path) })
                    .await;
                let outcome = match loaded {
                    Err(reason) => Err(reason),
                    Ok(file) if demo => {
                        let size = file.bytes.len() as u64;
                        let (folder_id, file_name) = (folder.item_id.clone(), name.clone());
                        this.update(cx, |this, _| {
                            this.demo_library.add_file(&folder_id, &file_name, size);
                        })
                        .ok();
                        Ok(())
                    }
                    Ok(file) => match engine {
                        None => Err(crate::i18n::tr("conversation.notice.not_connected")),
                        Some(engine) => {
                            let (target, file_name) = (folder.clone(), name.clone());
                            let receiver = runtime::spawn(async move {
                                engine
                                    .upload_to_library(&target, &file_name, &file.bytes, |_| {})
                                    .await
                            });
                            match receiver.await {
                                Ok(Ok(_)) => Ok(()),
                                Ok(Err(error)) => Err(short_error(&error)),
                                Err(error) => Err(short_error(&error)),
                            }
                        }
                    },
                };
                this.update(cx, |this, cx| {
                    let folder_done = this.shared.finish_upload(&folder);
                    let failure = tr_with("conversation.shared.not_uploaded", &[("name", &name)]);
                    if folder_done || outcome.is_err() {
                        this.finish_change(&folder, outcome, &failure, cx);
                    } else {
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{DriveEntry, DriveFolder, Listing, SharedState, sorted_entries};
    use crate::demo_library::DemoLibrary;

    fn library() -> SharedState {
        let mut demo = DemoLibrary::default();
        let root = demo.root("channel", "General");
        SharedState {
            listing: Listing::Ready(sorted_entries(demo.children(&root.id))),
            ..Default::default()
        }
    }

    #[test]
    fn authorization_readback_failure_has_a_distinct_unconfirmed_notice() {
        for status in [401, 403] {
            assert_eq!(
                super::color_verification_key(Some(status)),
                "shared_tab.color_verification_denied"
            );
        }
        assert_eq!(
            super::color_verification_key(Some(500)),
            "shared_tab.color_unconfirmed"
        );
        assert_eq!(
            super::color_verification_key(None),
            "shared_tab.color_unconfirmed"
        );
    }

    #[test]
    fn listing_reload_and_channel_reset_preserve_pending_color_write() {
        let mut state = library();
        state.color_running = true;
        let original = state.generation;
        assert_eq!(state.begin_listing_reload(), original + 1);
        assert!(state.color_running);
        state.reset_for_channel();
        assert_eq!(state.generation, original + 2);
        assert!(state.color_running);
        assert!(matches!(state.listing, Listing::Loading));
    }

    #[test]
    fn listing_reload_and_channel_reset_preserve_pending_uploads() {
        let mut state = library();
        let old_folder = DriveFolder {
            drive_id: "drive".into(),
            item_id: "old-folder".into(),
        };
        let new_folder = DriveFolder {
            drive_id: "drive".into(),
            item_id: "new-folder".into(),
        };
        state.begin_upload(&old_folder);
        state.begin_upload(&old_folder);
        state.begin_listing_reload();
        assert_eq!(state.uploads_running(), 2);
        state.reset_for_channel();
        assert_eq!(state.uploads_running(), 2);
        state.begin_upload(&new_folder);
        assert!(!state.finish_upload(&old_folder));
        assert_eq!(state.uploads_running(), 2);
        assert!(state.finish_upload(&new_folder));
        assert_eq!(state.uploads_running(), 1);
        assert!(state.finish_upload(&old_folder));
        assert_eq!(state.uploads_running(), 0);
    }

    #[test]
    fn select_all_skips_folders_and_clears_the_selection() {
        let mut state = library();
        let Listing::Ready(entries) = &state.listing else {
            unreachable!()
        };
        let folder = entries.iter().position(DriveEntry::is_folder).unwrap();
        let files = entries.iter().filter(|entry| !entry.is_folder()).count();
        state.select_file(folder, true);
        state.select_file(usize::MAX, true);
        assert!(state.selected.is_empty());
        state.select_all_files(true);
        assert_eq!(state.selected.len(), files);
        assert!(!state.selected.contains(&folder));
        state.select_all_files(false);
        assert_eq!(state.selected_links(), None);
    }

    #[test]
    fn links_follow_display_order_and_exclude_unchecked_files() {
        let mut state = library();
        let Listing::Ready(entries) = &state.listing else {
            unreachable!()
        };
        let mut files = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| !entry.is_folder());
        let (first, a) = files.next().unwrap();
        let (second, b) = files.next().unwrap();
        let expected = format!("{}\n{}", a.web_url, b.web_url);
        let remaining = b.web_url.clone();
        state.select_file(second, true);
        state.select_file(first, true);
        assert_eq!(state.selected_links(), Some(expected));
        state.select_file(first, false);
        assert_eq!(state.selected_links(), Some(remaining));
    }
}
