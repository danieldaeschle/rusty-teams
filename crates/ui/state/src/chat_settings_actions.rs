use gpui_kit::Context;
use store::Store;
use teams_core::{
    ChatAccountSettings, ChatNotificationMode, ChatSettingChange, ChatSettingsDocument,
    DesktopNotifications, ReceiptState,
};

use crate::app_state::{AppEvent, AppState};
use crate::quick_view_display::QuickViewDisplays;
use crate::rows::Receipt;
use crate::runtime;

const META_MARKDOWN_MODE: &str = "compose.markdown_mode";
const META_ACTIONS_ON_RIGHT_CLICK: &str = "chat.message_actions_on_right_click";
const META_CHANNEL_POST_ORDER: &str = "chat.channel_post_order";
const META_APP_BAR_AUTO_COLLAPSE: &str = "ui.app_bar_auto_collapse";
const META_STATUS_ICONS: &str = "chat.message_status_icons";
const META_DELETED_MESSAGE_DISPLAY: &str = "chat.deleted_message_display";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ChannelPostOrder {
    #[default]
    NewestFirst,
    OldestFirst,
}

impl ChannelPostOrder {
    fn as_meta(self) -> &'static str {
        match self {
            Self::NewestFirst => "newest_first",
            Self::OldestFirst => "oldest_first",
        }
    }

    fn from_meta(value: Option<&str>) -> Self {
        match value {
            Some("oldest_first") => Self::OldestFirst,
            _ => Self::NewestFirst,
        }
    }
}

/// How an own message shows that it was sent and seen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StatusIcons {
    /// A check in a circle, then an eye.
    #[default]
    Teams,
    /// One tick, then two.
    Ticks,
}

impl StatusIcons {
    fn as_meta(self) -> &'static str {
        match self {
            Self::Teams => "teams",
            Self::Ticks => "ticks",
        }
    }

    fn from_meta(value: Option<&str>) -> Self {
        match value {
            Some("ticks") => Self::Ticks,
            _ => Self::Teams,
        }
    }

    /// Teams shows the eye once everyone has read the message, the second tick needs one reader.
    pub fn receipt(self, state: &ReceiptState) -> Receipt {
        match state {
            ReceiptState::Unknown => Receipt::Hidden,
            ReceiptState::Sent => Receipt::Sent,
            ReceiptState::Read { .. } if self == Self::Teams && !state.read_by_everyone() => {
                Receipt::Sent
            }
            ReceiptState::Read { .. } => Receipt::Read,
        }
    }

    pub fn sent_symbol(self) -> &'static str {
        match self {
            Self::Teams => "check_circle",
            Self::Ticks => "done",
        }
    }

    pub fn seen_symbol(self) -> &'static str {
        match self {
            Self::Teams => "visibility",
            Self::Ticks => "done_all",
        }
    }
}

pub fn stored_markdown_mode(store: &Store) -> bool {
    store.meta(META_MARKDOWN_MODE).ok().flatten().as_deref() == Some("true")
}

pub fn stored_actions_on_right_click(store: &Store) -> bool {
    store
        .meta(META_ACTIONS_ON_RIGHT_CLICK)
        .ok()
        .flatten()
        .as_deref()
        == Some("true")
}

pub fn stored_app_bar_auto_collapse(store: &Store) -> bool {
    let stored = store.meta(META_APP_BAR_AUTO_COLLAPSE).ok().flatten();
    stored.as_deref() == Some("true")
}

pub fn stored_channel_post_order(store: &Store) -> ChannelPostOrder {
    let stored = store.meta(META_CHANNEL_POST_ORDER).ok().flatten();
    ChannelPostOrder::from_meta(stored.as_deref())
}

pub fn stored_status_icons(store: &Store) -> StatusIcons {
    let stored = store.meta(META_STATUS_ICONS).ok().flatten();
    StatusIcons::from_meta(stored.as_deref())
}

