// L'aperçu d'une pièce, dans la fenêtre : image, PDF ou texte. Rien du fichier ne s'exécute : une image est une
// image, un texte est du texte React, et un PDF passe par un blob dont la page impose le type `application/pdf`.
import { ApiError } from '@arcmail/api';
import { Button, formatSize, IconButton, IconClose, IconDownload } from '@arcmail/ui';
import { useEffect, useState } from 'react';
import { Dialog, Heading, Modal, ModalOverlay } from 'react-aria-components';
import { attachmentUrl, fetchFile } from './api.ts';
import { type FileEntry, previewKind } from './attachments.ts';
import { decodeText } from './decode.ts';
import { isWebKit } from './engine.ts';
import s from './Preview.module.css';
import { mayRunScript } from './pdfScripts.ts';
import { plainName } from './risk.ts';
import { t } from './strings.ts';
import { ZoomImage } from './ZoomImage.tsx';

/** Au-delà, le fichier n'est pas lu dans le navigateur. */
export const MAX_PREVIEW = 25 * 1024 * 1024;

type State =
  | { status: 'loading' }
  | { status: 'pdf'; url: string }
  /** Un PDF qui contient peut-être un script : montré seulement si la personne le demande. */
  | { status: 'script' }
  | { status: 'text'; text: string }
  | { status: 'failed'; why: string };

function useContent(href: string, kind: 'pdf' | 'text' | null, trusted: boolean): State {
  const [state, setState] = useState<State>({ status: 'loading' });
  useEffect(() => {
    if (!kind) return;
    const abort = new AbortController();
    let made: string | null = null;
    setState({ status: 'loading' });
    void (async () => {
      try {
        const bytes = new Uint8Array(await (await fetchFile(href, abort.signal)).arrayBuffer());
        if (abort.signal.aborted) return;
        if (kind === 'text') setState({ status: 'text', text: decodeText(bytes) });
        else if (!trusted && (await mayRunScript(bytes))) {
          if (!abort.signal.aborted) setState({ status: 'script' });
        } else {
          if (abort.signal.aborted) return;
          made = URL.createObjectURL(new Blob([bytes], { type: 'application/pdf' }));
          setState({ status: 'pdf', url: made });
        }
      } catch (e) {
        if (abort.signal.aborted) return;
        const damaged = e instanceof ApiError && e.code === 'damaged';
        setState({ status: 'failed', why: damaged ? t.previewDamaged : t.previewFailed });
      }
    })();
    return () => {
      abort.abort();
      if (made) URL.revokeObjectURL(made);
    };
  }, [href, kind, trusted]);
  return state;
}

function Viewer({
  tenant,
  message,
  file,
  onClose,
}: {
  tenant: string;
  message: number;
  file: FileEntry;
  onClose: () => void;
}) {
  const kind = previewKind(file);
  const href = attachmentUrl(tenant, message, file.ordinal);
  const name = plainName(file.filename);
  const tooLarge = file.size > MAX_PREVIEW;
  // Sans lecteur de PDF intégré (certains navigateurs), le cadre resterait vide.
  const noPdf = kind === 'pdf' && navigator.pdfViewerEnabled === false;
  const [trusted, setTrusted] = useState(false);
  const content = useContent(
    attachmentUrl(tenant, message, file.ordinal, true),
    !tooLarge && !noPdf && (kind === 'pdf' || kind === 'text') ? kind : null,
    trusted,
  );
  const [broken, setBroken] = useState(false);
  const unavailable = tooLarge
    ? t.previewTooLarge
    : noPdf
      ? t.previewNoPdf
      : broken
        ? t.previewFailed
        : content.status === 'failed'
          ? content.why
          : null;

  return (
    <Dialog className={s.dialog}>
      <header className={s.head}>
        <Heading slot="title" className={s.title}>
          {name}
        </Heading>
        <span className={s.size}>{formatSize(file.size)}</span>
        <a className={s.download} href={href} download={name}>
          <IconDownload size="sm" />
          {t.download}
        </a>
        <IconButton aria-label={t.close} icon={<IconClose />} onPress={onClose} />
      </header>
      <div className={s.stage} style={{ alignItems: 'stretch' }}>
        {unavailable ? (
          <div className={s.state} role="alert">
            <p className={s.stateTitle}>{t.previewUnavailable}</p>
            <span>{unavailable}</span>
          </div>
        ) : kind === 'image' ? (
          <ZoomImage
            src={attachmentUrl(tenant, message, file.ordinal, true)}
            alt={name}
            onError={() => setBroken(true)}
          />
        ) : content.status === 'script' ? (
          <div className={s.state} role="alert">
            <p className={s.stateTitle}>{t.previewScript}</p>
            <Button onPress={() => setTrusted(true)}>{t.previewAnyway}</Button>
          </div>
        ) : content.status === 'pdf' && isWebKit() ? (
          // Le cadre resterait vide (voir `engine.ts`) ; un onglet, lui, affiche le même blob.
          <div className={s.state}>
            <a className={s.download} href={content.url} target="_blank" rel="noopener">
              {t.openPdf}
            </a>
          </div>
        ) : content.status === 'pdf' ? (
          <iframe className={s.pdf} src={content.url} title={name} />
        ) : content.status === 'text' ? (
          // biome-ignore lint/a11y/noNoninteractiveTabindex: le bloc défile, le clavier doit l'atteindre
          <section className={s.raw} tabIndex={0} aria-label={name}>
            <pre className={s.pre} dir="auto">
              {content.text}
            </pre>
          </section>
        ) : (
          <div className={s.state} role="status">
            {t.previewLoading}
          </div>
        )}
      </div>
    </Dialog>
  );
}

export function AttachmentPreview({
  tenant,
  message,
  file,
  onClose,
}: {
  tenant: string;
  message: number;
  file: FileEntry | null;
  onClose: () => void;
}) {
  return (
    <ModalOverlay
      className={s.overlay}
      isOpen={!!file}
      isDismissable
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <Modal className={s.modal}>
        {file ? (
          <Viewer key={file.ordinal} tenant={tenant} message={message} file={file} onClose={onClose} />
        ) : null}
      </Modal>
    </ModalOverlay>
  );
}
