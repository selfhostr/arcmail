// Après la première installation : un rappel, jusqu'à ce qu'on dise l'avoir fait. L'interface ne montre
// jamais la clé, seulement la commande à lancer sur le serveur.
import { CopyBox, kit, PrimaryButton } from '@arcmail/ui';
import { useState } from 'react';
import { Dialog, Heading, Modal, ModalOverlay } from 'react-aria-components';
import { KEY_REMINDER } from './api.ts';
import { s } from './strings.ts';

export function KeyReminder() {
  const [due, setDue] = useState(() => localStorage.getItem(KEY_REMINDER) !== null);
  if (!due) return null;
  const done = () => {
    localStorage.removeItem(KEY_REMINDER);
    setDue(false);
  };
  return (
    <ModalOverlay className={kit.overlay} isOpen isKeyboardDismissDisabled>
      <Modal className={`${kit.modal} ${kit.modalWide}`}>
        <Dialog role="alertdialog" className={kit.dialog}>
          <Heading slot="title" className={kit.dialogTitle}>
            {s.keyTitle}
          </Heading>
          <p className={kit.dialogText}>{s.keyBody}</p>
          <CopyBox text={s.keyCommand} label={s.keyLabel} />
          <div className={kit.formActions}>
            <PrimaryButton onPress={done}>{s.done}</PrimaryButton>
          </div>
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}
