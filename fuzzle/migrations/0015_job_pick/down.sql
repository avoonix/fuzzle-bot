DROP TRIGGER sticker_edge_update;
CREATE TRIGGER sticker_edge_update AFTER UPDATE OF sticker_file_id, emoji ON sticker BEGIN
    INSERT INTO edge_change VALUES (OLD.sticker_file_id);
    INSERT INTO edge_change VALUES (NEW.sticker_file_id);
END;
DROP TRIGGER edge_change_queue;
CREATE TRIGGER edge_change_queue INSTEAD OF INSERT ON edge_change BEGIN
    UPDATE job SET version = version + 1 WHERE kind = 2 AND target = NEW.sticker_file_id AND model = '';
    INSERT OR IGNORE INTO job (kind, target, priority, not_before) VALUES (2, NEW.sticker_file_id, 1, '1970-01-01 00:00:00');
END;
DROP INDEX job_pick;
ALTER TABLE job DROP COLUMN turn;
