-- AUTOINCREMENT : un identifiant purgé n'est jamais réattribué (l'index de recherche et le journal
-- peuvent encore le citer). Sous Postgres : colonnes d'identité.
--
-- Une empreinte est aléatoire : chaque index qui la répète réécrit une page prise au hasard par
-- ligne, et doit tenir en mémoire pour rester rapide. Elle n'est donc indexée qu'une fois par
-- contenu et par message, sur ses 8 premiers octets : l'index est 2,4 fois plus petit, la ligne
-- tranche entre deux empreintes de même début (macro hash_is). Seul contents.rs insère dans ces
-- tables, un déclencheur refuse un doublon et check_integrity le chercherait. Tout le reste passe
-- par un entier croissant (blobs.id, packs.num, threads.id), dont les index grandissent par la fin.

CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);

CREATE TABLE accounts (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL,
  address TEXT NOT NULL,
  host TEXT NOT NULL,
  port INTEGER NOT NULL,
  tls TEXT NOT NULL CHECK (tls IN ('tls', 'starttls', 'none')),
  username TEXT NOT NULL,
  secret BLOB NOT NULL,                  -- chiffré par l'appelant, opaque ici
  created_at BIGINT NOT NULL,
  updated_at BIGINT NOT NULL,
  deleted_at BIGINT                      -- invisible ; la ligne part avec la dernière purge
);
CREATE UNIQUE INDEX accounts_name ON accounts (name) WHERE deleted_at IS NULL;

-- Une archive n'est jamais effacée : 'purged' reste comme trace. Les compteurs ne comptent que
-- les présences et évitent de parcourir des millions de lignes pour les statistiques.
CREATE TABLE archives (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  account_id INTEGER NOT NULL,           -- sans clé étrangère : la trace survit au compte
  name TEXT NOT NULL,
  include_folders TEXT NOT NULL,         -- JSON : liste de motifs
  exclude_folders TEXT NOT NULL,
  state TEXT NOT NULL CHECK (state IN ('active', 'paused', 'deleting', 'purged')),
  instance_count BIGINT NOT NULL DEFAULT 0,
  original_bytes BIGINT NOT NULL DEFAULT 0,
  created_at BIGINT NOT NULL,
  deleted_at BIGINT
);
CREATE UNIQUE INDEX archives_name ON archives (account_id, name)
  WHERE state IN ('active', 'paused');
CREATE INDEX archives_account ON archives (account_id);
CREATE INDEX archives_deleting ON archives (deleted_at, id) WHERE state = 'deleting';

CREATE TABLE folders (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  archive_id INTEGER NOT NULL REFERENCES archives (id),
  path TEXT NOT NULL,                    -- JSON : un élément par niveau
  server_name TEXT NOT NULL,
  delimiter TEXT,
  uid_validity BIGINT,
  last_uid BIGINT,
  gone_at BIGINT,                        -- disparu du serveur, mais conservé
  UNIQUE (archive_id, path)
);

-- blob_bytes : total stocké des contenus jamais rattachés à ce pack ; dead_bytes : la part qui
-- n'y vit plus. Invariant : blob_bytes - dead_bytes = somme des stored_size des contenus présents.
CREATE TABLE packs (
  num INTEGER PRIMARY KEY,               -- interne : évite de répéter l'UUID dans blobs
  id TEXT NOT NULL UNIQUE,
  archive_id INTEGER NOT NULL REFERENCES archives (id),
  size BIGINT NOT NULL,
  blob_bytes BIGINT NOT NULL DEFAULT 0,
  dead_bytes BIGINT NOT NULL DEFAULT 0,
  sealed INTEGER NOT NULL,
  compression TEXT NOT NULL,
  created_at BIGINT NOT NULL,
  scrubbed_at BIGINT,
  -- Empreinte du fichier une fois scellé : une ancienne version remise en place paraît saine au
  -- stockage, seule la base peut la voir. Ne change plus ensuite.
  file_hash BLOB,
  CHECK ((sealed = 1) = (file_hash IS NOT NULL))
);

-- Pas de compteur de références : les index messages_recipe et message_blobs_blob disent si un
-- contenu est encore cité, et les clés étrangères empêchent de l'effacer avant.
CREATE TABLE blobs (
  id INTEGER PRIMARY KEY,
  hash BLOB NOT NULL,
  kind INTEGER NOT NULL,
  size BIGINT NOT NULL,                  -- en clair
  stored_size BIGINT NOT NULL,           -- part occupée dans le pack
  pack_num INTEGER NOT NULL REFERENCES packs (num),
  block_offset BIGINT NOT NULL,
  entry BIGINT NOT NULL
);
CREATE INDEX blobs_hash ON blobs (substr(hash, 1, 8));
CREATE TRIGGER blobs_unique BEFORE INSERT ON blobs WHEN EXISTS
  (SELECT 1 FROM blobs WHERE substr(hash, 1, 8) = substr(NEW.hash, 1, 8) AND hash = NEW.hash)
  BEGIN SELECT RAISE(ABORT, 'contenu en double'); END;
