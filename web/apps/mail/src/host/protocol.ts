// Ce que la page et le complément Outlook se disent par `postMessage` (docs/outlook.md). La page ne reçoit aucun
// accès à Outlook : elle demande une action et fournit le contenu des messages que le complément lui redemande.

export const PROTOCOL = 1;
/** Octets d'un morceau avant base64. */
export const CHUNK = 384 * 1024;
/** Au-delà, un message ne passe pas dans Outlook ; le complément refuse aussi. */
export const MAX_MESSAGE = 256 * 1024 * 1024;
/** Messages remis en une fois. */
export const MAX_SELECTION = 500;

export type Action = 'open' | 'reply' | 'forward' | 'restore';
export type View = 'browse' | 'search' | 'advanced';
export type Outcome =
  'cancelled' | 'busy' | 'unauthorized' | 'not_found' | 'too_large' | 'outlook' | 'failed';

export type ToHost =
  | { type: 'arcmail.ready' }
  | { type: 'arcmail.action'; action: Action; tenant: string; messages: number[] }
  | { type: 'arcmail.chunk'; request: number; seq: number; data: string; last: boolean }
  | { type: 'arcmail.fail'; request: number; code: Outcome };

export type FromHost =
  | { type: 'arcmail.hello' }
  | { type: 'arcmail.fetch'; request: number; tenant: string; message: number }
  | { type: 'arcmail.next'; request: number }
  | { type: 'arcmail.cancel'; request: number }
  | { type: 'arcmail.result'; action: Action; done: number; total: number; code?: Outcome }
  | { type: 'arcmail.navigate'; view: View; q?: string };
