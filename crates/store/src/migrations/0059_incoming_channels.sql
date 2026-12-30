-- The team that owns a channel shared into `team_id`, NULL for a team's own channels.
ALTER TABLE channels ADD COLUMN host_team_id TEXT;
