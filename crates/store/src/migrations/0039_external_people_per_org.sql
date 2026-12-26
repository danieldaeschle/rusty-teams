-- Older code mixed orgs' outsiders; every org looks its people up again.
DELETE FROM external_people;
DELETE FROM meta WHERE key IN ('chats_full_refreshed_at', 'native_profiles', 'native_rosters');
