//! The tabs people add at the top of a chat or channel.
use gpui_kit::*;
use store::ChannelTabRecord;
use teams_core::{FileCard, NewTab, TabTarget, file_site_url, file_tab_viewer};
use url::Url;

use crate::app_state::{AppEvent, AppState, Selection};
use app_base::ui_locale::tr;

/// What was typed as a web address, with `https://` where it was left out.
pub fn web_address(typed: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.is_empty() || typed.contains(char::is_whitespace) {
        return None;
    }
    let address = if typed.contains("://") {
        typed.to_owned()
    } else {
        format!("https://{typed}")
    };
    let parsed = Url::parse(&address).ok()?;
    let host = parsed.host_str()?;
    let is_web = matches!(parsed.scheme(), "http" | "https") && host.contains(['.', ':']);
    is_web.then_some(address)
}

/// The name of a link nobody named.
pub fn link_tab_name(address: &str) -> String {
    let host = Url::parse(address)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| address.to_owned());
    host.strip_prefix("www.").unwrap_or(&host).to_owned()
}

/// A tab that shows the file as Teams does, or a link to it where Teams needs more than we know.
fn file_tab(card: &FileCard, object_id: Option<String>) -> NewTab {
    let extension = card
        .name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_owned())
        .filter(|extension| file_tab_viewer(extension).is_some());
    let target = match (object_id, file_site_url(&card.open_url), extension) {
        (Some(object_id), Some(site_url), Some(extension)) => TabTarget::File {
            object_id,
            url: card.open_url.clone(),
            site_url,
            extension,
        },
        _ => TabTarget::Link(card.open_url.clone()),
    };
    let name = match card.name.trim() {
        "" => link_tab_name(&card.open_url),
        name => name.to_owned(),
    };
    NewTab { name, target }
}

impl AppState {
    /// Whether the user may add, rename and remove the tabs of the open chat or channel.
    pub fn can_change_tabs(&self, selection: &Selection) -> bool {
        let allowed = match selection {
            Selection::Chat(chat_id) => chat_id.starts_with("19:") || self.mode.demo,
            Selection::Channel(channel_id) => self.channel_access(channel_id).change_tabs,
        };
        allowed && !self.mode.read_only && (self.engine.is_some() || self.mode.demo)
    }

    fn tabs_of(&self, conversation_id: &str) -> Vec<ChannelTabRecord> {
        if self.is_channel(conversation_id) {
            return self.store.channel_tabs(conversation_id).unwrap_or_default();
        }
        self.chat_tabs
            .get(conversation_id)
            .cloned()
            .unwrap_or_default()
    }

    fn set_tabs(
        &mut self,
        conversation_id: &str,
        tabs: Vec<ChannelTabRecord>,
        cx: &mut Context<Self>,
    ) {
        if self.is_channel(conversation_id) {
            if let Err(error) = self.store.set_channel_tabs(conversation_id, &tabs) {
                log::warn!("the tabs of a channel were not saved: {error}");
            }
        } else {
            self.chat_tabs.insert(conversation_id.to_owned(), tabs);
        }
        cx.emit(AppEvent::Pins(conversation_id.to_owned()));
        cx.notify();
    }

    /// `tab_id` is the tab that gets the name, when there is one already.
    pub fn tab_name_taken(&self, conversation_id: &str, name: &str, tab_id: Option<&str>) -> bool {
        let name = name.to_lowercase();
        self.tabs_of(conversation_id)
            .iter()
            .any(|tab| Some(tab.tab_id.as_str()) != tab_id && tab.name.to_lowercase() == name)
    }

    /// The name, or "Name (1)" and so on when it is taken, as in Teams.
    pub(crate) fn free_tab_name(&self, conversation_id: &str, name: &str) -> String {
        std::iter::once(name.to_owned())
            .chain((1..).map(|number| format!("{name} ({number})")))
            .find(|name| !self.tab_name_taken(conversation_id, name, None))
            .unwrap_or_default()
    }

    pub fn add_file_tab(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        card: &FileCard,
        cx: &mut Context<Self>,
    ) {
        let object_id = self
            .store
            .messages_by_id(conversation_id, &[message_id.to_owned()])
            .ok()
            .and_then(|mut records| records.remove(message_id))
            .and_then(|record| {
                let attachments = teams_core::attachments(&record);
                let file = attachments
                    .into_iter()
                    .find(|file| file.url.as_deref() == Some(card.open_url.as_str()))?;
                file.id
            });
        let mut tab = file_tab(card, object_id);
        tab.name = self.free_tab_name(conversation_id, &tab.name);
        self.add_tab(conversation_id, tab, cx);
    }

    pub fn add_tab(&mut self, conversation_id: &str, tab: NewTab, cx: &mut Context<Self>) {
        self.add_tab_then(conversation_id, tab, cx, |_, _| {});
    }

