// « à Alice +2 » (repris de Plimail) : le premier destinataire, les autres comptés et dépliables. Chaque nom
// ouvre son menu ; le texte reste sélectionnable.
import type { EmailAddress, Message } from '@arcmail/api';
import { menuStyles } from '@arcmail/ui';
import {
  Dialog,
  DialogTrigger,
  Menu,
  MenuItem,
  MenuTrigger,
  Popover,
  Pressable,
} from 'react-aria-components';
import { copyText } from './ArchiveInfo.tsx';
import { personFull, personName } from './format.ts';
import s from './ReadingPane.module.css';
import { t } from './strings.ts';

export function AddressMenu({
  person,
  className,
  children,
}: {
  person: EmailAddress;
  className?: string | undefined;
  children?: React.ReactNode;
}) {
  return (
    <MenuTrigger>
      <Pressable>
        <button
          type="button"
          className={`${s.address} ${className ?? ''}`}
          aria-label={`${personName(person)}, ${t.addressMenu(person.address)}`}
          title={person.address}
          dir="auto"
        >
          {children ?? personName(person)}
        </button>
      </Pressable>
      <Popover placement="bottom start" className={menuStyles.popover}>
        <Menu className={menuStyles.menu} aria-label={t.addressMenu(person.address)}>
          <MenuItem className={menuStyles.item} onAction={() => void copyText(person.address)}>
            {t.copyAddress}
          </MenuItem>
        </Menu>
      </Popover>
    </MenuTrigger>
  );
}

export function Recipients({ message }: { message: Message }) {
  const people = [
    ...message.to.map((p) => ({ p, kind: '' })),
    ...message.cc.map((p) => ({ p, kind: t.cc })),
    ...message.bcc.map((p) => ({ p, kind: t.bcc })),
  ];
  const [first, ...rest] = people;
  if (!first) return null;
  return (
    <>
      <span className={s.recipientsTo}>{t.to}</span>
      <AddressMenu person={first.p} className={s.recipientsFirst} />
      {rest.length > 0 ? (
        <DialogTrigger>
          <Pressable>
            <button
              type="button"
              className={s.recipientsMore}
              title={people.map((x) => personName(x.p)).join(', ')}
              aria-label={t.everyone}
            >
              +{rest.length}
            </button>
          </Pressable>
          <Popover placement="bottom start" className={menuStyles.popover}>
            <Dialog aria-label={t.everyone} className={s.everyone}>
              <ul>
                {people.map((x, i) => (
                  // biome-ignore lint/suspicious/noArrayIndexKey: une adresse peut être en à et en copie
                  <li key={`${x.p.address}:${i}`}>
                    {x.kind ? <span className={s.kind}>{x.kind}</span> : null}
                    <AddressMenu person={x.p}>{personFull(x.p)}</AddressMenu>
                  </li>
                ))}
              </ul>
            </Dialog>
          </Popover>
        </DialogTrigger>
      ) : null}
    </>
  );
}
