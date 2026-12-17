-- Older code mixed orgs' outsiders; the next full chat refresh relearns them.
DELETE FROM external_people;
DELETE FROM meta WHERE key = 'chats_full_refreshed_at';
