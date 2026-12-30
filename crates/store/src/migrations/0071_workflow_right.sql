-- Who may set up workflows in the channels of a team.
ALTER TABLE team_layout ADD COLUMN add_workflow INTEGER NOT NULL DEFAULT 0;
