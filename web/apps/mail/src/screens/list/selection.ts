// Reprise de Plimail. Multi-select in the message list: Ctrl or Cmd click (and x) toggles a message, Shift click adds the
// range from the last toggled one. Pure functions over ids in list order.

export type Selection = { ids: ReadonlySet<string>; anchor: string | undefined };

export const emptySelection: Selection = { ids: new Set(), anchor: undefined };

/** A plain click or a plain arrow: the selection is that one message, which is the anchor of a later Shift. */
export function only(id: string): Selection {
  return { ids: new Set(), anchor: id };
}

/**
 * Ctrl or Cmd click: adds or removes one message. The message opened by a plain click counts as selected
 * once a second one joins it, as in a desktop client.
 */
export function toggle(sel: Selection, id: string): Selection {
  const ids = new Set(sel.ids);
  if (ids.size === 0 && sel.anchor && sel.anchor !== id) ids.add(sel.anchor);
  if (!ids.delete(id)) ids.add(id);
  return { ids, anchor: id };
}

function span(order: readonly string[], a: string, b: string): string[] {
  const from = order.indexOf(a);
  const to = order.indexOf(b);
  if (from < 0 || to < 0) return [];
  return order.slice(Math.min(from, to), Math.max(from, to) + 1);
}

/**
 * Shift click: the messages from the anchor to `id`, both included, replace the selection. With `add`
 * (Ctrl+Shift) they join it. The anchor stays where it is, so the next Shift click pivots around it too.
 * Without a known anchor it toggles `id`.
 */
export function extend(sel: Selection, order: readonly string[], id: string, add = false): Selection {
  const range = sel.anchor ? span(order, sel.anchor, id) : [];
  if (range.length === 0) return toggle({ ids: sel.ids, anchor: undefined }, id);
  return { ids: new Set([...(add ? sel.ids : []), ...range]), anchor: sel.anchor };
}

/** Shift+arrow: the range from the anchor to the row the cursor has reached (anchor first if none yet). */
export function extendTo(sel: Selection, order: readonly string[], from: string, to: string): Selection {
  const anchor = sel.anchor && order.includes(sel.anchor) ? sel.anchor : from;
  const range = span(order, anchor, to);
  return range.length === 0 ? sel : { ids: new Set(range), anchor };
}
