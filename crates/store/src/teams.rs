use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, Row, params};

use crate::error::Result;
use crate::models::{ChannelReadState, ChannelRecord, TeamRecord};
use crate::store::{Store, json_ids};
use crate::time::{optional_from_millis, optional_to_millis};

const CHANNEL_COLUMNS: &str = "id, team_id, name, membership_type, last_message_at, unread";

impl Store {
    pub fn upsert_teams(&self, teams: &[TeamRecord]) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        {
            let mut upsert = transaction.prepare_cached(
                "INSERT INTO teams (id, name) VALUES (?1, ?2) ON CONFLICT (id) DO UPDATE SET name = excluded.name",
            )?;
            for team in teams {
                upsert.execute(params![team.id, team.name])?;
            }
        }
        Ok(transaction.commit()?)
    }

    pub fn set_team_thread_id(&self, team_id: &str, thread_id: &str) -> Result<()> {
        self.lock()?.execute(
            "UPDATE teams SET thread_id = ?2 WHERE id = ?1",
            params![team_id, thread_id],
        )?;
        Ok(())
    }

    pub fn listed_team_thread_id(&self, team_id: &str) -> Result<Option<String>> {
        let connection = self.read()?;
        let found: Option<Option<String>> = connection
            .query_row(
                "SELECT thread_id FROM teams WHERE id = ?1",
                [team_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.flatten())
    }

    pub fn upsert_channels(&self, channels: &[ChannelRecord]) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        {
            let mut upsert = transaction.prepare_cached(
                "INSERT INTO channels (id, team_id, name, membership_type, last_message_at, unread)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (id) DO UPDATE SET
                    team_id = excluded.team_id, name = excluded.name, membership_type = excluded.membership_type,
                    last_message_at = COALESCE(excluded.last_message_at, channels.last_message_at)",
            )?;
            for channel in channels {
                upsert.execute(params![
                    channel.id,
                    channel.team_id,
                    channel.name,
                    channel.membership_type,
                    optional_to_millis(channel.last_message_at),
                    channel.unread,
                ])?;
            }
        }
        Ok(transaction.commit()?)
    }

    /// Read state comes from chatsvc only; channel metadata refreshes leave it alone.
    pub fn apply_channel_read_states(&self, states: &[ChannelReadState]) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        {
            let mut update = transaction.prepare_cached(
                "UPDATE channels SET unread = ?2,
                    last_message_at = COALESCE(?3, last_message_at),
                    read_until = COALESCE(?4, read_until)
                 WHERE id = ?1",
            )?;
            for state in states {
                update.execute(params![
                    state.channel_id,
                    state.unread,
                    optional_to_millis(state.last_message_at),
                    optional_to_millis(state.read_until)
                ])?;
            }
        }
        Ok(transaction.commit()?)
    }

    pub fn mark_channel_read(&self, channel_id: &str) -> Result<()> {
        self.lock()?
            .execute("UPDATE channels SET unread = 0 WHERE id = ?1", [channel_id])?;
        Ok(())
    }

    pub fn mark_all_channels_read(&self) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        transaction.execute("UPDATE channels SET unread = 0 WHERE unread != 0", [])?;
        transaction.execute("DELETE FROM channel_mentions", [])?;
        Ok(transaction.commit()?)
    }

    /// Clear only channels whose last known activity is covered by the server horizon.
    pub fn mark_channels_read_through(&self, horizon_ms: i64) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        transaction.execute(
            "UPDATE channels SET unread = 0
             WHERE unread != 0 AND last_message_at <= ?1",
            [horizon_ms],
        )?;
        transaction.execute(
            "UPDATE channels SET read_until = ?1 WHERE COALESCE(read_until, 0) < ?1",
            [horizon_ms],
        )?;
        transaction.execute(
            "DELETE FROM channel_mentions WHERE channel_id IN (
                 SELECT id FROM channels WHERE last_message_at <= ?1
             )",
            [horizon_ms],
        )?;
        Ok(transaction.commit()?)
    }

    pub fn remove_teams_except(&self, kept_team_ids: &[String]) -> Result<usize> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        let kept = json_ids(kept_team_ids);
        let removed = transaction.execute(
            "DELETE FROM teams WHERE id NOT IN (SELECT value FROM json_each(?1))",
            [kept],
        )?;
        transaction.commit()?;
        Ok(removed)
    }

    pub fn remove_channels_except(
        &self,
        team_id: &str,
        kept_channel_ids: &[String],
    ) -> Result<usize> {
        let connection = self.lock()?;
        Ok(connection.execute(
            "DELETE FROM channels WHERE team_id = ?1 AND id NOT IN (SELECT value FROM json_each(?2))",
            params![team_id, json_ids(kept_channel_ids)],
        )?)
    }

    pub fn team(&self, team_id: &str) -> Result<Option<TeamRecord>> {
        let connection = self.read()?;
        Ok(connection
            .query_row(
                "SELECT id, name FROM teams WHERE id = ?1",
                [team_id],
                |row| {
                    Ok(TeamRecord {
                        id: row.get(0)?,
                        name: row.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn channel_read_until(&self, channel_id: &str) -> Result<Option<DateTime<Utc>>> {
        let connection = self.read()?;
        let read_until: Option<Option<i64>> = connection
            .query_row(
                "SELECT read_until FROM channels WHERE id = ?1",
                [channel_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(optional_from_millis(read_until.flatten()))
    }

    pub fn set_channel_host(&self, channel_id: &str, host_team_id: Option<&str>) -> Result<()> {
        self.lock()?.execute(
            "UPDATE channels SET host_team_id = ?2 WHERE id = ?1",
            params![channel_id, host_team_id],
        )?;
        Ok(())
    }

    /// Replaces the channels listed under the team that another team's row holds.
    pub fn set_channel_shares(&self, team_id: &str, channel_ids: &[String]) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        transaction.execute("DELETE FROM channel_shares WHERE team_id = ?1", [team_id])?;
        transaction.execute(
            "INSERT INTO channel_shares (channel_id, team_id)
             SELECT value, ?1 FROM json_each(?2)",
            params![team_id, json_ids(channel_ids)],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// The team that owns the channel, when it is shared into the team it is listed under.
    pub fn channel_host(&self, channel_id: &str) -> Result<Option<String>> {
        let connection = self.read()?;
        let host: Option<Option<String>> = connection
            .query_row(
                "SELECT host_team_id FROM channels WHERE id = ?1",
                [channel_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(host.flatten())
    }

    /// The channels of other teams listed under the team, each with the team that owns it. A
    /// channel whose row is under another team has that one's id.
    pub fn incoming_channels(&self, team_id: &str) -> Result<Vec<(ChannelRecord, String)>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(&format!(
            "SELECT {CHANNEL_COLUMNS}, COALESCE(host_team_id, team_id) FROM channels
             WHERE team_id = ?1 AND host_team_id IS NOT NULL
                OR id IN (SELECT channel_id FROM channel_shares WHERE team_id = ?1)"
        ))?;
        let channels = statement
            .query_map([team_id], |row| Ok((channel_from_row(row)?, row.get(6)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(channels)
    }

    pub fn channel(&self, channel_id: &str) -> Result<Option<ChannelRecord>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(&format!(
            "SELECT {CHANNEL_COLUMNS} FROM channels WHERE id = ?1"
        ))?;
        let mut channels = statement
            .query_map([channel_id], channel_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(channels.pop())
    }
}

pub(crate) fn channel_from_row(row: &Row<'_>) -> rusqlite::Result<ChannelRecord> {
    Ok(ChannelRecord {
        id: row.get(0)?,
        team_id: row.get(1)?,
        name: row.get(2)?,
        membership_type: row.get(3)?,
        last_message_at: optional_from_millis(row.get(4)?),
        unread: row.get(5)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ChannelMentions;

    #[test]
    fn mark_channels_read_through_preserves_newer_and_unknown_activity() {
        let store = Store::open_in_memory().unwrap();
        store
            .upsert_teams(&[TeamRecord {
                id: "team".into(),
                name: "Team".into(),
            }])
            .unwrap();
        let channels =
            [("old", Some(100)), ("new", Some(300)), ("unknown", None)].map(|(id, timestamp)| {
                ChannelRecord {
                    id: id.into(),
                    team_id: "team".into(),
                    name: id.into(),
                    membership_type: None,
                    last_message_at: timestamp.and_then(DateTime::from_timestamp_millis),
                    unread: true,
                }
            });
        store.upsert_channels(&channels).unwrap();
        let counts = channels.map(|channel| {
            (
                channel.id,
                ChannelMentions {
                    personal: 1,
                    ..Default::default()
                },
            )
        });
        store.replace_channel_mentions(&counts).unwrap();

        store.mark_channels_read_through(200).unwrap();
        store.mark_channels_read_through(150).unwrap();
        assert_eq!(
            store
                .channel_read_until("new")
                .unwrap()
                .unwrap()
                .timestamp_millis(),
            200
        );

        let sidebar = store.sidebar().unwrap();
        let team = &sidebar.teams[0];
        assert!(!store.channel("old").unwrap().unwrap().unread);
        assert!(team.channel_mentions("old").is_empty());
        for id in ["new", "unknown"] {
            assert!(store.channel(id).unwrap().unwrap().unread);
            assert_eq!(team.channel_mentions(id).personal, 1);
        }
    }
}
