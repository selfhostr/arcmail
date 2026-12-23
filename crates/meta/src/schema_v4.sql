-- Nettoyage de la boîte (docs/nettoyage.md) : supprimer du serveur mail ce qui est déjà archivé.

-- Une ligne par compte où quelqu'un l'a activé. Pas de ligne : rien n'est jamais supprimé.
CREATE TABLE cleanup_policies (
  account_id INTEGER PRIMARY KEY REFERENCES accounts (id) ON DELETE CASCADE,
  keep_days INTEGER NOT NULL CHECK (keep_days >= 0),            -- 0 : ne rien garder
  keep_flagged INTEGER NOT NULL CHECK (keep_flagged IN (0, 1)),
  exclude_folders TEXT NOT NULL,         -- JSON : motifs des dossiers laissés tels quels
  confirmed_count BIGINT NOT NULL,       -- ce que l'aperçu confirmé annonçait
  confirmed_bytes BIGINT NOT NULL,
  confirmed_at BIGINT NOT NULL,
  removed_since BIGINT NOT NULL DEFAULT 0,  -- supprimés depuis cette confirmation
  held TEXT                              -- pourquoi une nouvelle confirmation est exigée
);

CREATE TABLE cleanup_runs (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
  started_at BIGINT NOT NULL,
  finished_at BIGINT,
  removed BIGINT NOT NULL DEFAULT 0,
  removed_bytes BIGINT NOT NULL DEFAULT 0,
  remaining BIGINT NOT NULL DEFAULT 0,   -- à supprimer, laissés au passage suivant
  kept TEXT NOT NULL DEFAULT '{}',       -- JSON : nombre gardé par raison
  error TEXT
);
CREATE INDEX cleanup_runs_account ON cleanup_runs (account_id, id);

-- Messages que nous allons marquer \Deleted, écrits avant le premier drapeau : un arrêt ne laisse
-- jamais un drapeau dont on ne saurait plus qu'il est à nous. Désignés comme le serveur les désigne,
-- sans lien vers l'archive : la supprimer ne doit pas faire oublier un drapeau à retirer.
CREATE TABLE cleanup_marks (
  account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
  folder TEXT NOT NULL,                  -- JSON : un élément par niveau
  uid_validity BIGINT NOT NULL,
  uid BIGINT NOT NULL,
  raw_hash BLOB NOT NULL,
  at BIGINT NOT NULL,
  PRIMARY KEY (account_id, folder, uid_validity, uid)
) WITHOUT ROWID;

-- Présences que nous avons supprimées du serveur : l'archive en est peut-être la seule copie.
-- 'unknown' : un arrêt, puis le dossier a changé. Personne ne peut dire si le message y est encore.
CREATE TABLE server_removals (
  instance_id INTEGER PRIMARY KEY REFERENCES instances (id) ON DELETE CASCADE,
  state TEXT NOT NULL CHECK (state IN ('removed', 'unknown')),
  at BIGINT NOT NULL
);

-- La dernière sauvegarde complète : toute présence dont le numéro ne dépasse pas up_to y est.
CREATE TABLE backup_mark (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  snapshot TEXT NOT NULL,
  up_to BIGINT NOT NULL,
  at BIGINT NOT NULL
);
