use std::sync::{Arc, Mutex};

use store::{ChannelLayoutRecord, ChannelRecord, ChannelTabRecord, TeamLayoutRecord, TeamRecord};
use teams_core::{
    BoxFuture, ChannelPrivacy, ChatFolder, ChatSection, ChatSectionSettings, CoreEvent, Error,
    FolderChange, FolderKind, FolderSort, FolderSource, Result, SyncConfig, SyncEngine,
};

use super::common::*;
use super::presence::ids;

pub(crate) struct FakeFolders {
    pub(crate) state: Mutex<Vec<ChatFolder>>,
    pub(crate) channels: Vec<String>,
    pub(crate) layout: Vec<TeamLayoutRecord>,
    pub(crate) listing: Vec<chatsvc::ListedTeam>,
    pub(crate) settings: ChatSectionSettings,
    pub(crate) folders_fail: bool,
    pub(crate) layout_fail: bool,
    pub(crate) copy_blocks: Vec<(String, bool)>,
    pub(crate) change_fail_after_apply: std::sync::atomic::AtomicBool,
    pub(crate) team_order: Mutex<Option<Vec<(String, i64)>>>,
    pub(crate) calls: Mutex<Vec<String>>,
    /// Held by a folder read from its snapshot until the test releases it, so the answer is
    /// older than anything written meanwhile.
    pub(crate) slow_read: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    /// The same for a team layout read.
    pub(crate) slow_layout: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    /// The same for a channel hide.
    pub(crate) slow_hide: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    /// The same for a section collapse or expand.
    pub(crate) slow_expand: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    /// The same for a move, which answers with the sections of its snapshot.
    pub(crate) slow_move: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    /// The same for a settings read, which answers with the skin tone of its snapshot.
    pub(crate) slow_settings: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    pub(crate) skin_tone: Mutex<Option<u8>>,
    pub(crate) read_skin_tone: Mutex<Option<u8>>,
}
impl FakeFolders {
    pub(crate) fn new() -> Arc<Self> {
        let folder = |id: &str, kind, items: &[&str]| ChatFolder {
            id: id.to_owned(),
            name: id.to_owned(),
            kind,
            expanded: true,
            sort_type: None,
            unread_only: false,
            conversation_ids: ids(items),
            emoji: None,
        };
        Arc::new(FakeFolders {
            state: Mutex::new(vec![
                folder("fav", FolderKind::Favorites, &["a", "b"]),
                folder("work", FolderKind::UserCreated, &["c"]),
            ]),
            channels: ids(&["ch1", "ch2"]),
            layout: Vec::new(),
            listing: Vec::new(),
            settings: ChatSectionSettings::default(),
            folders_fail: false,
            layout_fail: false,
            copy_blocks: Vec::new(),
            change_fail_after_apply: std::sync::atomic::AtomicBool::new(false),
            team_order: Mutex::new(Some(Vec::new())),
            calls: Mutex::new(Vec::new()),
            slow_read: Mutex::new(None),
            slow_layout: Mutex::new(None),
            slow_hide: Mutex::new(None),
            slow_expand: Mutex::new(None),
            slow_move: Mutex::new(None),
            slow_settings: Mutex::new(None),
            skin_tone: Mutex::new(None),
            read_skin_tone: Mutex::new(None),
        })
    }
}
impl FolderSource for FakeFolders {
    fn folders(&self) -> BoxFuture<'_, Result<Vec<ChatFolder>>> {
        Box::pin(async {
            if self.folders_fail {
                return Err(Error::Folders("folders down".to_owned()));
            }
            let snapshot = self.state.lock().unwrap().clone();
            let release = self.slow_read.lock().unwrap().take();
            if let Some(release) = release {
                let _ = release.await;
            }
            Ok(snapshot)
        })
    }

    fn pinned_channels(&self) -> BoxFuture<'_, Result<Vec<String>>> {
        Box::pin(async { Ok(self.channels.clone()) })
    }

    fn team_layout(&self) -> BoxFuture<'_, Result<teams_core::TeamLayoutAnswer>> {
        Box::pin(async {
            if self.layout_fail {
                return Err(Error::Folders("layout down".to_owned()));
            }
            let release = self.slow_layout.lock().unwrap().take();
            if let Some(release) = release {
                let _ = release.await;
            }
            Ok(teams_core::TeamLayoutAnswer {
                teams: self.layout.clone(),
                copy_blocks: self.copy_blocks.clone(),
                about: Default::default(),
            })
        })
    }

    fn team_listing(&self) -> BoxFuture<'_, Result<Vec<chatsvc::ListedTeam>>> {
        Box::pin(async { Ok(self.listing.clone()) })
    }

    fn section_settings(&self) -> BoxFuture<'_, Result<ChatSectionSettings>> {
        Box::pin(async {
            *self.read_skin_tone.lock().unwrap() = *self.skin_tone.lock().unwrap();
            let release = self.slow_settings.lock().unwrap().take();
            if let Some(release) = release {
                let _ = release.await;
            }
            Ok(self.settings)
        })
    }

    fn preferred_skin_tone(&self) -> Option<u8> {
        *self.read_skin_tone.lock().unwrap()
    }

    fn set_skin_tone(&self, tone: u8) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            *self.skin_tone.lock().unwrap() = Some(tone);
            Ok(())
        })
    }

    fn teams_order(&self) -> BoxFuture<'_, Result<Vec<(String, i64)>>> {
        Box::pin(async {
            self.team_order
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| Error::Folders("order down".to_owned()))
        })
    }

    fn set_section_enabled(
        &self,
        section: ChatSection,
        enabled: bool,
    ) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push(format!("section {section:?} {enabled}"));
            Ok(())
        })
    }

    fn set_folder_expanded<'a>(
        &'a self,
        folder_id: &'a str,
        expanded: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push(format!("expanded {folder_id} {expanded}"));
            let release = self.slow_expand.lock().unwrap().take();
            if let Some(release) = release {
                let _ = release.await;
            }
            Ok(())
        })
    }

    fn move_to_folder<'a>(
        &'a self,
        conversation_id: &'a str,
        target_folder_id: &'a str,
        _index: Option<usize>,
    ) -> BoxFuture<'a, Result<Vec<ChatFolder>>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push(format!("move {conversation_id} {target_folder_id}"));
            let answer = {
                let mut state = self.state.lock().unwrap();
                for folder in state
                    .iter_mut()
                    .filter(|folder| folder.kind == FolderKind::UserCreated)
                {
                    folder.conversation_ids.retain(|id| id != conversation_id);
                }
                state
                    .iter_mut()
                    .find(|folder| folder.id == target_folder_id)
                    .unwrap()
                    .conversation_ids
                    .push(conversation_id.to_owned());
                state.clone()
            };
            let release = self.slow_move.lock().unwrap().take();
            if let Some(release) = release {
                let _ = release.await;
            }
            Ok(answer)
        })
    }

    fn remove_from_folder<'a>(
        &'a self,
        conversation_id: &'a str,
        folder_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ChatFolder>>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push(format!("remove {conversation_id} {folder_id}"));
            let mut state = self.state.lock().unwrap();
            state
                .iter_mut()
                .find(|folder| folder.id == folder_id)
                .unwrap()
                .conversation_ids
                .retain(|id| id != conversation_id);
            Ok(state.clone())
        })
    }

    fn change_folders(&self, change: FolderChange) -> BoxFuture<'_, Result<Vec<ChatFolder>>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!("{change:?}"));
            let mut state = self.state.lock().unwrap();
            match change {
                FolderChange::Create { name, emoji } => state.push(ChatFolder {
                    id: name.clone(),
                    name,
                    kind: FolderKind::UserCreated,
                    expanded: true,
                    sort_type: None,
                    unread_only: false,
                    conversation_ids: Vec::new(),
                    emoji,
                }),
                FolderChange::Rename {
                    folder_id,
                    name,
                    emoji,
                } => {
                    let folder = state
                        .iter_mut()
                        .find(|folder| folder.id == folder_id)
                        .unwrap();
                    if let Some(name) = name {
                        folder.name = name;
                    }
                    if let Some(emoji) = emoji {
                        folder.emoji = emoji;
                    }
                }
                FolderChange::Delete { folder_id } => state.retain(|folder| folder.id != folder_id),
                FolderChange::Move {
                    folder_id,
                    target_folder_id,
                } => {
                    let source = state
                        .iter()
                        .position(|folder| folder.id == folder_id)
                        .unwrap();
                    let target = state
                        .iter()
                        .position(|folder| folder.id == target_folder_id)
                        .unwrap();
                    state.swap(source, target);
                }
                FolderChange::Sort { folder_id, sort } => {
                    state
                        .iter_mut()
                        .find(|folder| folder.id == folder_id)
                        .unwrap()
                        .sort_type = Some(sort.server_value().to_owned());
                }
                FolderChange::View {
                    folder_id,
                    unread_only,
                } => {
                    state
                        .iter_mut()
                        .find(|folder| folder.id == folder_id)
                        .unwrap()
                        .unread_only = unread_only;
                }
            }
            if self
                .change_fail_after_apply
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(Error::Folders("write failed after apply".to_owned()));
            }
            Ok(state.clone())
        })
    }

    fn set_channel_pinned<'a>(
        &'a self,
        channel_id: &'a str,
        pinned: bool,
    ) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push(format!("pin channel {channel_id} {pinned}"));
            let mut channel_ids = self.channels.clone();
            channel_ids.retain(|id| id != channel_id);
            if pinned {
                channel_ids.push(channel_id.to_owned());
            }
            Ok(channel_ids)
        })
    }

    fn set_channel_shown<'a>(
        &'a self,
        target: chatsvc::ChannelTarget<'a>,
        own_user_id: &'a str,
        shown: bool,
        _now_ms: i64,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!(
                "show channel {} general={} {:?} {own_user_id} {shown}",
                target.channel_id, target.general, target.kind
            ));
            let release = self.slow_hide.lock().unwrap().take();
            if let Some(release) = release {
                let _ = release.await;
            }
            Ok(())
        })
    }

    fn set_team_shown<'a>(
        &'a self,
        team_thread_id: &'a str,
        shown: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push(format!("show team {team_thread_id} {shown}"));
            Ok(())
        })
    }

    fn create_channel<'a>(
        &'a self,
        channel: chatsvc::NewChannel<'a>,
        mailbox: chatsvc::Mailbox<'a>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!(
                "create {} {} {} '{}' {:?} {}@{}",
                channel.team_thread_id,
                channel.group_id,
                channel.name,
                channel.description,
                channel.privacy,
                mailbox.object_id,
                mailbox.tenant_id
            ));
            Ok(())
        })
    }

    fn create_team<'a>(
        &'a self,
        team: chatsvc::NewTeam<'a>,
    ) -> BoxFuture<'a, Result<chatsvc::CreateTeamOutcome>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!(
                "create team {} '{}' {:?} {}",
                team.name, team.description, team.privacy, team.check_name
            ));
            Ok(chatsvc::CreateTeamOutcome::Created {
                team_thread_id: "19:new@thread.tacv2".into(),
                group_id: Some("alpha".into()),
            })
        })
    }

    fn set_channel_layout<'a>(
        &'a self,
        channel: chatsvc::ExistingChannel<'a>,
        threaded: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!(
                "layout {} {} {threaded}",
                channel.team_thread_id, channel.channel_id
            ));
            if self.layout.is_empty() {
                return Err(Error::Unsupported("unconfirmed"));
            }
            Ok(())
        })
    }

    fn update_channel<'a>(
        &'a self,
        channel: chatsvc::ExistingChannel<'a>,
        edit: chatsvc::ChannelEdit<'a>,
        _mailbox: chatsvc::Mailbox<'a>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!(
                "edit {} {} {:?} '{}' {:?}",
                channel.team_thread_id,
                channel.channel_id,
                channel.substrate_group_id,
                edit.name.unwrap_or_default(),
                edit.description
            ));
            Ok(())
        })
    }

    fn delete_channel<'a>(
        &'a self,
        channel: chatsvc::ExistingChannel<'a>,
        _mailbox: chatsvc::Mailbox<'a>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!(
                "delete {} {}",
                channel.team_thread_id, channel.channel_id
            ));
            Ok(())
        })
    }

    fn linked_folders<'a>(
        &'a self,
        _channel_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<chatsvc::LinkedFolder>>> {
        Box::pin(async move {
            Ok(["Class Materials", "Gone"]
                .map(|title| chatsvc::LinkedFolder {
                    title: title.to_owned(),
                    web_url: format!("https://contoso.sharepoint.com/sites/Biology/{title}"),
                })
                .to_vec())
        })
    }

    fn share_channel<'a>(
        &'a self,
        channel: chatsvc::SharedChannel<'a>,
        with: &'a chatsvc::ChannelShare,
    ) -> BoxFuture<'a, Result<Vec<chatsvc::ShareRefusal>>> {
        Box::pin(async move {
            let of = (
                channel.team_group_id,
                channel.substrate_group_id,
                channel.tenant_id,
            );
            self.calls.lock().unwrap().push(format!("{of:?} {with:?}"));
            Ok(Vec::new())
        })
    }

    fn archive_channel<'a>(
        &'a self,
        group_id: &'a str,
        channel_id: &'a str,
        change: chatsvc::ChannelArchiving,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let call = format!("{group_id} {channel_id} {change:?}");
            self.calls.lock().unwrap().push(call);
            Ok(())
        })
    }

    fn change_team<'a>(
        &'a self,
        team_thread_id: &'a str,
        group_id: &'a str,
        change: &'a chatsvc::TeamChange,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let call = format!("change {team_thread_id} {group_id} {change:?}");
            self.calls.lock().unwrap().push(call);
            Ok(())
        })
    }

    fn set_team_picture<'a>(
        &'a self,
        team_thread_id: &'a str,
        group_id: &'a str,
        jpeg: &'a [u8],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let call = format!("picture {team_thread_id} {group_id} {}", jpeg.len());
            self.calls.lock().unwrap().push(call);
            Ok(())
        })
    }

    fn leave_team<'a>(
        &'a self,
        team_thread_id: &'a str,
        group_id: &'a str,
        my_user_id: &'a str,
    ) -> BoxFuture<'a, Result<chatsvc::LeaveTeamOutcome>> {
        Box::pin(async move {
            let mut calls = self.calls.lock().unwrap();
            let refused = !calls.iter().any(|call| call.starts_with("leave"));
            calls.push(format!("leave {team_thread_id} {group_id} {my_user_id}"));
            Ok(if refused {
                chatsvc::LeaveTeamOutcome::LastOwner
            } else {
                chatsvc::LeaveTeamOutcome::Left
            })
        })
    }
}
#[tokio::test]
async fn channel_pin_and_show_hide_go_through_the_source_and_cache() {
    let fake = Arc::new(Fake::default());
    let source = FakeFolders::new();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    store_alpha_team(&engine);
    let mut events = engine.subscribe();

    engine.set_channel_pinned("ch3", true).await.unwrap();
    assert_eq!(
        engine.pinned_channels().unwrap(),
        ids(&["ch1", "ch2", "ch3"])
    );
    assert_eq!(events.try_recv().unwrap(), CoreEvent::FoldersChanged);
    engine.set_channel_pinned("ch1", false).await.unwrap();
    assert_eq!(engine.pinned_channels().unwrap(), ids(&["ch2"]));

    engine
        .set_channel_shown("19:secret@thread.tacv2", false)
        .await
        .unwrap();
    engine
        .set_channel_shown("19:general@thread.tacv2", false)
        .await
        .unwrap();
    engine.set_team_shown("alpha", false).await.unwrap();
    let team = engine.store().sidebar().unwrap().teams.remove(0);
    assert!(team.hidden);
    assert_eq!(team.hidden_channel_ids.len(), 2);
    let calls = source.calls.lock().unwrap().clone();
    assert_eq!(
        calls[2..],
        [
            format!("show channel 19:secret@thread.tacv2 general=false Private {ME} false"),
            format!("show channel 19:general@thread.tacv2 general=true Standard {ME} false"),
            "show team 19:general@thread.tacv2 false".to_owned(),
        ]
    );
}
#[tokio::test]
async fn channel_and_team_links_use_the_cached_tenant() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, SyncConfig::default());
    store_alpha_team(&engine);
    engine
        .store()
        .set_meta("me_home_tenant_id", "tenant-1")
        .unwrap();

    assert_eq!(
        engine.channel_link("19:secret@thread.tacv2").await.unwrap(),
        "https://teams.cloud.microsoft/l/channel/19%3Asecret%40thread.tacv2/Secret?groupId=alpha&tenantId=tenant-1&ngc=true"
    );
    assert_eq!(
        engine.team_link("alpha").await.unwrap(),
        "https://teams.cloud.microsoft/l/team/19%3Ageneral%40thread.tacv2/conversations?groupId=alpha&tenantId=tenant-1"
    );
}
#[tokio::test]
async fn folder_create_rename_move_and_delete_update_the_cache() {
    let fake = Arc::new(Fake::default());
    let source = FakeFolders::new();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    engine.refresh_folders().await.unwrap();
    let mut events = engine.subscribe();
    let names = |engine: &SyncEngine<_>| -> Vec<String> {
        engine
            .chat_folders()
            .unwrap()
            .into_iter()
            .map(|folder| folder.name)
            .collect()
    };

    engine
        .change_folders(FolderChange::Create {
            name: "todo".into(),
            emoji: Some("launch".into()),
        })
        .await
        .unwrap();
    assert_eq!(names(&engine), ["fav", "work", "todo"]);
    assert_eq!(
        engine.chat_folders().unwrap()[2].emoji.as_deref(),
        Some("launch")
    );
    assert_eq!(events.try_recv().unwrap(), CoreEvent::FoldersChanged);

    engine
        .change_folders(FolderChange::Rename {
            folder_id: "todo".into(),
            name: Some("later".into()),
            emoji: Some(Some("star".into())),
        })
        .await
        .unwrap();
    assert_eq!(
        engine.chat_folders().unwrap()[2].emoji.as_deref(),
        Some("star")
    );
    engine
        .change_folders(FolderChange::Move {
            folder_id: "todo".into(),
            target_folder_id: "work".into(),
        })
        .await
        .unwrap();
    assert_eq!(names(&engine), ["fav", "later", "work"]);

    engine
        .change_folders(FolderChange::Delete {
            folder_id: "work".into(),
        })
        .await
        .unwrap();
    assert_eq!(names(&engine), ["fav", "later"]);
    assert_eq!(source.calls.lock().unwrap().len(), 4);
}
#[tokio::test]
async fn folder_sort_is_cached_and_announced() {
    let fake = Arc::new(Fake::default());
    let source = FakeFolders::new();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    engine.refresh_folders().await.unwrap();
    let mut events = engine.subscribe();

    engine
        .change_folders(FolderChange::Sort {
            folder_id: "work".into(),
            sort: FolderSort::MostRecent,
        })
        .await
        .unwrap();

    let folders = engine.chat_folders().unwrap();
    assert_eq!(folders[1].sort_type.as_deref(), Some("MostRecent"));
    assert_eq!(
        FolderSort::of(folders[1].sort_type.as_deref()),
        FolderSort::MostRecent
    );
    assert_eq!(
        FolderSort::of(folders[0].sort_type.as_deref()),
        FolderSort::Custom
    );
    assert_eq!(events.try_recv().unwrap(), CoreEvent::FoldersChanged);
}

