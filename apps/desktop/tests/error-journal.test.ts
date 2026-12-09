import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import type { Screen } from '../src/renderer/features/shell/AppShell.js';
import {
  ERROR_JOURNAL_KEY,
  ERROR_JOURNAL_LIMIT,
  browserErrorJournalStorage,
  createErrorReporter,
  readErrorJournal,
  recordErrorJournal,
  resolveErrorJournalStorage,
  siteFromStack,
  type ErrorJournalEntry,
  type ErrorJournalStorage,
} from '../src/renderer/features/shell/error-journal.js';

function memoryStorage(initial: Record<string, string> = {}): ErrorJournalStorage & { readonly values: Map<string, string> } {
  const values = new Map<string, string>(Object.entries(initial));
  return {
    values,
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string): void => {
      values.set(key, value);
    },
  };
}

function entry(overrides: Partial<ErrorJournalEntry> = {}): ErrorJournalEntry {
  return {
    at: '2026-12-09T16:28:41.000Z',
    source: 'general',
    screen: 'home',
    message: 'NOT_FOUND: File operation failed: The system cannot find the file specified. (os error 2)',
    site: 'loadLogSessionHistory app.js:42',
    ...overrides,
  };
}

const APP_SOURCE = readFileSync(
  new URL('../src/renderer/App.tsx', import.meta.url),
  'utf8',
);

describe('error journal persistence', () => {
  it('appends banners in the order they were raised', () => {
    const storage = memoryStorage();
    recordErrorJournal(storage, entry({ message: 'NOT_FOUND: first' }));
    recordErrorJournal(storage, entry({ message: 'CONFLICT: second' }));

    expect(readErrorJournal(storage).map((row) => row.message)).toEqual(['NOT_FOUND', 'CONFLICT']);
  });

  it('keeps the newest entries once the ring buffer is full', () => {
    const storage = memoryStorage();
    for (let index = 0; index < ERROR_JOURNAL_LIMIT + 5; index += 1) {
      recordErrorJournal(storage, entry({ at: new Date(index * 1000).toISOString() }));
    }

    const rows = readErrorJournal(storage);
    expect(rows).toHaveLength(ERROR_JOURNAL_LIMIT);
    expect(rows[0]?.at).toBe(new Date(5_000).toISOString());
    expect(rows.at(-1)?.at).toBe(new Date((ERROR_JOURNAL_LIMIT + 4) * 1000).toISOString());
  });

  it('replaces a corrupt value instead of losing the next banner', () => {
    const storage = memoryStorage({ [ERROR_JOURNAL_KEY]: '{"not":"an array"' });
    expect(readErrorJournal(storage)).toEqual([]);

    recordErrorJournal(storage, entry({ message: 'NOT_FOUND: after corruption' }));

    expect(readErrorJournal(storage).map((row) => row.message)).toEqual(['NOT_FOUND']);
  });

  it('drops a non-array or structurally wrong value without throwing', () => {
    const object = memoryStorage({ [ERROR_JOURNAL_KEY]: '{"at":"x"}' });
    expect(readErrorJournal(object)).toEqual([]);

    const mixed = memoryStorage({
      [ERROR_JOURNAL_KEY]: JSON.stringify([{ message: 'no fields' }, { ...entry(), source: 'nonsense' }, entry({ message: 'NOT_FOUND: valid' })]),
    });
    // A row missing fields or carrying a foreign source is not a banner this
    // journal wrote; the valid row beside it survives.
    expect(readErrorJournal(mixed).map((row) => row.message)).toEqual(['NOT_FOUND']);
    recordErrorJournal(mixed, entry({ message: 'CONFLICT: appended' }));
    expect(readErrorJournal(mixed).map((row) => row.message)).toEqual(['NOT_FOUND', 'CONFLICT']);
  });

  it('persists diagnostic codes, never raw banner payloads or unknown secrets', () => {
    const storage = memoryStorage();
    const secret = 'private-token-value';
    const path = 'C:/Users/private-profile/settings.json';
    recordErrorJournal(storage, entry({ message: `NOT_FOUND: ${path} ${secret}` }));
    recordErrorJournal(storage, entry({ message: secret.repeat(1000) }));
    expect(readErrorJournal(storage).map((row) => row.message)).toEqual(['NOT_FOUND', 'UNCLASSIFIED']);
    expect(storage.getItem(ERROR_JOURNAL_KEY)).not.toContain(secret);
    expect(storage.getItem(ERROR_JOURNAL_KEY)).not.toContain(path);
  });

  it('caps foreign stored arrays at the newest valid journal entries', () => {
    const rows = Array.from({ length: ERROR_JOURNAL_LIMIT + 5 }, (_, index) =>
      entry({ at: new Date(index * 1000).toISOString(), message: 'NOT_FOUND: private detail' }));
    const storage = memoryStorage({ [ERROR_JOURNAL_KEY]: JSON.stringify(rows) });
    const result = readErrorJournal(storage);
    expect(result).toHaveLength(ERROR_JOURNAL_LIMIT);
    expect(result[0]?.at).toBe(new Date(5_000).toISOString());
    expect(result.every((row) => row.message === 'NOT_FOUND')).toBe(true);
  });

  it('drops a huge foreign journal without parsing it', () => {
    const storage = memoryStorage({ [ERROR_JOURNAL_KEY]: JSON.stringify([entry({ message: 'x'.repeat(128 * 1024) })]) });
    expect(readErrorJournal(storage)).toEqual([]);
  });

  it('never throws when storage is unavailable or refuses to write', () => {
    expect(readErrorJournal(null)).toEqual([]);
    expect(recordErrorJournal(null, entry())).toEqual([]);

    const hostileRead: ErrorJournalStorage = {
      getItem: () => {
        throw new Error('SecurityError');
      },
      setItem: () => undefined,
    };
    expect(readErrorJournal(hostileRead)).toEqual([]);

    const hostileWrite: ErrorJournalStorage = {
      getItem: () => null,
      setItem: () => {
        throw new Error('QuotaExceededError');
      },
    };
    expect(() => recordErrorJournal(hostileWrite, entry())).not.toThrow();
    expect(recordErrorJournal(hostileWrite, entry())).toEqual([]);
  });

  it('resolves storage lazily and rejects a value without both accessors', () => {
    expect(resolveErrorJournalStorage(memoryStorage())).not.toBeNull();
    expect(resolveErrorJournalStorage(null)).toBeNull();
    expect(resolveErrorJournalStorage({ getItem: () => null })).toBeNull();
    expect(resolveErrorJournalStorage({ setItem: () => undefined })).toBeNull();
    expect(resolveErrorJournalStorage('localStorage')).toBeNull();
    expect(resolveErrorJournalStorage({ get getItem() { throw new Error('blocked'); } })).toBeNull();
    // A document that denies storage makes the property read throw.
    expect(() => browserErrorJournalStorage()).not.toThrow();
  });
});

