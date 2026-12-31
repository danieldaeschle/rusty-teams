//! The choice of an author that only they and the moderators of the channel answer a post.
use serde_json::{Value, json};

use crate::stored::AttachmentInfo;

pub const REPLY_LIMIT_TYPE: &str = "application/vnd.rusty-teams.reply-limit";
pub(crate) const REPLY_PERMISSION: &str = "replyPermission";
pub(crate) const AUTHOR_AND_OWNERS: &str = "AuthorAndOwners";

pub(crate) fn attachment_of_native(native: &Value) -> Option<Value> {
    let limited = native["properties"][REPLY_PERMISSION] == AUTHOR_AND_OWNERS;
    limited.then(|| json!({ "contentType": REPLY_LIMIT_TYPE }))
}

pub fn replies_are_limited(attachments: &[AttachmentInfo]) -> bool {
    (attachments.iter())
        .any(|attachment| attachment.content_type.as_deref() == Some(REPLY_LIMIT_TYPE))
}
