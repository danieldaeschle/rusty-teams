-- A listed departure or rename keeps a chat at its stored time. The listed event's time is kept
-- apart, so a refresh after a restart knows it was already listed, and the check for a message sent
-- before it is made once.
ALTER TABLE chats ADD COLUMN listed_departure_at INTEGER;
ALTER TABLE chats ADD COLUMN departure_checked_at INTEGER;
