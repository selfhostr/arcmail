-- Une archive d'import ne se synchronise jamais avec la boîte du compte. Les archives existantes
-- restent synchronisées.
ALTER TABLE archives ADD COLUMN import_only INTEGER NOT NULL DEFAULT 0 CHECK (import_only IN (0, 1));
