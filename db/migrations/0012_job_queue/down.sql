ALTER TABLE sticker_file DROP COLUMN file_unavailable;
DROP INDEX sticker_set_next_fetch_at;
ALTER TABLE sticker_set DROP COLUMN fetch_interval_days;
ALTER TABLE sticker_set DROP COLUMN next_fetch_at;
DROP TABLE job;
