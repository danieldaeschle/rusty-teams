-- "Remind me" on a message. Teams keeps reminders in the account (48:reminders); this table caches
-- them so the due toast fires offline and remembers which reminders were already shown.
CREATE TABLE IF NOT EXISTS message_reminders (
    conversation_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    root_id TEXT,
    author_id TEXT,
    author_name TEXT,
    preview TEXT NOT NULL DEFAULT '',
    remind_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    notified INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (conversation_id, message_id)
);
CREATE INDEX IF NOT EXISTS message_reminders_by_time ON message_reminders (remind_at);
