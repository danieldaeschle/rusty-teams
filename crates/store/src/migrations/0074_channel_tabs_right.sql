-- Whether this user may add, rename and remove the tabs of a channel.
ALTER TABLE channel_layout ADD COLUMN change_tabs INTEGER NOT NULL DEFAULT 0;
