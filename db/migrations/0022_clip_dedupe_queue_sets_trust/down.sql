ALTER TABLE user DROP COLUMN vote_weight;
ALTER TABLE user DROP COLUMN checked_votes;
ALTER TABLE user DROP COLUMN reliability;

DROP TRIGGER sticker_set_fts_delete;
DROP TRIGGER sticker_set_fts_update;
DROP TRIGGER sticker_set_fts_insert;
DROP TABLE sticker_set_fts;

ALTER TABLE bot_state DROP COLUMN update_offset;
DROP TABLE incoming_update;

ALTER TABLE bot_state DROP COLUMN dedupe_cursor;
ALTER TABLE bot_state DROP COLUMN dedupe_done_at;

ALTER TABLE banned_sticker ADD COLUMN clip_max_match_distance REAL NOT NULL DEFAULT 0;
CREATE TABLE legacy_sticker_file_tag_history (
    id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    sticker_file_id TEXT NOT NULL,
    tag TEXT NOT NULL,
    removed_by_user_id INTEGER NULL,
    added_by_user_id INTEGER NULL,
    created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
    FOREIGN KEY(sticker_file_id) REFERENCES sticker_file(id) ON UPDATE RESTRICT ON DELETE CASCADE,
    FOREIGN KEY(removed_by_user_id) REFERENCES user(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY(added_by_user_id) REFERENCES user(id) ON UPDATE RESTRICT ON DELETE RESTRICT
);
