-- Chat history used to page by arrival time (the epochTimeStamp BACKWARD route), which the chat
-- service answers only for a recent window: chats ended early and were marked complete. Chats now
-- page along the service's older-page link; ask again for every chat marked complete without one.
-- The engine walks from the newest page to the oldest loaded message once to find the link.
-- Channels page with real links.
UPDATE sync_state
SET has_more = 1
WHERE has_more = 0
  AND older_cursor IS NULL
  AND (conversation_id IN (SELECT id FROM chats) OR conversation_id = '48:notes');
