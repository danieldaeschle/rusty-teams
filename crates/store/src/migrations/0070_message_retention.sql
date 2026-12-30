-- The retention policy of the organization: content up to this time is gone.
CREATE TABLE IF NOT EXISTS message_retention (
    conversation_id TEXT PRIMARY KEY NOT NULL,
    retained_from INTEGER NOT NULL
) WITHOUT ROWID;
