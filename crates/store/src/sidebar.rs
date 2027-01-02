#[cfg(test)]
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::LazyLock;

use rusqlite::OptionalExtension;
use rusqlite::params;

use crate::error::Result;
use crate::models::{
    ChannelAccess, ChannelLock, ChannelMentions, ChannelNotificationLevel, ChannelNotifications,
    ChannelRecord, ChannelTabRecord, Sidebar, SidebarTeam, TeamLayoutRecord, TeamRecord,
    TeamRights,
};
use crate::store::Store;
use crate::teams::channel_from_row;

const GENERAL_FALLBACK_NAME: &str = "General";

const INSERT_CHANNEL_TAB: &str =
    "INSERT OR REPLACE INTO channel_tabs (channel_id, position, tab_id, name, definition_id, open_url)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6)";

struct TeamRow {
    team: TeamRecord,
    position: Option<i64>,
    hidden: bool,
    rights: TeamRights,
}

#[derive(Clone)]
struct ChannelRow {
    channel: ChannelRecord,
    general: bool,
    hidden: bool,
    threaded: bool,
    notifications: ChannelNotifications,
    access: ChannelAccess,
}

fn lock_from_row(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Option<ChannelLock>> {
    let key: Option<String> = row.get(index)?;
    Ok(key.as_deref().and_then(ChannelLock::from_key))
}

impl Store {
    pub fn sidebar(&self) -> Result<Sidebar> {
        Ok(Sidebar {
            chats: self.recent_chats(usize::MAX >> 1)?,
            teams: self.sidebar_teams()?,
        })
    }

    /// The teams and channels of [`Store::sidebar`].
    pub fn sidebar_teams(&self) -> Result<Vec<SidebarTeam>> {
        let connection = self.read()?;
        let mut team_rows: Vec<TeamRow> = connection
            .prepare_cached(
                "SELECT teams.id, teams.name, team_layout.position, COALESCE(team_layout.hidden, 0),
                        COALESCE(team_layout.owner, 0), COALESCE(team_layout.add_channel, 0),
                        COALESCE(team_layout.add_private_channel, 0),
                        COALESCE(team_layout.edit_channel, 0), COALESCE(team_layout.delete_channel, 0),
                        COALESCE(team_layout.leave, 0), COALESCE(team_layout.add_workflow, 0),
                        COALESCE(team_layout.add_shared_channel, 0)
                 FROM teams LEFT JOIN team_layout ON team_layout.team_id = teams.id",
            )?
            .query_map([], |row| {
                Ok(TeamRow {
                    team: TeamRecord {
                        id: row.get(0)?,
                        name: row.get(1)?,
                    },
                    position: row.get(2)?,
                    hidden: row.get(3)?,
                    rights: TeamRights {
                        owner: row.get(4)?,
                        add_channel: row.get(5)?,
                        add_private_channel: row.get(6)?,
                        edit_channel: row.get(7)?,
                        delete_channel: row.get(8)?,
                        leave: row.get(9)?,
                        add_workflow: row.get(10)?,
                        add_shared_channel: row.get(11)?,
                    },
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        team_rows.sort_by_cached_key(|row| {
            (
                row.position.is_none(),
                row.position.unwrap_or(i64::MAX),
                sort_key(&row.team.name),
                row.team.id.clone(),
            )
        });
        let mut channel_rows: Vec<ChannelRow> = connection
            .prepare_cached(
                "SELECT id, team_id, name, membership_type, last_message_at, unread,
                        COALESCE(channel_layout.general, name = ?1), COALESCE(channel_layout.hidden, 0),
                        COALESCE(channel_layout.notification_level, 'feed'),
                        COALESCE(channel_layout.include_replies, 0),
                        COALESCE(channel_layout.threaded, 0),
                        COALESCE(channel_layout.can_leave, 0),
                        channel_layout.post_lock, channel_layout.reply_lock,
                        COALESCE(channel_layout.change_tabs, 0)
                 FROM channels LEFT JOIN channel_layout ON channel_layout.channel_id = channels.id",
            )?
            .query_map(params![GENERAL_FALLBACK_NAME], |row| {
                Ok(ChannelRow {
                    channel: channel_from_row(row)?,
                    general: row.get(6)?,
                    hidden: row.get(7)?,
                    notifications: ChannelNotifications {
                        level: ChannelNotificationLevel::from_key(&row.get::<_, String>(8)?),
                        include_replies: row.get(9)?,
                    },
                    threaded: row.get(10)?,
                    access: ChannelAccess {
                        can_leave: row.get(11)?,
                        post_lock: lock_from_row(row, 12)?,
                        reply_lock: lock_from_row(row, 13)?,
                        change_tabs: row.get(14)?,
                    },
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let shares: Vec<(String, String)> = connection
            .prepare_cached("SELECT channel_id, team_id FROM channel_shares")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (channel_id, team_id) in shares {
            let found = channel_rows.iter().find(|row| row.channel.id == channel_id);
            if let Some(mut row) = found.filter(|row| row.channel.team_id != team_id).cloned() {
                row.channel.team_id = team_id;
                channel_rows.push(row);
            }
        }
        channel_rows.sort_by_cached_key(|row| {
            (
                !row.general,
                sort_key(&row.channel.name),
                row.channel.id.clone(),
            )
        });
        let mentions: HashMap<String, ChannelMentions> = connection
            .prepare_cached("SELECT channel_id, personal, channel, team FROM channel_mentions")?
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    ChannelMentions {
                        personal: row.get(1)?,
                        channel: row.get(2)?,
                        team: row.get(3)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut teams: Vec<SidebarTeam> = team_rows
            .into_iter()
            .map(|row| SidebarTeam {
                team: row.team,
                channels: Vec::new(),
                hidden: row.hidden,
                rights: row.rights,
                hidden_channel_ids: Vec::new(),
                threaded_channel_ids: Vec::new(),
                notifications: HashMap::new(),
                mentions: HashMap::new(),
                access: HashMap::new(),
            })
            .collect();
        let team_index: HashMap<String, usize> = teams
            .iter()
            .enumerate()
            .map(|(index, entry)| (entry.team.id.clone(), index))
            .collect();
        for row in channel_rows {
            if let Some(&index) = team_index.get(&row.channel.team_id) {
                let team = &mut teams[index];
                // Teams keeps an archived channel out of the channel list.
                let archived = row.access.post_lock == Some(ChannelLock::ChannelArchived);
                if row.access != ChannelAccess::default() {
                    team.access.insert(row.channel.id.clone(), row.access);
                }
                if row.hidden || archived {
                    team.hidden_channel_ids.push(row.channel.id.clone());
                }
                if row.threaded {
                    team.threaded_channel_ids.push(row.channel.id.clone());
                }
                if row.notifications != ChannelNotifications::default() {
                    team.notifications
                        .insert(row.channel.id.clone(), row.notifications);
                }
                if let Some(found) = mentions.get(&row.channel.id).cloned() {
                    team.mentions.insert(row.channel.id.clone(), found);
                }
                team.channels.push(row.channel);
            }
        }
        Ok(teams)
    }

    pub fn replace_team_layout(&self, layout: &[TeamLayoutRecord]) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        transaction.execute("DELETE FROM team_layout", [])?;
        transaction.execute(
            "DELETE FROM meta WHERE key GLOB 'verified_team_thread:*'",
            [],
        )?;
        transaction.execute("DELETE FROM channel_layout", [])?;
        transaction.execute("DELETE FROM channel_tabs", [])?;
        {
            let mut team_insert = transaction.prepare_cached(
                "INSERT OR REPLACE INTO team_layout
                    (team_id, position, hidden, owner, add_channel, add_private_channel, edit_channel, delete_channel, leave, add_workflow, add_shared_channel)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?;
            let mut thread_insert = transaction.prepare_cached(
                // Reject ambiguous layouts. A second General designation invalidates the mapping.
                "INSERT INTO meta (key, value) VALUES ('verified_team_thread:' || ?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = ''",
            )?;
            let mut channel_insert = transaction.prepare_cached(
                "INSERT OR REPLACE INTO channel_layout
                    (channel_id, general, hidden, notification_level, include_replies, substrate_group_id, threaded, external_members, can_leave, post_lock, reply_lock, change_tabs)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            )?;
            let mut tab_insert = transaction.prepare_cached(INSERT_CHANNEL_TAB)?;
            for (position, team) in layout.iter().enumerate() {
                team_insert.execute(params![
                    team.team_id,
                    position as i64,
                    team.hidden,
                    team.rights.owner,
                    team.rights.add_channel,
                    team.rights.add_private_channel,
                    team.rights.edit_channel,
                    team.rights.delete_channel,
                    team.rights.leave,
                    team.rights.add_workflow,
                    team.rights.add_shared_channel
                ])?;
                for channel in &team.channels {
                    if channel.general {
                        thread_insert.execute(params![team.team_id, channel.channel_id])?;
                    }
                    channel_insert.execute(params![
                        channel.channel_id,
                        channel.general,
                        channel.hidden,
                        channel.notifications.level.key(),
                        channel.notifications.include_replies,
                        channel.substrate_group_id,
                        channel.threaded,
                        channel.external_members,
                        channel.access.can_leave,
                        channel.access.post_lock.map(ChannelLock::key),
                        channel.access.reply_lock.map(ChannelLock::key),
                        channel.access.change_tabs
                    ])?;
                    for (tab_position, tab) in channel.tabs.iter().enumerate() {
                        tab_insert.execute(params![
                            channel.channel_id,
                            tab_position as i64,
                            tab.tab_id,
                            tab.name,
                            tab.definition_id,
                            tab.open_url
                        ])?;
                    }
                }
            }
        }
        Ok(transaction.commit()?)
    }

    /// Replaces every stored mention count; channels left out have none.
    pub fn replace_channel_mentions(&self, mentions: &[(String, ChannelMentions)]) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        transaction.execute("DELETE FROM channel_mentions", [])?;
        {
            let mut insert = transaction.prepare_cached(
                "INSERT OR REPLACE INTO channel_mentions (channel_id, personal, channel, team)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (channel_id, counts) in mentions.iter().filter(|(_, counts)| !counts.is_empty()) {
                insert.execute(params![
                    channel_id,
                    counts.personal,
                    counts.channel,
                    counts.team
                ])?;
            }
        }
        Ok(transaction.commit()?)
    }

    pub fn clear_channel_mentions(&self, channel_id: &str) -> Result<()> {
        self.lock()?.execute(
            "DELETE FROM channel_mentions WHERE channel_id = ?1",
            [channel_id],
        )?;
        Ok(())
    }

    pub fn channel_has_external_members(&self, channel_id: &str) -> Result<bool> {
        let connection = self.read()?;
        let found: Option<bool> = connection
            .query_row(
                "SELECT external_members FROM channel_layout WHERE channel_id = ?1",
                [channel_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.unwrap_or(false))
    }

    pub fn channel_substrate_group_id(&self, channel_id: &str) -> Result<Option<String>> {
        let connection = self.read()?;
        Ok(connection
            .prepare_cached("SELECT substrate_group_id FROM channel_layout WHERE channel_id = ?1")?
            .query_map([channel_id], |row| row.get::<_, Option<String>>(0))?
            .next()
            .transpose()?
            .flatten())
    }

    pub fn rename_channel(&self, channel_id: &str, name: &str) -> Result<()> {
        self.lock()?.execute(
            "UPDATE channels SET name = ?2 WHERE id = ?1",
            params![channel_id, name],
        )?;
        Ok(())
    }

    pub fn rename_team(&self, team_id: &str, name: &str) -> Result<()> {
        self.lock()?.execute(
            "UPDATE teams SET name = ?2 WHERE id = ?1",
            params![team_id, name],
        )?;
        Ok(())
    }

    pub fn remove_channel(&self, channel_id: &str) -> Result<()> {
        self.lock()?
            .execute("DELETE FROM channels WHERE id = ?1", [channel_id])?;
        Ok(())
    }

    /// With its channels and their messages.
    pub fn remove_team(&self, team_id: &str) -> Result<()> {
        let channel_ids: Vec<String> = self
            .read()?
            .prepare_cached("SELECT id FROM channels WHERE team_id = ?1")?
            .query_map([team_id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        self.remove_chats(&channel_ids)?;
        self.lock()?
            .execute("DELETE FROM teams WHERE id = ?1", [team_id])?;
        Ok(())
    }

    /// Only edit a verified standard channel with channel editing rights.
    pub fn editable_channel_layout(&self, id: &str) -> Result<Option<(String, bool)>> {
        let connection = self.read()?;
        Ok(connection
            .prepare_cached(
                "SELECT g.id, l.threaded FROM channels c
             JOIN channel_layout l ON l.channel_id = c.id
             JOIN team_layout t ON t.team_id = c.team_id
             JOIN meta m ON m.key = 'verified_team_thread:' || c.team_id
             JOIN channels g ON g.id = m.value AND g.team_id = c.team_id
             WHERE c.id = ?1 AND lower(c.membership_type) = 'standard'
               AND t.edit_channel = 1 AND l.general = 0 AND l.substrate_group_id IS NULL
               AND g.id <> c.id AND g.id <> ''",
            )?
            .query_map([id], |row| Ok((row.get(0)?, row.get(1)?)))?
            .next()
            .transpose()?)
    }

    pub fn save_confirmed_channel_layout(
        &self,
        team_thread: &str,
        id: &str,
        threaded: bool,
    ) -> Result<bool> {
        Ok(self.lock()?.execute(
            "UPDATE channel_layout SET threaded=?2 WHERE channel_id=?1 AND general=0
             AND substrate_group_id IS NULL AND EXISTS (
                SELECT 1 FROM channels c
                JOIN meta m ON m.key='verified_team_thread:' || c.team_id
                JOIN channels g ON g.id=m.value AND g.team_id=c.team_id
                WHERE c.id=?1 AND lower(c.membership_type)='standard' AND g.id=?3 AND g.id<>c.id
             )",
            params![id, threaded, team_thread],
        )? == 1)
    }

    pub fn set_channel_archived(&self, channel_id: &str, archived: bool) -> Result<()> {
        let lock = archived.then(|| ChannelLock::ChannelArchived.key());
        self.lock()?.execute(
            "UPDATE channel_layout SET post_lock=?2, reply_lock=?2, change_tabs=?3
             WHERE channel_id=?1",
            params![channel_id, lock, !archived],
        )?;
        Ok(())
    }

    /// Whether Teams lays the channel out as Threads (`modality`), false while that is not known.
    pub fn channel_threaded(&self, channel_id: &str) -> Result<bool> {
        let connection = self.read()?;
        Ok(connection
            .prepare_cached("SELECT threaded FROM channel_layout WHERE channel_id = ?1")?
            .query_map(params![channel_id], |row| row.get::<_, bool>(0))?
            .next()
            .transpose()?
            .unwrap_or(false))
    }

    /// The team's own thread id, which Teams' CSA routes take: the id of its General channel.
    pub fn team_thread_id(&self, team_id: &str) -> Result<Option<String>> {
        let connection = self.read()?;
        Ok(connection
            .prepare_cached(
                "SELECT channels.id FROM channels
                 LEFT JOIN channel_layout ON channel_layout.channel_id = channels.id
                 WHERE channels.team_id = ?1
                   AND COALESCE(channel_layout.general, channels.name = ?2)
                 ORDER BY channels.id LIMIT 1",
            )?
            .query_map(params![team_id, GENERAL_FALLBACK_NAME], |row| row.get(0))?
            .next()
            .transpose()?)
    }

    /// Mention rosters and tags require one service-confirmed General channel
    /// that still belongs to this team. Never infer its identity from a name.
    pub fn verified_team_thread_id(&self, team_id: &str) -> Result<Option<String>> {
        let connection = self.read()?;
        Ok(connection
            .prepare_cached(
                "SELECT channels.id FROM channels JOIN meta ON channels.id = meta.value
                 WHERE channels.team_id = ?1 AND meta.key = 'verified_team_thread:' || ?1
                   AND meta.value <> ''",
            )?
            .query_map([team_id], |row| row.get(0))?
            .next()
            .transpose()?)
    }

    pub fn set_channel_notifications(
        &self,
        channel_id: &str,
        notifications: ChannelNotifications,
    ) -> Result<()> {
        self.lock()?.execute(
            "INSERT INTO channel_layout (channel_id, general, notification_level, include_replies)
             SELECT id, name = ?2, ?3, ?4 FROM channels WHERE id = ?1
             ON CONFLICT (channel_id) DO UPDATE SET
                 notification_level = excluded.notification_level,
                 include_replies = excluded.include_replies",
            params![
                channel_id,
                GENERAL_FALLBACK_NAME,
                notifications.level.key(),
                notifications.include_replies
            ],
        )?;
        Ok(())
    }

    pub fn set_channel_hidden(&self, channel_id: &str, hidden: bool) -> Result<()> {
        self.lock()?.execute(
            "INSERT INTO channel_layout (channel_id, general, hidden)
             SELECT id, name = ?2, ?3 FROM channels WHERE id = ?1
             ON CONFLICT (channel_id) DO UPDATE SET hidden = excluded.hidden",
            params![channel_id, GENERAL_FALLBACK_NAME, hidden],
        )?;
        Ok(())
    }

    pub fn set_team_hidden(&self, team_id: &str, hidden: bool) -> Result<()> {
        self.lock()?.execute(
            "INSERT INTO team_layout (team_id, position, hidden)
             SELECT ?1, COALESCE(MAX(position) + 1, 0), ?2 FROM team_layout WHERE true
             ON CONFLICT (team_id) DO UPDATE SET hidden = excluded.hidden",
            params![team_id, hidden],
        )?;
        Ok(())
    }
}

impl Store {
    pub fn channel_tabs(&self, channel_id: &str) -> Result<Vec<ChannelTabRecord>> {
        let connection = self.read()?;
        let tabs = connection
            .prepare_cached(
                "SELECT tab_id, name, definition_id, open_url FROM channel_tabs
                 WHERE channel_id = ?1 ORDER BY position",
            )?
            .query_map(params![channel_id], |row| {
                Ok(ChannelTabRecord {
                    tab_id: row.get(0)?,
                    name: row.get(1)?,
                    definition_id: row.get(2)?,
                    open_url: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(tabs)
    }

    pub fn set_channel_tabs(&self, channel_id: &str, tabs: &[ChannelTabRecord]) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        transaction.execute(
            "DELETE FROM channel_tabs WHERE channel_id = ?1",
            [channel_id],
        )?;
        for (position, tab) in tabs.iter().enumerate() {
            transaction.execute(
                INSERT_CHANNEL_TAB,
                params![
                    channel_id,
                    position as i64,
                    tab.tab_id,
                    tab.name,
                    tab.definition_id,
                    tab.open_url
                ],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }
}

#[cfg(test)]
fn compare_names(left: &str, right: &str) -> Ordering {
    sort_key(left).cmp(&sort_key(right))
}

/// Sort key that orders names the way a person reads them: case and accents only break
/// ties, so "Élodie" sorts with the E names and "Österreich" with the O names. Build it once
/// per name (`sort_by_cached_key`), it allocates.
pub fn name_sort_key(name: &str) -> NameSortKey {
    let (primary, lowered) = sort_key(name);
    NameSortKey(primary, lowered, name.to_owned())
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct NameSortKey(Vec<(u8, u32)>, String, String);

const PUNCTUATION_ORDER: &str = "_-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";

const LETTER_FOLDS: &[(&str, &str)] = &[
    ("àáâãäåāăąạảấầẩẫậắằẳẵặ", "a"),
    ("æ", "ae"),
    ("çćĉċč", "c"),
    ("ďđ", "d"),
    ("èéêëēĕėęěẹẻẽếềểễệ", "e"),
    ("ĝğġģ", "g"),
    ("ĥħ", "h"),
    ("ìíîïĩīĭįıǐỉị", "i"),
    ("ĵ", "j"),
    ("ķ", "k"),
    ("ĺļľŀł", "l"),
    ("ñńņňŉ", "n"),
    ("òóôõöøōŏőǒơọỏốồổỗộớờởỡợ", "o"),
    ("œ", "oe"),
    ("ŕŗř", "r"),
    ("śŝşšș", "s"),
    ("ß", "ss"),
    ("ţťŧț", "t"),
    ("ùúûüũūŭůűųǔưụủứừửữự", "u"),
    ("ŵ", "w"),
    ("ýÿŷỳỵỷỹ", "y"),
    ("źżž", "z"),
    // Cyrillic letters that sort with a base letter in Ukrainian and Russian order.
    ("ґ", "г"),
    ("єё", "е"),
    ("ії", "и"),
];

static BASE_LETTERS: LazyLock<HashMap<char, &'static str>> = LazyLock::new(|| {
    LETTER_FOLDS
        .iter()
        .flat_map(|(variants, base)| variants.chars().map(|variant| (variant, *base)))
        .collect()
});

fn base_letters(lowercase: char) -> Option<&'static str> {
    if lowercase.is_ascii() {
        return None;
    }
    BASE_LETTERS.get(&lowercase).copied()
}

/// An accent stored as its own character after the letter, as in "e\u{301}".
fn is_combining_accent(character: char) -> bool {
    matches!(character, '\u{300}'..='\u{36f}')
}

/// Lower case without accents, so a search for "elodie" finds "Élodie".
pub fn folded_name(name: &str) -> String {
    let mut folded = String::with_capacity(name.len());
    for character in name.chars().flat_map(char::to_lowercase) {
        match base_letters(character) {
            Some(base) => folded.push_str(base),
            None if is_combining_accent(character) => {}
            None => folded.push(character),
        }
    }
    folded
}

fn push_primary_weights(character: char, out: &mut Vec<(u8, u32)>) {
    if character.is_whitespace() {
        out.push((0, 0));
        return;
    }
    if let Some(position) = PUNCTUATION_ORDER.find(character) {
        out.push((1, position as u32));
        return;
    }
    if character.is_ascii_digit() || character.is_alphabetic() {
        let class = if character.is_numeric() { 2 } else { 3 };
        if let Some(base) = base_letters(character) {
            for letter in base.chars() {
                out.push((class, letter as u32));
            }
            return;
        }
        out.push((class, character as u32));
        return;
    }
    out.push((1, PUNCTUATION_ORDER.len() as u32 + character as u32));
}

fn sort_key(name: &str) -> (Vec<(u8, u32)>, String) {
    let trimmed = name.trim_start();
    let mut lowered = String::with_capacity(trimmed.len());
    for character in trimmed.chars() {
        if character.is_ascii() {
            lowered.push(character.to_ascii_lowercase());
        } else {
            lowered.extend(character.to_lowercase());
        }
    }
    let mut primary = Vec::with_capacity(lowered.len());
    for character in lowered.chars() {
        push_primary_weights(character, &mut primary);
    }
    (primary, lowered)
}

#[cfg(test)]
mod tests {
    use super::{compare_names, folded_name, name_sort_key};
    use crate::store::Store;
    use std::cmp::Ordering;

    #[test]
    fn a_channel_is_threaded_only_when_its_layout_says_so() {
        use crate::models::{ChannelLayoutRecord, TeamLayoutRecord, TeamRights};
        let store = Store::open_in_memory().unwrap();
        let channel = |channel_id: &str, threaded| ChannelLayoutRecord {
            channel_id: channel_id.into(),
            general: false,
            hidden: false,
            tabs: Vec::new(),
            notifications: Default::default(),
            substrate_group_id: None,
            threaded,
            external_members: false,
            access: Default::default(),
        };
        assert!(
            !store.channel_threaded("19:a").unwrap(),
            "unknown: not threaded"
        );
        store
            .replace_team_layout(&[TeamLayoutRecord {
                team_id: "t".into(),
                copy_blocked: false,
                hidden: false,
                rights: TeamRights::default(),
                channels: vec![channel("19:a", true), channel("19:b", false)],
            }])
            .unwrap();
        assert!(store.channel_threaded("19:a").unwrap());
        assert!(!store.channel_threaded("19:b").unwrap());
    }

    #[test]
    fn names_compare_like_a_person_reads_them() {
        assert_eq!(compare_names("alpha", "Beta"), Ordering::Less);
        assert_eq!(compare_names("Übergabe", "Zoll"), Ordering::Less);
        assert_eq!(compare_names("Übergabe", "Tests"), Ordering::Greater);
        assert_eq!(compare_names("🚩 Rollout", "Alpha"), Ordering::Less);
        assert_eq!(compare_names("Élodie", "Zoé"), Ordering::Less);
        assert_eq!(compare_names("Österreich", "Polen"), Ordering::Less);
        assert_eq!(compare_names("Łukasz", "Marta"), Ordering::Less);
        assert_eq!(compare_names("Ștefan", "Tudor"), Ordering::Less);
        assert_eq!(compare_names("Італія", "Канада"), Ordering::Less);
        assert_eq!(compare_names("Єгипет", "Жовква"), Ordering::Less);
    }

    #[test]
    fn name_sort_key_orders_like_compare_names_and_breaks_case_ties() {
        let mut names = ["Zoé", "anna", "Élodie", "Anna", "Österreich"];
        names.sort_by_cached_key(|name| name_sort_key(name));
        assert_eq!(names, ["Anna", "anna", "Élodie", "Österreich", "Zoé"]);
    }

    #[test]
    fn folded_names_have_no_case_and_no_accents() {
        assert_eq!(folded_name("Élodie Weiß"), "elodie weiss");
        assert_eq!(folded_name("Łukasz ØRSTED"), "lukasz orsted");
        assert_eq!(folded_name("İbrahim Nguyễn"), "ibrahim nguyen");
        assert_eq!(folded_name("Zoe\u{308}"), "zoe");
        assert_eq!(folded_name("Release 42 / 日本"), "release 42 / 日本");
    }

    #[test]
    fn tie_breaks_follow_locale_compare() {
        let ordered = ["x y", "x_y", "x-y", "xy"];
        for pair in ordered.windows(2) {
            assert_eq!(compare_names(pair[0], pair[1]), Ordering::Less);
        }
        assert_eq!(compare_names("_a", "-a"), Ordering::Less);
        assert_eq!(compare_names("-a", "(a"), Ordering::Less);
        assert_eq!(compare_names("(a", "#a"), Ordering::Less);
        assert_eq!(compare_names("#a", "🚩a"), Ordering::Less);
        assert_eq!(compare_names("10 x", "2 x"), Ordering::Less);
        assert_eq!(compare_names("9", "a"), Ordering::Less);
        assert_eq!(compare_names("e", "é"), Ordering::Less);
        assert_eq!(compare_names("ss", "ß"), Ordering::Less);
        assert_eq!(compare_names("a", "ä"), Ordering::Less);
        assert_eq!(compare_names("ä", "ae"), Ordering::Less);
        assert_eq!(compare_names("ø", "p"), Ordering::Less);
        assert_eq!(compare_names("o", "ø"), Ordering::Less);
        assert_eq!(compare_names("ł", "m"), Ordering::Less);
        assert_eq!(compare_names("ı", "j"), Ordering::Less);
    }
}
