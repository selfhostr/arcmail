// La fenêtre nue (Plimail : screens/mail/Dialogs), pour ce que `FormDialog` et `ConfirmDialog` ne couvrent pas.
import type { ReactNode } from 'react';
import { Dialog, Modal, ModalOverlay } from 'react-aria-components';
import s from './Dialogs.module.css';

export function DialogFrame({
  open,
  onClose,
  role = 'dialog',
  children,
}: {
  open: boolean;
  onClose: () => void;
  role?: 'dialog' | 'alertdialog';
  children: ReactNode;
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
        <Dialog role={role} className={s.dialog}>
          {children}
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}

export { s as dialogStyles };
