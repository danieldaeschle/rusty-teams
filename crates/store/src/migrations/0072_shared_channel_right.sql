-- Who may add shared channels to a team.
ALTER TABLE team_layout ADD COLUMN add_shared_channel INTEGER NOT NULL DEFAULT 0;
