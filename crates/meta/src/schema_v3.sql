-- Gel d'un client entier : ni archive ni compte. SQLite ne change pas une contrainte en place,
-- la table est recopiée.
CREATE TABLE legal_holds_new (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  archive_id INTEGER REFERENCES archives (id),
  account_id INTEGER,                    -- sans clé étrangère : le gel levé survit au compte
  reason TEXT NOT NULL,
  created_at BIGINT NOT NULL,
  released_at BIGINT,
  CHECK (archive_id IS NULL OR account_id IS NULL)
);
INSERT INTO legal_holds_new SELECT id, archive_id, account_id, reason, created_at, released_at
  FROM legal_holds;
-- Les numéros des gels sont au journal : aucun ne resservira. La recopie ne garde que le plus grand numéro
-- encore présent, le compteur de l'ancienne table est donc repris.
INSERT INTO sqlite_sequence (name, seq) SELECT 'legal_holds_new', 0
  WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'legal_holds_new');
UPDATE sqlite_sequence
  SET seq = MAX(seq, COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'legal_holds'), 0))
  WHERE name = 'legal_holds_new';
DROP TABLE legal_holds;
ALTER TABLE legal_holds_new RENAME TO legal_holds;
