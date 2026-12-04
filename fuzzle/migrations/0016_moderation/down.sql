ALTER TABLE legacy_sticker_file_tag_history RENAME TO sticker_file_tag_history;

CREATE TABLE sticker_file_tag_vote_old (
    sticker_file_id TEXT NOT NULL,
    tag TEXT NOT NULL,
    user_id INTEGER NULL,
    vote INTEGER NOT NULL CHECK (vote IN (-1, 1)),
    created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
    FOREIGN KEY(sticker_file_id) REFERENCES sticker_file(id) ON UPDATE RESTRICT ON DELETE CASCADE,
    FOREIGN KEY(user_id) REFERENCES user(id) ON UPDATE RESTRICT ON DELETE RESTRICT
);
INSERT INTO sticker_file_tag_vote_old (sticker_file_id, tag, user_id, vote, created_at)
SELECT sticker_file_id, tag, user_id, vote, created_at FROM sticker_file_tag_vote WHERE NOT is_model;
DROP TABLE sticker_file_tag_vote;
ALTER TABLE sticker_file_tag_vote_old RENAME TO sticker_file_tag_vote;
CREATE UNIQUE INDEX sticker_file_tag_vote_voter ON sticker_file_tag_vote(sticker_file_id, tag, coalesce(user_id, 0));
CREATE INDEX sticker_file_tag_vote_user_index ON sticker_file_tag_vote(user_id, created_at);

ALTER TABLE removed_set DROP COLUMN reason;
ALTER TABLE removed_set DROP COLUMN removed_at;

ALTER TABLE sticker_set ADD COLUMN is_pending BOOLEAN NOT NULL CHECK (is_pending IN (0, 1)) DEFAULT 1;

ALTER TABLE sticker_file DROP COLUMN allowed_by_user_id;
ALTER TABLE sticker_file DROP COLUMN allowed_at;
ALTER TABLE sticker_file DROP COLUMN moderation_score;
DROP TRIGGER sticker_file_hidden_edge;
ALTER TABLE sticker_file DROP COLUMN hidden;

DROP INDEX banned_sticker_sticker_file_id_index;
