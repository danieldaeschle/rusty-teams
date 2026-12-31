use crate::channel_menu::OwnerMenu;
use gpui_kit::*;
use store::{ChannelAccess, TeamRights};
use teams_core::{
    ChannelArchiving, ChannelPrivacy, GroupPicture, LeaveTeamOutcome, MAX_CHANNEL_NAME_LENGTH,
    TeamChange, TeamPrivacy,
};

use crate::app_state::{AppState, Selection};

pub fn create_channel_failure() -> String {
    app_base::ui_locale::tr("state.team_admin.create_failed")
}
pub fn edit_channel_failure() -> String {
    app_base::ui_locale::tr("state.team_admin.edit_failed")
}
pub fn channel_name_characters() -> String {
    app_base::ui_locale::tr("state.team_admin.name_characters")
}
pub fn channel_name_edges() -> String {
    app_base::ui_locale::tr("state.team_admin.name_edges")
}
pub fn channel_name_length() -> String {
    app_base::ui_locale::tr("state.team_admin.name_length")
}
const FORBIDDEN_CHARACTERS: &[char] = &[
    '~', '#', '%', '&', '*', '{', '}', '+', '/', '\\', ':', '<', '>', '?', '|', '\'', '"', ',',
];

/// Why Teams would refuse this channel name, `None` when it may be created.
pub fn channel_name_problem(raw: &str) -> Option<String> {
    let name = raw.trim();
    if name.chars().count() > MAX_CHANNEL_NAME_LENGTH {
        return Some(channel_name_length());
    }
    if name.contains(FORBIDDEN_CHARACTERS) || name.contains("..") {
        return Some(channel_name_characters());
    }
    if name.starts_with(['_', '.']) || name.ends_with('.') {
        return Some(channel_name_edges());
    }
    None
}

pub fn can_create_channel(raw: &str) -> bool {
    !raw.trim().is_empty() && channel_name_problem(raw).is_none()
}

pub fn delete_channel_failure(channel_name: &str) -> String {
    app_base::ui_locale::tr_with("state.team_admin.delete_failed", &[("name", channel_name)])
}

pub fn channel_deleted_notice(channel_name: &str) -> String {
    app_base::ui_locale::tr_with("state.team_admin.deleted", &[("name", channel_name)])
}

