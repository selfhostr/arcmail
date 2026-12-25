// Le même faux serveur pour les essais vitest.
import { setupServer } from 'msw/node';
import { adminHandlers } from './admin.ts';

export { mockDamagedBackup, mockUnusableBackup } from './admin.ts';

import { complianceHandlers } from './compliance.ts';
import { extendData, handlers } from './handlers.ts';
import { listHandlers } from './liste.ts';
import { portHandlers } from './port.ts';
import { addReadingMessages, readingHandlers } from './reading.ts';

// La même copie de msw que le serveur ci-dessus, pour les routes qu'un essai ajoute.
export { HttpResponse, http } from 'msw';
export { DAMAGED_PACK, mockRulesUnconfirmed } from './compliance.ts';
export { PASSWORD } from './data.ts';
export { expiryOf } from './expiry.ts';
export type { Scenario } from './handlers.ts';
export { mockData, mockState, resetMock, setScenario } from './handlers.ts';
export { setVolume } from './liste.ts';
export { setConsultationPort } from './port.ts';
export { essais } from './reading.ts';

/** Les messages d'essai de la lecture, à la demande : les autres essais comptent les données de base. */
export const withReading = () => extendData((d) => addReadingMessages(d.messages));
export const server = setupServer(
  ...portHandlers,
  ...adminHandlers,
  ...listHandlers,
  ...complianceHandlers,
  ...readingHandlers,
  ...handlers,
);