#[test]
fn folder_sort_reads_teams_values_and_remaps_unread_first() {
    assert_eq!(FolderSort::of(None), FolderSort::Custom);
    assert_eq!(
        FolderSort::of(Some("UserDefinedCustomOrder")),
        FolderSort::Custom
    );
    assert_eq!(FolderSort::of(Some("MostRecent")), FolderSort::MostRecent);
    assert_eq!(
        FolderSort::of(Some("UnreadThenMostRecent")),
        FolderSort::MostRecent
    );
    assert_eq!(FolderSort::of(Some("NameAlphabetical")), FolderSort::Custom);
    assert_eq!(FolderSort::of(Some("UnreadOnly")), FolderSort::Custom);
}

#[tokio::test]
async fn a_section_created_during_a_slow_folder_read_survives_it() {
    let fake = Arc::new(Fake::default());
    let source = FakeFolders::new();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    engine.refresh_folders().await.unwrap();
    let names = |engine: &SyncEngine<_>| -> Vec<String> {
        engine
            .chat_folders()
            .unwrap()
            .into_iter()
            .map(|folder| folder.name)
            .collect()
    };

    let (release, held) = tokio::sync::oneshot::channel();
    *source.slow_read.lock().unwrap() = Some(held);
    let refresh = engine.refresh_folders();
    let create = async {
        engine
            .change_folders(FolderChange::Create {
                name: "todo".into(),
                emoji: None,
            })
            .await
            .unwrap();
        release.send(()).unwrap();
    };
    let (refreshed, ()) = tokio::join!(refresh, create);
    refreshed.unwrap();

    assert_eq!(names(&engine), ["fav", "work", "todo"]);
}
const GENERAL: &str = "19:general@thread.tacv2";
const SECRET: &str = "19:secret@thread.tacv2";

