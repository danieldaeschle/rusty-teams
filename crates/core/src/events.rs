use chatsvc::PresenceStatus;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreEvent {
    SidebarChanged,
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
    PinsChanged {
        conversation_id: String,
    },
    AvatarsChanged {
        user_ids: Vec<String>,
    },
    ImagesChanged {
        keys: Vec<String>,
    },
    FoldersChanged,
    PresenceChanged,
    PresenceStatusChanged(PresenceStatus),
    AttachmentNotShared,
    Error {
        message: String,
    },
}
