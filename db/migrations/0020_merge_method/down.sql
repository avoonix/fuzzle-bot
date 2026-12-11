CREATE TABLE potentially_similar_file_old (
    file_id_a TEXT NOT NULL,
    file_id_b TEXT NOT NULL,
    status INTEGER NOT NULL,
    PRIMARY KEY (file_id_a, file_id_b)
);
INSERT INTO potentially_similar_file_old (file_id_a, file_id_b, status)
SELECT file_id_a, file_id_b, 0 FROM potentially_similar_file;
DROP TABLE potentially_similar_file;
ALTER TABLE potentially_similar_file_old RENAME TO potentially_similar_file;
