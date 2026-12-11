DELETE FROM sticker_file_tag WHERE coalesce((
    SELECT sum(vote) FROM sticker_file_tag_vote v
    WHERE v.sticker_file_id = sticker_file_tag.sticker_file_id AND v.tag = sticker_file_tag.tag
), 0) < 1;

ALTER TABLE job ADD COLUMN version INTEGER NOT NULL DEFAULT 0;

CREATE VIEW edge_change (sticker_file_id) AS SELECT NULL WHERE 0;
CREATE TRIGGER edge_change_queue INSTEAD OF INSERT ON edge_change BEGIN
    UPDATE job SET version = version + 1 WHERE kind = 2 AND target = NEW.sticker_file_id AND model = '';
    INSERT OR IGNORE INTO job (kind, target, priority, not_before) VALUES (2, NEW.sticker_file_id, 1, '1970-01-01 00:00:00');
END;
CREATE TRIGGER sticker_edge_insert AFTER INSERT ON sticker BEGIN
    INSERT INTO edge_change VALUES (NEW.sticker_file_id);
END;
CREATE TRIGGER sticker_edge_delete AFTER DELETE ON sticker BEGIN
    INSERT INTO edge_change VALUES (OLD.sticker_file_id);
END;
CREATE TRIGGER sticker_edge_update AFTER UPDATE OF sticker_file_id, emoji ON sticker BEGIN
    INSERT INTO edge_change VALUES (OLD.sticker_file_id);
    INSERT INTO edge_change VALUES (NEW.sticker_file_id);
END;
CREATE TRIGGER sticker_file_tag_edge_insert AFTER INSERT ON sticker_file_tag BEGIN
    INSERT INTO edge_change VALUES (NEW.sticker_file_id);
END;
CREATE TRIGGER sticker_file_tag_edge_delete AFTER DELETE ON sticker_file_tag BEGIN
    INSERT INTO edge_change VALUES (OLD.sticker_file_id);
END;
CREATE TRIGGER sticker_file_tag_edge_update AFTER UPDATE ON sticker_file_tag BEGIN
    INSERT INTO edge_change VALUES (OLD.sticker_file_id);
    INSERT INTO edge_change VALUES (NEW.sticker_file_id);
END;

ALTER TABLE bot_state ADD COLUMN edge_payload_cursor TEXT NULL;
ALTER TABLE bot_state ADD COLUMN edge_payload_done_at TIMESTAMP NULL;

CREATE TABLE backfill (
    model TEXT NOT NULL PRIMARY KEY,
    pass INTEGER NOT NULL DEFAULT 0,
    cursor TEXT NOT NULL DEFAULT '',
    done_at TIMESTAMP NULL
);

ALTER TABLE banned_sticker ADD COLUMN file_unavailable BOOLEAN NOT NULL DEFAULT 0;
