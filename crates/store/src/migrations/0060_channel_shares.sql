-- Further teams a shared channel is listed under, besides `channels.team_id`.
CREATE TABLE channel_shares (
    channel_id TEXT NOT NULL,
    team_id    TEXT NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
    PRIMARY KEY (channel_id, team_id)
) WITHOUT ROWID;
