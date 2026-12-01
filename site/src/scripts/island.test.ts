// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createIsland } from './island';
import { DEFAULT_SETTINGS } from '../lib/settings';
import { EXPANDED, superellipsePath } from '../lib/superellipse';

type MotionListener = (event: MediaQueryListEvent) => void;

function mockMotionPreference() {
  let matches = false;
  const listeners = new Set<MotionListener>();
  const query = {
    get matches() { return matches; },
    media: '(prefers-reduced-motion: reduce)',
    addEventListener: (_type: string, listener: MotionListener) => listeners.add(listener),
    removeEventListener: (_type: string, listener: MotionListener) => listeners.delete(listener),
    addListener: (listener: MotionListener) => listeners.add(listener),
    removeListener: (listener: MotionListener) => listeners.delete(listener),
  } as unknown as MediaQueryList;
  vi.spyOn(window, 'matchMedia').mockReturnValue(query);
  return {
    set(value: boolean) {
      matches = value;
      const event = { matches, media: query.media } as MediaQueryListEvent;
      listeners.forEach((listener) => listener(event));
    },
  };
}

afterEach(() => {
  vi.restoreAllMocks();
});

function island() {
  document.body.innerHTML =
    '<div data-island="test"><svg><path data-shape></path><path data-rim></path><path data-halo></path></svg><div class="island__text island__text--compact"></div><div class="island__text island__text--expanded"></div><button class="island__button" type="button"></button></div>';
  const root = document.querySelector<HTMLElement>('[data-island]')!;
  const button = root.querySelector<HTMLButtonElement>('.island__button')!;
  return { root, button };
}

describe('island interaction', () => {
  it('opens on Enter and exposes aria-expanded', () => {
    const { root, button } = island();
    const controller = createIsland(root, { settings: DEFAULT_SETTINGS });
    button.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    expect(button.getAttribute('aria-expanded')).toBe('true');
    expect(root.dataset.expanded).toBe('true');
    controller.destroy();
  });

  it('toggles on tap', () => {
    const { root, button } = island();
    const controller = createIsland(root, { settings: DEFAULT_SETTINGS });
    button.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    expect(button.getAttribute('aria-expanded')).toBe('true');
    controller.destroy();
  });

  it('collapses on Escape and reopens on Enter', () => {
    const { root, button } = island();
    const controller = createIsland(root, { settings: DEFAULT_SETTINGS });
    button.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    button.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    expect(button.getAttribute('aria-expanded')).toBe('false');
    expect(root.dataset.expanded).toBe('false');
    expect(controller.isOpen()).toBe(false);
    button.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    expect(button.getAttribute('aria-expanded')).toBe('true');
    expect(controller.isOpen()).toBe(true);
    controller.destroy();
  });

  it('opens immediately under reduced motion', () => {
    const { root, button } = island();
    const controller = createIsland(root, { settings: DEFAULT_SETTINGS, reducedMotion: true });
    button.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    expect(root.dataset.expanded).toBe('true');
    controller.destroy();
  });

  it('starts a one-shot motion preview under reduced motion', () => {
    const { root, button } = island();
    const controller = createIsland(root, { settings: DEFAULT_SETTINGS, reducedMotion: true });
    controller.previewMotion();
    expect(button.getAttribute('aria-expanded')).toBe('true');
    expect(controller.isOpen()).toBe(true);
    expect(root.classList.contains('is-previewing')).toBe(true);
    controller.destroy();
  });

  it('applies dock and compact lyrics settings and propagates changes', () => {
    const { root, button } = island();
    const controller = createIsland(root, {
      settings: { ...DEFAULT_SETTINGS, dock: 'right', compactLyrics: false },
    });

    expect(root.dataset.dock).toBe('right');
    expect(root.dataset.compactLyrics).toBe('false');

    controller.setSettings({ ...DEFAULT_SETTINGS, dock: 'left', compactLyrics: true });
    expect(root.dataset.dock).toBe('left');
    expect(root.dataset.compactLyrics).toBe('true');
    expect(button.getAttribute('aria-expanded')).toBe('false');
    expect(root.querySelector('.island__text--compact')?.getAttribute('aria-hidden')).toBe('false');
    expect(root.querySelector('.island__text--expanded')?.getAttribute('aria-hidden')).toBe('true');
    controller.destroy();
  });

  it('settles at the current target when reduced motion changes at runtime', () => {
    const motion = mockMotionPreference();
    const { root, button } = island();
    const controller = createIsland(root, { settings: DEFAULT_SETTINGS });
    button.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));

    motion.set(true);

    expect(root.querySelector('[data-shape]')?.getAttribute('d')).toBe(superellipsePath(EXPANDED));
    controller.destroy();
  });
});