/// Team alpha as the server lists it: a tab in General, the second channel hidden or not.
fn alpha_layout(secret_hidden: bool) -> Vec<TeamLayoutRecord> {
    let channel = |channel_id: &str, general: bool, hidden: bool| ChannelLayoutRecord {
        substrate_group_id: None,
        threaded: false,
        external_members: false,
        access: Default::default(),
        channel_id: channel_id.into(),
        general,
        hidden,
        tabs: if general {
            vec![ChannelTabRecord {
                tab_id: "tab-1".into(),
                name: "Wiki".into(),
                definition_id: "com.microsoft.teamspace.tab.wiki".into(),
                open_url: None,
            }]
        } else {
            Vec::new()
        },
        notifications: Default::default(),
    };
    vec![TeamLayoutRecord {
        copy_blocked: false,
        rights: Default::default(),
        team_id: "alpha".into(),
        hidden: false,
        channels: vec![
            channel(GENERAL, true, false),
            channel(SECRET, false, secret_hidden),
        ],
    }]
}

#[tokio::test]
async fn a_channel_hidden_during_a_slow_team_layout_read_stays_hidden() {
    let fake = Arc::new(Fake::default());
    let mut source = FakeFolders::new();
    Arc::get_mut(&mut source).unwrap().layout = alpha_layout(false);
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    store_alpha_team(&engine);

    let (release, held) = tokio::sync::oneshot::channel();
    *source.slow_layout.lock().unwrap() = Some(held);
    let refresh = engine.refresh_folders();
    let hide = async {
        engine.set_channel_shown(SECRET, false).await.unwrap();
        release.send(()).unwrap();
    };
    let (refreshed, ()) = tokio::join!(refresh, hide);
    refreshed.unwrap();

    let team = engine.store().sidebar().unwrap().teams.remove(0);
    assert_eq!(team.hidden_channel_ids, ids(&[SECRET]));
}
#[tokio::test]
async fn a_team_layout_read_that_answers_during_a_hide_keeps_the_channel_hidden() {
    let fake = Arc::new(Fake::default());
    let mut source = FakeFolders::new();
    Arc::get_mut(&mut source).unwrap().layout = alpha_layout(false);
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    store_alpha_team(&engine);
    // The app shows the hide at once, then asks Teams.
    engine.store().set_channel_hidden(SECRET, true).unwrap();

    let (release, held) = tokio::sync::oneshot::channel();
    *source.slow_hide.lock().unwrap() = Some(held);
    let hide = engine.set_channel_shown(SECRET, false);
    let refresh = async {
        engine.refresh_folders().await.unwrap();
        let team = engine.store().sidebar().unwrap().teams.remove(0);
        assert_eq!(team.hidden_channel_ids, ids(&[SECRET]));
        release.send(()).unwrap();
    };
    let (hidden, ()) = tokio::join!(hide, refresh);
    hidden.unwrap();
}
#[tokio::test]
async fn a_new_channel_reads_the_team_layout_again_after_an_overlapping_hide() {
    let fake = Arc::new(Fake::default());
    // The team list read after the new channel gives alpha one channel, CHANNEL.
    *fake.teams.lock().unwrap() = vec![
        serde_json::from_value(serde_json::json!({"id": "alpha", "displayName": "Alpha"})).unwrap(),
    ];
    let mut source = FakeFolders::new();
    Arc::get_mut(&mut source).unwrap().layout = vec![TeamLayoutRecord {
        copy_blocked: false,
        rights: Default::default(),
        team_id: "alpha".into(),
        hidden: false,
        channels: vec![ChannelLayoutRecord {
            substrate_group_id: None,
            threaded: false,
            external_members: false,
            access: Default::default(),
            channel_id: CHANNEL.into(),
            general: false,
            hidden: true,
            tabs: vec![ChannelTabRecord {
                tab_id: "tab-1".into(),
                name: "Wiki".into(),
                definition_id: "com.microsoft.teamspace.tab.wiki".into(),
                open_url: None,
            }],
            notifications: Default::default(),
        }],
    }];
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    store_alpha_team(&engine);
    engine.store().set_meta("me_tenant_id", "tenant-1").unwrap();

    let (release, held) = tokio::sync::oneshot::channel();
    *source.slow_layout.lock().unwrap() = Some(held);
    let create = engine.create_channel("alpha", "Planning", "", ChannelPrivacy::Standard);
    let hide = async {
        engine.set_channel_shown(CHANNEL, false).await.unwrap();
        release.send(()).unwrap();
    };
    let (created, ()) = tokio::join!(create, hide);
    created.unwrap();

    assert_eq!(engine.store().channel_tabs(CHANNEL).unwrap().len(), 1);
    let team = engine.store().sidebar().unwrap().teams.remove(0);
    assert_eq!(team.hidden_channel_ids, ids(&[CHANNEL]));
}
#[tokio::test]
async fn a_section_collapse_is_stored_again_once_teams_has_it() {
    let fake = Arc::new(Fake::default());
    let source = FakeFolders::new();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    engine.refresh_folders().await.unwrap();
    let expanded = |engine: &SyncEngine<Handle>| {
        let folders = engine.chat_folders().unwrap();
        folders
            .iter()
            .find(|folder| folder.id == "work")
            .unwrap()
            .expanded
    };

    // A folder read stores Teams' older answer between the app's own store and the request.
    engine.store().set_folder_expanded("work", false).unwrap();
    engine.refresh_folders().await.unwrap();
    assert!(expanded(&engine));
    let mut events = engine.subscribe();
    engine.set_folder_expanded("work", false).await.unwrap();

    assert!(!expanded(&engine));
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| event == CoreEvent::FoldersChanged)
    );
}
#[tokio::test(start_paused = true)]
async fn a_new_channel_layout_dropped_every_time_is_read_on_the_next_refresh() {
    let fake = Arc::new(Fake::default());
    *fake.teams.lock().unwrap() = vec![
        serde_json::from_value(serde_json::json!({"id": "alpha", "displayName": "Alpha"})).unwrap(),
    ];
    let mut source = FakeFolders::new();
    Arc::get_mut(&mut source).unwrap().layout = vec![TeamLayoutRecord {
        copy_blocked: false,
        rights: Default::default(),
        team_id: "alpha".into(),
        hidden: false,
        channels: vec![ChannelLayoutRecord {
            substrate_group_id: None,
            threaded: false,
            external_members: false,
            access: Default::default(),
            channel_id: CHANNEL.into(),
            general: false,
            hidden: false,
            tabs: vec![ChannelTabRecord {
                tab_id: "tab-1".into(),
                name: "Wiki".into(),
                definition_id: "com.microsoft.teamspace.tab.wiki".into(),
                open_url: None,
            }],
            notifications: Default::default(),
        }],
    }];
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    store_alpha_team(&engine);
    engine.store().set_meta("me_tenant_id", "tenant-1").unwrap();
    // A layout read a moment ago.
    teams_core::save_teams_about(engine.store(), &Default::default()).unwrap();
    engine
        .store()
        .set_meta_time("team_layout_refreshed_at", chrono::Utc::now())
        .unwrap();

    // A hide that runs through every read of the new channel's layout.
    let (release, held) = tokio::sync::oneshot::channel();
    *source.slow_hide.lock().unwrap() = Some(held);
    let hide = engine.set_channel_shown(SECRET, false);
    let create = async {
        engine
            .create_channel("alpha", "Planning", "", ChannelPrivacy::Standard)
            .await
            .unwrap();
        assert!(engine.store().channel_tabs(CHANNEL).unwrap().is_empty());
        release.send(()).unwrap();
    };
    let (hidden, ()) = tokio::join!(hide, create);
    hidden.unwrap();

    engine.refresh_folders().await.unwrap();
    assert_eq!(engine.store().channel_tabs(CHANNEL).unwrap().len(), 1);
}
#[tokio::test]
async fn a_fresh_layout_of_a_version_without_team_details_is_read_again() {
    let read_again = |details_known: bool| async move {
        let source = FakeFolders::new();
        let fake = Arc::new(Fake::default());
        let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source);
        let before = chrono::Utc::now() - chrono::Duration::minutes(1);
        let store = engine.store();
        store
            .set_meta_time("team_layout_refreshed_at", before)
            .unwrap();
        if details_known {
            teams_core::save_teams_about(store, &Default::default()).unwrap();
        }
        engine.refresh_folders().await.unwrap();
        let read = store.meta_time("team_layout_refreshed_at").unwrap();
        read.unwrap() > before + chrono::Duration::seconds(30)
    };
    assert!(read_again(false).await);
    assert!(!read_again(true).await);
}
#[tokio::test(start_paused = true)]
async fn a_new_channel_layout_waits_for_a_hide_that_overlapped_its_read() {
    let fake = Arc::new(Fake::default());
    *fake.teams.lock().unwrap() = vec![
        serde_json::from_value(serde_json::json!({"id": "alpha", "displayName": "Alpha"})).unwrap(),
    ];
    let mut source = FakeFolders::new();
    Arc::get_mut(&mut source).unwrap().layout = vec![TeamLayoutRecord {
        copy_blocked: false,
        rights: Default::default(),
        team_id: "alpha".into(),
        hidden: false,
        channels: vec![ChannelLayoutRecord {
            substrate_group_id: None,
            threaded: false,
            external_members: false,
            access: Default::default(),
            channel_id: CHANNEL.into(),
            general: false,
            hidden: false,
            tabs: vec![ChannelTabRecord {
                tab_id: "tab-1".into(),
                name: "Wiki".into(),
                definition_id: "com.microsoft.teamspace.tab.wiki".into(),
                open_url: None,
            }],
            notifications: Default::default(),
        }],
    }];
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    store_alpha_team(&engine);
    engine.store().set_meta("me_tenant_id", "tenant-1").unwrap();
    // A layout read a moment ago.
    teams_core::save_teams_about(engine.store(), &Default::default()).unwrap();
    engine
        .store()
        .set_meta_time("team_layout_refreshed_at", chrono::Utc::now())
        .unwrap();

    // A hide that ends a second after the first read of the new channel's layout.
    let (release, held) = tokio::sync::oneshot::channel();
    *source.slow_hide.lock().unwrap() = Some(held);
    let hide = engine.set_channel_shown(SECRET, false);
    let create = engine.create_channel("alpha", "Planning", "", ChannelPrivacy::Standard);
    let end_hide = async {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        release.send(()).unwrap();
    };
    let (hidden, created, ()) = tokio::join!(hide, create, end_hide);
    hidden.unwrap();
    created.unwrap();

    assert_eq!(engine.store().channel_tabs(CHANNEL).unwrap().len(), 1);
}
#[tokio::test]
async fn a_late_collapse_request_keeps_the_expand_made_after_it() {
    let fake = Arc::new(Fake::default());
    let source = FakeFolders::new();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    engine.refresh_folders().await.unwrap();

    let (release, held) = tokio::sync::oneshot::channel();
    *source.slow_expand.lock().unwrap() = Some(held);
    engine.store().set_folder_expanded("work", false).unwrap();
    let collapse = engine.set_folder_expanded("work", false);
    let expand = async {
        engine.store().set_folder_expanded("work", true).unwrap();
        engine.set_folder_expanded("work", true).await.unwrap();
        release.send(()).unwrap();
    };
    let (collapsed, ()) = tokio::join!(collapse, expand);
    collapsed.unwrap();

    let folders = engine.chat_folders().unwrap();
    assert!(
        folders
            .iter()
            .find(|folder| folder.id == "work")
            .unwrap()
            .expanded
    );
}
#[tokio::test]
async fn a_chat_moved_during_a_collapse_keeps_the_section_collapsed() {
    let fake = Arc::new(Fake::default());
    let source = FakeFolders::new();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    engine.refresh_folders().await.unwrap();

    let (release, held) = tokio::sync::oneshot::channel();
    *source.slow_expand.lock().unwrap() = Some(held);
    engine.store().set_folder_expanded("work", false).unwrap();
    let collapse = engine.set_folder_expanded("work", false);
    // The move stores the server's sections, which Teams answered before it had the collapse.
    let mv = async {
        engine.move_to_folder("a", "work", None).await.unwrap();
        release.send(()).unwrap();
    };
    let (collapsed, ()) = tokio::join!(collapse, mv);
    collapsed.unwrap();

    let folders = engine.chat_folders().unwrap();
    let work = folders.iter().find(|folder| folder.id == "work").unwrap();
    assert!(!work.expanded);
    assert_eq!(work.conversation_ids, ids(&["c", "a"]));
}
#[tokio::test]
async fn a_section_collapsed_while_a_move_waits_stays_collapsed() {
    let fake = Arc::new(Fake::default());
    let source = FakeFolders::new();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    engine.refresh_folders().await.unwrap();

    let (release, held) = tokio::sync::oneshot::channel();
    *source.slow_move.lock().unwrap() = Some(held);
    // Teams answers the move with the sections as they were before the collapse, and that
    // answer arrives after the collapse finished.
    let mv = engine.move_to_folder("a", "work", None);
    let collapse = async {
        engine.store().set_folder_expanded("work", false).unwrap();
        engine.set_folder_expanded("work", false).await.unwrap();
        release.send(()).unwrap();
    };
    let (moved, ()) = tokio::join!(mv, collapse);
    moved.unwrap();

    let folders = engine.chat_folders().unwrap();
    let work = folders.iter().find(|folder| folder.id == "work").unwrap();
    assert!(!work.expanded);
    assert_eq!(work.conversation_ids, ids(&["c", "a"]));
    let fav = folders.iter().find(|folder| folder.id == "fav").unwrap();
    assert!(fav.expanded);
}
#[tokio::test]
async fn a_skin_tone_set_during_a_slow_settings_read_stays_set() {
    let fake = Arc::new(Fake::default());
    let source = FakeFolders::new();
    *source.skin_tone.lock().unwrap() = Some(1);
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());

    let (release, held) = tokio::sync::oneshot::channel();
    *source.slow_settings.lock().unwrap() = Some(held);
    let refresh = engine.refresh_folders();
    let set = engine.set_skin_tone(3);
    let answer = async { release.send(()).unwrap() };
    let (refreshed, set, ()) = tokio::join!(refresh, set, answer);
    refreshed.unwrap();
    set.unwrap();

    assert_eq!(teams_core::skin_tone(engine.store()), 3);
}
#[tokio::test]
async fn a_section_collapsed_during_a_slow_folder_read_stays_collapsed() {
    let fake = Arc::new(Fake::default());
    let source = FakeFolders::new();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    engine.refresh_folders().await.unwrap();

    let (release, held) = tokio::sync::oneshot::channel();
    *source.slow_read.lock().unwrap() = Some(held);
    let refresh = engine.refresh_folders();
    let collapse = async {
        // The app stores the change itself, then tells the engine.
        engine.store().set_folder_expanded("work", false).unwrap();
        engine.set_folder_expanded("work", false).await.unwrap();
        release.send(()).unwrap();
    };
    let (refreshed, ()) = tokio::join!(refresh, collapse);
    refreshed.unwrap();

    let folders = engine.chat_folders().unwrap();
    let work = folders.iter().find(|folder| folder.id == "work").unwrap();
    assert!(!work.expanded);
}
#[tokio::test]
async fn a_partial_write_recovery_is_not_overwritten_by_an_older_refresh() {
    let fake = Arc::new(Fake::default());
    let source = FakeFolders::new();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    engine.refresh_folders().await.unwrap();
    let names = |engine: &SyncEngine<_>| -> Vec<String> {
        engine
            .chat_folders()
            .unwrap()
            .into_iter()
            .map(|folder| folder.name)
            .collect()
    };

    source
        .change_fail_after_apply
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let (release, held) = tokio::sync::oneshot::channel();
    *source.slow_read.lock().unwrap() = Some(held);
    let stale_refresh = engine.refresh_folders();
    let change = async {
        let error = engine
            .change_folders(FolderChange::Rename {
                folder_id: "work".into(),
                name: Some("Renamed".into()),
                emoji: None,
            })
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Folders(_)), "{error}");
        release.send(()).unwrap();
    };
    let (refreshed, ()) = tokio::join!(stale_refresh, change);
    refreshed.unwrap();
    assert_eq!(names(&engine), ["fav", "Renamed"]);
}

