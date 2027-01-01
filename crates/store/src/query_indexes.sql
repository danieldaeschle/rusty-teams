CREATE INDEX IF NOT EXISTS messages_by_thread
    ON messages (conversation_id, reply_to_id, created_at ASC, message_id ASC)
    WHERE reply_to_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS messages_by_call_event
    ON messages (conversation_id, created_at DESC)
    WHERE call_event_json IS NOT NULL;

CREATE INDEX IF NOT EXISTS messages_by_unnamed_sender
    ON messages (conversation_id, sender_id)
    WHERE sender_id IS NOT NULL AND sender_application_id IS NULL
        AND call_event_json IS NULL
        AND (sender_name IS NULL OR sender_name = '' OR substr(sender_name, 1, 6) = 'orgid:');

CREATE INDEX IF NOT EXISTS chats_by_last_message_id
    ON chats (last_message_at DESC, id);

CREATE INDEX IF NOT EXISTS images_by_age_size
    ON images (fetched_at, key, size);

CREATE INDEX IF NOT EXISTS agent_proposals_by_state
    ON agent_proposals (state, created_at, id);

CREATE INDEX IF NOT EXISTS messages_by_unread
    ON messages (conversation_id, created_at, sender_id)
    WHERE deleted = 0 AND call_event_json IS NULL;
