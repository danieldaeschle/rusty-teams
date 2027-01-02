mod auth;
mod command;
mod events;
pub mod extras;
mod history;
mod hub;
pub mod install;
mod meetings;
mod new_chat;
mod outcomes;
mod policy;
mod remote;
mod server;
mod settings;
mod skills;
mod source;
mod tools;

pub use command::{COMMAND_ROUTE, dispatch};
pub use hub::{
    AbsenceChange, AgentHub, AppAnswer, AppRequest, AppSession, BackgroundTarget, CallNow,
    CallParticipantAction, CallParticipantRole, CaptionLine, ChangeOutcome, ChangeProposal,
    ChosenMeeting, DeliveryResult, DraftPerson, Event, EventKind, EventName, FollowUp,
    ForwardedFrom, FreeWriting, FreeWritingAsk, LiveConnection, MeetingAnswer, MeetingEdit,
    MeetingForward, MeetingOutcome, MeetingProposal, MeetingResponse, MessageAction, NO_WINDOW,
    NewChatDraft, NewProposal, NewReactionProposal, Outcome, Proposal, ProposalFile, ProposalImage,
    ProposalMention, ReactionOutcome, ReactionProposal, RecordMode, ReviewedChange, Revision,
    StatusChange, StatusChoice, UiEvent, Wakeup, stored_attachments,
};
pub use outcomes::{LISTEN_WINDOW, UnseenOutcome};
pub use policy::{Access, AgentPolicy, ConversationKind, DEFAULT_PORT, normalize_allowed_host};
pub use remote::{ListedTool, ToolSession};
pub use server::{ServerError, ServerHandle, start};
pub use settings::{
    LocalServer, load as load_policy, load_or_create_token, local_server, regenerate_token,
    replaced_tokens, save as save_policy, save_replaced_tokens, save_server_name, server_name,
};
pub use source::{
    AbsenceInfo, ActivityInfo, AttendanceInfo, BusySlot, CalendarInfo, CallInfo, CreatedMeeting,
    DirectoryPerson, DraftInfo, EncodedImage, FileInfo, FilePicture, FolderEdit, ForwardedInfo,
    ImageInfo, ImageKind, Invitation, LinkInfo, ListChange, MEETING_OPTIONS, Meeting,
    MeetingAttendee, MeetingDraft, MentionInfo, MessageExtras, MessageTranslation,
    PersonAvailability, PersonDetails, PresenceInfo, QuoteInfo, ReactionInfo, ReadReceiptInfo,
    ReceiptReaderInfo, SavedFile, SavedInfo, ScheduledInfo, SourceError, SourceFuture, TeamsSource,
    Transcript, TranscriptTurn,
};
pub use tools::{mentioned_at, opened_path, without_hidden_characters};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpEndpoint {
    pub url: String,
    pub token: String,
}
