//! What the owners of a team allow its members and guests, on the page of the team.

use std::collections::HashSet;

use gpui_kit::*;
use teams_core::{GiphyRating, JoinCodeRequest, TeamPermission, TeamSettingChange, TeamSettings};

use crate::app_state::AppState;
use crate::manage_team::{ManageTeam, MembersLoad, can_change_team_members};
use crate::page_news::PageNews;
use crate::runtime;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SettingsLoad {
    #[default]
    Loading,
    Loaded(TeamSettings),
    Failed,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum JoinCodeLoad {
    #[default]
    Loading,
    /// `None` while the team has no code.
    Loaded(Option<String>),
    Failed,
}

/// One control of the tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TeamSettingKey {
    Members(TeamPermission),
    Guests(TeamPermission),
    GiphyRating,
    GeneralChannelPosting,
}

impl From<TeamSettingChange> for TeamSettingKey {
    fn from(change: TeamSettingChange) -> Self {
        match change {
            TeamSettingChange::Members(permission, _) => TeamSettingKey::Members(permission),
            TeamSettingChange::Guests(permission, _) => TeamSettingKey::Guests(permission),
            TeamSettingChange::GiphyRating(_) => TeamSettingKey::GiphyRating,
            TeamSettingChange::GeneralChannelPosting(_) => TeamSettingKey::GeneralChannelPosting,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TeamSettingsPage {
    pub load: SettingsLoad,
    pub code: JoinCodeLoad,
    pub on_the_way: HashSet<TeamSettingKey>,
    /// How many changes were made here: what was read before one is old.
    changes: usize,
    code_changes: usize,
    code_on_the_way: bool,
}

impl ManageTeam {
    /// Only the owners have this tab.
    pub fn shows_settings(&self, my_user_id: Option<&str>) -> bool {
        matches!(
            &self.members,
            MembersLoad::Loaded(members) if can_change_team_members(members, my_user_id)
        )
    }
}

fn demo_settings() -> TeamSettings {
    use TeamPermission as P;
    TeamSettings {
        members: HashSet::from([
            P::CreateChannels,
            P::CreatePrivateChannels,
            P::AddApps,
            P::ChangeTabs,
            P::OwnersDeleteMessages,
            P::DeleteMessages,
            P::EditMessages,
            P::MentionTeam,
            P::MentionChannels,
            P::Giphy,
            P::Stickers,
            P::Memes,
        ]),
        guests: HashSet::new(),
        giphy_rating: GiphyRating::Moderate,
    }
}

impl AppState {
    pub(crate) fn load_team_settings(&mut self, cx: &mut Context<Self>) {
        let demo = self.mode.demo;
        let engine = self.engine.clone();
        let Some(open) = self.manage_team.as_mut() else {
            return;
        };
        let team_id = open.team_id.clone();
        let changes = open.settings.changes;
        let Some(engine) = engine.filter(|_| !demo) else {
            // Changes made in the demo stay while the page is open.
            if open.settings.load == SettingsLoad::Loading {
                open.settings.load = if demo {
                    SettingsLoad::Loaded(demo_settings())
                } else {
                    SettingsLoad::Failed
                };
                open.settings.code = JoinCodeLoad::Loaded(demo.then(|| "k7m2xq9".to_owned()));
            }
            self.changed(cx);
            return;
        };
        self.request_join_code(JoinCodeRequest::Read, cx);
        let lookup = team_id.clone();
        let receiver = runtime::spawn(async move { engine.team_settings(&lookup).await });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let loaded = match receiver.await {
                Ok(Ok(settings)) => Some(settings),
                Ok(Err(error)) => {
                    log.record(format!("manage team: settings failed: {error}"));
                    None
                }
                Err(_) => None,
            };
            this.update(cx, |state, cx| {
                let open = state.manage_team.as_mut();
                let Some(open) = open.filter(|open| open.team_id == team_id) else {
                    return;
                };
                let shown = &mut open.settings;
                match loaded {
                    Some(_) if shown.changes != changes => return,
                    Some(settings) => shown.load = SettingsLoad::Loaded(settings),
                    None if shown.load == SettingsLoad::Loading => {
                        shown.load = SettingsLoad::Failed
                    }
                    None => return,
                }
                state.changed(cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn change_team_setting(&mut self, change: TeamSettingChange, cx: &mut Context<Self>) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let Some(open) = self.manage_team.as_mut() else {
            return;
        };
        let SettingsLoad::Loaded(settings) = &mut open.settings.load else {
            return;
        };
        let undo = settings.undo(change);
        let key = TeamSettingKey::from(change);
        if undo == change || open.settings.on_the_way.contains(&key) {
            return;
        }
        settings.apply(change);
        let Some(engine) = engine else {
            self.changed(cx);
            return;
        };
        open.settings.on_the_way.insert(key);
        open.settings.changes += 1;
        let team_id = open.team_id.clone();
        self.changed(cx);
        let team = team_id.clone();
        let receiver =
            runtime::spawn(async move { engine.change_team_setting(&team, change).await });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let answer = receiver.await;
            if let Ok(Err(error)) = &answer {
                log.record(format!("manage team: setting failed: {error}"));
            }
            let failed = !matches!(answer, Ok(Ok(())));
            this.update(cx, |state, cx| {
                let open = state.manage_team.as_mut();
                if let Some(open) = open.filter(|open| open.team_id == team_id) {
                    open.settings.on_the_way.remove(&key);
                    if let SettingsLoad::Loaded(settings) = &mut open.settings.load
                        && failed
                    {
                        settings.apply(undo);
                    }
                }
                if failed {
                    let notice = app_base::ui_locale::tr("state.team.change_failed");
                    state.raise_notice(notice, None, cx);
                }
                state.changed(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Makes a new code for joining the team, or takes it away.
    pub fn change_join_code(&mut self, request: JoinCodeRequest, cx: &mut Context<Self>) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        if engine.is_some() {
            self.request_join_code(request, cx);
            return;
        }
        if let Some(open) = self.manage_team.as_mut() {
            let code = (request == JoinCodeRequest::New).then(|| "p4w8zt3".to_owned());
            open.settings.code = JoinCodeLoad::Loaded(code.clone());
            self.tell_page(PageNews::TeamCode(code), cx);
        }
        self.changed(cx);
    }

    fn request_join_code(&mut self, request: JoinCodeRequest, cx: &mut Context<Self>) {
        let (Some(engine), Some(open)) = (self.engine.clone(), self.manage_team.as_mut()) else {
            return;
        };
        let read = request == JoinCodeRequest::Read;
        let page = &mut open.settings;
        if page.code_on_the_way {
            return;
        }
        let before = page.code.clone();
        if !read {
            page.code_changes += 1;
            page.code_on_the_way = true;
            page.code = JoinCodeLoad::Loading;
        }
        let changes = page.code_changes;
        let team_id = open.team_id.clone();
        self.changed(cx);
        let lookup = team_id.clone();
        let receiver = runtime::spawn(async move { engine.team_join_code(&lookup, request).await });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let answer = receiver.await;
            if let Ok(Err(error)) = &answer {
                log.record(format!("manage team: team code failed: {error}"));
            }
            this.update(cx, |state, cx| {
                let mut changed = false;
                let code = match answer {
                    Ok(Ok(code)) => {
                        changed = !read;
                        JoinCodeLoad::Loaded(code)
                    }
                    _ if read => JoinCodeLoad::Failed,
                    _ => {
                        let notice = app_base::ui_locale::tr("state.team.change_failed");
                        state.raise_notice(notice, None, cx);
                        before
                    }
                };
                let open = state.manage_team.as_mut();
                let same = |open: &&mut ManageTeam| {
                    open.team_id == team_id && open.settings.code_changes == changes
                };
                if let Some(open) = open.filter(same) {
                    open.settings.code = code.clone();
                    open.settings.code_on_the_way = false;
                    if let JoinCodeLoad::Loaded(code) = code
                        && changed
                    {
                        state.tell_page(PageNews::TeamCode(code), cx);
                    }
                }
                state.changed(cx);
            })
            .ok();
        })
        .detach();
    }
}
