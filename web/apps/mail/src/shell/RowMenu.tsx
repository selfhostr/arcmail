// Le menu « … » d'une ligne de la colonne (dossier, archive), repris de Plimail : son bouton, le clic droit, la
// touche menu et Maj+F10. Ici, on ne peut qu'exporter.
import { cx, IconButton, IconDownload, IconMore, menuStyles } from '@arcmail/ui';
import { type ReactNode, useRef, useState } from 'react';
import { Menu, MenuItem, Popover } from 'react-aria-components';
import { type ExportRequest, startExport } from '../screens/list/export.ts';
import f from './RowMenu.module.css';
import { t } from './strings.ts';

export function ExportMenu({
  label,
  request,
  children,
}: {
  label: string;
  request: (format: 'eml' | 'mbox') => ExportRequest;
  children: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const row = useRef<HTMLDivElement>(null);
  return (
    // biome-ignore lint/a11y/noStaticElementInteractions: le clic droit et la touche menu ouvrent le menu que « … » ouvre pour tous
    <div
      ref={row}
      className={cx(f.row, open && f.open)}
      onContextMenu={(e) => {
        e.preventDefault();
        setOpen(true);
      }}
      onKeyDown={(e) => {
        if (e.key !== 'ContextMenu' && !(e.shiftKey && e.key === 'F10')) return;
        e.preventDefault();
        setOpen(true);
      }}
    >
      {children}
      <IconButton
        size="sm"
        className={f.more}
        aria-label={label}
        aria-haspopup="menu"
        aria-expanded={open}
        icon={<IconMore size="sm" />}
        onPress={() => setOpen(true)}
      />
      <Popover
        triggerRef={row}
        isOpen={open}
        onOpenChange={setOpen}
        placement="bottom end"
        className={menuStyles.popover}
        aria-label={label}
      >
        <Menu
          aria-label={label}
          className={menuStyles.menu}
          autoFocus="first"
          onAction={(format) => void startExport(request(format as 'eml' | 'mbox'))}
          onClose={() => setOpen(false)}
        >
          {(['eml', 'mbox'] as const).map((format) => (
            <MenuItem key={format} id={format} className={menuStyles.item}>
              <IconDownload />
              {t.exportAs[format]}
            </MenuItem>
          ))}
        </Menu>
      </Popover>
    </div>
  );
}