describe('banner call site recovery', () => {
  it('names the calling handler from a Chromium stack', () => {
    const stack = [
      'Error',
      '    at reportError (app.js:1:1)',
      '    at loadLogSessionHistory (app.js:842:13)',
      '    at async Home.onExport (app.js:900:5)',
    ].join('\n');

    expect(siteFromStack(stack)).toBe('loadLogSessionHistory app.js:842:13');
  });

  it('keeps the last path segment of a Node stack', () => {
    const stack = [
      'Error',
      '        at reportError (file:///E:/lnwjud/apps/desktop/src/renderer/App.tsx:85:5)',
      '        at Object.startTunnel (file:///E:/lnwjud/apps/desktop/src/renderer/App.tsx:890:7)',
    ].join('\n');

    expect(siteFromStack(stack)).toBe('Object.startTunnel App.tsx:890:7');
  });

  it('skips unnamed frames that belong to the journal itself', () => {
    const stack = [
      'Error',
      '    at recordErrorJournal (file:///E:/lnwjud/apps/desktop/src/renderer/features/shell/error-journal.ts:10:3)',
      '    at app.js:55:1',
    ].join('\n');

    expect(siteFromStack(stack)).toBe('app.js:55:1');
  });

  it('does not retain an unbounded or non-source stack frame', () => {
    expect(siteFromStack('Error\n    at ' + 'x'.repeat(20000))).toBe('unknown');
    expect(siteFromStack('Error\n    at secret-token-value')).toBe('unknown');
  });

  it('falls back to a marker instead of an empty site', () => {
    expect(siteFromStack(undefined)).toBe('unknown');
    expect(siteFromStack('')).toBe('unknown');
    expect(siteFromStack('Error\n    at reportError (app.js:1:1)')).toBe('unknown');
  });
});

describe('renderer error reporting', () => {
  it('records the visible screen at report time even for an earlier async handler', () => {
    let screen: Screen = 'home';
    const storage = memoryStorage();
    const banners: string[] = [];
    const report = createErrorReporter(() => screen, (banner) => banners.push(banner.message), () => storage);
    screen = 'settings';
    report('NOT_FOUND: File operation failed', 'general', 'startup:getToolCatalog');
    expect(banners).toEqual(['NOT_FOUND: File operation failed']);
    expect(readErrorJournal(storage)[0]).toMatchObject({
      screen: 'settings', message: 'NOT_FOUND', site: 'startup:getToolCatalog',
    });
  });

  it('shows the original banner even if the storage resolver throws', () => {
    const banners: string[] = [];
    const report = createErrorReporter(() => 'home', (banner) => banners.push(banner.message),
      () => { throw new Error('Storage blocked'); });
    expect(() => report('visible failure')).not.toThrow();
    expect(banners).toEqual(['visible failure']);
  });
});

describe('renderer wiring', () => {
  it('routes banners through the reporter', () => {
    expect(APP_SOURCE).toContain('createErrorReporter(() => screenRef.current, setErrorState)');
  });
});
