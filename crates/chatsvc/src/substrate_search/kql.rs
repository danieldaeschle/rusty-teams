use chrono::{DateTime, SecondsFormat, Utc};

const NOT_SOFT_DELETED: &str = "NOT (isClientSoftDeleted:TRUE)";
const SENDER_MRI_FIELD: &str =
    "Extension_SkypeSpaces_ConversationPost_Extension_FromSkypeInternalId_String";
const THREAD_TYPE_FIELD: &str =
    "Extension_SkypeSpaces_ConversationPost_Extension_ThreadType_String";
const FILE_DATA_FIELD: &str = "Extension_SkypeSpaces_ConversationPost_Extension_FileData_String";
const IMAGE_SOURCE_FIELD: &str = "Extension_SkypeSpaces_ConversationPost_Extension_ImageSrc_String";
const IMAGE_TYPES: [&str; 7] = ["tiff", "jpg", "gif", "tif", "jpeg", "png", "tga"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageFilter {
    InChat {
        thread_id: String,
    },
    InChannel {
        thread_id: String,
    },
    MentionsMe,
    HasAttachment,
    /// Pasted into the message or attached.
    HasImage,
    FromSender {
        mri: String,
    },
    ChatsOnly,
    ChannelsOnly,
    Sent {
        from: DateTime<Utc>,
        before: DateTime<Utc>,
    },
    /// Teams asks for this with a header, not in the query text.
    WithoutApps,
}

impl MessageFilter {
    fn kql(&self, user_id: &str) -> Option<String> {
        let clause = match self {
            MessageFilter::WithoutApps => return None,
            MessageFilter::InChat { thread_id } => {
                format!("clientthreadid:{thread_id} AND NOT ({THREAD_TYPE_FIELD}:(topic OR space))")
            }
            MessageFilter::InChannel { thread_id } => format!("clientthreadid:{thread_id}"),
            MessageFilter::MentionsMe => format!("mentions:{}", user_id.replace('-', "")),
            MessageFilter::HasAttachment => "hasattachment:yes".to_owned(),
            MessageFilter::HasImage => {
                let attached = IMAGE_TYPES.map(|kind| format!("{FILE_DATA_FIELD}:{kind}"));
                format!(
                    "({} OR {IMAGE_SOURCE_FIELD}:https*im*)",
                    attached.join(" OR ")
                )
            }
            MessageFilter::FromSender { mri } => format!("({SENDER_MRI_FIELD}:{mri})"),
            MessageFilter::ChatsOnly => format!("NOT ({THREAD_TYPE_FIELD}:(topic OR space))"),
            MessageFilter::ChannelsOnly => format!("({THREAD_TYPE_FIELD}:(topic OR space))"),
            MessageFilter::Sent { from, before } => {
                let time = |time: &DateTime<Utc>| time.to_rfc3339_opts(SecondsFormat::Millis, true);
                format!("sent >= {} AND sent < {}", time(from), time(before))
            }
        };
        Some(clause)
    }
}

pub fn message_query_string(text: &str, filters: &[MessageFilter], user_id: &str) -> String {
    let mut clauses = vec![NOT_SOFT_DELETED.to_owned()];
    clauses.extend(filters.iter().filter_map(|filter| filter.kql(user_id)));
    let text = text.trim();
    if !text.is_empty() {
        clauses.push(text.to_owned());
    }
    clauses.join(" AND ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_excludes_soft_deleted_messages_like_teams() {
        assert_eq!(
            message_query_string("christian", &[], "user"),
            "NOT (isClientSoftDeleted:TRUE) AND christian"
        );
    }

    #[test]
    fn mentions_me_uses_the_object_id_without_dashes() {
        let query = message_query_string(
            "release",
            &[MessageFilter::MentionsMe, MessageFilter::HasAttachment],
            "0a1b2c3d-0000-1111-2222-333344445555",
        );
        assert_eq!(
            query,
            "NOT (isClientSoftDeleted:TRUE) AND mentions:0a1b2c3d000011112222333344445555 AND hasattachment:yes AND release"
        );
    }

    #[test]
    fn in_chat_scopes_to_the_thread_and_skips_channel_posts() {
        let query = message_query_string(
            "",
            &[MessageFilter::InChat {
                thread_id: "19:abc@thread.v2".to_owned(),
            }],
            "user",
        );
        assert_eq!(
            query,
            "NOT (isClientSoftDeleted:TRUE) AND clientthreadid:19:abc@thread.v2 AND NOT (Extension_SkypeSpaces_ConversationPost_Extension_ThreadType_String:(topic OR space))"
        );
    }

    #[test]
    fn sender_filter_matches_the_exact_mri() {
        let query = message_query_string(
            "x",
            &[MessageFilter::FromSender {
                mri: "8:orgid:abc".to_owned(),
            }],
            "user",
        );
        assert!(query.contains(
            "(Extension_SkypeSpaces_ConversationPost_Extension_FromSkypeInternalId_String:8:orgid:abc)"
        ));
    }

    #[test]
    fn dates_and_kinds_are_written_as_teams_writes_them() {
        let day = |day| chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 12, day, 23, 0, 0).unwrap();
        let filters = [
            MessageFilter::Sent {
                from: day(23),
                before: day(24),
            },
            MessageFilter::ChannelsOnly,
        ];
        assert_eq!(
            message_query_string("release", &filters, "user"),
            "NOT (isClientSoftDeleted:TRUE) \
             AND sent >= 2026-12-23T23:00:00.000Z AND sent < 2026-12-24T23:00:00.000Z \
             AND (Extension_SkypeSpaces_ConversationPost_Extension_ThreadType_String:(topic OR space)) \
             AND release"
        );
    }
}
