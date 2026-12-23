// Le client interrogé. Un compte peut en voir plusieurs : aucun n'est pris en silence.

/** Le client retenu s'il est toujours permis, le seul s'il n'y en a qu'un, sinon aucun. */
export function pickClient(clients, remembered) {
  if (clients.length === 1) return clients[0].id;
  return clients.some((c) => c.id === remembered) ? remembered : "";
}
