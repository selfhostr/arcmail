// Page d'attente de chaque section : chaque écran prend sa place.
import { EmptyState } from '@arcmail/ui';
import { useTitle } from '@arcmail/ui/app';
import type { ReactNode } from 'react';
import { t } from '../../shell/strings.ts';

export function Placeholder({ title, icon }: { title: string; icon: ReactNode }) {
  useTitle(title, t.brand);
  return (
    <div style={{ margin: 'auto' }}>
      <EmptyState level={1} icon={icon} title={title} />
    </div>
  );
}
