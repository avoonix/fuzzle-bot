ALTER TABLE banned_sticker DROP COLUMN clip_max_match_distance;
DROP TABLE legacy_sticker_file_tag_history;

ALTER TABLE bot_state ADD COLUMN dedupe_cursor TEXT;
ALTER TABLE bot_state ADD COLUMN dedupe_done_at TIMESTAMP;

CREATE TABLE incoming_update (
    id INTEGER PRIMARY KEY,
    update_id BIGINT NOT NULL,
    sender BIGINT NOT NULL,
    replace_key TEXT NOT NULL,
    kind INTEGER NOT NULL,
    turn INTEGER NOT NULL,
    stored_at TIMESTAMP NOT NULL,
    body TEXT NOT NULL
);
CREATE INDEX incoming_update_pick ON incoming_update (turn, id);
CREATE INDEX incoming_update_sender ON incoming_update (sender, id);
ALTER TABLE bot_state ADD COLUMN update_offset BIGINT NOT NULL DEFAULT 0;

CREATE VIRTUAL TABLE sticker_set_fts USING fts5(id, title, tokenize = 'trigram');
INSERT INTO sticker_set_fts (id, title) SELECT id, title FROM sticker_set;

CREATE TRIGGER sticker_set_fts_insert AFTER INSERT ON sticker_set BEGIN
    INSERT INTO sticker_set_fts (id, title) VALUES (new.id, new.title);
END;
CREATE TRIGGER sticker_set_fts_update AFTER UPDATE OF title ON sticker_set
WHEN old.title IS NOT new.title BEGIN
    DELETE FROM sticker_set_fts WHERE id LIKE old.id AND id = old.id;
    INSERT INTO sticker_set_fts (id, title) VALUES (new.id, new.title);
END;
CREATE TRIGGER sticker_set_fts_delete AFTER DELETE ON sticker_set BEGIN
    DELETE FROM sticker_set_fts WHERE id LIKE old.id AND id = old.id;
END;

ALTER TABLE user ADD COLUMN reliability REAL;
ALTER TABLE user ADD COLUMN checked_votes INTEGER;
ALTER TABLE user ADD COLUMN vote_weight REAL;
