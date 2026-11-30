ALTER TABLE sticker_file_tag ADD COLUMN added_by_user_id INTEGER NULL DEFAULT NULL REFERENCES user(id) ON UPDATE RESTRICT ON DELETE RESTRICT;
UPDATE sticker_file_tag SET added_by_user_id = (
    SELECT v.user_id FROM sticker_file_tag_vote v
    WHERE v.sticker_file_id = sticker_file_tag.sticker_file_id AND v.tag = sticker_file_tag.tag AND v.vote = 1
    ORDER BY v.created_at LIMIT 1
);
DROP TABLE sticker_file_tag_vote;