/// Where deleted-message placeholders are shown in the app.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DeletedMessageDisplay {
    Both,
    ChatOnly,
    PreviewOnly,
    /// Matches official Teams Desktop/Web (no deleted placeholders in chat or previews).
    #[default]
    Hidden,
}

impl DeletedMessageDisplay {
    fn as_meta(self) -> &'static str {
        match self {
            Self::Both => "both",
            Self::ChatOnly => "chat_only",
            Self::PreviewOnly => "preview_only",
            Self::Hidden => "hidden",
        }
    }

    fn from_meta(value: Option<&str>) -> Self {
        match value {
            Some("both") => Self::Both,
            Some("chat_only") => Self::ChatOnly,
            Some("preview_only") => Self::PreviewOnly,
            _ => Self::Hidden,
        }
    }

    pub fn show_in_chat(self) -> bool {
        matches!(self, Self::Both | Self::ChatOnly)
    }

    pub fn show_in_preview(self) -> bool {
        matches!(self, Self::Both | Self::PreviewOnly)
    }
}

pub fn stored_deleted_message_display(store: &Store) -> DeletedMessageDisplay {
    let stored = store.meta(META_DELETED_MESSAGE_DISPLAY).ok().flatten();
    DeletedMessageDisplay::from_meta(stored.as_deref())
}

/// Teams shows no read state at all while the own read receipts setting is off.
pub fn shown_receipt(settings: &ChatAccountSettings, receipt: Receipt) -> Receipt {
    if settings.read_receipts {
        receipt
    } else {
        Receipt::Hidden
    }
}

impl AppState {
    pub fn account_chat_settings(&self) -> ChatAccountSettings {
        self.chat_settings.settings()
    }

    pub fn refresh_chat_settings(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let read = runtime::spawn(async move { engine.refresh_chat_settings().await });
        cx.spawn(async move |this, cx| {
            let document = match read.await {
                Ok(Ok(document)) => document,
                Ok(Err(error)) => {
                    log::warn!("chat settings not read: {error}");
                    this.update(cx, |state, _| state.account_settings_failed = true)
                        .ok();
                    return;
                }
                Err(_) => return,
            };
            this.update(cx, |state, cx| state.apply_chat_settings(document, cx))
                .ok();
        })
        .detach();
    }

