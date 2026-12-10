// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { DEFAULT_SETTINGS } from '../lib/settings';
import { getIsland } from './island';
import { applySetting, initPlayground } from './playground';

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
  getIsland('playground')?.destroy();
  vi.restoreAllMocks();
  document.body.innerHTML = '';
});
  afterEach(() => {
    getIsland('playground')?.destroy();
    vi.restoreAllMocks();
    document.body.innerHTML = '';
  });

describe('applySetting', () => {
  it('applies every control', () => {
    let settings = applySetting(DEFAULT_SETTINGS, 'motion', 'fast');
    settings = applySetting(settings, 'bounce', 'high');
    settings = applySetting(settings, 'accent', 'mint');
    settings = applySetting(settings, 'hour12', 'true');
    settings = applySetting(settings, 'showSeconds', 'false');
    settings = applySetting(settings, 'gap', '16');
    settings = applySetting(settings, 'shadow', 'false');
    settings = applySetting(settings, 'dock', 'right');
    settings = applySetting(settings, 'compactLyrics', 'false');

    expect(settings).toEqual({
      motion: 'fast',
      bounce: 'high',
      accent: 'mint',
      hour12: true,
      showSeconds: false,
      gap: 16,
      shadow: false,
      dock: 'right',
      compactLyrics: false,
    });
  });

  it('ignores unknown and out-of-range values', () => {
    expect(applySetting(DEFAULT_SETTINGS, 'motion', 'turbo')).toEqual(DEFAULT_SETTINGS);
    expect(applySetting(DEFAULT_SETTINGS, 'gap', '12')).toEqual(DEFAULT_SETTINGS);
    expect(applySetting(DEFAULT_SETTINGS, 'dock', 'top')).toEqual(DEFAULT_SETTINGS);
    expect(applySetting(DEFAULT_SETTINGS, 'compactLyrics', 'yes')).toEqual(DEFAULT_SETTINGS);
    expect(applySetting(DEFAULT_SETTINGS, 'nonsense', '1')).toEqual(DEFAULT_SETTINGS);
  });
});

describe('playground clock controls', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date(2026, 11, 8, 13, 4, 5));
    document.body.innerHTML = `
      <div data-island="playground" data-settings='${JSON.stringify(DEFAULT_SETTINGS)}'>
        <div class="island__text--compact">
          <span data-time-compact></span><span data-meridiem-compact></span><span data-seconds-compact></span>
        </div>
        <div class="island__text--expanded"></div>
        <button class="island__button" type="button"></button>
      </div>
      <form data-settings-form>
        <input type="radio" name="hour12" value="false" checked>
        <input type="radio" name="hour12" value="true">
        <input type="checkbox" name="showSeconds" checked>
        <input type="checkbox" name="compactLyrics">
      </form>
      <button data-reset type="button">Reset defaults</button>`;
    initPlayground();
  });

  afterEach(() => {
    getIsland('playground')?.destroy();
    vi.useRealTimers();
    document.body.innerHTML = '';
  });

  const change = (selector: string, checked: boolean) => {
    const input = document.querySelector<HTMLInputElement>(selector)!;
    input.checked = checked;
    input.dispatchEvent(new Event('change', { bubbles: true }));
  };

  it('starts collapsed with the clock available and updates its format and seconds', () => {
    const root = document.querySelector<HTMLElement>('[data-island]')!;
    expect(root.dataset.expanded).toBe('false');
    expect(root.dataset.compactLyrics).toBe('false');
    expect(root.querySelector('[data-time-compact]')?.textContent).toBe('13:04');

    change('[name="hour12"][value="true"]', true);
    expect(root.querySelector('[data-time-compact]')?.textContent).toBe('1:04');
    expect(root.querySelector('[data-meridiem-compact]')?.textContent).toBe('PM');
    expect(root.dataset.compactLyrics).toBe('false');

    change('[name="showSeconds"]', false);
    expect(root.dataset.seconds).toBe('off');
    change('[name="showSeconds"]', true);
    expect(root.dataset.seconds).toBe('on');
    expect(root.querySelector('[data-seconds-compact]')?.textContent).toBe('05');
  });

  it('resets the form and preview to the clock after trying compact lyrics', () => {
    const root = document.querySelector<HTMLElement>('[data-island]')!;
    change('[name="compactLyrics"]', true);
    change('[name="hour12"][value="true"]', true);
    expect(root.dataset.compactLyrics).toBe('true');

    document.querySelector<HTMLButtonElement>('[data-reset]')!.click();
    expect(document.querySelector<HTMLInputElement>('[name="compactLyrics"]')!.checked).toBe(false);
    expect(document.querySelector<HTMLInputElement>('[name="hour12"][value="false"]')!.checked).toBe(true);
    expect(root.dataset.compactLyrics).toBe('false');
    expect(root.querySelector('[data-time-compact]')?.textContent).toBe('13:04');
    expect(DEFAULT_SETTINGS.compactLyrics).toBe(true);
  });
});

describe('reduced-motion preference', () => {
  it('updates the playground note when the media query changes', () => {
    const motion = mockMotionPreference();
    document.body.innerHTML = `
      <div data-island="playground"><button class="island__button" type="button"></button></div>
      <form data-settings-form></form>
      <p data-reduced-note hidden>Reduced motion is enabled.</p>`;
    initPlayground();
    const note = document.querySelector<HTMLParagraphElement>('[data-reduced-note]')!;
    expect(note.hidden).toBe(true);

    motion.set(true);

    expect(note.hidden).toBe(false);
  });
});
