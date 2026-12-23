// Une fenêtre centrée avec son titre et sa croix, comme les Réglages de Plimail.
import type { ReactNode } from 'react';
import { Button, Dialog, Heading, Modal, ModalOverlay } from 'react-aria-components';
import { IconClose } from '../icons.tsx';
import { t } from '../strings.ts';
import s from './Window.module.css';

export function Window({
  open,
  title,
  onClose,
  children,
}: {
  open: boolean;
  title: string;
  onClose: () => void;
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
        <Dialog className={s.dialog}>
          <header className={s.head}>
            <Heading slot="title" level={1} className={s.title}>
              {title}
            </Heading>
            <Button className={s.close} aria-label={t.close} onPress={onClose}>
              <IconClose />
            </Button>
          </header>
          <div className={s.scroll}>{children}</div>
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}
