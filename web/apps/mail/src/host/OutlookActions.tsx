// Les actions d'un message quand la page est dans Outlook. Elles ne touchent jamais à l'archive.
import { IconButton, Tip } from '@arcmail/ui';
import { sendToOutlook, useOutlook } from './bridge.ts';
import { IconForward, IconOpen, IconReply, IconRestore } from './icons.tsx';
import type { Action } from './protocol.ts';
import { t } from './strings.ts';

const actions: [Action, () => React.ReactNode][] = [
  ['open', IconOpen],
  ['reply', IconReply],
  ['forward', IconForward],
  ['restore', IconRestore],
];

export function OutlookActions({ tenant, message }: { tenant: string; message: number }) {
  if (!useOutlook()) return null;
  return actions.map(([action, Icon]) => (
    <Tip key={action} label={t[action]}>
      <IconButton
        aria-label={t[action]}
        icon={<Icon />}
        onPress={() => sendToOutlook(action, tenant, [message])}
      />
    </Tip>
  ));
}

export function OutlookRestore({ tenant, messages }: { tenant: string; messages: number[] }) {
  if (!useOutlook()) return null;
  return (
    <Tip label={t.restore}>
      <IconButton
        aria-label={t.restore}
        icon={<IconRestore />}
        onPress={() => sendToOutlook('restore', tenant, messages)}
      />
    </Tip>
  );
}
