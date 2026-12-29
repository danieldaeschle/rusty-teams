-- Where the next read of a channel's `rcmetadata` list starts: the newest `lu` (milliseconds) of
-- the entries read so far. A channel without a row has not been read, which is `startTime=0`.
CREATE TABLE IF NOT EXISTS thread_state_sync (
    conversation_id TEXT NOT NULL PRIMARY KEY,
    since_ms        INTEGER NOT NULL
) WITHOUT ROWID;
