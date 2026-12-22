CREATE TABLE IF NOT EXISTS discarded_uploads (
    drive_id TEXT NOT NULL,
    item_id TEXT NOT NULL,
    etag TEXT NOT NULL,
    PRIMARY KEY (drive_id, item_id, etag)
);
