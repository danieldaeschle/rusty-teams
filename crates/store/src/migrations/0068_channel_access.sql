ALTER TABLE channel_layout ADD COLUMN can_leave INTEGER NOT NULL DEFAULT 0;
ALTER TABLE channel_layout ADD COLUMN post_lock TEXT;
ALTER TABLE channel_layout ADD COLUMN reply_lock TEXT;
