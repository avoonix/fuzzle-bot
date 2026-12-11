DELETE FROM moderation_task WHERE json_type(details, '$.ReviewNewSets') IS NOT NULL;
ALTER TABLE sticker_set ADD COLUMN sticker_count INTEGER;