#[tokio::test]
async fn folders_refresh_move_and_remove_go_through_the_source_and_cache() {
    let fake = Arc::new(Fake::default());
    let source = FakeFolders::new();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    assert!(engine.chat_folders().unwrap().is_empty());
    let mut events = engine.subscribe();

    engine.refresh_folders().await.unwrap();
    let folders = engine.chat_folders().unwrap();
    assert_eq!(folders.len(), 2);
    assert_eq!(folders[0].kind, FolderKind::Favorites);
    assert_eq!(folders[0].conversation_ids, ids(&["a", "b"]));
    assert_eq!(engine.pinned_channels().unwrap(), ids(&["ch1", "ch2"]));
    assert_eq!(events.try_recv().unwrap(), CoreEvent::FoldersChanged);

    engine.refresh_folders().await.unwrap();
    assert!(events.try_recv().is_err());

    engine.move_to_folder("a", "work", None).await.unwrap();
    assert_eq!(
        engine.chat_folders().unwrap()[1].conversation_ids,
        ids(&["c", "a"])
    );
    assert_eq!(events.try_recv().unwrap(), CoreEvent::FoldersChanged);
    assert_eq!(engine.pinned_channels().unwrap(), ids(&["ch1", "ch2"]));

    engine.remove_from_folder("a", "work").await.unwrap();
    assert_eq!(
        engine.chat_folders().unwrap()[1].conversation_ids,
        ids(&["c"])
    );
    assert_eq!(
        *source.calls.lock().unwrap(),
        ["move a work", "remove a work"]
    );
}
#[tokio::test]
async fn collapse_and_section_settings_go_through_the_source() {
    let fake = Arc::new(Fake::default());
    let mut source = FakeFolders::new();
    Arc::get_mut(&mut source).unwrap().settings = ChatSectionSettings {
        muted: Some(false),
        meeting: Some(true),
        message_previews: Some(false),
        adaptive_rail: Some(true),
        combined_view: Some(false),
    };
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    let mut events = engine.subscribe();
    engine.refresh_folders().await.unwrap();
    assert_eq!(events.try_recv().unwrap(), CoreEvent::FoldersChanged);
    assert_eq!(events.try_recv().unwrap(), CoreEvent::FoldersChanged);
    assert_eq!(
        teams_core::stored_section_settings(engine.store()).unwrap(),
        ChatSectionSettings {
            muted: Some(false),
            meeting: Some(true),
            message_previews: Some(false),
            adaptive_rail: Some(true),
            combined_view: Some(false),
        }
    );

    engine.set_folder_expanded("work", false).await.unwrap();
    engine
        .set_section_enabled(ChatSection::Meeting, false)
        .await
        .unwrap();
    assert_eq!(
        *source.calls.lock().unwrap(),
        ["expanded work false", "section Meeting false"]
    );
    assert_eq!(
        teams_core::stored_section_settings(engine.store()).unwrap(),
        ChatSectionSettings {
            muted: Some(false),
            meeting: Some(false),
            message_previews: Some(false),
            adaptive_rail: Some(true),
            combined_view: Some(false),
        }
    );
}
#[tokio::test]
async fn a_failing_folder_list_still_stores_the_team_layout_and_tabs() {
    let fake = Arc::new(Fake::default());
    let mut source = FakeFolders::new();
    let source_mut = Arc::get_mut(&mut source).unwrap();
    source_mut.folders_fail = true;
    source_mut.copy_blocks = vec![("19:held".into(), true), ("19:free".into(), false)];
    source_mut.layout = vec![TeamLayoutRecord {
        copy_blocked: false,
        rights: Default::default(),
        team_id: "alpha".into(),
        hidden: false,
        channels: vec![ChannelLayoutRecord {
            substrate_group_id: None,
            threaded: false,
            external_members: false,
            access: Default::default(),
            channel_id: "alpha-general".into(),
            general: true,
            hidden: false,
            tabs: vec![ChannelTabRecord {
                tab_id: "tab-1".into(),
                name: "Wiki".into(),
                definition_id: "com.microsoft.teamspace.tab.wiki".into(),
                open_url: None,
            }],
            notifications: Default::default(),
        }],
    }];
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());

    let error = engine.refresh_folders().await.unwrap_err();

    assert!(teams_core::copy_blocked(engine.store(), "19:held"));
    assert!(!teams_core::copy_blocked(engine.store(), "19:free"));
    assert!(error.to_string().contains("folders down"));
    assert_eq!(
        engine.store().channel_tabs("alpha-general").unwrap().len(),
        1
    );
    assert!(
        engine
            .store()
            .meta_time("team_layout_refreshed_at")
            .unwrap()
            .is_some()
    );
}
#[tokio::test]
async fn the_folder_list_answers_before_the_layout_is_read() {
    let fake = Arc::new(Fake::default());
    let mut source = FakeFolders::new();
    Arc::get_mut(&mut source).unwrap().layout_fail = true;
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());

    let list = engine.refresh_folder_list().await;
    assert!(list.is_ok(), "a failing layout says nothing about the list");
    let error = engine.finish_folder_refresh(list).await.unwrap_err();
    assert!(error.to_string().contains("layout down"));
}
#[tokio::test]
async fn both_refresh_errors_are_reported_together() {
    let fake = Arc::new(Fake::default());
    let mut source = FakeFolders::new();
    let source_mut = Arc::get_mut(&mut source).unwrap();
    source_mut.folders_fail = true;
    source_mut.layout_fail = true;
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());

    let message = engine.refresh_folders().await.unwrap_err().to_string();

    assert!(message.contains("folders down") && message.contains("layout down"));
}
#[tokio::test]
async fn channel_notifications_go_to_the_service_then_the_store() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, SyncConfig::default());
    engine
        .store()
        .upsert_teams(&[TeamRecord {
            id: "alpha".into(),
            name: "alpha".into(),
        }])
        .unwrap();
    engine
        .store()
        .upsert_channels(&[ChannelRecord {
            id: "alpha-news".into(),
            team_id: "alpha".into(),
            name: "News".into(),
            membership_type: None,
            last_message_at: None,
            unread: false,
        }])
        .unwrap();
    let mut events = engine.subscribe();
    let banner = store::ChannelNotifications {
        level: store::ChannelNotificationLevel::BannerAndFeed,
        include_replies: true,
    };

    engine
        .set_channel_notifications("alpha-news", banner)
        .await
        .unwrap();

    assert_eq!(
        fake.calls().last().unwrap(),
        "channel notifications alpha-news banner true"
    );
    let teams = engine.store().sidebar().unwrap().teams;
    assert_eq!(teams[0].channel_notifications("alpha-news"), banner);
    assert_eq!(events.try_recv().unwrap(), CoreEvent::SidebarChanged);
}
#[tokio::test]
async fn folders_without_a_source_are_unsupported() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, SyncConfig::default());
    assert!(matches!(
        engine.refresh_folders().await,
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        engine.move_to_folder("a", "b", None).await,
        Err(Error::Unsupported(_))
    ));
}

