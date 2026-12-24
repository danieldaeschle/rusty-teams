ALTER TABLE channel_layout ADD COLUMN threaded INTEGER NOT NULL DEFAULT 0;
DELETE FROM meta WHERE key = 'team_layout_refreshed_at';
