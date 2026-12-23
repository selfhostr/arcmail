import { render, screen } from '@testing-library/react';
import { userEvent } from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { Badge } from './Badge.tsx';
import { Button, IconButton } from './Button.tsx';
import { EmptyState } from './EmptyState.tsx';
import { IconCompose, IconInbox, IconMail, IconStar } from './icons.tsx';
import { NavItem } from './NavItem.tsx';
import { Panel } from './Panel.tsx';
import { Skeleton } from './Skeleton.tsx';

describe('Button', () => {
  it('calls onPress on click and on Enter', async () => {
    const onPress = vi.fn();
    render(
      <Button variant="primary" icon={<IconCompose />} onPress={onPress}>
        Écrire
      </Button>,
    );
    const button = screen.getByRole('button', { name: 'Écrire' });
    await userEvent.click(button);
    button.focus();
    await userEvent.keyboard('{Enter}');
    expect(onPress).toHaveBeenCalledTimes(2);
  });

  it('does not fire when disabled', async () => {
    const onPress = vi.fn();
    render(
      <Button isDisabled onPress={onPress}>
        Envoyer
      </Button>,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Envoyer' }));
    expect(onPress).not.toHaveBeenCalled();
  });
});

describe('IconButton', () => {
  it('is named by its aria-label and its icon is hidden', () => {
    render(<IconButton aria-label="Suivre ce mail" icon={<IconStar size="sm" />} />);
    const button = screen.getByRole('button', { name: 'Suivre ce mail' });
    expect(button.querySelector('svg')?.getAttribute('aria-hidden')).toBe('true');
  });
});

describe('NavItem', () => {
  it('links with its label and count', () => {
    render(
      <NavItem href="/mail" icon={<IconInbox />} count={12} countLabel={(n) => `${n} non lus`}>
        Toutes les boîtes
      </NavItem>,
    );
    const link = screen.getByRole('link', { name: /^Toutes les boîtes ?12 non lus$/ });
    expect(link.getAttribute('href')).toBe('/mail');
    expect(link.getAttribute('aria-current')).toBeNull();
  });

  it('says and shows when its count is not confirmed', () => {
    render(
      <NavItem href="/mail" count={1} countLabel={(n) => `${n} non lu`} countUnconfirmed="pas confirmé">
        hello@
      </NavItem>,
    );
    const link = screen.getByRole('link', { name: /^hello@ ?1 non lu, pas confirmé$/ });
    expect(link.querySelector('[title="pas confirmé"]')?.textContent).toBe('1');
  });

  it('marks the current page and hides a zero count', () => {
    render(
      <NavItem href="/mail" isActive count={0}>
        Envoyés
      </NavItem>,
    );
    const link = screen.getByRole('link', { name: 'Envoyés' });
    expect(link.getAttribute('aria-current')).toBe('page');
  });

  it('as an app icon, is named by aria-label only', () => {
    render(<NavItem variant="app" href="/mail" aria-label="Courrier" icon={<IconMail />} isActive />);
    expect(screen.getByRole('link', { name: 'Courrier' }).getAttribute('aria-current')).toBe('page');
  });
});

describe('Panel', () => {
  it('is a labelled region when labelled', () => {
    render(<Panel aria-label="À venir">x</Panel>);
    expect(screen.getByRole('region', { name: 'À venir' })).toBeTruthy();
  });

  it('is a plain block without a label', () => {
    render(<Panel>y</Panel>);
    expect(screen.queryByRole('region')).toBeNull();
  });
});

describe('Badge', () => {
  it('shows a count', () => {
    render(<Badge>3</Badge>);
    expect(screen.getByText('3').getAttribute('aria-hidden')).toBeNull();
  });

  it('gives a count a spoken label, hiding the bare number', () => {
    render(
      <button type="button">
        Perso<Badge label="3 non lus">3</Badge>
      </button>,
    );
    expect(screen.getByRole('button', { name: /^Perso ?3 non lus$/ })).toBeTruthy();
    expect(screen.getByText('3').getAttribute('aria-hidden')).toBe('true');
  });

  it('as a plate, carries an icon and a word', () => {
    render(
      <Badge kind="plate" tone="warning" icon={<IconStar size="sm" />}>
        Erreur
      </Badge>,
    );
    const plate = screen.getByText('Erreur');
    expect(plate.querySelector('svg')).not.toBeNull();
  });
});

describe('EmptyState', () => {
  it('renders a heading at the requested level, a description and an action', () => {
    render(
      <EmptyState
        level={3}
        title="Aucun compte"
        description="Ajoute un compte."
        action={<a href="/s">Réglages</a>}
      />,
    );
    expect(screen.getByRole('heading', { level: 3, name: 'Aucun compte' })).toBeTruthy();
    expect(screen.getByText('Ajoute un compte.')).toBeTruthy();
    expect(screen.getByRole('link', { name: 'Réglages' })).toBeTruthy();
  });
});

describe('Skeleton', () => {
  it('is hidden from assistive tech and sized', () => {
    const { container } = render(<Skeleton width={120} height={10} />);
    const el = container.firstElementChild as HTMLElement;
    expect(el.getAttribute('aria-hidden')).toBe('true');
    expect(el.style.width).toBe('120px');
    expect(el.style.height).toBe('10px');
  });
});
