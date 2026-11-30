CREATE TABLE e621_tag (
    name TEXT NOT NULL PRIMARY KEY,
    category INTEGER NOT NULL,
    post_count INTEGER NOT NULL
);
CREATE TABLE e621_alias (
    alias TEXT NOT NULL PRIMARY KEY,
    tag TEXT NOT NULL
);
CREATE TABLE e621_implication (
    tag TEXT NOT NULL,
    implied TEXT NOT NULL,
    PRIMARY KEY (tag, implied)
);
CREATE TABLE bot_state (
    id INTEGER NOT NULL PRIMARY KEY CHECK (id = 1),
    e621_checked_at TIMESTAMP NULL,
    e621_tags_checksum TEXT NULL,
    e621_aliases_checksum TEXT NULL,
    e621_implications_checksum TEXT NULL,
    discovery_offset INTEGER NOT NULL DEFAULT 0
);
INSERT INTO bot_state (id) VALUES (1);

-- source: 0 own tag, 1 e621
ALTER TABLE tag ADD COLUMN source INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tag ADD COLUMN post_count INTEGER NULL;

CREATE TABLE tag_alias (
    alias TEXT NOT NULL PRIMARY KEY,
    tag TEXT NOT NULL,
    source INTEGER NOT NULL
);

CREATE TABLE tag_closure (
    tag TEXT NOT NULL,
    implied TEXT NOT NULL,
    PRIMARY KEY (tag, implied)
);
CREATE INDEX tag_closure_implied_index ON tag_closure(implied);

CREATE VIRTUAL TABLE tag_name_fts USING fts5(name, tag UNINDEXED, tokenize = 'trigram');

CREATE INDEX IF NOT EXISTS sticker_file_tag_tag_index ON sticker_file_tag(tag);