#[tokio::test]
async fn channel_layout_refresh_repairs_missing_metadata_without_writing() {
    let fake = Arc::new(Fake::default());
    let mut source = FakeFolders::new();
    let mut layout = alpha_layout(false);
    layout[0].rights.edit_channel = true;
    Arc::get_mut(&mut source).unwrap().layout = layout.clone();
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    store_alpha_team(&engine);
    let store = engine.store();
    let mut channel = store.channel(SECRET).unwrap().unwrap();
    channel.membership_type = Some("standard".into());
    store.upsert_channels(&[channel]).unwrap();
    layout[0].channels[0].general = false;
    store.replace_team_layout(&layout).unwrap();
    assert_eq!(store.editable_channel_layout(SECRET).unwrap(), None);
    engine.refresh_channel_layout(SECRET).await.unwrap();
    assert_eq!(
        store.editable_channel_layout(SECRET).unwrap(),
        Some((GENERAL.to_owned(), false))
    );
    assert!(
        !source
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call.starts_with("layout "))
    );
}

#[tokio::test]
async fn channel_layout_requires_rights_and_confirmation() {
    for confirmed in [false, true] {
        let fake = Arc::new(Fake::default());
        let mut source = FakeFolders::new();
        let mut layout = alpha_layout(false);
        if confirmed {
            Arc::get_mut(&mut source).unwrap().layout = layout.clone();
        }
        let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
        store_alpha_team(&engine);
        let store = engine.store();
        store.replace_team_layout(&layout).unwrap();
        assert!(engine.set_channel_layout(SECRET, true).await.is_err());
        layout[0].rights.edit_channel = true;
        store.replace_team_layout(&layout).unwrap();
        assert!(engine.set_channel_layout(GENERAL, true).await.is_err());
        let mut channel = store.channel(SECRET).unwrap().unwrap();
        for kind in [
            None,
            Some("private"),
            Some("shared"),
            Some("other"),
            Some("standard"),
        ] {
            channel.membership_type = kind.map(str::to_owned);
            store.upsert_channels(&[channel.clone()]).unwrap();
            if kind != Some("standard") {
                assert!(engine.set_channel_layout(SECRET, true).await.is_err());
            }
        }
        assert!(source.calls.lock().unwrap().is_empty());
        let mut events = engine.subscribe();
        assert_eq!(
            engine.set_channel_layout(SECRET, true).await.is_ok(),
            confirmed
        );
        if confirmed {
            assert_eq!(
                events.try_recv().unwrap(),
                CoreEvent::ChannelLayoutChanged {
                    channel_id: SECRET.to_owned()
                }
            );
        }
        assert!(events.try_recv().is_err());
        assert!(
            !store
                .save_confirmed_channel_layout("other", SECRET, !confirmed)
                .unwrap()
        );
        assert!(
            !store
                .save_confirmed_channel_layout(GENERAL, "missing", true)
                .unwrap()
        );
        assert_eq!(store.channel_threaded(SECRET).unwrap(), confirmed);
        assert_eq!(store.channel(SECRET).unwrap().unwrap().name, channel.name);
        assert_eq!(
            *source.calls.lock().unwrap(),
            [format!("layout {GENERAL} {SECRET} true")]
        );
    }
}

