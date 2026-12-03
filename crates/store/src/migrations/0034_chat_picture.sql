ALTER TABLE chats ADD COLUMN picture_url TEXT;
DELETE FROM meta WHERE key = 'chats_full_refreshed_at';
