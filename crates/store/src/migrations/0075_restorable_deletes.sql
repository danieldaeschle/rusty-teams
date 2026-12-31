-- Own messages deleted here. Undo is offered for a day, also after a restart.
CREATE TABLE IF NOT EXISTS restorable_deletes (
    conversation_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    deleted_at INTEGER NOT NULL,
    PRIMARY KEY (conversation_id, message_id)
) WITHOUT ROWID;
