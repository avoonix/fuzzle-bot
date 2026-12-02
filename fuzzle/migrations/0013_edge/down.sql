ALTER TABLE banned_sticker DROP COLUMN file_unavailable;
DROP TABLE backfill;
ALTER TABLE bot_state DROP COLUMN edge_payload_done_at;
ALTER TABLE bot_state DROP COLUMN edge_payload_cursor;
DROP TRIGGER sticker_file_tag_edge_update;
DROP TRIGGER sticker_file_tag_edge_delete;
DROP TRIGGER sticker_file_tag_edge_insert;
DROP TRIGGER sticker_edge_update;
DROP TRIGGER sticker_edge_delete;
DROP TRIGGER sticker_edge_insert;
DROP TRIGGER edge_change_queue;
DROP VIEW edge_change;
ALTER TABLE job DROP COLUMN version;
INSERT OR IGNORE INTO sticker_file_tag (sticker_file_id, tag)
SELECT s.sticker_file_id, c.implied FROM sticker_file_tag s JOIN tag_closure c ON c.tag = s.tag;
