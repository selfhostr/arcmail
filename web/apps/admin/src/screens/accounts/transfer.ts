// Import et export. `api()` ne dit pas l'avancement d'un envoi ; un export se télécharge par un jeton, pour
// que le navigateur l'écrive sur le disque sans le tenir en mémoire.
import { ApiError, api, errorMessage, NetworkError, type Schemas, url } from '@arcmail/api';
import { showToast } from '@arcmail/ui';
import { t } from './strings.ts';

export type ImportResult = Schemas['ImportResult'];
export type UploadFormat = 'eml' | 'mbox' | 'zip';

/** Le format d'après le nom. Sans extension : un mbox, comme ceux de Thunderbird. */
export function formatOf(name: string): UploadFormat | null {
  const ext = /\.([^./]+)$/.exec(name)?.[1]?.toLowerCase();
  if (ext === undefined || ext === 'mbox' || ext === 'mbx') return 'mbox';
  return ext === 'eml' || ext === 'zip' ? ext : null;
}

export function upload(
  tenant: string,
  archive: number,
  file: File,
  format: UploadFormat,
  onProgress: (percent: number) => void,
  /** Importer même si le client supprime les vieux mails de l'archive. */
  acceptExpiry = false,
): { done: Promise<ImportResult>; abort: () => void } {
  const xhr = new XMLHttpRequest();
  const done = new Promise<ImportResult>((resolve, reject) => {
    xhr.open(
      'POST',
      url(
        '/api/v1/tenants/{tenant}/archives/{archive}/import',
        { tenant, archive },
        { format, name: file.name, ...(acceptExpiry ? { accept_expiry: true } : {}) },
      ),
    );
    xhr.setRequestHeader('x-arcmail-client', 'web');
    xhr.setRequestHeader('content-type', 'application/octet-stream');
    xhr.setRequestHeader('accept', 'application/json');
    xhr.upload.onprogress = (e) => {
      if (e.lengthComputable) onProgress(Math.round((100 * e.loaded) / e.total));
    };
    xhr.upload.onload = () => onProgress(100);
    xhr.onload = () => {
      const body = parse(xhr.responseText);
      if (xhr.status === 200 && body) return resolve(body as ImportResult);
      const error = (
        body as { error?: { code?: string; message?: string; details?: Record<string, unknown> } } | null
      )?.error;
      reject(new ApiError(xhr.status, error?.code ?? 'unknown', error?.message ?? '', error?.details));
    };
    xhr.onerror = () => reject(new NetworkError());
    xhr.onabort = () => reject(new DOMException('annulé', 'AbortError'));
    xhr.send(file);
  });
  return { done, abort: () => xhr.abort() };
}

function parse(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return null;
  }
}

export type ExportFormat = 'eml' | 'mbox' | 'maildir';

export const exportFormats: readonly { id: ExportFormat; label: string }[] = [
  { id: 'eml', label: 'EML' },
  { id: 'mbox', label: 'MBOX' },
  { id: 'maildir', label: 'Maildir' },
];

/** Exporte une archive et l'enregistre. Des messages illisibles sont dits, jamais tus. */
export async function exportArchive(tenant: string, archive: number, name: string, format: ExportFormat) {
  const abort = new AbortController();
  const close = { label: t.export.close };
  const slot = `export-${archive}`;
  showToast({
    slot,
    text: t.export.running(name),
    ms: null,
    close: { label: t.export.cancel, run: () => abort.abort() },
  });
  try {
    const made = (await api('post', '/api/v1/tenants/{tenant}/export', {
      path: { tenant },
      body: { archive, format, ticket: true },
      signal: abort.signal,
    })) as Schemas['ExportTicket'];
    save(url('/api/v1/tenants/{tenant}/export/{ticket}', { tenant, ticket: made.ticket }), `${name}.zip`);
    showToast(
      made.failures
        ? { slot, text: t.export.incomplete(name, made.failures), tone: 'error', close }
        : { slot, text: t.export.done(name), close },
    );
  } catch (e) {
    if (abort.signal.aborted) return;
    showToast({ slot, text: t.export.failed(name, errorMessage(e)), tone: 'error', close });
  }
}

/** Un lien de même origine : le cookie part avec, et le fichier va droit au disque. */
function save(href: string, name: string) {
  const link = document.createElement('a');
  link.href = href;
  link.download = name.replace(/[/\\:]/g, '-');
  link.click();
}
