CREATE INDEX IF NOT EXISTS messages_by_thread
    ON messages (conversation_id, reply_to_id, created_at ASC, message_id ASC)
    WHERE reply_to_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS messages_by_call_event
    ON messages (conversation_id, created_at DESC)
    WHERE call_event_json IS NOT NULL;

CREATE INDEX IF NOT EXISTS chats_by_last_message_id
    ON chats (last_message_at DESC, id);

CREATE INDEX IF NOT EXISTS images_by_age_size
    ON images (fetched_at, key, size);

CREATE INDEX IF NOT EXISTS agent_proposals_by_state
    ON agent_proposals (state, created_at, id);
