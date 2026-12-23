// Le formulaire de recherche devient la requête de l'API (`POST …/search`).

export const PAGE = 50;

/** `2026-03-01` : le début ou la fin de ce jour, à l'heure du poste. */
function day(value, end) {
  const found = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value ?? "");
  if (!found) return null;
  const [, y, m, d] = found.map(Number);
  const date = end ? new Date(y, m - 1, d, 23, 59, 59, 999) : new Date(y, m - 1, d);
  return Number.isNaN(date.getTime()) ? null : date.toISOString();
}

export function buildQuery(form, cursor = null) {
  const text = (form.text ?? "").trim();
  const query = { text, limit: PAGE, sort: text ? "relevance" : "newest" };
  for (const name of ["from", "to"]) {
    const value = (form[name] ?? "").trim();
    if (value) query[name] = value;
  }
  const dateFrom = day(form.dateFrom, false);
  const dateTo = day(form.dateTo, true);
  if (dateFrom) query.date_from = dateFrom;
  if (dateTo) query.date_to = dateTo;
  if (form.attachment) query.has_attachment = true;
  if (form.archive) query.archives = [Number(form.archive)];
  if (form.folder) query.folders = [Number(form.folder)];
  if (cursor) query.cursor = cursor;
  return query;
}