CREATE INDEX blobs_pack ON blobs (pack_num, block_offset, entry);

-- Une ligne par conversation, effacée avec son dernier message. digest : 8 premiers octets du BLAKE3
-- de la clé, seuls indexés (un Message-ID est aléatoire et dépasse souvent 70 caractères).
CREATE TABLE threads (id INTEGER PRIMARY KEY, digest BLOB NOT NULL, key TEXT NOT NULL);
CREATE INDEX threads_digest ON threads (digest);
CREATE TRIGGER threads_unique BEFORE INSERT ON threads WHEN EXISTS
  (SELECT 1 FROM threads WHERE digest = NEW.digest AND key = NEW.key)
  BEGIN SELECT RAISE(ABORT, 'conversation en double'); END;

CREATE TABLE messages (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  raw_hash BLOB NOT NULL,
  recipe_id INTEGER NOT NULL REFERENCES blobs (id),
  raw_size BIGINT NOT NULL,
  message_id TEXT,
  in_reply_to TEXT,
  refs TEXT NOT NULL,                    -- JSON
  thread_id INTEGER REFERENCES threads (id),  -- vide : aucune conversation
  subject TEXT NOT NULL,
  from_addr TEXT NOT NULL,               -- JSON
  to_addr TEXT NOT NULL,
  cc_addr TEXT NOT NULL,
  bcc_addr TEXT NOT NULL,
  sent_at BIGINT,                        -- en-tête Date, jamais utilisé pour la rétention
  has_attachments INTEGER NOT NULL
);
CREATE INDEX messages_hash ON messages (substr(raw_hash, 1, 8));
CREATE TRIGGER messages_unique BEFORE INSERT ON messages WHEN EXISTS
  (SELECT 1 FROM messages
   WHERE substr(raw_hash, 1, 8) = substr(NEW.raw_hash, 1, 8) AND raw_hash = NEW.raw_hash)
  BEGIN SELECT RAISE(ABORT, 'message en double'); END;
CREATE INDEX messages_recipe ON messages (recipe_id);
CREATE INDEX messages_thread ON messages (thread_id);

-- Contenus cités en plus de la recette.
CREATE TABLE message_blobs (
  message_id INTEGER NOT NULL REFERENCES messages (id),
  blob_id INTEGER NOT NULL REFERENCES blobs (id),
  PRIMARY KEY (message_id, blob_id)
) WITHOUT ROWID;
CREATE INDEX message_blobs_blob ON message_blobs (blob_id);

-- Une partie est soit un contenu cité par le message (blob_id), soit une empreinte seule : trop
-- petite, encodée autrement ou prise dans un message joint, elle n'est pas stockée à part.
CREATE TABLE message_parts (
  message_id INTEGER NOT NULL REFERENCES messages (id),
  ordinal BIGINT NOT NULL,
  kind TEXT NOT NULL,
  filename TEXT,
  content_type TEXT NOT NULL,
  content_id TEXT,
  size BIGINT NOT NULL,
  blob_id INTEGER,
  hash BLOB,
  PRIMARY KEY (message_id, ordinal),
  FOREIGN KEY (message_id, blob_id) REFERENCES message_blobs (message_id, blob_id),
  CHECK ((blob_id IS NULL) <> (hash IS NULL))
) WITHOUT ROWID;
CREATE INDEX message_parts_hash ON message_parts (substr(hash, 1, 8)) WHERE hash IS NOT NULL;

-- ref_date : date de référence de la rétention. L'échéance n'est pas stockée : elle est calculée à
-- la lecture avec la politique en vigueur. thread_id est recopié pour paginer par conversation.
CREATE TABLE instances (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  archive_id INTEGER NOT NULL REFERENCES archives (id),
  folder_id INTEGER NOT NULL REFERENCES folders (id),
  message_id INTEGER NOT NULL REFERENCES messages (id),
  uid_validity BIGINT,
  uid BIGINT,
  import_ref TEXT,
  internal_date BIGINT,
  flags TEXT NOT NULL,                   -- JSON
  archived_at BIGINT NOT NULL,
  ref_date BIGINT NOT NULL,
  thread_id INTEGER
);
CREATE INDEX instances_archive ON instances (archive_id, ref_date, id);
CREATE INDEX instances_thread ON instances (archive_id, thread_id, ref_date, id)
  WHERE thread_id IS NOT NULL;
CREATE INDEX instances_folder ON instances (folder_id, ref_date, id);
CREATE INDEX instances_message ON instances (message_id, folder_id);
CREATE UNIQUE INDEX instances_uid ON instances (folder_id, uid_validity, uid, message_id)
  WHERE uid IS NOT NULL;
CREATE UNIQUE INDEX instances_import ON instances (folder_id, import_ref, message_id)
  WHERE import_ref IS NOT NULL;

