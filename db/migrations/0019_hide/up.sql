ALTER TABLE sticker_file ADD COLUMN hide_marked_by_user_id BIGINT NULL;
ALTER TABLE sticker_file ADD COLUMN hide_marked_at TIMESTAMP NULL;
ALTER TABLE sticker_file ADD COLUMN hide_score REAL NULL;
