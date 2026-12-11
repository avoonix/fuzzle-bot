ALTER TABLE job ADD COLUMN turn INTEGER NOT NULL DEFAULT 0;
CREATE INDEX job_pick ON job (kind, model, priority, turn, id);

DELETE FROM job WHERE kind = 2;
UPDATE bot_state SET edge_payload_cursor = NULL, edge_payload_done_at = NULL;

UPDATE job SET turn = ranked.turn
FROM (SELECT id, row_number() OVER (PARTITION BY kind, user_id ORDER BY id) - 1 AS turn FROM job WHERE priority = 1) AS ranked
WHERE job.id = ranked.id;

DELETE FROM job WHERE kind = 1 AND priority = 3 AND model IN (SELECT model FROM backfill WHERE done_at IS NULL);

DROP TRIGGER edge_change_queue;
CREATE TRIGGER edge_change_queue INSTEAD OF INSERT ON edge_change BEGIN
    UPDATE job SET version = version + 1 WHERE kind = 2 AND target = NEW.sticker_file_id AND model = '';
    INSERT OR IGNORE INTO job (kind, target, priority, not_before) VALUES (2, NEW.sticker_file_id, 3, '1970-01-01 00:00:00');
END;
DROP TRIGGER sticker_edge_update;
CREATE TRIGGER sticker_edge_update AFTER UPDATE OF sticker_file_id, emoji ON sticker
WHEN OLD.sticker_file_id IS NOT NEW.sticker_file_id OR OLD.emoji IS NOT NEW.emoji BEGIN
    INSERT INTO edge_change VALUES (OLD.sticker_file_id);
    INSERT INTO edge_change VALUES (NEW.sticker_file_id);
END;
