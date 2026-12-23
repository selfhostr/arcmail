// Le profil au pied de la colonne ouvre un petit menu. La dernière entrée « danger » (Se déconnecter) est séparée.
import { Fragment, type ReactNode, useState } from 'react';
import { Button, Menu, MenuItem, MenuTrigger, Popover, Separator } from 'react-aria-components';
import { cx } from '../Button.tsx';
import p from '../menu/Popover.module.css';
import { t } from '../strings.ts';
import s from './BottomBar.module.css';

export type ProfileItem = {
  id: string;
  label: string;
  icon?: ReactNode;
  danger?: boolean;
  onAction: () => void;
};

export function ProfileMenu({ name, items }: { name: string; items: readonly ProfileItem[] }) {
  const [open, setOpen] = useState(false);
  return (
    <MenuTrigger isOpen={open} onOpenChange={setOpen}>
      <Button className={s.profile}>
        {/* Le nom accessible vient de ce texte : l'initiale et le nom visibles sont décoratifs. */}
        <span className="sr-only">{name ? `${name} ${t.profile}` : t.profile}</span>
        <span aria-hidden="true" className={s.avatar} title={name}>
          {name.charAt(0).toUpperCase()}
        </span>
        {name ? (
          <span aria-hidden="true" className={s.name}>
            {name}
          </span>
        ) : null}
      </Button>
      <Popover placement="top start" className={p.popover}>
        <Menu
          aria-label={t.account}
          className={p.menu}
          onAction={(key) => items.find((i) => i.id === key)?.onAction()}
        >
          {items.map((i) => (
            <Fragment key={i.id}>
              {i.danger && items.length > 1 ? <Separator className={p.separator} /> : null}
              <MenuItem id={i.id} textValue={i.label} className={cx(p.item, i.danger && p.itemDanger)}>
                {i.icon}
                {i.label}
              </MenuItem>
            </Fragment>
          ))}
        </Menu>
      </Popover>
    </MenuTrigger>
  );
}
