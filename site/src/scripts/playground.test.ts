// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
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
