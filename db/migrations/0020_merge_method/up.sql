CREATE TABLE potentially_similar_file_new (
    file_id_a TEXT NOT NULL,
    file_id_b TEXT NOT NULL,
    method TEXT NOT NULL,
    PRIMARY KEY (file_id_a, file_id_b)
);
INSERT INTO potentially_similar_file_new (file_id_a, file_id_b, method)
SELECT file_id_a, file_id_b, 'legacy+clip-l-q8' FROM potentially_similar_file;
DROP TABLE potentially_similar_file;
ALTER TABLE potentially_similar_file_new RENAME TO potentially_similar_file;

DELETE FROM job WHERE model = 'clip-l-q8';