#[tokio::test]
async fn a_new_tab_of_a_channel_is_there_at_once() {
    let fake = Arc::new(Fake::default());
    let engine = engine_with(&fake, SyncConfig::default());
    store_alpha_team(&engine);
    let tab = teams_core::NewTab {
        name: "Plan".to_owned(),
        target: teams_core::TabTarget::Link("https://example.com/plan".to_owned()),
    };

    engine.add_tab(SECRET, &tab).await.unwrap();
    engine
        .rename_tab(SECRET, "tab-new", "Roadmap")
        .await
        .unwrap();

    let tabs = engine.store().channel_tabs(SECRET).unwrap();
    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0].tab_id, "tab-new");
    assert_eq!(
        tabs[0].open_url.as_deref(),
        Some("https://example.com/plan")
    );
    let calls = fake.calls();
    assert!(calls.contains(&format!("add tab alpha {SECRET} Plan")));
    assert!(calls.contains(&format!("rename tab alpha {SECRET} tab-new Roadmap")));
}

#[tokio::test]
async fn an_archived_channel_leaves_the_list_until_it_is_restored() {
    use chatsvc::ChannelArchiving;

    let fake = Arc::new(Fake::default());
    let mut source = FakeFolders::new();
    Arc::get_mut(&mut source).unwrap().layout = alpha_layout(false);
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    store_alpha_team(&engine);
    engine.refresh_folders().await.unwrap();
    let team = || engine.store().sidebar().unwrap().teams.remove(0);

    let archive = ChannelArchiving::Archive {
        read_only_site: true,
    };
    engine.archive_channel(SECRET, archive).await.unwrap();
    let locked = Some(store::ChannelLock::ChannelArchived);
    assert_eq!(team().channel_access(SECRET).post_lock, locked);
    assert_eq!(team().hidden_channel_ids, ids(&[SECRET]));

    let restore = ChannelArchiving::Restore;
    engine.archive_channel(SECRET, restore).await.unwrap();
    assert_eq!(team().channel_access(SECRET).post_lock, None);
    assert!(team().hidden_channel_ids.is_empty());
    let calls = source.calls.lock().unwrap().clone();
    let expected = [archive, restore].map(|change| format!("alpha {SECRET} {change:?}"));
    assert!(calls.ends_with(&expected), "{calls:?}");
}

#[tokio::test]
async fn only_a_shared_channel_is_shared_under_the_id_of_its_group() {
    let fake = Arc::new(Fake::default());
    let mut source = FakeFolders::new();
    let mut layout = alpha_layout(false);
    layout[0].channels[1].substrate_group_id = Some("secret-group".into());
    Arc::get_mut(&mut source).unwrap().layout = layout;
    let engine = engine_with(&fake, SyncConfig::default()).with_folder_source(source.clone());
    store_alpha_team(&engine);
    engine.refresh_folders().await.unwrap();

    let with = chatsvc::ChannelShare::People(vec!["user-ada".into()]);
    assert!(engine.share_channel(GENERAL, &with).await.is_err());
    engine.share_channel(SECRET, &with).await.unwrap();
    let calls = source.calls.lock().unwrap().clone();
    let expected = format!("{:?} {with:?}", ("alpha", "secret-group", "tenant-1"));
    assert_eq!(calls.last(), Some(&expected));
}
