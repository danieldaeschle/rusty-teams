mod app_tabs;
mod channel_feed;
mod channels;
mod chats;
mod folders;
mod pinbar;
mod posts;
mod state;
mod tags;
mod teams;
pub(crate) mod transport;

use session::Session;

pub use app_tabs::{AppTabPage, parse_app_tabs};
pub(crate) use channel_feed::number;
pub use channel_feed::{
    ChannelFeed, FeedFollow, ThreadState, parse_shared_reply_ids, parse_thread_states,
};
pub use folders::{Folder, FolderKind, Folders, parse_folders};
pub use pinbar::{
    APP_STORE_LINK, ChatPinbar, NewTab, PinnedMessage, TabPlace, TabTarget, add_tab_body,
    change_tab_body, entity_tab_link, entity_tab_link_with_sub_entity, file_site_url,
    file_tab_viewer,
};
pub use posts::{PINNED_POSTS_PAGE_SIZE, PinnedPostsPage, parse_pinned_posts};
pub use state::{PinnedChannels, PinnedChats};
pub use tags::{
    TagCard, TagChange, TagMember, TagOutcome, TagPolicy, TeamTag, TeamTagSettings, TeamTags,
};
pub use teams::{
    ChannelAccess, ChannelLayout, ChannelLock, ChannelManageSettings, ChannelModerationChoice,
    ChannelModerationSettings, ChannelPostPermission, ChannelSettingsSnapshot, ChannelTab,
    ListedChannel, ListedTeam, TeamAbout, TeamLayout, TeamRights, TeamRole, parse_team_layout,
    parse_team_listing, parse_team_rights,
};
pub use transport::{CSA_RESOURCE, CSA_SCOPE, CsaTransport, SessionTransport, SkypeTokenTransport};

pub const DEFAULT_REGION: &str = "emea";

pub struct Pins<T: CsaTransport = SessionTransport> {
    transport: T,
    base_url: String,
    api_url: String,
}

impl Pins<SessionTransport> {
    pub fn new(session: &Session) -> Self {
        Self::with_region(session, DEFAULT_REGION)
    }

    pub fn with_region(session: &Session, region: &str) -> Self {
        Pins::with_transport(SessionTransport::new(session), region)
    }
}

impl Pins<SkypeTokenTransport> {
    pub fn with_skype_token(session: &Session) -> Self {
        Pins::with_transport(SkypeTokenTransport::new(session), DEFAULT_REGION)
    }
}

impl<T: CsaTransport> Pins<T> {
    pub fn with_transport(transport: T, region: &str) -> Self {
        Pins {
            transport,
            base_url: format!(
                "https://teams.cloud.microsoft/api/csa/{region}/api/v1/teams/users/me"
            ),
            api_url: format!("https://teams.cloud.microsoft/api/csa/{region}/api/v1"),
        }
    }
}
