// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createIsland, type IslandController } from './island';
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
    '<div data-island="test"><svg><path data-shape></path><path data-rim></path><path data-halo></path></svg><div class="island__text island__text--compact"><span data-time-compact></span><span data-seconds-compact></span></div><div class="island__text island__text--expanded"><span data-time></span><span data-seconds></span></div><button class="island__button" type="button"></button></div>';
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

  it('anchors the capsule edge with a dock offset that follows the display width', () => {
    const { root } = island();
    const controller = createIsland(root, { settings: DEFAULT_SETTINGS });

    controller.setSettings({ ...DEFAULT_SETTINGS, dock: 'left' });
    // Compact display width is 184 against the 420 expanded box: -(420-184)/2.
    expect(parseFloat(root.style.getPropertyValue('--island-dock-x'))).toBeCloseTo(-118);

    controller.setSettings({ ...DEFAULT_SETTINGS, dock: 'right' });
    expect(parseFloat(root.style.getPropertyValue('--island-dock-x'))).toBeCloseTo(118);

    controller.setSettings({ ...DEFAULT_SETTINGS, dock: 'center' });
    expect(parseFloat(root.style.getPropertyValue('--island-dock-x'))).toBeCloseTo(0);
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

describe('island tab visibility', () => {
  let hidden: boolean;
  let now: number;
  let nextFrame: number;
  let frames: Map<number, FrameRequestCallback>;
  let controller: IslandController | undefined;

  const setHidden = (value: boolean) => {
    hidden = value;
    document.dispatchEvent(new Event('visibilitychange'));
  };

  const advanceFrame = () => {
    now += 1000 / 60;
    const pending = [...frames.values()];
    frames.clear();
    pending.forEach((callback) => callback(now));
  };

  const settle = () => {
    for (let i = 0; i < 240 && frames.size; i += 1) advanceFrame();
    expect(frames.size).toBe(0);
  };

  beforeEach(() => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] });
    vi.setSystemTime(new Date(2026, 11, 8, 13, 4, 5));
    vi.spyOn(document, 'hidden', 'get').mockImplementation(() => hidden);
    // Cancel any frame left by an earlier interaction test before replacing RAF.
    setHidden(true);
    hidden = false;
    now = 0;
    nextFrame = 1;
    frames = new Map();
    vi.spyOn(performance, 'now').mockImplementation(() => now);
    vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
      const id = nextFrame++;
      frames.set(id, callback);
      return id;
    });
    vi.stubGlobal('cancelAnimationFrame', (id: number) => frames.delete(id));
  });

  afterEach(() => {
    setHidden(true);
    controller?.destroy();
    controller = undefined;
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it.each([false, true])('refreshes an idle clock without scheduling animation (reduced motion: %s)', (reducedMotion) => {
    const { root } = island();
    controller = createIsland(root, { settings: DEFAULT_SETTINGS, reducedMotion });
    settle();
    expect(root.querySelector('[data-time-compact]')?.textContent).toBe('13:04');

    setHidden(true);
    vi.setSystemTime(new Date(2026, 11, 8, 14, 6, 42));
    vi.advanceTimersByTime(1000);
    expect(root.querySelector('[data-time-compact]')?.textContent).toBe('13:04');

    setHidden(false);
    expect(root.querySelector('[data-time-compact]')?.textContent).toBe('14:06');
    expect(root.querySelector('[data-seconds-compact]')?.textContent).toBe('43');
    expect(root.querySelector('[data-time]')?.textContent).toBe('14:06');
    expect(frames.size).toBe(0);
  });

  it('keeps an idle island idle after applying settings before hiding', () => {
    const { root } = island();
    controller = createIsland(root, { settings: DEFAULT_SETTINGS, reducedMotion: false });
    settle();
    controller.setSettings({ ...DEFAULT_SETTINGS, hour12: true });
    expect(root.querySelector('[data-time-compact]')?.textContent).toBe('1:04');

    setHidden(true);
    setHidden(false);
    expect(frames.size).toBe(0);
  });

  it.each([false, true])('resumes an active spring after hiding (reduced motion: %s)', (reducedMotion) => {
    const { root } = island();
    controller = createIsland(root, { settings: DEFAULT_SETTINGS, reducedMotion });
    settle();
    controller.previewMotion();
    advanceFrame();
    const pausedShape = root.querySelector('[data-shape]')?.getAttribute('d');

    setHidden(true);
    expect(frames.size).toBe(0);
    now += 60_000;
    vi.setSystemTime(new Date(2026, 11, 8, 14, 6, 42));
    setHidden(false);

    expect(root.querySelector('[data-time-compact]')?.textContent).toBe('14:06');
    expect(root.querySelector('[data-shape]')?.getAttribute('d')).toBe(pausedShape);
    expect(frames.size).toBe(1);
    settle();
    expect(root.querySelector('[data-shape]')?.getAttribute('d')).not.toBe(pausedShape);
    expect(root.style.getPropertyValue('--expanded-opacity')).toBe('1.000');
    expect(root.classList.contains('is-previewing')).toBe(false);

    setHidden(true);
    setHidden(false);
    expect(frames.size).toBe(0);
  });

  it('keeps changes made while hidden paused until the tab is visible', () => {
    const { root } = island();
    controller = createIsland(root, { settings: DEFAULT_SETTINGS, reducedMotion: false });
    settle();
    setHidden(true);
    controller.open();
    expect(frames.size).toBe(0);

    setHidden(false);
    expect(frames.size).toBe(1);
    settle();
    expect(root.style.getPropertyValue('--expanded-opacity')).toBe('1.000');
  });
});
