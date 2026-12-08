// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Release } from '../lib/releases';
import { initDownload } from './download';

const executable = {
  name: 'HiyoDyna.exe',
  size: 1719296,
  browser_download_url: 'https://example.test/HiyoDyna.exe',
};

function release(tag: string, prerelease: boolean): Release {
  return { tag_name: tag, prerelease, draft: false, assets: [executable] };
}

function response(body: unknown, status = 200): Response {
  return {
    ok: status >= 200 && status < 300,
    status,
    json: async () => body,
  } as Response;
}

const originalIdleCallback = Object.getOwnPropertyDescriptor(window, 'requestIdleCallback');

beforeEach(() => {
  document.body.innerHTML = '<a data-download>Releases</a><span data-download-meta></span>';
  sessionStorage.clear();
  Object.defineProperty(window, 'requestIdleCallback', {
    configurable: true,
    value: (callback: IdleRequestCallback) => {
      callback({ didTimeout: false, timeRemaining: () => 0 } as IdleDeadline);
      return 1;
    },
  });
});

afterEach(() => {
  vi.unstubAllGlobals();
  sessionStorage.clear();
  if (originalIdleCallback) {
    Object.defineProperty(window, 'requestIdleCallback', originalIdleCallback);
  } else {
    Reflect.deleteProperty(window, 'requestIdleCallback');
  }
});

describe('download release lookup', () => {
  it('uses the latest official release even after more than 20 prereleases', async () => {
    const prereleases = Array.from({ length: 25 }, (_, index) => release(`pre-${25 - index}`, true));
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith('/releases/latest')) return response(release('v0.0.1-9', false));
      if (url.includes('/releases?per_page=20')) return response(prereleases);
      throw new Error(`Unexpected URL: ${url}`);
    });
    vi.stubGlobal('fetch', fetchMock);

    initDownload();

    const link = document.querySelector<HTMLAnchorElement>('[data-download]')!;
    await vi.waitFor(() => expect(link.textContent).toBe('Download v0.0.1-9'));
    expect(link.href).toBe('https://example.test/HiyoDyna.exe');
    expect(fetchMock.mock.calls[0]?.[0]).toBe(
      'https://api.github.com/repos/hiyo41/HiyoDyna/releases/latest',
    );
  });

  it('falls back to prereleases only when no official latest release exists', async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith('/releases/latest')) return response({ message: 'Not Found' }, 404);
      if (url.includes('/releases?per_page=20')) {
        return response([release('pre-8', true), release('pre-7', true)]);
      }
      throw new Error(`Unexpected URL: ${url}`);
    });
    vi.stubGlobal('fetch', fetchMock);

    initDownload();

    const link = document.querySelector<HTMLAnchorElement>('[data-download]')!;
    await vi.waitFor(() => expect(link.textContent).toBe('Download build 8'));
    expect(fetchMock.mock.calls.map(([url]) => String(url))).toEqual([
      'https://api.github.com/repos/hiyo41/HiyoDyna/releases/latest',
      'https://api.github.com/repos/hiyo41/HiyoDyna/releases?per_page=20',
    ]);
  });
});
