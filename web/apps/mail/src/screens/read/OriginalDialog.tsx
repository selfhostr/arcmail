// « Afficher l'original » (repris de Plimail) : les en-têtes, la source, et le .eml.
import { Button, IconButton, IconClose, IconDownload } from '@arcmail/ui';
import { useQuery } from '@tanstack/react-query';
import { Dialog, Heading, Modal, ModalOverlay, Tab, TabList, TabPanel, Tabs } from 'react-aria-components';
import { fetchFile, rawUrl, useHeaders } from './api.ts';
import { decodeText } from './decode.ts';
import s from './Preview.module.css';
import { t } from './strings.ts';

/** La source affichée s'arrête là : un message de 100 Mo figerait l'onglet. */
const MAX_SOURCE = 1024 * 1024;

function Raw({ label, text, note }: { label: string; text: string; note: string | null }) {
  return (
    <>
      {note ? (
        <p role="status" className={s.note}>
          {note}
        </p>
      ) : null}
      {/* biome-ignore lint/a11y/noNoninteractiveTabindex: le bloc défile, le clavier doit l'atteindre */}
      <section className={s.raw} tabIndex={0} aria-label={label}>
        <pre className={s.pre}>{text}</pre>
      </section>
    </>
  );
}

function Failed({ text, onRetry }: { text: string; onRetry: () => void }) {
  return (
    <div className={s.note}>
      <p role="alert" className={s.noteError}>
        {text}
      </p>
      <Button onPress={onRetry}>{t.retry}</Button>
    </div>
  );
}

const loading = (
  <p role="status" className={s.note}>
    {t.loading}
  </p>
);

function Headers({ tenant, message }: { tenant: string; message: number }) {
  const q = useHeaders(tenant, message);
  if (q.isError) return <Failed text={t.headersError} onRetry={() => void q.refetch()} />;
  if (!q.data) return loading;
  return (
    <Raw
      label={t.headers}
      text={q.data.headers.map((h) => `${h.name}: ${h.value}`).join('\n')}
      note={q.data.truncated ? t.headersTruncated : null}
    />
  );
}

function Source({ tenant, message }: { tenant: string; message: number }) {
  const q = useQuery({
    queryKey: ['source', tenant, message],
    queryFn: async ({ signal }) => {
      const blob = await (await fetchFile(rawUrl(tenant, message), signal)).blob();
      const bytes = new Uint8Array(await blob.slice(0, MAX_SOURCE).arrayBuffer());
      return { text: decodeText(bytes), truncated: blob.size > MAX_SOURCE };
    },
    gcTime: 0,
  });
  if (q.isError) return <Failed text={t.sourceError} onRetry={() => void q.refetch()} />;
  if (!q.data) return loading;
  return <Raw label={t.source} text={q.data.text} note={q.data.truncated ? t.sourceTruncated : null} />;
}

export function OriginalDialog({
  tenant,
  message,
  open,
  onClose,
}: {
  tenant: string;
  message: number;
  open: boolean;
  onClose: () => void;
}) {
  return (
    <ModalOverlay
      className={s.overlay}
      isOpen={open}
      isDismissable
      onOpenChange={(isOpen) => {
        if (!isOpen) onClose();
      }}
    >
      <Modal className={s.modal}>
        <Dialog className={s.dialog}>
          <Tabs className={s.tabbed}>
            <header className={s.head}>
              <Heading slot="title" className={s.title}>
                {t.originalTitle}
              </Heading>
              <TabList aria-label={t.originalTitle} className={s.tabs}>
                <Tab id="headers" className={s.tab}>
                  {t.headers}
                </Tab>
                <Tab id="source" className={s.tab}>
                  {t.source}
                </Tab>
              </TabList>
              <a className={s.download} href={rawUrl(tenant, message)} download>
                <IconDownload size="sm" />
                {t.eml}
              </a>
              <IconButton aria-label={t.close} icon={<IconClose />} onPress={onClose} />
            </header>
            <TabPanel id="headers" className={s.tabPanel}>
              <Headers tenant={tenant} message={message} />
            </TabPanel>
            <TabPanel id="source" className={s.tabPanel}>
              <Source tenant={tenant} message={message} />
            </TabPanel>
          </Tabs>
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}
