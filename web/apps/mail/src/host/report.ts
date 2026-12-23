// L'avis d'une action : un seul à la fois, remplacé par son résultat. Un échec reste à l'écran.
import { showToast } from '@arcmail/ui';
import type { Action, FromHost } from './protocol.ts';
import { t } from './strings.ts';

const SLOT = 'outlook';

export function waiting(action: Action, total: number) {
  showToast({ slot: SLOT, text: t.waiting(action, total), ms: null, close: { label: t.close } });
}

export function report({ action, done, total, code }: Extract<FromHost, { type: 'arcmail.result' }>) {
  const close = { label: t.close };
  if (!code) showToast({ slot: SLOT, text: t.done(action, done), close });
  else if (code === 'cancelled' && done === 0) showToast({ slot: SLOT, text: t.cancelled, close });
  else showToast({ slot: SLOT, text: t.failed(code, done, total), tone: 'error', close });
}