pub(crate) fn is_archived(team: &store::SidebarTeam) -> bool {
    team.channels.iter().any(|channel| {
        team.channel_access(&channel.id).post_lock == Some(store::ChannelLock::TeamArchived)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelKind {
    General,
    Standard,
    Private,
    Shared,
}

impl ChannelKind {
    pub fn of(general: bool, membership_type: Option<&str>) -> Self {
        match membership_type.map(str::to_ascii_lowercase).as_deref() {
            _ if general => ChannelKind::General,
            Some("private") => ChannelKind::Private,
            Some("shared") => ChannelKind::Shared,
            _ => ChannelKind::Standard,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChannelAdmin {
    pub can_edit: bool,
    pub can_delete: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChannelArchive {
    #[default]
    None,
    Archive,
    Restore,
}

/// Private channels are managed by team owners here, the channel's own owner role is not loaded.
pub fn channel_admin(rights: TeamRights, kind: ChannelKind) -> ChannelAdmin {
    match kind {
        ChannelKind::General | ChannelKind::Shared => ChannelAdmin::default(),
        ChannelKind::Private => ChannelAdmin {
            can_edit: rights.owner,
            can_delete: rights.owner,
        },
        ChannelKind::Standard => ChannelAdmin {
            can_edit: rights.edit_channel,
            can_delete: rights.delete_channel,
        },
    }
}

/// The texts after a change and after a failure.
fn team_change_notices(change: &TeamChange) -> (Option<&'static str>, &'static str) {
    match change {
        TeamChange::Edit { .. } => (None, "state.team.change_failed"),
        TeamChange::Archive { .. } => (
            Some("state.team_admin.team_archived"),
            "state.team_admin.team_archive_failed",
        ),
        TeamChange::Restore => (
            Some("state.team_admin.team_restored"),
            "state.team_admin.team_restore_failed",
        ),
        TeamChange::Delete => (None, "state.team.change_failed"),
    }
}

impl AppState {
    pub fn team_rights(&self, team_id: &str) -> TeamRights {
        self.sidebar
            .teams
            .iter()
            .find(|team| team.team.id == team_id)
            .map(|team| team.rights)
            .unwrap_or_default()
    }

    pub fn team_name(&self, team_id: &str) -> Option<String> {
        self.sidebar
            .teams
            .iter()
            .find(|team| team.team.id == team_id)
            .map(|team| team.team.name.clone())
    }

    /// The owners of the team archive its channels, but not those another team shares with it.
    /// The channel's own owner role is not loaded.
    pub fn channel_archive(&self, channel_id: &str) -> ChannelArchive {
        let lock = self.channel_access(channel_id).post_lock;
        let Some(team_id) = self.channel_team_id(channel_id) else {
            return ChannelArchive::None;
        };
        let general = self.store.team_thread_id(&team_id).ok().flatten();
        let shared_with_team = || {
            let incoming = self.store.incoming_channels(&team_id).unwrap_or_default();
            incoming.iter().any(|(channel, _)| channel.id == channel_id)
        };
        if self.mode.read_only
            || !self.team_rights(&team_id).owner
            || lock == Some(store::ChannelLock::TeamArchived)
            || general.as_deref() == Some(channel_id)
            || shared_with_team()
        {
            ChannelArchive::None
        } else if lock == Some(store::ChannelLock::ChannelArchived) {
            ChannelArchive::Restore
        } else {
            ChannelArchive::Archive
        }
    }

    pub fn archive_channel(
        &mut self,
        channel_id: &str,
        change: ChannelArchiving,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let (done, failed) = match change {
            ChannelArchiving::Archive { .. } => ("archived", "archive_failed"),
            ChannelArchiving::Restore => ("restored", "restore_failed"),
        };
        let text = |key: &str| app_base::ui_locale::tr(&format!("channel_archive.{key}"));
        let channel_id = channel_id.to_owned();
        let Some(engine) = engine else {
            let archived = change != ChannelArchiving::Restore;
            let _ = self.store.set_channel_archived(&channel_id, archived);
            self.reload_sidebar(cx);
            self.raise_notice(text(done), None, cx);
            return;
        };
        self.run_channel_action(
            text(failed),
            async move { engine.archive_channel(&channel_id, change).await },
            |_, _| {},
            Some(text(done)),
            cx,
        );
    }

    pub fn channel_admin(&self, channel_id: &str) -> ChannelAdmin {
        let Some((team, channel)) = self.sidebar.teams.iter().find_map(|team| {
            team.channels
                .iter()
                .find(|channel| channel.id == channel_id)
                .map(|channel| (team, channel))
        }) else {
            return ChannelAdmin::default();
        };
        let general = self
            .store
            .team_thread_id(&team.team.id)
            .ok()
            .flatten()
            .is_some_and(|thread_id| thread_id == channel_id);
        let kind = ChannelKind::of(general, channel.membership_type.as_deref());
        let mut admin = channel_admin(team.rights, kind);
        let lock = team.channel_access(channel_id).post_lock;
        admin.can_edit &= lock != Some(store::ChannelLock::ChannelArchived);
        admin
    }

    pub fn channel_kind(&self, channel_id: &str) -> ChannelKind {
        self.sidebar
            .teams
            .iter()
            .flat_map(|team| &team.channels)
            .find(|channel| channel.id == channel_id)
            .map(|channel| ChannelKind::of(false, channel.membership_type.as_deref()))
            .unwrap_or(ChannelKind::Standard)
    }

    pub fn channel_is_private(&self, channel_id: &str) -> bool {
        self.channel_kind(channel_id) == ChannelKind::Private
    }

    pub fn load_channel_description(
        &self,
        channel_id: &str,
        cx: &mut Context<Self>,
    ) -> Task<Option<String>> {
        let Some(engine) = self.engine.clone() else {
            return Task::ready(None);
        };
        let channel_id = channel_id.to_owned();
        let receiver =
            crate::runtime::spawn(async move { engine.channel_description(&channel_id).await });
        cx.background_spawn(async move { receiver.await.ok().and_then(Result::ok) })
    }

    pub fn refresh_channel_layout(&self, id: &str, cx: &mut Context<Self>) -> Task<bool> {
        let Some(engine) = self.engine.clone() else {
            return Task::ready(false);
        };
        let id = id.to_owned();
        let receiver =
            crate::runtime::spawn(async move { engine.refresh_channel_layout(&id).await });
        cx.background_spawn(async move { matches!(receiver.await, Ok(Ok(()))) })
    }

    pub fn editable_channel_layout(&self, id: &str) -> Option<bool> {
        if self.mode.read_only
            || (!self.mode.demo && self.engine.is_none())
            || !self.channel_admin(id).can_edit
        {
            return None;
        }
        self.store
            .editable_channel_layout(id)
            .ok()
            .flatten()
            .map(|(_, value)| value)
    }

    // A layout confirmation changes no memberships, unread counts or directory entries.
    // Read the current row so an older queued event cannot undo a newer sync.
    pub(crate) fn apply_channel_layout(&mut self, id: &str, cx: &mut Context<Self>) {
        let Ok(Some((_, threaded))) = self.store.editable_channel_layout(id) else {
            self.reload_sidebar_after_sync(cx);
            return;
        };
        let Some(team) = self
            .sidebar
            .teams
            .iter_mut()
            .find(|team| team.channels.iter().any(|channel| channel.id == id))
        else {
            self.reload_sidebar_after_sync(cx);
            return;
        };
        // Invalidate any full sidebar snapshot started before this confirmation.
        self.sidebar_load.local_change();
        let ids = &mut team.threaded_channel_ids;
        if threaded == ids.iter().any(|channel| channel == id) {
            return;
        }
        if threaded {
            ids.push(id.to_owned());
        } else {
            ids.retain(|channel| channel != id);
        }
        cx.emit(crate::app_state::AppEvent::Sidebar);
        cx.notify();
    }

    pub fn channel_layout_saving(&self, id: &str) -> bool {
        self.saving_channel_layouts.contains(id)
    }

    /// True only if the editor can close because the save was accepted.
    #[must_use]
    pub fn set_channel_layout(
        &mut self,
        id: &str,
        threaded: bool,
        details: Option<(Option<String>, Option<String>)>,
        cx: &mut Context<Self>,
    ) -> bool {
        let failure = app_base::ui_locale::tr("channel_dialog.layout_failed");
        if self.editable_channel_layout(id).is_none() {
            self.raise_notice(failure, None, cx);
            return false;
        }
        match self.chat_action_engine(cx) {
            Some(Some(engine)) => {
                let id = id.to_owned();
                let saving = app_base::ui_locale::tr("channel_dialog.layout_saving");
                if !self.saving_channel_layouts.insert(id.clone()) {
                    return false;
                }
                cx.notify();
                self.raise_notice(saving, None, cx);
                let notice = self.notice_count;
                let target = id.clone();
                let combined = details.is_some();
                let description = details
                    .as_ref()
                    .and_then(|(_, description)| description.clone());
                let result = crate::runtime::spawn(async move {
                    if let Some((name, description)) = details {
                        engine
                            .edit_channel(&target, name.as_deref(), description.as_deref())
                            .await?;
                    }
                    Ok::<_, teams_core::Error>(engine.set_channel_layout(&target, threaded).await)
                });
                cx.spawn(async move |this, cx| {
                    let error = match result.await {
                        Ok(Ok(Ok(()))) => None,
                        Ok(Ok(Err(_))) if combined => {
                            Some(app_base::ui_locale::tr("channel_dialog.layout_partial"))
                        }
                        Ok(Err(_)) => Some(edit_channel_failure()),
                        _ => Some(failure),
                    };
                    let _ = this.update(cx, |state, cx| {
                        state.saving_channel_layouts.remove(&id);
                        cx.notify();
                        if error.is_none()
                            && let Some(description) = description
                        {
                            state.keep_channel_description(&id, description, cx);
                        }
                        if state.notice.as_ref().is_some_and(|n| n.id == notice) {
                            state.dismiss_notice(cx);
                        }
                        if let Some(error) = error {
                            state.raise_notice(error, None, cx);
                        }
                    });
                })
                .detach();
            }
            Some(None) => {
                if let Ok(Some((team, _))) = self.store.editable_channel_layout(id)
                    && self
                        .store
                        .save_confirmed_channel_layout(&team, id, threaded)
                        .unwrap_or(false)
                {
                    self.apply_channel_layout(id, cx);
                } else {
                    self.raise_notice(failure, None, cx);
                    return false;
                }
            }
            None => return false,
        }
        true
    }

    pub fn edit_channel(
        &mut self,
        channel_id: &str,
        name: Option<&str>,
        description: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let Some(engine) = engine else {
            if let Some(description) = description {
                self.keep_channel_description(channel_id, description.to_owned(), cx);
            }
            return;
        };
        let saved = description.map(|text| (channel_id.to_owned(), text.to_owned()));
        let (channel_id, name, description) = (
            channel_id.to_owned(),
            name.map(str::to_owned),
            description.map(str::to_owned),
        );
        self.run_channel_action_settled(
            edit_channel_failure(),
            async move {
                engine
                    .edit_channel(&channel_id, name.as_deref(), description.as_deref())
                    .await
            },
            |_, _| {},
            move |state, cx| {
                if let Some((channel_id, description)) = saved {
                    state.keep_channel_description(&channel_id, description, cx);
                }
            },
            None,
            cx,
        );
    }

    pub fn delete_channel(&mut self, channel_id: &str, cx: &mut Context<Self>) {
        let Some(Some(engine)) = self.chat_action_engine(cx) else {
            return;
        };
        let channel_name = self.channel_name(channel_id).unwrap_or_default();
        let general_id = self
            .channel_team_id(channel_id)
            .and_then(|team_id| self.store.team_thread_id(&team_id).ok().flatten());
        let owned_id = channel_id.to_owned();
        let receiver = crate::runtime::spawn(async move { engine.delete_channel(&owned_id).await });
        let channel_id = channel_id.to_owned();
        cx.spawn(async move |this, cx| {
            let deleted = matches!(receiver.await, Ok(Ok(())));
            this.update(cx, |state, cx| {
                if !deleted {
                    state.raise_notice(delete_channel_failure(&channel_name), None, cx);
                    return;
                }
                if state.selection == Some(Selection::Channel(channel_id.clone()))
                    && let Some(general_id) = general_id
                {
                    state.select(Selection::Channel(general_id), cx);
                }
                state.raise_notice(channel_deleted_notice(&channel_name), None, cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn channel_access(&self, channel_id: &str) -> ChannelAccess {
        (self.sidebar.teams.iter())
            .find(|team| team.channels.iter().any(|channel| channel.id == channel_id))
            .map(|team| team.channel_access(channel_id))
            .unwrap_or_default()
    }

    pub fn leave_channel(&mut self, channel_id: &str, cx: &mut Context<Self>) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let channel_name = self.channel_name(channel_id).unwrap_or_default();
        let channel_id = channel_id.to_owned();
        let Some(engine) = engine else {
            let _ = self.store.remove_channel(&channel_id);
            self.after_leaving(cx);
            return;
        };
        let receiver =
            crate::runtime::spawn(async move { engine.leave_channel(&channel_id).await });
        cx.spawn(async move |this, cx| {
            let answer = receiver.await.ok().and_then(Result::ok);
            this.update(cx, |state, cx| match answer {
                Some(LeaveTeamOutcome::Left) => state.after_leaving(cx),
                Some(LeaveTeamOutcome::LastOwner) => {
                    let notice = app_base::ui_locale::tr_with(
                        "state.team_admin.leave_channel_last_owner",
                        &[("channel", &channel_name)],
                    );
                    state.raise_notice(notice, None, cx);
                }
                None => {
                    let notice = app_base::ui_locale::tr("state.team_admin.leave_channel_failed");
                    state.raise_notice(notice, None, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn owner_menu(&self, team_id: &str) -> OwnerMenu {
        let team = self
            .sidebar
            .teams
            .iter()
            .find(|team| team.team.id == team_id);
        let Some(team) = team else {
            return OwnerMenu::None;
        };
        let archived = is_archived(team);
        // Of an archived team only an owner can leave.
        match (team.rights.owner, archived && team.rights.leave) {
            (true, _) => OwnerMenu::Active,
            (_, true) => OwnerMenu::Archived,
            _ => OwnerMenu::None,
        }
    }

    pub fn load_team_description(
        &self,
        team_id: &str,
        cx: &mut Context<Self>,
    ) -> Task<Option<String>> {
        // The General channel has the description of the team.
        match self.store.team_thread_id(team_id).ok().flatten() {
            Some(general) => self.load_channel_description(&general, cx),
            None => Task::ready(None),
        }
    }

    pub fn load_team_privacy(
        &self,
        team_id: &str,
        cx: &mut Context<Self>,
    ) -> Task<Option<TeamPrivacy>> {
        if self.mode.demo {
            return Task::ready(Some(TeamPrivacy::Private));
        }
        let Some(engine) = self.engine.clone() else {
            return Task::ready(None);
        };
        let team_id = team_id.to_owned();
        let receiver = crate::runtime::spawn(async move { engine.team_privacy(&team_id).await });
        let log = self.diagnostics.clone();
        cx.spawn(async move |_, _| match receiver.await {
            Ok(Ok(privacy)) => privacy,
            Ok(Err(error)) => {
                log.record(format!("edit team: privacy failed: {error}"));
                None
            }
            Err(_) => None,
        })
    }

    pub fn set_team_picture(
        &mut self,
        team_id: &str,
        picture: GroupPicture,
        cx: &mut Context<Self>,
    ) {
        if self.team_picture_in_flight(team_id) {
            return;
        }
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let Some(engine) = engine else {
            self.directory.set_avatar(
                &teams_core::team_avatar_key(team_id),
                crate::data::avatar_state_from("image/jpeg", picture.jpeg, false),
            );
            self.release_retired_avatar_textures(cx);
            cx.emit(crate::app_state::AppEvent::Directory);
            cx.notify();
            return;
        };
        let team_id = team_id.to_owned();
        self.pictures_in_flight.insert(team_id.clone());
        let (failed_id, done_id) = (team_id.clone(), team_id.clone());
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.change_picture"),
            async move { engine.set_team_picture(&team_id, picture).await },
            move |state, cx| {
                state.pictures_in_flight.remove(&failed_id);
                cx.notify();
            },
            move |state, cx| {
                state.pictures_in_flight.remove(&done_id);
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    pub fn team_picture_in_flight(&self, team_id: &str) -> bool {
        self.pictures_in_flight.contains(team_id)
    }

    pub fn change_team(&mut self, team_id: &str, change: TeamChange, cx: &mut Context<Self>) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let team_id = team_id.to_owned();
        let Some(engine) = engine else {
            if change == TeamChange::Delete {
                let _ = self.store.remove_team(&team_id);
                self.after_leaving(cx);
            }
            return;
        };
        let (done, failed) = team_change_notices(&change);
        let deleted = change == TeamChange::Delete;
        let receiver =
            crate::runtime::spawn(async move { engine.change_team(&team_id, change).await });
        cx.spawn(async move |this, cx| {
            let changed = matches!(receiver.await, Ok(Ok(())));
            this.update(cx, |state, cx| {
                if changed && deleted {
                    state.after_leaving(cx);
                }
                let notice = if changed { done } else { Some(failed) };
                if let Some(key) = notice {
                    state.raise_notice(app_base::ui_locale::tr(key), None, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn leave_team(&mut self, team_id: &str, cx: &mut Context<Self>) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let team_name = self.team_name(team_id).unwrap_or_default();
        let team_id = team_id.to_owned();
        let Some(engine) = engine else {
            let _ = self.store.remove_team(&team_id);
            self.after_leaving(cx);
            return;
        };
        let receiver = crate::runtime::spawn(async move { engine.leave_team(&team_id).await });
        cx.spawn(async move |this, cx| {
            let answer = receiver.await.ok().and_then(Result::ok);
            this.update(cx, |state, cx| match answer {
                Some(LeaveTeamOutcome::Left) => state.after_leaving(cx),
                Some(LeaveTeamOutcome::LastOwner) => {
                    let notice = app_base::ui_locale::tr_with(
                        "state.team_admin.leave_last_owner",
                        &[("team", &team_name)],
                    );
                    state.raise_notice(notice, None, cx);
                }
                None => {
                    let notice = app_base::ui_locale::tr("state.team_admin.leave_failed");
                    state.raise_notice(notice, None, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// The conversation on screen can be a channel of the team that is gone.
    fn after_leaving(&mut self, cx: &mut Context<Self>) {
        self.reload_sidebar(cx);
        if let Some(Selection::Channel(channel_id)) = &self.selection
            && self.store.channel(channel_id).ok().flatten().is_none()
        {
            self.leave_removed_selection(None, cx);
        }
    }

    pub fn create_channel(
        &mut self,
        team_id: &str,
        name: &str,
        description: &str,
        privacy: ChannelPrivacy,
        cx: &mut Context<Self>,
    ) {
        let Some(Some(engine)) = self.chat_action_engine(cx) else {
            return;
        };
        let (team_id, name, description) =
            (team_id.to_owned(), name.to_owned(), description.to_owned());
        self.run_channel_action(
            create_channel_failure(),
            async move {
                engine
                    .create_channel(&team_id, &name, &description, privacy)
                    .await
            },
            |_, _| {},
            None,
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use teams_core::MAX_CHANNEL_NAME_LENGTH;

    use store::TeamRights;

    use super::{
        ChannelAdmin, ChannelKind, can_create_channel, channel_admin, channel_name_characters,
        channel_name_edges, channel_name_length, channel_name_problem,
    };

    #[test]
    fn channel_names_follow_the_teams_rules() {
        assert!(can_create_channel(" Planning 2027 "));
        assert!(!can_create_channel("   "));
        assert!(!can_create_channel(
            &"a".repeat(MAX_CHANNEL_NAME_LENGTH + 1)
        ));
        assert_eq!(
            channel_name_problem(&"a".repeat(MAX_CHANNEL_NAME_LENGTH + 1)),
            Some(channel_name_length())
        );
        assert_eq!(channel_name_problem("Q&A"), Some(channel_name_characters()));
        assert_eq!(
            channel_name_problem("a..b"),
            Some(channel_name_characters())
        );
        assert_eq!(channel_name_problem("_drafts"), Some(channel_name_edges()));
        assert_eq!(channel_name_problem("notes."), Some(channel_name_edges()));
        assert_eq!(channel_name_problem("Release notes"), None);
    }

    #[test]
    fn channel_admin_follows_the_team_rights_and_channel_kind() {
        let member = TeamRights {
            edit_channel: true,
            delete_channel: false,
            ..TeamRights::default()
        };
        assert_eq!(
            channel_admin(member, ChannelKind::Standard),
            ChannelAdmin {
                can_edit: true,
                can_delete: false
            }
        );
        assert_eq!(
            channel_admin(member, ChannelKind::Private),
            ChannelAdmin::default()
        );
        let owner = TeamRights {
            owner: true,
            edit_channel: true,
            delete_channel: true,
            ..TeamRights::default()
        };
        assert_eq!(
            channel_admin(owner, ChannelKind::General),
            ChannelAdmin::default()
        );
        assert_eq!(
            channel_admin(owner, ChannelKind::Private),
            ChannelAdmin {
                can_edit: true,
                can_delete: true
            }
        );
        assert_eq!(
            ChannelKind::of(false, Some("Private")),
            ChannelKind::Private
        );
        assert_eq!(
            ChannelKind::of(true, Some("standard")),
            ChannelKind::General
        );
        assert_eq!(ChannelKind::of(false, None), ChannelKind::Standard);
    }
}
