mod chat;
mod markup;
mod message;
mod source;

pub use chat::{
    NativeMember, aggregator_members, chat_type, graph_chat, graph_chat_from_aggregator,
    graph_member, one_on_one_ids,
};
pub(crate) use markup::inline_quotes;
pub use message::graph_message;
pub(crate) use message::with_personal_item_fragment;
pub use source::{NativeCache, NativeChats, is_email_address, user_has_address};

#[cfg(test)]
mod event_tests {
    use chatsvc::graph_events::event_detail;

    use crate::call_event::{CallEvent, CallPhase, CallType};
    use crate::roster_event::{RosterChange, RosterEvent, SharedHistory};

    #[test]
    fn an_ended_call_lists_participants_and_the_longest_duration() {
        let content = r#"<ended/><partlist alt="" count="2"><part identity="28:ann"><name>8:orgid:ann</name><displayName>Ann</displayName><duration>61</duration></part><part identity="8:orgid:bob"><name>8:orgid:bob</name><displayName></displayName><duration>125</duration></part></partlist><callEventType>meeting</callEventType><callId>call-1</callId>"#;
        let detail =
            event_detail("Event/Call", content, "19:meeting_x@thread.v2", Some("ann")).unwrap();
        let event = CallEvent::from_graph(&detail).unwrap();
        assert_eq!(event.phase, CallPhase::Ended);
        assert_eq!(event.call_type, CallType::Meeting);
        assert_eq!(event.call_id, "call-1");
        assert_eq!(event.duration_seconds, Some(125));
        assert_eq!(event.participant_ids, vec!["ann", "bob"]);
        assert_eq!(event.initiator_id.as_deref(), Some("ann"));
    }

    #[test]
    fn a_call_without_end_is_a_started_call() {
        let content = "<partlist alt=\"\"></partlist><meetingDetails><meetingType>Scheduled</meetingType></meetingDetails><callId>call-3</callId>";
        let detail = event_detail("Event/Call", content, "19:a@thread.v2", Some("ann")).unwrap();
        let event = CallEvent::from_graph(&detail).unwrap();
        assert_eq!(event.phase, CallPhase::Started);
        assert_eq!(event.call_type, CallType::Meeting);
    }

    #[test]
    fn a_saved_recording_names_its_file_and_link() {
        let content = r#"<URIObject type="Video.2/CallRecording.1"><RecordingStatus status="Success" code="200"></RecordingStatus><Title>Daily</Title><a href="https://contoso.sharepoint.com/:v:/rec">Play</a><OriginalName v="Daily-20261104_103230-Meeting Recording.mp4" /><MeetingOrganizerId value="8:orgid:boss" /><Identifiers><Id type="callId" value="call-2" /></Identifiers><RecordingContent duration="0:08:51.02"></RecordingContent></URIObject>"#;
        let detail = event_detail(
            "RichText/Media_CallRecording",
            content,
            "19:a@thread.v2",
            None,
        )
        .unwrap();
        let event = CallEvent::from_graph(&detail).unwrap();
        assert_eq!(event.phase, CallPhase::RecordingSaved);
        assert_eq!(event.call_id, "call-2");
        assert_eq!(event.duration_seconds, Some(531));
        let recording = event.recording.unwrap();
        assert_eq!(recording.title().as_deref(), Some("Daily"));
        assert_eq!(
            recording.url.as_deref(),
            Some("https://contoso.sharepoint.com/:v:/rec")
        );
        assert_eq!(recording.organizer_id.as_deref(), Some("boss"));
    }

    #[test]
    fn added_members_carry_the_shared_history() {
        let content = "<addmember><eventtime>1</eventtime><initiator>8:orgid:boss</initiator><target>8:orgid:ann</target><detailedtargetinfo><id>8:orgid:ann</id></detailedtargetinfo><sharehistorytime>0</sharehistorytime></addmember>";
        let detail =
            event_detail("ThreadActivity/AddMember", content, "19:a@thread.v2", None).unwrap();
        let event = RosterEvent::from_graph(&detail, None).unwrap();
        assert_eq!(event.change, RosterChange::Added);
        assert_eq!(event.member_ids, vec!["ann"]);
        assert_eq!(event.initiator_id.as_deref(), Some("boss"));
        assert_eq!(event.history, SharedHistory::All);
    }

