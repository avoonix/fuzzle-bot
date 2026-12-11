CREATE TABLE job (
    id INTEGER PRIMARY KEY,
    kind INTEGER NOT NULL,
    target TEXT NOT NULL,
    model TEXT NOT NULL DEFAULT '',
    priority INTEGER NOT NULL,
    user_id BIGINT,
    telegram_pack_id BIGINT,
    not_before TIMESTAMP NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (kind, target, model)
);
CREATE INDEX job_next ON job (kind, priority, id);

ALTER TABLE sticker_set ADD COLUMN next_fetch_at TIMESTAMP;
ALTER TABLE sticker_set ADD COLUMN fetch_interval_days INTEGER NOT NULL DEFAULT 1;
UPDATE sticker_set SET next_fetch_at = coalesce(datetime(last_fetched, '+1 day'), datetime('now'));
CREATE INDEX sticker_set_next_fetch_at ON sticker_set (next_fetch_at);

ALTER TABLE sticker_file ADD COLUMN file_unavailable BOOLEAN NOT NULL DEFAULT 0;
