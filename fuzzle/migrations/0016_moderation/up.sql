CREATE INDEX banned_sticker_sticker_file_id_index ON banned_sticker(sticker_file_id);

ALTER TABLE sticker_file ADD COLUMN allowed_by_user_id BIGINT NULL;
ALTER TABLE sticker_file ADD COLUMN allowed_at TIMESTAMP NULL;
ALTER TABLE sticker_file ADD COLUMN moderation_score REAL NULL;
ALTER TABLE sticker_file ADD COLUMN hidden BOOLEAN NOT NULL DEFAULT 0;
CREATE TRIGGER sticker_file_hidden_edge AFTER UPDATE OF hidden ON sticker_file BEGIN
    INSERT INTO edge_change VALUES (NEW.id);
END;

INSERT OR IGNORE INTO sticker_file (id, thumbnail_file_id, sticker_type)
SELECT sticker_file_id, max(thumbnail_file_id), max(sticker_type) FROM banned_sticker GROUP BY sticker_file_id;

INSERT OR IGNORE INTO banned_sticker (id, telegram_file_identifier, sticker_set_id, sticker_file_id, thumbnail_file_id, sticker_type, clip_max_match_distance, ban_reason, file_unavailable)
SELECT s.id, s.telegram_file_identifier, s.sticker_set_id, s.sticker_file_id, f.thumbnail_file_id, f.sticker_type, b.distance, b.reason, f.file_unavailable
FROM sticker s
JOIN sticker_file f ON f.id = s.sticker_file_id
JOIN (SELECT sticker_file_id, min(ban_reason) AS reason, max(clip_max_match_distance) AS distance FROM banned_sticker GROUP BY sticker_file_id) b
    ON b.sticker_file_id = s.sticker_file_id;
DELETE FROM sticker WHERE sticker_file_id IN (SELECT sticker_file_id FROM banned_sticker);

UPDATE sticker_file SET allowed_at = CURRENT_TIMESTAMP WHERE id IN (
    SELECT s.sticker_file_id FROM sticker s JOIN sticker_set ss ON ss.id = s.sticker_set_id
    WHERE NOT ss.is_pending AND ss.created_at >= '2026-02-06'
);
ALTER TABLE sticker_set DROP COLUMN is_pending;

CREATE TABLE removed_set_new (
    id TEXT NOT NULL PRIMARY KEY,
    added_by_user_id INTEGER NULL REFERENCES user(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    reason INTEGER NOT NULL,
    removed_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
);
INSERT INTO removed_set_new (id, added_by_user_id, reason)
SELECT r.id, r.added_by_user_id, CASE WHEN coalesce(b.count, 0) > 20 THEN 1 ELSE 0 END
FROM removed_set r LEFT JOIN (SELECT sticker_set_id, count(*) AS count FROM banned_sticker GROUP BY sticker_set_id) b ON b.sticker_set_id = r.id;
DROP TABLE removed_set;
ALTER TABLE removed_set_new RENAME TO removed_set;

CREATE TABLE sticker_file_tag_vote_new (
    sticker_file_id TEXT NOT NULL,
    tag TEXT NOT NULL,
    user_id INTEGER NULL,
    is_model BOOLEAN NOT NULL DEFAULT 0,
    vote INTEGER NOT NULL CHECK (vote IN (-1, 1) OR (is_model AND vote = 2)),
    created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
    FOREIGN KEY(sticker_file_id) REFERENCES sticker_file(id) ON UPDATE RESTRICT ON DELETE CASCADE,
    FOREIGN KEY(user_id) REFERENCES user(id) ON UPDATE RESTRICT ON DELETE RESTRICT
);
INSERT INTO sticker_file_tag_vote_new (sticker_file_id, tag, user_id, vote, created_at)
SELECT sticker_file_id, tag, user_id, vote, created_at FROM sticker_file_tag_vote;
DROP TABLE sticker_file_tag_vote;
ALTER TABLE sticker_file_tag_vote_new RENAME TO sticker_file_tag_vote;
CREATE UNIQUE INDEX sticker_file_tag_vote_voter ON sticker_file_tag_vote(sticker_file_id, tag, coalesce(user_id, 0), is_model);
CREATE INDEX sticker_file_tag_vote_user_index ON sticker_file_tag_vote(user_id, created_at);

ALTER TABLE sticker_file_tag_history RENAME TO legacy_sticker_file_tag_history;
