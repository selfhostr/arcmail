import { render } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { icons } from './icons.tsx';

describe('icons', () => {
  it.each(Object.entries(icons))('%s is decorative and sized by its size', (_name, Icon) => {
    const { container } = render(
      <>
        <Icon />
        <Icon size="sm" />
      </>,
    );
    const [md, sm] = [...container.querySelectorAll('svg')];
    expect(md?.getAttribute('aria-hidden')).toBe('true');
    expect([md?.getAttribute('width'), md?.getAttribute('stroke-width')]).toEqual(['18', '1.6']);
    expect([sm?.getAttribute('width'), sm?.getAttribute('stroke-width')]).toEqual(['14', '1.8']);
  });
});
