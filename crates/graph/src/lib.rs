mod client;
mod cloud_files;
mod content;
mod error;
mod files;
mod library;
mod mail;
mod mailbox;
mod models;
mod outgoing;
mod page;
mod people;
mod profile;
mod tabs;
mod target;
mod urls;
mod writes;

pub use client::{BATCH_SIZE, CHAT_PAGE_SIZE, Graph, MESSAGE_PAGE_SIZE};
pub use cloud_files::{CloudFile, QuickSite};
pub use error::{Error, Result};
pub use files::{
    DOWNLOAD_CHUNK_BYTES, DriveFolder, Recipient, SharedFile, UPLOAD_CHUNK_BYTES,
    UploadDestination, UploadedFile, chunk_range_at, chunk_ranges, download_ranges, etag_guid,
    next_expected_start, percent_done, share_id,
};
pub use library::DriveEntry;
pub use mail::{
    InboxMail, MailMessage, parse_inbox_messages, parse_mail_message, parse_unread_count,
    text_to_html,
};
pub use mailbox::{MailboxWorkingHours, parse_working_hours, working_hours_body};
pub use models::{
    Attachment, Body, Channel, Chat, ChatViewpoint, Identity, Member, Mention, Message,
    OnlineMeetingInfo, Photo, Presence, Reaction, Sender, Tag, Team, UNKNOWN_USER_NAME, User,
};
pub use outgoing::{
    FileReference, HostedImage, KeptAttachment, MentionTarget, MessageExtras, OutgoingMention,
    hosted_image_order,
};
pub use page::Page;
pub use profile::{OrgPerson, ProfileDetails, UserProfile};
pub use target::MessageTarget;
