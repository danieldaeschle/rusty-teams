-- Older code set preview_at on listed chats whose line it could not read (departures, renames, file or
-- card messages), which now marks the line as known to be empty. Forget that time so the line is filled
-- from the cached messages on the next open; deleted lines and chats with a line are left alone.
UPDATE chats
SET preview_at = NULL
WHERE preview_at IS NOT NULL
  AND last_message_preview IS NULL
  AND NOT last_message_deleted;