    #[test]
    fn leaving_and_renaming_read_like_graph() {
        let left = r#"{"eventtime":1,"initiator":"8:orgid:ann","members":[{"friendlyname":"Ann","id":"8:orgid:ann"}]}"#;
        let detail =
            event_detail("ThreadActivity/MemberLeft", left, "19:a@thread.v2", None).unwrap();
        assert_eq!(
            RosterEvent::from_graph(&detail, None).unwrap().change,
            RosterChange::Left
        );
        let topic = "<topicupdate><eventtime>1</eventtime><initiator>8:orgid:ann</initiator><value>Plan &amp; do</value></topicupdate>";
        let detail =
            event_detail("ThreadActivity/TopicUpdate", topic, "19:a@thread.v2", None).unwrap();
        let renamed = RosterEvent::from_graph(&detail, None).unwrap();
        assert_eq!(renamed.topic.as_deref(), Some("Plan & do"));
        assert!(
            event_detail(
                "ThreadActivity/TopicUpdate",
                topic,
                "19:meeting_x@thread.v2",
                None
            )
            .is_none()
        );
    }

    #[test]
    fn pins_pictures_apps_and_retention_read_like_teams_writes_them() {
        let line = |message_type: &str, content: &str| {
            let detail = event_detail(message_type, content, "19:a@thread.v2", None)?;
            let event = RosterEvent::from_graph(&detail, None)?;
            Some(event.text(|user_id, _| user_id.unwrap_or("nobody").to_owned()))
        };
        assert_eq!(
            line(
                "ThreadActivity/PinnedItemsUpdate",
                r#"{"userId":"8:orgid:ann","operation":"pinned","eventtime":1}"#
            )
            .as_deref(),
            Some("ann pinned a message.")
        );
        assert_eq!(
            line(
                "ThreadActivity/PinnedItemsUpdate",
                r#"{"userId":"8:orgid:ann","operation":"unpinned"}"#
            )
            .as_deref(),
            Some("ann unpinned a message.")
        );
        assert_eq!(line("ThreadActivity/PinnedItemsUpdate", "{}"), None);
        assert_eq!(
            line(
                "ThreadActivity/PictureUpdate",
                "<pictureupdate><initiator>8:orgid:ann</initiator><value>x</value></pictureupdate>"
            )
            .as_deref(),
            Some("ann changed the group profile picture.")
        );
        let removed = "<deletecustomapp><initiator>8:orgid:ann</initiator><target>28:bot</target><targetName>Polls &amp; more</targetName></deletecustomapp>";
        assert_eq!(
            line("ThreadActivity/DeleteCustomApp", removed).as_deref(),
            Some("ann removed Polls & more from the chat.")
        );
        assert_eq!(line("ThreadActivity/DeleteMember", removed), None);
        assert!(line("ThreadActivity/RetentionDeleted", "").is_some());
        assert!(line("ThreadActivity/PartialHistoryShared", "").is_some());
    }

    #[test]
    fn changed_names_of_a_meeting_read_like_teams_writes_them() {
        let line = |message_type: &str, content: &str| {
            let detail = event_detail(message_type, content, "19:meeting_x@thread.v2", None)?;
            let event = RosterEvent::from_graph(&detail, None)?;
            Some(event.text(|user_id, _| user_id.unwrap_or("nobody").to_owned()))
        };
        let renamed = |members: &str| {
            let content = format!(r#"{{"eventtime":1,"members":[{members}]}}"#);
            line("ThreadActivity/MemberRenamed", &content)
        };
        let ann = r#"{"id":"8:orgid:ann","displayNameOverride":"Annie"}"#;
        let ben = r#"{"id":"8:orgid:ben","priorDisplayNameOverride":"Benny","displayNameOverride":"Ben B"}"#;
        assert_eq!(
            renamed(ann).as_deref(),
            Some("ann changed their display name to Annie.")
        );
        assert_eq!(
            renamed(ben).as_deref(),
            Some("Benny changed their display name to Ben B.")
        );
        assert_eq!(
            renamed(&format!("{ben},{ann}")).as_deref(),
            Some("Benny and 1 other changed their display names.")
        );
        assert_eq!(renamed(""), None);
        assert_eq!(renamed(r#"{"id":"8:orgid:ann"}"#), None);
        assert_eq!(line("ThreadActivity/MemberRenamed", "<x/>"), None);
        assert_eq!(
            line("ThreadActivity/OriginalDisplayNamesRestored", "").as_deref(),
            Some("Original display names have been restored.")
        );
    }
}
