use rusqlite::{Connection, Transaction};

use crate::error::{Error, Result};
use crate::search;

struct Migration {
    script: &'static str,
    after: Option<fn(&Transaction<'_>) -> Result<()>>,
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        script: include_str!("migrations/0001_initial.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0002_delta_and_meta.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0003_previews_avatars_folders.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0004_images_and_search.sql"),
        after: Some(search::backfill),
    },
    Migration {
        script: include_str!("migrations/0005_team_layout.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0006_presence.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0007_sender_application.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0008_activity.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0009_muted.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0010_name_lookup_indexes.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0011_message_links.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0012_outbox_drafts.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0013_message_subject.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0014_folder_expanded.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0015_channel_tabs.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0016_channel_notifications.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0017_agents.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0018_agent_rich_proposals.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0019_messages_by_sender.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0020_call_events.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0021_recording_events.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0022_read_horizons.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0023_channel_mentions.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0024_message_importance.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0025_float_message_ids.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0026_channel_read_until.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0027_team_rights.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0028_chat_preview_at.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0029_departed_names.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0030_chat_time_without_departures.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0031_agent_meeting_proposals.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0032_external_people.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0033_full_chat_refresh_for_external_people.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0034_agent_proposal_subject.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0035_chat_picture.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0036_calendar_events.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0037_chat_history_by_link.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0038_chat_line_never_known.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0039_external_people_per_org.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0040_agent_message_actions.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0041_agent_proposal_writers.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0042_discarded_uploads.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0043_listed_departures.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0044_folder_sort_type.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0045_channel_threaded.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0046_draft_sync.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0047_folder_emoji.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0048_folder_unread_only.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0049_leave_team.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0050_message_reminders.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0051_agent_proposal_send_at.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0052_agent_proposal_forward.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0053_agent_proposal_messages.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0054_agent_proposal_importance.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0055_agent_proposal_gif.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0056_chat_threads.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0057_shared_replies.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0058_thread_state.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0059_incoming_channels.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0060_channel_shares.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0061_channel_external_members.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0062_team_thread_id.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0063_agent_uploads.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0064_thread_state_sync.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0065_cleared_history.sql"),
        after: None,
    },
    Migration {
        script: "",
        after: Some(search::reindex_formatted),
    },
    Migration {
        script: include_str!("migrations/0066_chat_requests.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0067_guests.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0068_channel_access.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0069_chat_writing.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0070_message_retention.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0071_workflow_right.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0072_shared_channel_right.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0073_meeting_answer.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0074_channel_tabs_right.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0075_restorable_deletes.sql"),
        after: None,
    },
    Migration {
        script: include_str!("migrations/0076_deleted_text.sql"),
        after: None,
    },
];

pub fn latest_version() -> i64 {
    MIGRATIONS.len() as i64
}

pub fn migrate(connection: &mut Connection) -> Result<()> {
    let found: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if found > latest_version() {
        return Err(Error::SchemaTooNew {
            found,
            supported: latest_version(),
        });
    }
    for (index, migration) in MIGRATIONS.iter().enumerate().skip(found as usize) {
        let transaction = connection.transaction()?;
        transaction.execute_batch(migration.script)?;
        if let Some(after) = migration.after {
            after(&transaction)?;
        }
        transaction.pragma_update(None, "user_version", index as i64 + 1)?;
        transaction.commit()?;
    }
    // These optional indexes do not change the stored schema or data format. Keep the
    // existing schema version so earlier binaries can still open the database.
    if let Err(error) = connection.execute_batch(include_str!("query_indexes.sql")) {
        log::warn!("query indexes not created: {error}");
    }
    Ok(())
}
