CREATE TABLE IF NOT EXISTS draft_sync (
    conversation_id TEXT PRIMARY KEY,
    draft_id TEXT NOT NULL,
    client_message_id TEXT NOT NULL,
    version INTEGER,
    payload TEXT
);
