-- "Remove chat history": messages up to this time are not stored again.
CREATE TABLE IF NOT EXISTS cleared_history (
    conversation_id TEXT PRIMARY KEY NOT NULL,
    cleared_until INTEGER NOT NULL
) WITHOUT ROWID;
