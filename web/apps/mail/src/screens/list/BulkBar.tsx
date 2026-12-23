// La barre qui prend la place de la recherche pendant une sélection. Dans une archive, on ne peut qu'exporter.
import { IconButton, IconClose, IconDownload, menuStyles } from '@arcmail/ui';
import { Menu, MenuItem, MenuTrigger, Popover, Toolbar } from 'react-aria-components';
import { OutlookRestore } from '../../host/OutlookActions.tsx';
import type { ExportFormat } from './export.ts';
import s from './MailScreen.module.css';
import { t } from './strings.ts';

export function BulkBar({
  count,
  tenant,
  ids,
  onClear,
  onExport,
}: {
  count: number;
  tenant: string;
  /** Les messages cochés, sans doublon. */
  ids: number[];
  onClear: () => void;
  onExport: (format: ExportFormat) => void;
}) {
  return (
    <Toolbar aria-label={t.toolbar} className={s.bulk}>
      <IconButton aria-label={t.clear} icon={<IconClose />} onPress={onClear} />
      <span className={s.bulkCount} role="status">
        {t.selected(count)}
      </span>
      <span className={s.bulkSpacer} />
      <OutlookRestore tenant={tenant} messages={ids} />
      <MenuTrigger>
        <IconButton aria-label={t.export} icon={<IconDownload />} />
        <Popover placement="bottom end" className={menuStyles.popover}>
          <Menu
            aria-label={t.export}
            className={menuStyles.menu}
            onAction={(key) => onExport(key as ExportFormat)}
          >
            <MenuItem id="eml" className={menuStyles.item}>
              {t.exportEml}
            </MenuItem>
            <MenuItem id="mbox" className={menuStyles.item}>
              {t.exportMbox}
            </MenuItem>
          </Menu>
        </Popover>
      </MenuTrigger>
    </Toolbar>
  );
}
