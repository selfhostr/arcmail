-- Suppression à la main sans blocage par défaut, et suppression des vieux mails
-- (docs/vieux-mails.md).

-- Une base neuve n'a pas encore de client : elle naît sans rétention. Une base existante garde la
-- sienne, même restée à 10 ans : la réenregistrer telle quelle ne laissait aucune trace, donc rien ne
-- dit avec certitude que personne ne l'a choisie.
UPDATE retention SET years = 0 WHERE NOT EXISTS (SELECT 1 FROM meta WHERE key = 'tenant_id');

-- Une seule ligne, si quelqu'un l'a activée. Pas de ligne : rien n'est jamais supprimé tout seul.
CREATE TABLE expiry_policy (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  years INTEGER NOT NULL CHECK (years >= 1),
  confirmed_count BIGINT NOT NULL,       -- ce que l'aperçu confirmé annonçait
  confirmed_bytes BIGINT NOT NULL,
  confirmed_at BIGINT NOT NULL,
  removed_since BIGINT NOT NULL DEFAULT 0,  -- supprimés depuis cette confirmation
  last_pass_at BIGINT,                   -- NULL : le prochain passage est dû
  held TEXT                              -- pourquoi une nouvelle confirmation est exigée
);

CREATE TABLE expiry_runs (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  started_at BIGINT NOT NULL,
  finished_at BIGINT,
  planned BIGINT NOT NULL,               -- présences à supprimer, comptées au départ
  removed BIGINT NOT NULL DEFAULT 0,
  removed_bytes BIGINT NOT NULL DEFAULT 0,
  oldest BIGINT,                         -- période des présences supprimées
  newest BIGINT,
  kept TEXT NOT NULL,                    -- JSON : nombre gardé par raison
  error TEXT
);

-- Empreintes des messages supprimés pour leur âge : ils ne reviennent ni par la synchronisation ni
-- par un import. ref_date : la plus récente des présences supprimées.
CREATE TABLE expired_messages (
  raw_hash BLOB PRIMARY KEY,
  ref_date BIGINT NOT NULL
) WITHOUT ROWID;

-- Messages laissés de côté par une synchronisation, déjà supprimés pour leur âge.
ALTER TABLE sync_runs ADD COLUMN expired BIGINT NOT NULL DEFAULT 0;
