CREATE INDEX IF NOT EXISTS messages_by_thread
    ON messages (conversation_id, reply_to_id, created_at ASC, message_id ASC)
    WHERE reply_to_id IS NOT NULL;