    pub(crate) fn add_tab_then(
        &mut self,
        conversation_id: &str,
        tab: NewTab,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        if self.tab_name_taken(conversation_id, &tab.name, None) {
            return self.raise_notice(tr("chat_tabs.name_taken"), None, cx);
        }
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let conversation_id = conversation_id.to_owned();
        let Some(engine) = engine else {
            let url = tab.target.content().url.to_owned();
            let mut tabs = self.tabs_of(&conversation_id);
            tabs.push(ChannelTabRecord {
                tab_id: format!("{conversation_id}-{}", tab.name),
                name: tab.name,
                definition_id: String::new(),
                open_url: Some(url),
            });
            self.set_tabs(&conversation_id, tabs, cx);
            return then(self, cx);
        };
        let id = conversation_id.clone();
        self.run_chat_action(
            tr("chat_tabs.add"),
            async move { engine.add_tab(&id, &tab).await },
            |_, _| {},
            move |state, cx| {
                cx.emit(AppEvent::Pins(conversation_id));
                then(state, cx);
            },
            cx,
        );
    }

    pub fn rename_tab(
        &mut self,
        conversation_id: &str,
        tab_id: &str,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let Some(previous) = self.set_tab_name(conversation_id, tab_id, name, cx) else {
            return;
        };
        let Some(engine) = engine else {
            return;
        };
        let (id, tab, name) = (
            conversation_id.to_owned(),
            tab_id.to_owned(),
            name.to_owned(),
        );
        let (revert_id, revert_tab) = (id.clone(), tab.clone());
        self.run_chat_action(
            tr("chat_tabs.rename"),
            async move { engine.rename_tab(&id, &tab, &name).await },
            move |state, cx| {
                state.set_tab_name(&revert_id, &revert_tab, &previous, cx);
            },
            |_, _| {},
            cx,
        );
    }

    /// Gives back the name before.
    fn set_tab_name(
        &mut self,
        conversation_id: &str,
        tab_id: &str,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let mut tabs = self.tabs_of(conversation_id);
        let tab = tabs.iter_mut().find(|tab| tab.tab_id == tab_id)?;
        let previous = std::mem::replace(&mut tab.name, name.to_owned());
        self.set_tabs(conversation_id, tabs, cx);
        Some(previous)
    }

    pub fn remove_tab(&mut self, conversation_id: &str, tab_id: &str, cx: &mut Context<Self>) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let mut tabs = self.tabs_of(conversation_id);
        let Some(position) = tabs.iter().position(|tab| tab.tab_id == tab_id) else {
            return;
        };
        let removed = tabs.remove(position);
        self.set_tabs(conversation_id, tabs, cx);
        let Some(engine) = engine else {
            return;
        };
        let (id, tab) = (conversation_id.to_owned(), tab_id.to_owned());
        let revert_id = id.clone();
        self.run_chat_action(
            tr("chat_tabs.remove"),
            async move { engine.remove_tab(&id, &tab).await },
            move |state, cx| {
                let mut tabs = state.tabs_of(&revert_id);
                if !tabs.iter().any(|tab| tab.tab_id == removed.tab_id) {
                    tabs.insert(position.min(tabs.len()), removed);
                }
                state.set_tabs(&revert_id, tabs, cx);
            },
            |_, _| {},
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use teams_core::{FileCard, FileKind, TabTarget};

    use super::{file_tab, link_tab_name, web_address};

    fn card(name: &str, open_url: &str) -> FileCard {
        FileCard {
            name: name.to_owned(),
            kind: FileKind::Other,
            content_type: None,
            size: None,
            open_url: open_url.to_owned(),
        }
    }

    #[test]
    fn a_typed_address_may_leave_out_https() {
        let full = Some("https://example.com/plan".to_owned());
        assert_eq!(web_address(" example.com/plan "), full);
        assert_eq!(web_address("https://example.com/plan"), full);
        for wrong in [
            "",
            "plan",
            "two words.com",
            "file:///etc/hosts",
            "javascript:x",
        ] {
            assert_eq!(web_address(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn a_link_without_a_name_is_called_after_its_host() {
        assert_eq!(link_tab_name("https://www.example.com/plan"), "example.com");
    }

    #[test]
    fn a_file_on_a_site_becomes_a_file_tab_and_any_other_a_link() {
        let url = "https://contoso.sharepoint.com/personal/mara/Documents/Plan.XLSX";
        let tab = file_tab(&card("Plan.XLSX", url), Some("f1".to_owned()));
        assert_eq!(
            tab.target,
            TabTarget::File {
                object_id: "f1".to_owned(),
                url: url.to_owned(),
                site_url: "https://contoso.sharepoint.com/personal/mara".to_owned(),
                extension: "XLSX".to_owned(),
            }
        );
        let link = |name: &str, url: &str, id: Option<&str>| {
            let tab = file_tab(&card(name, url), id.map(str::to_owned));
            assert_eq!(tab.target, TabTarget::Link(url.to_owned()));
        };
        link("Plan.XLSX", url, None);
        link("Plan.zip", url, Some("f1"));
        link("Plan.xlsx", "https://example.com/Plan.xlsx", Some("f1"));
        assert_eq!(
            file_tab(&card("", url), None).name,
            "contoso.sharepoint.com"
        );
    }
}
