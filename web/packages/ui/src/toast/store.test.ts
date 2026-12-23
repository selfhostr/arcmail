import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  closeSlot,
  closeToast,
  holdToast,
  toastItems as items,
  releaseToast,
  resetToasts,
  showToast,
  TOAST_MS,
  updateToast,
} from './store.ts';

const base = { close: { label: 'Fermer' } };

beforeEach(() => vi.useFakeTimers());
afterEach(() => {
  resetToasts();
  vi.useRealTimers();
});

describe('toast store', () => {
  it('goes away after its time, once', () => {
    const ends: string[] = [];
    showToast({ ...base, text: 'a', onEnd: (why) => ends.push(why) });
    vi.advanceTimersByTime(TOAST_MS - 1);
    expect(items()).toHaveLength(1);
    vi.advanceTimersByTime(1);
    vi.advanceTimersByTime(TOAST_MS * 2);
    expect(items()).toHaveLength(0);
    expect(ends).toEqual(['expired']);
  });

  it('changes a notice in place: same id and place, and a new clock only when asked', () => {
    showToast({ ...base, text: 'autre' });
    const id = showToast({ ...base, text: 'Déplacement… 0/12', ms: null });
    vi.advanceTimersByTime(TOAST_MS * 3);
    expect(updateToast(id, { text: 'Déplacement… 5/12' })).toBe(true);
    expect(items().map((x) => [x.id, x.text])).toEqual([[id, 'Déplacement… 5/12']]);
    updateToast(id, { text: '12 mails déplacés', ms: TOAST_MS });
    vi.advanceTimersByTime(TOAST_MS - 1);
    expect(items()).toHaveLength(1);
    vi.advanceTimersByTime(1);
    expect(items()).toHaveLength(0);
    expect(updateToast(id, { text: 'trop tard' })).toBe(false);
  });

  it('keeps an error until it is closed', () => {
    const id = showToast({ ...base, text: 'raté', tone: 'error' });
    vi.advanceTimersByTime(TOAST_MS * 10);
    expect(items()).toHaveLength(1);
    closeToast(id);
    expect(items()).toHaveLength(0);
  });

  it('replaces the notice of the same slot, and says so', () => {
    const ends: string[] = [];
    showToast({ ...base, slot: 'undo', text: 'a', onEnd: (why) => ends.push(`a ${why}`) });
    showToast({ ...base, slot: 'undo', text: 'b' });
    expect(items().map((x) => x.text)).toEqual(['b']);
    expect(ends).toEqual(['a replaced']);
  });

  it('shows three at most: the oldest goes', () => {
    for (const text of ['1', '2', '3', '4']) showToast({ ...base, text });
    expect(items().map((x) => x.text)).toEqual(['2', '3', '4']);
  });

  it('waits while the pointer is on it, then gives the full time again', () => {
    const id = showToast({ ...base, text: 'a' });
    vi.advanceTimersByTime(TOAST_MS - 1);
    holdToast(id);
    vi.advanceTimersByTime(TOAST_MS * 3);
    expect(items()).toHaveLength(1);
    releaseToast(id);
    vi.advanceTimersByTime(TOAST_MS - 1);
    expect(items()).toHaveLength(1);
    vi.advanceTimersByTime(1);
    expect(items()).toHaveLength(0);
  });

  it('a notice with a progress bar does not pause: its clock is the undo window', () => {
    const id = showToast({ ...base, text: 'a', ms: 1000, progress: true });
    holdToast(id);
    vi.advanceTimersByTime(1000);
    expect(items()).toHaveLength(0);
  });

  it('closeSlot closes what is there and is quiet when nothing is', () => {
    closeSlot('x');
    showToast({ ...base, slot: 'x', text: 'a' });
    closeSlot('x');
    expect(items()).toHaveLength(0);
  });
});
