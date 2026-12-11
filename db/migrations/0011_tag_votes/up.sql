CREATE TABLE sticker_file_tag_vote (
    sticker_file_id TEXT NOT NULL,
    tag TEXT NOT NULL,
    user_id INTEGER NULL,
    vote INTEGER NOT NULL CHECK (vote IN (-1, 1)),
    created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
    FOREIGN KEY(sticker_file_id) REFERENCES sticker_file(id) ON UPDATE RESTRICT ON DELETE CASCADE,
    FOREIGN KEY(user_id) REFERENCES user(id) ON UPDATE RESTRICT ON DELETE RESTRICT
);
CREATE UNIQUE INDEX sticker_file_tag_vote_voter ON sticker_file_tag_vote(sticker_file_id, tag, coalesce(user_id, 0));
CREATE INDEX sticker_file_tag_vote_user_index ON sticker_file_tag_vote(user_id, created_at);

INSERT INTO sticker_file_tag_vote (sticker_file_id, tag, user_id, vote, created_at)
SELECT s.sticker_file_id, s.tag, s.added_by_user_id, 1, s.created_at FROM sticker_file_tag s
WHERE NOT EXISTS (
    SELECT 1 FROM sticker_file_tag o JOIN tag_closure c ON c.tag = o.tag AND c.implied = s.tag
    WHERE o.sticker_file_id = s.sticker_file_id AND o.tag != s.tag
      AND NOT EXISTS (SELECT 1 FROM tag_closure r WHERE r.tag = s.tag AND r.implied = o.tag)
);

CREATE TABLE sticker_file_tag_new (
    sticker_file_id TEXT NOT NULL,
    tag TEXT NOT NULL,
    created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
    FOREIGN KEY(sticker_file_id) REFERENCES sticker_file(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    PRIMARY KEY(sticker_file_id, tag)
);
INSERT INTO sticker_file_tag_new (sticker_file_id, tag, created_at) SELECT sticker_file_id, tag, created_at FROM sticker_file_tag;
DROP TABLE sticker_file_tag;
ALTER TABLE sticker_file_tag_new RENAME TO sticker_file_tag;
CREATE INDEX sticker_file_tag_tag_index ON sticker_file_tag(tag);
