import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import {
  ERROR_JOURNAL_KEY,
  ERROR_JOURNAL_LIMIT,
  ERROR_JOURNAL_MESSAGE_LIMIT,
  browserErrorJournalStorage,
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
    recordErrorJournal(storage, entry({ message: 'first' }));
    recordErrorJournal(storage, entry({ message: 'second' }));

    expect(readErrorJournal(storage).map((row) => row.message)).toEqual(['first', 'second']);
  });

  it('keeps the newest entries once the ring buffer is full', () => {
    const storage = memoryStorage();
    for (let index = 0; index < ERROR_JOURNAL_LIMIT + 5; index += 1) {
      recordErrorJournal(storage, entry({ message: `banner-${index}` }));
    }

    const rows = readErrorJournal(storage);
    expect(rows).toHaveLength(ERROR_JOURNAL_LIMIT);
    expect(rows[0]?.message).toBe('banner-5');
    expect(rows.at(-1)?.message).toBe(`banner-${ERROR_JOURNAL_LIMIT + 4}`);
  });

  it('replaces a corrupt value instead of losing the next banner', () => {
    const storage = memoryStorage({ [ERROR_JOURNAL_KEY]: '{"not":"an array"' });
    expect(readErrorJournal(storage)).toEqual([]);

    recordErrorJournal(storage, entry({ message: 'after corruption' }));

    expect(readErrorJournal(storage).map((row) => row.message)).toEqual(['after corruption']);
  });

  it('drops a non-array or structurally wrong value without throwing', () => {
    const object = memoryStorage({ [ERROR_JOURNAL_KEY]: '{"at":"x"}' });
    expect(readErrorJournal(object)).toEqual([]);

    const mixed = memoryStorage({
      [ERROR_JOURNAL_KEY]: JSON.stringify([{ message: 'no fields' }, { ...entry(), source: 'nonsense' }, entry({ message: 'valid' })]),
    });
    // A row missing fields or carrying a foreign source is not a banner this
    // journal wrote; the valid row beside it survives.
    expect(readErrorJournal(mixed).map((row) => row.message)).toEqual(['valid']);
    recordErrorJournal(mixed, entry({ message: 'appended' }));
    expect(readErrorJournal(mixed).map((row) => row.message)).toEqual(['valid', 'appended']);
  });

  it('bounds an oversized message so one failure cannot exhaust the quota', () => {
    const storage = memoryStorage();
    const oversized = 'x'.repeat(ERROR_JOURNAL_MESSAGE_LIMIT * 3);

    recordErrorJournal(storage, entry({ message: oversized }));

    const [row] = readErrorJournal(storage);
    expect(row?.message).toHaveLength(ERROR_JOURNAL_MESSAGE_LIMIT + 1);
    expect(row?.message.endsWith('…')).toBe(true);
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

  it('falls back to a marker instead of an empty site', () => {
    expect(siteFromStack(undefined)).toBe('unknown');
    expect(siteFromStack('')).toBe('unknown');
    expect(siteFromStack('Error\n    at reportError (app.js:1:1)')).toBe('unknown');
  });
});

describe('renderer wiring', () => {
  it('records every banner before it reaches the screen', () => {
    // The banner state alone is discarded on dismiss and never persisted, so a
    // report from the field is the only surviving record of the failure.
    expect(APP_SOURCE).toContain('recordErrorJournal(browserErrorJournalStorage(), {');
    expect(APP_SOURCE).toContain('site: siteFromStack(new Error().stack),');
    expect(APP_SOURCE).toContain("screen,");
    expect(APP_SOURCE).toContain("source,");
    expect(APP_SOURCE).toContain("message,");
  });
});
