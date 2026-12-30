ALTER TABLE team_layout ADD COLUMN leave INTEGER NOT NULL DEFAULT 0;
DELETE FROM meta WHERE key = 'team_layout_refreshed_at';
