//! What the agents did in the demo: open proposals and the access they have.

use chrono::{Duration, Utc};
use store::Store;

use crate::demo::{MARA, MARA_ID, PHOTO_SIZE, PRIORITY_CHAT, RELEASE_CHAT, at, encode_png};

pub fn meeting_draft() -> mcp::MeetingDraft {
    let start = at(-1, 10, 0);
    mcp::MeetingDraft {
        subject: "Release 42 go/no-go".to_owned(),
        start,
        end: start + Duration::minutes(30),
        attendees: vec![
            "mara.lindqvist@example.com".to_owned(),
            "jonas.ortega@example.com".to_owned(),
        ],
        description:
            "Walk through the regression results and decide on Friday's rollout.\nOwner: Mara"
                .to_owned(),
    }
}

const AGENT_DEMO_PROPOSAL: &str = "I ran the regression suite on staging: 412 passed, 0 failed. The release candidate is good to ship, @Mara Lindqvist.";

pub fn seed(store: &Store) {
    let selected =
        |ids: &[&str]| mcp::Access::Selected(ids.iter().map(|id| (*id).to_owned()).collect());
    let _ = mcp::save_policy(
        store,
        &mcp::AgentPolicy {
            enabled: true,
            chats: selected(&[RELEASE_CHAT, "demo-chat-mara", "demo-chat-meeting-standup"]),
            channels: selected(&["demo-channel-1-1"]),
            write: true,
            calendar: true,
            transcripts: false,
            meetings: true,
            ..mcp::AgentPolicy::default()
        },
    );
    let _ = store.insert_agent_proposal(&store::AgentProposalRecord {
        id: "demo-proposal".to_owned(),
        conversation_id: RELEASE_CHAT.to_owned(),
        reply_to_message_id: Some("m1".to_owned()),
        subject: None,
        text: AGENT_DEMO_PROPOSAL.to_owned(),
        send_at: None,
        forward: None,
        messages: Vec::new(),
        importance: Default::default(),
        gif: None,
        mentions: vec![store::AgentProposalMention {
            user_id: MARA_ID.to_owned(),
            name: "Mara Lindqvist".to_owned(),
        }],
        images: vec![
            store::AttachmentImage {
                name: r"C:\Projects\Release 43\Release notes.md".to_owned(),
                format: "application/octet-stream".to_owned(),
                bytes: b"# Release notes\n\nThe checklist is ready for review.".to_vec(),
                width: None,
                height: None,
            },
            store::AttachmentImage {
                name: r"C:\Projects\Release 43\Regression summary.png".to_owned(),
                format: "image/png".to_owned(),
                bytes: encode_png(&MARA),
                width: Some(PHOTO_SIZE as u32),
                height: Some(PHOTO_SIZE as u32),
            },
        ],
        agent: Some("claude".to_owned()),
        session_id: Some("demo-session-1".to_owned()),
        writer: None,
        created_at: Utc::now() - Duration::minutes(1),
        state: "pending".to_owned(),
        resolved_at: None,
    });
    let _ = store.insert_agent_proposal(&store::AgentProposalRecord {
        id: "demo-post-proposal".to_owned(),
        conversation_id: "demo-channel-1-3".to_owned(),
        reply_to_message_id: None,
        subject: Some("Release 43 checklist".to_owned()),
        text: "- Changelog reviewed\n- Staging smoke test green\n- Rollback plan in the runbook"
            .to_owned(),
        send_at: None,
        forward: None,
        messages: Vec::new(),
        importance: Default::default(),
        gif: None,
        mentions: Vec::new(),
        images: Vec::new(),
        agent: Some("claude".to_owned()),
        session_id: None,
        writer: None,
        created_at: Utc::now() - Duration::minutes(2),
        state: "pending".to_owned(),
        resolved_at: None,
    });
    let _ = store.insert_agent_reaction(&store::AgentReactionRecord {
        id: "demo-reaction".to_owned(),
        conversation_id: "demo-chat-mara".to_owned(),
        message_id: "ml1".to_owned(),
        emoji: "\u{1F44D}".to_owned(),
        agent: Some("claude".to_owned()),
        session_id: None,
        writer: None,
        created_at: Utc::now() - Duration::minutes(1),
        state: "pending".to_owned(),
        resolved_at: None,
        action: "react".to_owned(),
        text: None,
        mentions: Vec::new(),
    });
    let _ = store.insert_agent_reaction(&store::AgentReactionRecord {
        id: "demo-edit".to_owned(),
        conversation_id: PRIORITY_CHAT.to_owned(),
        message_id: "p1".to_owned(),
        emoji: String::new(),
        agent: Some("claude".to_owned()),
        session_id: None,
        writer: None,
        created_at: Utc::now() - Duration::minutes(1),
        state: "pending".to_owned(),
        resolved_at: None,
        action: "edit".to_owned(),
        text: Some(
            "Have you seen the error on staging yet? It started after the 10:30 deploy.".to_owned(),
        ),
        mentions: Vec::new(),
    });
}
