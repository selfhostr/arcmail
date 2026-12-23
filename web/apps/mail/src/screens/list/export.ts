// L'export : préparé par le serveur (avis annulable), puis téléchargé par un jeton, pour que le navigateur
// l'écrive sur le disque sans le tenir en mémoire. Un échec reste affiché jusqu'à sa fermeture.
import { api, errorMessage, type Schemas, url } from '@arcmail/api';
import { closeToast, showToast } from '@arcmail/ui';
import { t } from './strings.ts';

export type ExportFormat = 'eml' | 'mbox';
export type ExportBody = Schemas['ExportInput'];

export type ExportRequest = { tenant: string; label: string; body: ExportBody };

const x = t.exporting;

export function saveFile(href: string, name: string) {
  const link = document.createElement('a');
  link.href = href;
  link.download = name;
  document.body.append(link);
  link.click();
  link.remove();
}

/** Un seul message en EML : son fichier d'origine, sans passer par un zip. */
export function downloadEml(tenant: string, message: number) {
  saveFile(
    url('/api/v1/tenants/{tenant}/messages/{message}/raw', { tenant, message }),
    `message-${message}.eml`,
  );
}

export async function startExport(request: ExportRequest): Promise<void> {
  const controller = new AbortController();
  const cancel = () => controller.abort();
  const { label } = request;
  const notice = showToast({
    text: x.preparing(label),
    ms: null,
    actions: [{ label: x.cancelShort, run: cancel }],
    close: { label: x.cancel, run: cancel },
  });
  const close = { label: x.close };
  try {
    const made = (await api('post', '/api/v1/tenants/{tenant}/export', {
      path: { tenant: request.tenant },
      body: { ...request.body, ticket: true },
      signal: controller.signal,
    })) as Schemas['ExportTicket'];
    controller.signal.throwIfAborted();
    closeToast(notice);
    saveFile(
      url('/api/v1/tenants/{tenant}/export/{ticket}', { tenant: request.tenant, ticket: made.ticket }),
      'export-arcmail.zip',
    );
    if (made.failures > 0) showToast({ text: x.partial(label, made.failures), tone: 'error', close });
    else showToast({ text: x.done(label), close });
  } catch (e) {
    closeToast(notice);
    if (controller.signal.aborted) {
      showToast({ text: x.cancelled, close });
      return;
    }
    showToast({
      text: x.failed(label, errorMessage(e)),
      tone: 'error',
      actions: [{ label: x.retry, run: () => void startExport(request) }],
      close,
    });
  }
}