-- folder_id vide : fichier d'import illisible, dont on ne connaît pas le dossier.
CREATE TABLE failures (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  archive_id INTEGER NOT NULL REFERENCES archives (id),
  folder_id INTEGER REFERENCES folders (id),
  uid_validity BIGINT,
  uid BIGINT,
  import_ref TEXT,
  reason TEXT NOT NULL,
  attempts BIGINT NOT NULL,
  first_at BIGINT NOT NULL,
  last_at BIGINT NOT NULL,
  permanent INTEGER NOT NULL
);
CREATE INDEX failures_archive ON failures (archive_id, id);
CREATE INDEX failures_folder ON failures (folder_id);
CREATE UNIQUE INDEX failures_uid ON failures (folder_id, uid_validity, uid) WHERE uid IS NOT NULL;
CREATE UNIQUE INDEX failures_import ON failures (folder_id, import_ref)
  WHERE import_ref IS NOT NULL;
CREATE UNIQUE INDEX failures_source ON failures (archive_id, import_ref) WHERE folder_id IS NULL;

-- Files durables (voir outbox.rs). uid : clé de dédoublonnage du journal.
CREATE TABLE journal_outbox (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  uid TEXT NOT NULL,
  subject BIGINT,
  kind TEXT NOT NULL,
  payload TEXT NOT NULL,
  created_at BIGINT NOT NULL
);

-- Une ligne par message. generation vient d'un compteur global : jamais réutilisée.
CREATE TABLE index_queue (
  message_id BIGINT PRIMARY KEY,
  reason INTEGER NOT NULL,
  generation BIGINT NOT NULL
);
CREATE INDEX index_queue_order ON index_queue (generation);
CREATE TABLE index_seq (id INTEGER PRIMARY KEY CHECK (id = 1), value BIGINT NOT NULL);
INSERT INTO index_seq (id, value) VALUES (1, 0);

-- Reconstruction de l'index en cours : dernier message traité, dernier à traiter.
CREATE TABLE index_rebuild (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  after_id BIGINT NOT NULL,
  up_to BIGINT NOT NULL
);

-- Par empreinte de partie, qui n'est pas forcément un contenu stocké : pas de clé étrangère, la
-- purge efface la ligne avec le dernier usage.
CREATE TABLE extraction (
  hash BLOB PRIMARY KEY,
  state TEXT NOT NULL CHECK (state IN ('done', 'failed', 'skipped')),
  reason TEXT,
  extractor_version BIGINT NOT NULL,
  updated_at BIGINT NOT NULL
) WITHOUT ROWID;
CREATE INDEX extraction_failed ON extraction (hash) WHERE state = 'failed';

-- La plus grande heure crédible vue, et les secondes que l'horloge peut encore avancer sans preuve
-- (voir clock.rs). Pas de ligne : aucune heure encore.
CREATE TABLE clock (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  seen BIGINT NOT NULL,
  spare BIGINT NOT NULL
);

CREATE TABLE retention (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  years INTEGER NOT NULL,
  fiscal_end_month INTEGER NOT NULL
);
INSERT INTO retention (id, years, fiscal_end_month) VALUES (1, 10, 12);

CREATE TABLE legal_holds (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  archive_id INTEGER REFERENCES archives (id),
  account_id INTEGER,                    -- sans clé étrangère : le gel levé survit au compte
  reason TEXT NOT NULL,
  created_at BIGINT NOT NULL,
  released_at BIGINT,
  CHECK ((archive_id IS NULL) <> (account_id IS NULL))
);

CREATE TABLE jobs (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  kind TEXT NOT NULL,
  archive_id INTEGER REFERENCES archives (id),
  state TEXT NOT NULL CHECK (state IN ('running', 'done', 'failed')),
  detail TEXT NOT NULL,
  error TEXT,
  created_at BIGINT NOT NULL,
  updated_at BIGINT NOT NULL
);

CREATE TABLE sync_runs (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  archive_id INTEGER NOT NULL REFERENCES archives (id),
  started_at BIGINT NOT NULL,
  finished_at BIGINT,
  stored BIGINT NOT NULL DEFAULT 0,
  deduplicated BIGINT NOT NULL DEFAULT 0,
  present BIGINT NOT NULL DEFAULT 0,
  failed BIGINT NOT NULL DEFAULT 0,
  bytes BIGINT NOT NULL DEFAULT 0,
  size_mismatches BIGINT NOT NULL DEFAULT 0,  -- archivés, mais pas à la taille annoncée
  error TEXT
);
CREATE INDEX sync_runs_archive ON sync_runs (archive_id, id);

-- Écarts de taille que personne n'a encore confirmé avoir vus. Pas de ligne : rien à signaler.
CREATE TABLE size_mismatches (
  archive_id INTEGER PRIMARY KEY REFERENCES archives (id),
  count BIGINT NOT NULL,
  first_at BIGINT NOT NULL,
  last_at BIGINT NOT NULL
);
