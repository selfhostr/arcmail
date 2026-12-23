// Sous le champ, pendant une recherche : combien, dans quel ordre, et si l'index est en retard.
import { IconAlert, IconButton, IconDownload, menuStyles } from '@arcmail/ui';
import { Menu, MenuItem, MenuTrigger, Popover } from 'react-aria-components';
import type { ExportFormat } from '../list/export.ts';
import { IconCheck, IconSort } from '../list/icons.tsx';
import type { Sort } from './params.ts';
import s from './Search.module.css';
import { t } from './strings.ts';

export function ResultsBar({
  total,
  warning,
  sort,
  onSort,
  onExport,
}: {
  /** `null` tant que la première page n'est pas là. */
  total: number | null;
  warning: string | null;
  sort: Sort;
  onSort: (sort: Sort) => void;
  onExport: (format: ExportFormat) => void;
}) {
  return (
    <>
      <div className={s.results}>
        <p role="status" className={s.resultsCount}>
          {total === null ? t.searching : t.results(total)}
        </p>
        <MenuTrigger>
          <IconButton size="sm" aria-label={`${t.sort} : ${t.sorts[sort]}`} icon={<IconSort />} />
          <Popover placement="bottom end" className={menuStyles.popover}>
            <Menu
              aria-label={t.sort}
              className={menuStyles.menu}
              selectionMode="single"
              disallowEmptySelection
              selectedKeys={[sort]}
              onSelectionChange={(keys) => {
                if (keys !== 'all') onSort([...keys][0] as Sort);
              }}
            >
              {(['relevance', 'newest', 'oldest'] as const).map((key) => (
                <MenuItem key={key} id={key} textValue={t.sorts[key]} className={menuStyles.item}>
                  {({ isSelected }) => (
                    <>
                      <span className={menuStyles.itemText}>{t.sorts[key]}</span>
                      {isSelected && <IconCheck size={16} />}
                    </>
                  )}
                </MenuItem>
              ))}
            </Menu>
          </Popover>
        </MenuTrigger>
        {total !== null && total > 0 && (
          <MenuTrigger>
            <IconButton size="sm" aria-label={t.exportResults} icon={<IconDownload size="sm" />} />
            <Popover placement="bottom end" className={menuStyles.popover}>
              <Menu
                aria-label={t.exportResults}
                className={menuStyles.menu}
                onAction={(key) => onExport(key as ExportFormat)}
              >
                <MenuItem id="eml" className={menuStyles.item}>
                  EML
                </MenuItem>
                <MenuItem id="mbox" className={menuStyles.item}>
                  MBOX
                </MenuItem>
              </Menu>
            </Popover>
          </MenuTrigger>
        )}
      </div>
      {warning !== null && (
        <p role="alert" className={s.warning}>
          <IconAlert size="sm" />
          {warning}
        </p>
      )}
    </>
  );
}
