-- Replies sent to "thread and channel" in a Threads channel. Graph does not tell, the chat service
-- feed does. Kept apart from `messages`, so a later Graph sync of the reply cannot clear it.
CREATE TABLE IF NOT EXISTS shared_replies (
    conversation_id TEXT NOT NULL,
    message_id      TEXT NOT NULL,
    PRIMARY KEY (conversation_id, message_id)
) WITHOUT ROWID;
