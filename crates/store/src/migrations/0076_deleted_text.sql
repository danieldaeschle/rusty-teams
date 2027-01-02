INSERT INTO message_search (message_search, rank) VALUES ('secure-delete', 1);
INSERT INTO title_search (title_search, rank) VALUES ('secure-delete', 1);
INSERT OR REPLACE INTO meta (key, value) VALUES ('deleted_text_cleanup', 'vacuum');