    pub fn save_chat_setting(&mut self, change: ChatSettingChange, cx: &mut Context<Self>) {
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let previous = self.chat_settings.clone();
        let mut updated = previous.clone();
        updated.apply(change);
        self.apply_chat_settings(updated, cx);
        let Some(engine) = engine_or_demo else {
            return;
        };
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.setting"),
            async move { engine.save_chat_setting(change).await.map(|_| ()) },
            move |state, cx| state.apply_chat_settings(previous, cx),
            |_, _| {},
            cx,
        );
    }

    fn apply_chat_settings(&mut self, document: ChatSettingsDocument, cx: &mut Context<Self>) {
        if self.chat_settings == document {
            return;
        }
        let _ = teams_core::store_chat_settings(&self.store, &document);
        self.chat_settings = document;
        cx.emit(AppEvent::ChatSettings);
        cx.notify();
    }

    pub fn set_markdown_mode(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.markdown_mode = enabled;
        let _ = self
            .store
            .set_meta(META_MARKDOWN_MODE, if enabled { "true" } else { "false" });
        cx.emit(AppEvent::ChatSettings);
        cx.notify();
    }

    pub fn set_actions_on_right_click(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.actions_on_right_click = enabled;
        let _ = self.store.set_meta(
            META_ACTIONS_ON_RIGHT_CLICK,
            if enabled { "true" } else { "false" },
        );
        cx.emit(AppEvent::ChatSettings);
        cx.notify();
    }

    pub fn set_channel_post_order(&mut self, order: ChannelPostOrder, cx: &mut Context<Self>) {
        if self.channel_post_order == order {
            return;
        }
        self.channel_post_order = order;
        let _ = self
            .store
            .set_meta(META_CHANNEL_POST_ORDER, order.as_meta());
        cx.emit(AppEvent::ChatSettings);
        cx.notify();
    }

    /// Only what is kept in this app, see [`Store::take_app_settings_from`].
    pub(crate) fn reload_chat_settings(&mut self, cx: &mut Context<Self>) {
        self.app_bar_auto_collapse = stored_app_bar_auto_collapse(&self.store);
        app_ui_kit::layout::set_rail_auto_collapse(self.app_bar_auto_collapse);
        let current = (
            self.markdown_mode,
            self.actions_on_right_click,
            self.channel_post_order,
            self.status_icons,
            self.deleted_message_display,
            self.quick_view_displays,
        );
        let stored = (
            stored_markdown_mode(&self.store),
            stored_actions_on_right_click(&self.store),
            stored_channel_post_order(&self.store),
            stored_status_icons(&self.store),
            stored_deleted_message_display(&self.store),
            QuickViewDisplays::stored(&self.store),
        );
        if current != stored {
            let deleted_message_display_changed = self.deleted_message_display != stored.4;
            (
                self.markdown_mode,
                self.actions_on_right_click,
                self.channel_post_order,
                self.status_icons,
                self.deleted_message_display,
                self.quick_view_displays,
            ) = stored;
            // An open chat has to work out its receipts and deleted rows again.
            cx.emit(AppEvent::ChatSettings);
            if deleted_message_display_changed {
                cx.emit(AppEvent::Sidebar);
            }
        }
    }

    pub fn set_app_bar_auto_collapse(&mut self, collapse: bool, cx: &mut Context<Self>) {
        if self.app_bar_auto_collapse == collapse {
            return;
        }
        self.app_bar_auto_collapse = collapse;
        app_ui_kit::layout::set_rail_auto_collapse(collapse);
        let _ = self
            .store
            .set_meta(META_APP_BAR_AUTO_COLLAPSE, &collapse.to_string());
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    }

    pub fn set_status_icons(&mut self, icons: StatusIcons, cx: &mut Context<Self>) {
        if self.status_icons == icons {
            return;
        }
        self.status_icons = icons;
        let _ = self.store.set_meta(META_STATUS_ICONS, icons.as_meta());
        cx.emit(AppEvent::ChatSettings);
        cx.notify();
    }

    pub fn set_deleted_message_display(
        &mut self,
        display: DeletedMessageDisplay,
        cx: &mut Context<Self>,
    ) {
        if self.deleted_message_display == display {
            return;
        }
        self.deleted_message_display = display;
        let _ = self
            .store
            .set_meta(META_DELETED_MESSAGE_DISPLAY, display.as_meta());
        cx.emit(AppEvent::ChatSettings);
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    }

    pub fn chat_desktop_notifications(&self, chat_id: &str) -> DesktopNotifications {
        match &self.engine {
            Some(engine) => engine.chat_desktop_notifications(chat_id),
            None => self
                .demo_chat_desktop
                .get(chat_id)
                .copied()
                .unwrap_or_default(),
        }
    }

    pub fn set_chat_notifications(
        &mut self,
        chat_id: &str,
        mode: ChatNotificationMode,
        desktop: DesktopNotifications,
        cx: &mut Context<Self>,
    ) {
        let Some(previous_muted) = self.chat_record(chat_id).map(|chat| chat.muted) else {
            return;
        };
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let muted = mode == ChatNotificationMode::Mute;
        let _ = self.store.set_chat_muted(chat_id, muted);
        self.reload_sidebar(cx);
        let Some(engine) = engine_or_demo else {
            self.demo_chat_desktop.insert(chat_id.to_owned(), desktop);
            return;
        };
        let owned_id = chat_id.to_owned();
        let revert_id = owned_id.clone();
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.chat_notifications"),
            async move {
                engine
                    .set_chat_notifications(&owned_id, mode, desktop)
                    .await
            },
            move |state, cx| {
                let _ = state.store.set_chat_muted(&revert_id, previous_muted);
                state.reload_sidebar(cx);
            },
            |_, _| {},
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipts_disappear_while_the_own_setting_is_off() {
        let mut settings = ChatAccountSettings::default();
        assert_eq!(shown_receipt(&settings, Receipt::Read), Receipt::Read);
        assert_eq!(shown_receipt(&settings, Receipt::Sent), Receipt::Sent);
        settings.read_receipts = false;
        assert_eq!(shown_receipt(&settings, Receipt::Read), Receipt::Hidden);
        assert_eq!(shown_receipt(&settings, Receipt::Sent), Receipt::Hidden);
    }

    #[test]
    fn right_click_actions_are_a_local_setting_that_starts_off() {
        let store = Store::open_in_memory().unwrap();
        assert!(!stored_actions_on_right_click(&store));
        store.set_meta(META_ACTIONS_ON_RIGHT_CLICK, "true").unwrap();
        assert!(stored_actions_on_right_click(&store));
    }

    #[test]
    fn markdown_mode_is_a_local_setting_that_starts_off() {
        let store = Store::open_in_memory().unwrap();
        assert!(!stored_markdown_mode(&store));
        store.set_meta(META_MARKDOWN_MODE, "true").unwrap();
        assert!(stored_markdown_mode(&store));
    }

    #[test]
    fn status_icons_are_a_local_setting_that_starts_with_the_teams_icons() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(stored_status_icons(&store), StatusIcons::Teams);
        store
            .set_meta(META_STATUS_ICONS, StatusIcons::Ticks.as_meta())
            .unwrap();
        assert_eq!(stored_status_icons(&store), StatusIcons::Ticks);
        store.set_meta(META_STATUS_ICONS, "unknown").unwrap();
        assert_eq!(stored_status_icons(&store), StatusIcons::Teams);
    }

    #[test]
    fn deleted_message_display_is_a_local_setting_that_starts_hidden() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(
            stored_deleted_message_display(&store),
            DeletedMessageDisplay::Hidden
        );
        assert!(!DeletedMessageDisplay::Hidden.show_in_chat());
        assert!(!DeletedMessageDisplay::Hidden.show_in_preview());

        store
            .set_meta(
                META_DELETED_MESSAGE_DISPLAY,
                DeletedMessageDisplay::Both.as_meta(),
            )
            .unwrap();
        let stored = stored_deleted_message_display(&store);
        assert_eq!(stored, DeletedMessageDisplay::Both);
        assert!(stored.show_in_chat());
        assert!(stored.show_in_preview());

        store
            .set_meta(
                META_DELETED_MESSAGE_DISPLAY,
                DeletedMessageDisplay::ChatOnly.as_meta(),
            )
            .unwrap();
        let stored = stored_deleted_message_display(&store);
        assert_eq!(stored, DeletedMessageDisplay::ChatOnly);
        assert!(stored.show_in_chat());
        assert!(!stored.show_in_preview());

        store
            .set_meta(
                META_DELETED_MESSAGE_DISPLAY,
                DeletedMessageDisplay::PreviewOnly.as_meta(),
            )
            .unwrap();
        let stored = stored_deleted_message_display(&store);
        assert_eq!(stored, DeletedMessageDisplay::PreviewOnly);
        assert!(!stored.show_in_chat());
        assert!(stored.show_in_preview());

        store
            .set_meta(META_DELETED_MESSAGE_DISPLAY, "unknown")
            .unwrap();
        assert_eq!(
            stored_deleted_message_display(&store),
            DeletedMessageDisplay::Hidden
        );
    }

    #[test]
    fn the_eye_waits_for_everyone_and_the_second_tick_for_one_reader() {
        let read_by = |readers: usize, total_others| ReceiptState::Read {
            readers: vec![
                teams_core::ReceiptReader {
                    name: "Ada".to_owned(),
                    at: chrono::Utc::now(),
                };
                readers
            ],
            total_others,
        };
        for (state, teams, ticks) in [
            (ReceiptState::Unknown, Receipt::Hidden, Receipt::Hidden),
            (ReceiptState::Sent, Receipt::Sent, Receipt::Sent),
            (read_by(1, 1), Receipt::Read, Receipt::Read),
            (read_by(1, 3), Receipt::Sent, Receipt::Read),
            (read_by(3, 3), Receipt::Read, Receipt::Read),
        ] {
            assert_eq!(StatusIcons::Teams.receipt(&state), teams, "{state:?}");
            assert_eq!(StatusIcons::Ticks.receipt(&state), ticks, "{state:?}");
        }
    }

    #[gpui_kit::test]
    fn another_org_picks_up_the_chat_settings_when_it_shows(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        use std::sync::Arc;

        cx.update(gpui_kit::init);
        let home_store = Arc::new(Store::open_in_memory().unwrap());
        let guest_store = Arc::new(Store::open_in_memory().unwrap());
        guest_store.take_app_settings_from(home_store.clone());
        let mode = crate::app_state::Mode {
            demo: true,
            ..Default::default()
        };
        let home = cx.new(|_| AppState::new(home_store, mode));
        let guest = cx.new(|_| AppState::new(guest_store, mode));
        let mut changes = cx.events::<AppEvent, _>(&guest);
        guest.update(cx, |state, cx| {
            state.set_status_icons(StatusIcons::Ticks, cx)
        });
        assert!(matches!(changes.try_recv(), Ok(AppEvent::ChatSettings)));
        let mut home_changes = cx.events::<AppEvent, _>(&home);
        home.update(cx, |state, cx| {
            assert_eq!(state.status_icons, StatusIcons::Teams);
            state.set_shown(true, cx);
            assert_eq!(state.status_icons, StatusIcons::Ticks);
        });
        assert!(matches!(
            home_changes.try_recv(),
            Ok(AppEvent::ChatSettings)
        ));
        home.update(cx, |state, cx| state.set_shown(true, cx));
        assert!(home_changes.try_recv().is_err());

        guest.update(cx, |state, cx| {
            state.set_channel_post_order(ChannelPostOrder::OldestFirst, cx);
            state.set_markdown_mode(true, cx);
            state.set_actions_on_right_click(true, cx);
        });
        home.update(cx, |state, cx| {
            state.set_shown(true, cx);
            assert_eq!(state.channel_post_order, ChannelPostOrder::OldestFirst);
            assert!(state.markdown_mode && state.actions_on_right_click);
        });
    }

    #[test]
    fn every_status_icon_is_a_bundled_symbol() {
        use gpui_kit::AssetSource as _;
        for icons in [StatusIcons::Teams, StatusIcons::Ticks] {
            for name in [icons.sent_symbol(), icons.seen_symbol()] {
                let path = format!("symbols/{name}.svg");
                let bundled = app_ui_kit::assets::AppAssets.load(&path).unwrap();
                assert!(bundled.is_some(), "{path} is not bundled");
            }
        }
    }

    #[test]
    fn channel_post_order_is_a_local_setting_that_defaults_to_newest_first() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(
            stored_channel_post_order(&store),
            ChannelPostOrder::NewestFirst
        );
        store
            .set_meta(META_CHANNEL_POST_ORDER, "oldest_first")
            .unwrap();
        assert_eq!(
            stored_channel_post_order(&store),
            ChannelPostOrder::OldestFirst
        );
        store.set_meta(META_CHANNEL_POST_ORDER, "unknown").unwrap();
        assert_eq!(
            stored_channel_post_order(&store),
            ChannelPostOrder::NewestFirst
        );
    }
}
