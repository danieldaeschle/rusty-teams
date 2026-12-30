-- A live upload is held for its outbox row. Existing discards remain ready to retry.
ALTER TABLE discarded_uploads ADD COLUMN agent_outbox_id TEXT;
