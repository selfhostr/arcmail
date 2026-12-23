// La liste virtualisée : des titres de date et des lignes, une par message.
import { groupLabel } from './format.ts';
import type { Row } from './queries.ts';

export type Line = { kind: 'row'; key: string; row: Row };

export type Item = { kind: 'day'; key: string; label: string } | Line;

/** Sans `days` (classement par pertinence), les dates se répéteraient : pas de titres. */
export function listItems(rows: readonly Row[], now: Date, { days }: { days: boolean }): Item[] {
  // Une page relue après un ajout peut redonner une ligne : une seule fois, les clés doivent rester uniques.
  const seen = new Set<string>();
  const items: Item[] = [];
  let current = '';
  for (const row of rows) {
    if (seen.has(row.key)) continue;
    seen.add(row.key);
    if (days) {
      const label = groupLabel(row.date, now);
      if (label !== current) {
        current = label;
        items.push({ kind: 'day', key: `day:${row.key}`, label });
      }
    }
    items.push({ kind: 'row', key: row.key, row });
  }
  return items;
}
