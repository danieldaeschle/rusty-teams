-- The service's id of a team whose General channel is not stored: one the user is not in.
ALTER TABLE teams ADD COLUMN thread_id TEXT;
-- The next start reads the team list again, which fills it.
DELETE FROM meta WHERE key = 'teams_refreshed_at';
