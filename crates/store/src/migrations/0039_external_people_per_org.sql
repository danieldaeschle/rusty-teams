-- Older code shared one outsider list across orgs, so a guest org's outsiders reached the home cache.
-- Forget them; the next full chat refresh learns each org's outsiders again.
DELETE FROM external_people;
DELETE FROM meta WHERE key = 'chats_full_refreshed_at';
