use chatsvc::PresenceStatus;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreEvent {
    SidebarChanged,
    ChannelLayoutChanged {
        channel_id: String,
    },
    /// Another device marked the chat as unread, or read a marked one. The sidebar change follows.
    ChatUnreadMarkChanged {
        chat_id: String,
        marked_unread: bool,
    },
    ChatRekeyed {
        old_id: String,
        new_id: String,
        kept_target_draft: bool,
    },
    ActivityChanged,
    MessagesChanged {
        conversation_id: String,
    },
    MessagesStoredLate {
        conversation_id: String,
        message_ids: Vec<String>,
    },
    ReceiptsChanged {
        conversation_id: String,
    },
    /// A post or an edit went to several channels, but the teams of the others may not be able to
    /// open all its files.
    PostFilesNotShared,
    PinsChanged {
        conversation_id: String,
    },
    SuggestedReplies {
        conversation_id: String,
        replies: crate::SuggestedReplies,
    },
    AvatarsChanged {
        user_ids: Vec<String>,
    },
    ImagesChanged {
        keys: Vec<String>,
    },
    FoldersChanged,
    DraftsChanged,
    PresenceChanged,
    PresenceStatusChanged(PresenceStatus),
    Error {
        message: String,
    },
}
