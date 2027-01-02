use std::future::Future;

use gpui_kit::*;

use crate::app_state::AppState;
use crate::sidebar_model::channel_shown;
use crate::team_admin::{ChannelAdmin, ChannelArchive};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelMenuItem {
    PopOut,
    Notifications,
    Pin,
    Unpin,
    /// Into a chat folder (Favorites or the user's own): a submenu of the folders.
    MoveTo,
    /// Out of the chat folder (Favorites or the user's own) that keeps the channel.
    RemoveFromSection,
    Show,
    Hide,
    EditChannel,
    ManageChannel,
    /// A submenu with the link and, where the channel can have one, the email address.
    CopyLinkAndEmail,
    CopyLink,
    /// A submenu: with people, with a team, with a team of the user.
    ShareChannel,
    Workflows,
    LeaveChannel,
    ArchiveChannel,
    RestoreChannel,
    DeleteChannel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamMenuItem {
    AddChannel,
    Show,
    Hide,
    ManageTeam,
    ManageTags,
    CopyLink,
    Leave,
    Edit,
    Archive,
    Restore,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuEntry<Item> {
    Item(Item),
    Separator,
}

impl ChannelMenuItem {
    pub fn label(self) -> String {
        match self {
            ChannelMenuItem::Notifications => {
                app_base::ui_locale::tr("state.channel.notifications")
            }
            ChannelMenuItem::PopOut => app_base::ui_locale::tr("chat_pop_out.new_window"),
            ChannelMenuItem::Pin => app_base::ui_locale::tr("state.channel.pin"),
            ChannelMenuItem::Unpin => app_base::ui_locale::tr("state.channel.unpin"),
            ChannelMenuItem::MoveTo => app_base::ui_locale::tr("chat_menu.move_to_section"),
            ChannelMenuItem::RemoveFromSection => {
                app_base::ui_locale::tr("chat_menu.remove_from_section")
            }
            ChannelMenuItem::Show => app_base::ui_locale::tr("state.channel.show"),
            ChannelMenuItem::Hide => app_base::ui_locale::tr("state.channel.hide"),
            ChannelMenuItem::EditChannel => app_base::ui_locale::tr("state.channel.edit"),
            ChannelMenuItem::ManageChannel => app_base::ui_locale::tr("state.channel.manage"),
            ChannelMenuItem::CopyLinkAndEmail => {
                app_base::ui_locale::tr("channel_email.copy_link_and_email")
            }
            ChannelMenuItem::CopyLink => app_base::ui_locale::tr("common.copy_link"),
            ChannelMenuItem::ShareChannel => app_base::ui_locale::tr("channel_share.menu"),
            ChannelMenuItem::Workflows => app_base::ui_locale::tr("workflows_dialog.title"),
            ChannelMenuItem::LeaveChannel => app_base::ui_locale::tr("state.channel.leave"),
            ChannelMenuItem::ArchiveChannel => app_base::ui_locale::tr("channel_archive.archive"),
            ChannelMenuItem::RestoreChannel => app_base::ui_locale::tr("channel_archive.restore"),
            ChannelMenuItem::DeleteChannel => app_base::ui_locale::tr("state.channel.delete"),
        }
    }
}

impl TeamMenuItem {
    pub fn label(self) -> String {
        match self {
            TeamMenuItem::AddChannel => app_base::ui_locale::tr("state.channel.add"),
            TeamMenuItem::Show => app_base::ui_locale::tr("state.channel.show"),
            TeamMenuItem::Hide => app_base::ui_locale::tr("state.channel.hide"),
            TeamMenuItem::ManageTeam => app_base::ui_locale::tr("state.channel.manage_team"),
            TeamMenuItem::ManageTags => app_base::ui_locale::tr("state.channel.manage_tags"),
            TeamMenuItem::CopyLink => app_base::ui_locale::tr("common.copy_link"),
            TeamMenuItem::Leave => app_base::ui_locale::tr("state.channel.leave_team"),
            TeamMenuItem::Edit => app_base::ui_locale::tr("state.channel.edit_team"),
            TeamMenuItem::Archive => app_base::ui_locale::tr("state.channel.archive_team"),
            TeamMenuItem::Restore => app_base::ui_locale::tr("state.channel.restore_team"),
            TeamMenuItem::Delete => app_base::ui_locale::tr("state.channel.delete_team"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkUse {
    Copy,
    OpenInBrowser,
}

impl LinkUse {
    fn failure(self, reason: &str) -> String {
        match self {
            LinkUse::Copy => {
                app_base::ui_locale::tr_with("state.channel.copy_failed", &[("reason", reason)])
            }
            LinkUse::OpenInBrowser => {
                app_base::ui_locale::tr_with("state.channel.open_web_failed", &[("reason", reason)])
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChannelMenuState {
    pub pinned: bool,
    /// The channel sits in a chat folder, so the chat list shows it.
    pub in_folder: bool,
    /// There is a chat folder to move the channel to, other than the one it sits in.
    pub can_move: bool,
    pub shown: bool,
    pub admin: ChannelAdmin,
    /// Only a private or shared channel has members of its own.
    pub can_leave: bool,
    pub can_share: bool,
    pub workflows: bool,
    pub archive: ChannelArchive,
    pub archived: bool,
}

impl ChannelMenuState {
    pub fn disables(self, item: ChannelMenuItem) -> bool {
        item == ChannelMenuItem::Hide && self.pinned
    }
}

pub fn channel_menu_entries(state: ChannelMenuState) -> Vec<MenuEntry<ChannelMenuItem>> {
    let mut entries = vec![
        MenuEntry::Item(ChannelMenuItem::PopOut),
        MenuEntry::Separator,
        MenuEntry::Item(ChannelMenuItem::Notifications),
        MenuEntry::Item(if state.pinned {
            ChannelMenuItem::Unpin
        } else {
            ChannelMenuItem::Pin
        }),
    ];
    if state.can_move {
        entries.push(MenuEntry::Item(ChannelMenuItem::MoveTo));
    }
    if state.in_folder {
        entries.push(MenuEntry::Item(ChannelMenuItem::RemoveFromSection));
    }
    // Nobody shows or hides an archived channel.
    if !state.archived {
        entries.push(MenuEntry::Item(if state.shown {
            ChannelMenuItem::Hide
        } else {
            ChannelMenuItem::Show
        }));
    }
    entries.push(MenuEntry::Separator);
    if state.can_share {
        entries.push(MenuEntry::Item(ChannelMenuItem::ShareChannel));
    }
    if state.admin.can_edit {
        entries.push(MenuEntry::Item(ChannelMenuItem::EditChannel));
    }
    entries.extend([
        MenuEntry::Item(ChannelMenuItem::ManageChannel),
        MenuEntry::Item(ChannelMenuItem::CopyLinkAndEmail),
    ]);
    if state.workflows {
        entries.push(MenuEntry::Item(ChannelMenuItem::Workflows));
    }
    if state.can_leave || state.admin.can_delete || state.archive != ChannelArchive::None {
        entries.push(MenuEntry::Separator);
    }
    if state.can_leave {
        entries.push(MenuEntry::Item(ChannelMenuItem::LeaveChannel));
    }
    match state.archive {
        ChannelArchive::None => {}
        ChannelArchive::Archive => {
            entries.push(MenuEntry::Item(ChannelMenuItem::ArchiveChannel));
        }
        ChannelArchive::Restore => {
            entries.push(MenuEntry::Item(ChannelMenuItem::RestoreChannel));
        }
    }
    if state.admin.can_delete {
        entries.push(MenuEntry::Item(ChannelMenuItem::DeleteChannel));
    }
    entries
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TeamMenuState {
    pub hidden: bool,
    pub can_add_channel: bool,
    pub can_leave: bool,
    /// The organization turned tags off.
    pub tags_off: bool,
    pub owner: OwnerMenu,
}

/// What the menu of a team offers to its owners only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OwnerMenu {
    #[default]
    None,
    Active,
    Archived,
}

pub fn team_menu_entries(state: TeamMenuState) -> Vec<MenuEntry<TeamMenuItem>> {
    let mut entries = Vec::new();
    if state.can_add_channel {
        entries.push(MenuEntry::Item(TeamMenuItem::AddChannel));
    }
    entries.extend([
        MenuEntry::Item(if state.hidden {
            TeamMenuItem::Show
        } else {
            TeamMenuItem::Hide
        }),
        MenuEntry::Separator,
        MenuEntry::Item(TeamMenuItem::ManageTeam),
    ]);
    if !state.tags_off {
        entries.push(MenuEntry::Item(TeamMenuItem::ManageTags));
    }
    entries.push(MenuEntry::Item(TeamMenuItem::CopyLink));
    if state.can_leave {
        entries.push(MenuEntry::Item(TeamMenuItem::Leave));
    }
    if state.owner != OwnerMenu::None {
        entries.push(MenuEntry::Separator);
    }
    match state.owner {
        OwnerMenu::None => {}
        OwnerMenu::Active => entries.extend([
            MenuEntry::Item(TeamMenuItem::Edit),
            MenuEntry::Item(TeamMenuItem::Archive),
            MenuEntry::Item(TeamMenuItem::Delete),
        ]),
        OwnerMenu::Archived => entries.extend([
            MenuEntry::Item(TeamMenuItem::Restore),
            MenuEntry::Item(TeamMenuItem::Delete),
        ]),
    }
    entries
}

pub fn pin_failure(pinned: bool) -> String {
    if pinned {
        app_base::ui_locale::tr("state.channel.pin_failed")
    } else {
        app_base::ui_locale::tr("state.channel.unpin_failed")
    }
}

pub fn channel_visibility_failure(shown: bool) -> String {
    if shown {
        app_base::ui_locale::tr("state.channel.show_failed")
    } else {
        app_base::ui_locale::tr("state.channel.hide_failed")
    }
}

pub fn team_visibility_failure(shown: bool) -> String {
    if shown {
        app_base::ui_locale::tr("state.channel.team_show_failed")
    } else {
        app_base::ui_locale::tr("state.channel.team_hide_failed")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostPinDialog {
    pub title: String,
    pub body: String,
    pub confirm: String,
}

pub fn post_pin_dialog(pin: bool) -> PostPinDialog {
    if pin {
        PostPinDialog {
            title: app_base::ui_locale::tr("state.channel.pin_post_title"),
            body: app_base::ui_locale::tr("state.channel.pin_post_body"),
            confirm: app_base::ui_locale::tr("state.channel.pin"),
        }
    } else {
        PostPinDialog {
            title: app_base::ui_locale::tr("state.channel.unpin_post_title"),
            body: app_base::ui_locale::tr("state.channel.unpin_post_body"),
            confirm: app_base::ui_locale::tr("state.channel.unpin"),
        }
    }
}

pub fn post_pin_notice(pin: bool) -> String {
    if pin {
        app_base::ui_locale::tr("state.channel.post_pinned")
    } else {
        app_base::ui_locale::tr("state.channel.post_unpinned")
    }
}

pub fn post_pin_failure(pin: bool) -> String {
    if pin {
        app_base::ui_locale::tr("state.channel.post_pin_failed")
    } else {
        app_base::ui_locale::tr("state.channel.post_unpin_failed")
    }
}

impl AppState {
    pub fn channel_menu_state(&self, channel_id: &str) -> ChannelMenuState {
        let lock = self.channel_access(channel_id).post_lock;
        let archived = lock == Some(store::ChannelLock::ChannelArchived);
        ChannelMenuState {
            can_move: !self.channel_move_targets(channel_id).is_empty(),
            pinned: self.channel_pinned(channel_id),
            in_folder: self.directory.folder_of(channel_id).is_some_and(|folder| {
                matches!(
                    folder.kind,
                    crate::data::FolderKind::Favorites | crate::data::FolderKind::UserCreated
                )
            }),
            shown: self
                .sidebar
                .teams
                .iter()
                .find(|team| team.channels.iter().any(|channel| channel.id == channel_id))
                .is_none_or(|team| channel_shown(team, channel_id)),
            admin: self.channel_admin(channel_id),
            can_leave: self.channel_access(channel_id).can_leave,
            can_share: self.can_share_channel(channel_id),
            workflows: self.can_set_up_workflows(channel_id) && !archived,
            archive: self.channel_archive(channel_id),
            archived,
        }
    }

    /// `(folder id, name)` of the sections a channel can move to, minus its current one.
    pub fn channel_move_targets(&self, channel_id: &str) -> Vec<(String, String)> {
        self.directory.move_targets_for(channel_id)
    }

    pub fn channel_pinned(&self, channel_id: &str) -> bool {
        self.directory
            .pinned_channels
            .iter()
            .any(|id| id == channel_id)
    }

    pub fn set_channel_pinned(&mut self, channel_id: &str, pinned: bool, cx: &mut Context<Self>) {
        if self.channel_pinned(channel_id) == pinned {
            return;
        }
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let previous = self.directory.pinned_channels.clone();
        let mut changed = previous.clone();
        changed.retain(|id| id != channel_id);
        if pinned {
            changed.push(channel_id.to_owned());
        }
        self.apply_pinned_channels(changed, cx);
        let Some(engine) = engine_or_demo else {
            return;
        };
        let owned_id = channel_id.to_owned();
        self.run_channel_action(
            pin_failure(pinned),
            async move { engine.set_channel_pinned(&owned_id, pinned).await },
            move |state, cx| state.apply_pinned_channels(previous, cx),
            None,
            cx,
        );
    }

    fn apply_pinned_channels(&mut self, channel_ids: Vec<String>, cx: &mut Context<Self>) {
        let _ = self.store.replace_pinned_channels(&channel_ids);
        self.directory.pinned_channels = channel_ids;
        cx.emit(crate::app_state::AppEvent::Sidebar);
        cx.notify();
    }

    pub fn set_channel_shown(&mut self, channel_id: &str, shown: bool, cx: &mut Context<Self>) {
        if !shown && self.channel_pinned(channel_id) {
            self.raise_notice(
                app_base::ui_locale::tr("state.channel.pinned_cannot_hide"),
                None,
                cx,
            );
            return;
        }
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let _ = self.store.set_channel_hidden(channel_id, !shown);
        self.show_changed_teams(cx);
        let Some(engine) = engine_or_demo else {
            return;
        };
        let owned_id = channel_id.to_owned();
        let revert_id = owned_id.clone();
        self.run_channel_action(
            channel_visibility_failure(shown),
            async move { engine.set_channel_shown(&owned_id, shown).await },
            move |state, cx| {
                let _ = state.store.set_channel_hidden(&revert_id, shown);
                state.show_changed_teams(cx);
            },
            None,
            cx,
        );
    }

    pub fn set_team_shown(&mut self, team_id: &str, shown: bool, cx: &mut Context<Self>) {
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let _ = self.store.set_team_hidden(team_id, !shown);
        self.show_changed_teams(cx);
        let Some(engine) = engine_or_demo else {
            return;
        };
        let owned_id = team_id.to_owned();
        let revert_id = owned_id.clone();
        self.run_channel_action(
            team_visibility_failure(shown),
            async move { engine.set_team_shown(&owned_id, shown).await },
            move |state, cx| {
                let _ = state.store.set_team_hidden(&revert_id, shown);
                state.show_changed_teams(cx);
            },
            None,
            cx,
        );
    }

    pub fn copy_channel_link(&mut self, channel_id: &str, cx: &mut Context<Self>) {
        self.with_channel_link(channel_id, LinkUse::Copy, cx);
    }

    pub fn manage_channel_in_browser(&mut self, channel_id: &str, cx: &mut Context<Self>) {
        self.with_channel_link(channel_id, LinkUse::OpenInBrowser, cx);
    }

    fn with_channel_link(&mut self, channel_id: &str, link_use: LinkUse, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.clone() else {
            if self.mode.demo {
                let link = teams_core::channel_link(&teams_core::ChannelAddress {
                    tenant_id: crate::demo::DEMO_TENANT_ID.to_owned(),
                    group_id: self.channel_team_id(channel_id).unwrap_or_default(),
                    channel_id: channel_id.to_owned(),
                    channel_name: self.channel_name(channel_id).unwrap_or_default(),
                    membership_type: None,
                });
                self.use_link(link, link_use, cx);
            }
            return;
        };
        let owned_id = channel_id.to_owned();
        self.link_from(
            async move { engine.channel_link(&owned_id).await },
            link_use,
            cx,
        );
    }

    pub fn copy_team_link(&mut self, team_id: &str, cx: &mut Context<Self>) {
        self.with_team_link(team_id, LinkUse::Copy, cx);
    }

    pub fn manage_team_in_browser(&mut self, team_id: &str, cx: &mut Context<Self>) {
        self.with_team_link(team_id, LinkUse::OpenInBrowser, cx);
    }

    fn with_team_link(&mut self, team_id: &str, link_use: LinkUse, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.clone() else {
            if self.mode.demo {
                let team_thread_id = self.store.team_thread_id(team_id).ok().flatten();
                let link = teams_core::team_link(
                    team_thread_id.as_deref().unwrap_or(team_id),
                    team_id,
                    crate::demo::DEMO_TENANT_ID,
                );
                self.use_link(link, link_use, cx);
            }
            return;
        };
        let owned_id = team_id.to_owned();
        self.link_from(
            async move { engine.team_link(&owned_id).await },
            link_use,
            cx,
        );
    }

    pub fn channel_team_id(&self, channel_id: &str) -> Option<String> {
        self.sidebar.teams.iter().find_map(|team| {
            team.channels
                .iter()
                .any(|channel| channel.id == channel_id)
                .then(|| team.team.id.clone())
        })
    }

    pub fn channel_name(&self, channel_id: &str) -> Option<String> {
        self.sidebar
            .teams
            .iter()
            .flat_map(|team| &team.channels)
            .find(|channel| channel.id == channel_id)
            .map(|channel| channel.name.clone())
    }

    fn use_link(&mut self, link: String, link_use: LinkUse, cx: &mut Context<Self>) {
        match link_use {
            LinkUse::Copy => {
                cx.write_to_clipboard(ClipboardItem::new_string(link));
                self.raise_notice(
                    app_base::ui_locale::tr("state.channel.copied_to_clipboard"),
                    None,
                    cx,
                );
            }
            LinkUse::OpenInBrowser => app_base::open_link::open_url(cx, &link),
        }
    }

    fn link_from(
        &mut self,
        call: impl Future<Output = teams_core::Result<String>> + Send + 'static,
        link_use: LinkUse,
        cx: &mut Context<Self>,
    ) {
        let receiver = crate::runtime::spawn(call);
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(link)) => Ok(link),
                Ok(Err(error)) => Err(crate::notice::short_error(&error)),
                Err(_) => Err(app_base::ui_locale::tr("state.cancelled")),
            };
            this.update(cx, |state, cx| match outcome {
                Ok(link) => state.use_link(link, link_use, cx),
                Err(reason) => state.raise_notice(link_use.failure(&reason), None, cx),
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn run_channel_action(
        &mut self,
        failure: String,
        call: impl Future<Output = teams_core::Result<()>> + Send + 'static,
        revert: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        success: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.run_channel_action_settled(failure, call, revert, |_, _| {}, success, cx);
    }

    /// Like `run_channel_action`, and `succeeded` runs when the call went through, before the
    /// notice: for state that only stood in for the answer.
    pub(crate) fn run_channel_action_settled(
        &mut self,
        failure: String,
        call: impl Future<Output = teams_core::Result<()>> + Send + 'static,
        revert: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        succeeded: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        success: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let receiver = crate::runtime::spawn(call);
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let failed = match receiver.await {
                Ok(Ok(())) => false,
                Ok(Err(error)) => {
                    // The notice says only what failed; the reason goes to the diagnostics log.
                    log.record_debug(format!("{failure}: {error}"));
                    log.record(format!("channel action: {failure}: {error}"));
                    true
                }
                Err(_) => true,
            };
            this.update(cx, |state, cx| {
                if failed {
                    revert(state, cx);
                    state.raise_notice(failure, None, cx);
                } else {
                    succeeded(state, cx);
                    if let Some(text) = success {
                        state.raise_notice(text, None, cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use crate::team_admin::{ChannelAdmin, ChannelArchive};

    use super::{
        ChannelMenuItem, ChannelMenuState, MenuEntry, OwnerMenu, TeamMenuItem, TeamMenuState,
        channel_menu_entries, channel_visibility_failure, pin_failure, post_pin_dialog,
        post_pin_failure, post_pin_notice, team_menu_entries, team_visibility_failure,
    };

    fn labels<Item: Copy>(
        entries: &[MenuEntry<Item>],
        label: impl Fn(Item) -> String,
    ) -> Vec<String> {
        entries
            .iter()
            .map(|entry| match entry {
                MenuEntry::Item(item) => label(*item),
                MenuEntry::Separator => "-".to_owned(),
            })
            .collect()
    }

    /// The entries below "Open in new window", which leads every channel menu.
    fn channel_labels(entries: &[MenuEntry<ChannelMenuItem>]) -> Vec<String> {
        let mut labels: Vec<String> = labels(entries, ChannelMenuItem::label)
            .into_iter()
            .map(|label| label.to_string())
            .collect();
        assert_eq!(
            labels.drain(..2).collect::<Vec<_>>(),
            ["Open in new window", "-"]
        );
        labels
    }

    #[test]
    fn channel_menu_follows_teams_order() {
        let shown = channel_menu_entries(ChannelMenuState {
            pinned: false,
            shown: true,
            ..ChannelMenuState::default()
        });
        assert_eq!(
            channel_labels(&shown),
            [
                "Channel notifications",
                "Pin",
                "Hide",
                "-",
                "Manage channel",
                "Copy link and email"
            ]
        );
        let hidden_pinned = channel_menu_entries(ChannelMenuState {
            pinned: true,
            shown: false,
            ..ChannelMenuState::default()
        });
        assert_eq!(
            channel_labels(&hidden_pinned),
            [
                "Channel notifications",
                "Unpin",
                "Show",
                "-",
                "Manage channel",
                "Copy link and email"
            ]
        );
    }

    #[test]
    fn workflows_stand_below_the_link() {
        let entries = channel_menu_entries(ChannelMenuState {
            workflows: true,
            ..ChannelMenuState::default()
        });
        assert_eq!(
            channel_labels(&entries).split_off(4),
            ["Manage channel", "Copy link and email", "Workflows"]
        );
    }

    #[test]
    fn a_channel_can_move_to_a_chat_folder() {
        let movable = channel_menu_entries(ChannelMenuState {
            shown: true,
            can_move: true,
            ..ChannelMenuState::default()
        });
        assert_eq!(
            channel_labels(&movable)[..4],
            ["Channel notifications", "Pin", "Move to section", "Hide"]
        );
        let in_folder = channel_menu_entries(ChannelMenuState {
            shown: true,
            in_folder: true,
            can_move: true,
            ..ChannelMenuState::default()
        });
        assert_eq!(
            channel_labels(&in_folder)[..5],
            [
                "Channel notifications",
                "Pin",
                "Move to section",
                "Remove from section",
                "Hide"
            ]
        );
    }

    #[test]
    fn a_channel_in_a_chat_folder_can_leave_it() {
        let favorite = channel_menu_entries(ChannelMenuState {
            shown: true,
            in_folder: true,
            ..ChannelMenuState::default()
        });
        assert_eq!(
            channel_labels(&favorite)[..4],
            [
                "Channel notifications",
                "Pin",
                "Remove from section",
                "Hide"
            ]
        );
    }

    #[test]
    fn pinned_channels_cannot_be_hidden() {
        let pinned = ChannelMenuState {
            pinned: true,
            shown: true,
            ..ChannelMenuState::default()
        };
        assert!(pinned.disables(ChannelMenuItem::Hide));
        assert!(!pinned.disables(ChannelMenuItem::Unpin));
        let unpinned = ChannelMenuState {
            pinned: false,
            shown: true,
            ..ChannelMenuState::default()
        };
        assert!(!unpinned.disables(ChannelMenuItem::Hide));
    }

    #[test]
    fn edit_and_delete_appear_only_with_the_rights() {
        let admin = ChannelMenuState {
            pinned: false,
            in_folder: false,
            can_move: false,
            shown: true,
            workflows: false,
            admin: ChannelAdmin {
                can_edit: true,
                can_delete: true,
            },
            can_leave: true,
            can_share: true,
            archive: ChannelArchive::Archive,
            archived: false,
        };
        assert_eq!(
            channel_labels(&channel_menu_entries(admin)),
            [
                "Channel notifications",
                "Pin",
                "Hide",
                "-",
                "Share channel",
                "Edit channel",
                "Manage channel",
                "Copy link and email",
                "-",
                "Leave channel",
                "Archive channel",
                "Delete channel"
            ]
        );
        let archived = ChannelMenuState {
            admin: ChannelAdmin {
                can_edit: false,
                can_delete: true,
            },
            can_leave: false,
            can_share: false,
            archive: ChannelArchive::Restore,
            archived: true,
            ..admin
        };
        let labels = channel_labels(&channel_menu_entries(archived));
        assert!(labels.ends_with(&["Restore channel".to_owned(), "Delete channel".to_owned()]));
        assert!(!labels.contains(&"Hide".to_owned()));
    }

    #[test]
    fn team_menu_switches_between_show_and_hide() {
        let shown = TeamMenuState::default();
        assert_eq!(
            labels(&team_menu_entries(shown), TeamMenuItem::label),
            ["Hide", "-", "Manage team", "Manage tags", "Copy link"]
        );
        let hidden = TeamMenuState {
            hidden: true,
            ..shown
        };
        assert_eq!(
            labels(&team_menu_entries(hidden), TeamMenuItem::label),
            ["Show", "-", "Manage team", "Manage tags", "Copy link"]
        );
        let without_tags = TeamMenuState {
            tags_off: true,
            ..shown
        };
        assert_eq!(
            labels(&team_menu_entries(without_tags), TeamMenuItem::label),
            ["Hide", "-", "Manage team", "Copy link"]
        );
    }

    #[test]
    fn add_channel_leads_the_team_menu_when_the_team_allows_it() {
        let state = TeamMenuState {
            can_add_channel: true,
            ..TeamMenuState::default()
        };
        assert_eq!(
            labels(&team_menu_entries(state), TeamMenuItem::label),
            [
                "Add channel",
                "Hide",
                "-",
                "Manage team",
                "Manage tags",
                "Copy link"
            ]
        );
        let state = TeamMenuState {
            can_leave: true,
            ..TeamMenuState::default()
        };
        assert_eq!(
            labels(&team_menu_entries(state), TeamMenuItem::label),
            [
                "Hide",
                "-",
                "Manage team",
                "Manage tags",
                "Copy link",
                "Leave team"
            ]
        );
    }

    #[test]
    fn only_owners_edit_archive_and_delete_a_team() {
        let of = |owner| {
            let state = TeamMenuState {
                owner,
                ..TeamMenuState::default()
            };
            labels(&team_menu_entries(state), TeamMenuItem::label).split_off(5)
        };
        assert!(of(OwnerMenu::None).is_empty());
        assert_eq!(
            of(OwnerMenu::Active),
            ["-", "Edit team", "Archive team", "Delete team"]
        );
        assert_eq!(
            of(OwnerMenu::Archived),
            ["-", "Restore team", "Delete team"]
        );
    }

    #[test]
    fn post_pin_dialogs_and_notices_use_teams_strings() {
        let unpin = post_pin_dialog(false);
        assert_eq!(unpin.title, "Unpin this message?");
        assert_eq!(
            unpin.body,
            "The message will be unpinned for everyone who views the channel."
        );
        assert_eq!(unpin.confirm, "Unpin");
        let pin = post_pin_dialog(true);
        assert_eq!(pin.title, "Pin in channel");
        assert_eq!(pin.confirm, "Pin");
        assert_eq!(post_pin_notice(true), "Post pinned");
        assert_eq!(post_pin_notice(false), "Post unpinned");
        assert_eq!(post_pin_failure(true), "We couldn't pin the post.");
        assert_eq!(post_pin_failure(false), "We couldn't unpin the post.");
    }

    #[test]
    fn failures_use_teams_strings() {
        assert_eq!(pin_failure(true), "We couldn't pin the channel.");
        assert_eq!(pin_failure(false), "We couldn't unpin the channel.");
        assert_eq!(
            channel_visibility_failure(false),
            "We couldn't hide the channel."
        );
        assert_eq!(team_visibility_failure(true), "We couldn't show the team.");
    }
}
