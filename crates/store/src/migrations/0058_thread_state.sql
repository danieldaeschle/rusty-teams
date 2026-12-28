-- Follow and read state of the threads of a Threads channel, as the chat service feed gives it.
-- `follow` is the code of `PostFollowState` (1 explicit follow, 2 implicit, 3 unfollow), NULL when
-- the feed names none. `seen_reply_id` is `l2ch`, `unread_after` is `l2chBookmark` (NULL when 0).
CREATE TABLE IF NOT EXISTS thread_state (
    conversation_id TEXT NOT NULL,
    root_id         TEXT NOT NULL,
    follow          INTEGER,
    seen_reply_id   INTEGER,
    unread_after    INTEGER,
    PRIMARY KEY (conversation_id, root_id)
) WITHOUT ROWID;
