// Le faux serveur dans le navigateur (`dev:mock` et les essais Playwright) : jamais dans une vraie construction.
import { setupWorker } from 'msw/browser';
import { adminHandlers } from './admin.ts';
import { complianceHandlers } from './compliance.ts';
import { extendData, handlers, type Scenario, setScenario } from './handlers.ts';
import { listHandlers, startVolume } from './liste.ts';
import { portHandlers } from './port.ts';
import { addReadingMessages, readingHandlers } from './reading.ts';

export { setConsultationPort } from './port.ts';
export { essais } from './reading.ts';

export async function startMockApi(): Promise<void> {
  extendData((d) => addReadingMessages(d.messages));
  const asked = new URLSearchParams(window.location.search).get('mock');
  if (asked !== null) sessionStorage.setItem('arcmail.mock.scenario', asked);
  startVolume();
  setScenario((sessionStorage.getItem('arcmail.mock.scenario') ?? '') as Scenario);
  const routes = [
    ...portHandlers,
    ...adminHandlers,
    ...listHandlers,
    ...complianceHandlers,
    ...readingHandlers,
    ...handlers,
  ];
  await setupWorker(...routes).start({
    onUnhandledFrame: 'bypass',
    quiet: true,
  });
}
