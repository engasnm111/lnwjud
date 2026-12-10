import type { ErrorBannerState, ErrorSource } from './error-banner.js';
import type { Screen } from './AppShell.js';

/** The subset of Storage the journal needs, so tests can inject a fake. */
export interface ErrorJournalStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

export interface ErrorJournalEntry {
  readonly at: string;
  readonly source: ErrorSource;
  readonly screen: string;
  /** Only the diagnostic error code is persisted, never arbitrary banner text. */
  readonly message: string;
  readonly site: string;
}

export const ERROR_JOURNAL_KEY = 'lnwjud.error-journal.v1';
export const ERROR_JOURNAL_LIMIT = 20;
const MAX_STORED_CHARACTERS = 64 * 1024;
const MAX_STACK_CHARACTERS = 16 * 1024;
const SCREENS = new Set<Screen>(['home', 'projects', 'tools', 'git', 'worklog', 'live', 'settings', 'doctor', 'workflows']);
const DIAGNOSTIC_CODES = new Set([
  'INVALID_INPUT', 'NOT_FOUND', 'PERMISSION_DENIED', 'APPROVAL_REQUIRED',
  'CONFLICT', 'RESOURCE_LIMIT', 'NETWORK_ERROR', 'INTERNAL_ERROR',
  'UNCLASSIFIED',
]);
const STARTUP_SITES = new Set(['startup:runDoctor', 'startup:getToolCatalog', 'startup:recheckToolCatalog', 'startup:listBackups']);
const INTERNAL_FRAME = /error-journal|\breportError\b/;
const SOURCE_SITE = /^(?:[a-zA-Z_$][\w.$<>]{0,95} )?[a-zA-Z0-9_.-]{1,96}\.(?:js|mjs|ts|tsx):\d{1,8}(?::\d{1,8})?$/;

export function diagnosticCode(message: string): string {
  const code = /^[A-Z_]{1,40}(?=:|$)/.exec(message)?.[0];
  return code !== undefined && DIAGNOSTIC_CODES.has(code) ? code : 'UNCLASSIFIED';
}

function safeSite(site: string): string {
  return STARTUP_SITES.has(site) || SOURCE_SITE.test(site) ? site : 'unknown';
}

/** Reduce a bounded stack to a source basename and optional function name. */
export function siteFromStack(stack: string | undefined): string {
  if (stack === undefined || stack.length > MAX_STACK_CHARACTERS) return 'unknown';
  for (const raw of stack.split(/\r?\n/)) {
    const line = raw.trim();
    if (!line.startsWith('at ') || INTERNAL_FRAME.test(line)) continue;
    const frame = line.slice(3).trim();
    const withFunction = /^(.*?)\s+\((.*)\)$/.exec(frame);
    const functionName = (withFunction?.[1]?.trim() ?? '').replace(/^async /, '');
    const location = withFunction?.[2]?.trim() ?? frame;
    const file = location.split(/[\\/]/).pop() ?? location;
    const site = safeSite(functionName.length > 0 ? functionName + ' ' + file : file);
    if (site !== 'unknown') return site;
  }
  return 'unknown';
}

function entryFromUnknown(value: unknown): ErrorJournalEntry | null {
  if (typeof value !== 'object' || value === null) return null;
  const record = value as Record<string, unknown>;
  const { at, source, screen, message, site } = record;
  if (typeof at !== 'string' || !/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/.test(at)
    || (source !== 'update' && source !== 'general')
    || typeof screen !== 'string' || !SCREENS.has(screen as Screen)
    || typeof message !== 'string' || typeof site !== 'string') return null;
  return { at, source, screen, message: diagnosticCode(message), site: safeSite(site) };
}

/** Foreign and legacy values are bounded and sanitized before being returned. */
export function readErrorJournal(storage: ErrorJournalStorage | null): readonly ErrorJournalEntry[] {
  if (storage === null) return [];
  try {
    const raw = storage.getItem(ERROR_JOURNAL_KEY);
    if (typeof raw !== 'string' || raw.length === 0 || raw.length > MAX_STORED_CHARACTERS) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    const entries: ErrorJournalEntry[] = [];
    for (let index = parsed.length - 1; index >= 0 && entries.length < ERROR_JOURNAL_LIMIT; index -= 1) {
      const entry = entryFromUnknown(parsed[index]);
      if (entry !== null) entries.push(entry);
    }
    return entries.reverse();
  } catch {
    return [];
  }
}

/** Store only bounded diagnostic metadata. Failure must never hide the banner. */
export function recordErrorJournal(
  storage: ErrorJournalStorage | null,
  entry: ErrorJournalEntry,
): readonly ErrorJournalEntry[] {
  if (storage === null) return [];
  const previous = readErrorJournal(storage);
  try {
    const bounded = entryFromUnknown(entry);
    if (bounded === null) return previous;
    const next = [...previous, bounded].slice(-ERROR_JOURNAL_LIMIT);
    storage.setItem(ERROR_JOURNAL_KEY, JSON.stringify(next));
    return next;
  } catch {
    return previous;
  }
}

export function resolveErrorJournalStorage(candidate: unknown): ErrorJournalStorage | null {
  try {
    if (candidate === null || typeof candidate !== 'object') return null;
    const storage = candidate as Partial<ErrorJournalStorage>;
    if (typeof storage.getItem !== 'function' || typeof storage.setItem !== 'function') return null;
    return candidate as ErrorJournalStorage;
  } catch {
    return null;
  }
}

/** The window's localStorage, or null when the document denies it. */
export function browserErrorJournalStorage(): ErrorJournalStorage | null {
  try {
    return resolveErrorJournalStorage(globalThis.localStorage);
  } catch {
    return null;
  }
}

/** Keep the banner independent of storage and read the visible screen when reporting. */
export function createErrorReporter(
  screen: () => Screen,
  show: (state: ErrorBannerState) => void,
  storage: () => ErrorJournalStorage | null = browserErrorJournalStorage,
): (message: string, source?: ErrorSource, site?: string) => void {
  return function reportError(message, source = 'general', site): void {
    show({ message, source });
    try {
      recordErrorJournal(storage(), {
        at: new Date().toISOString(),
        source,
        screen: screen(),
        message,
        site: site ?? siteFromStack(new Error().stack),
      });
    } catch {
      // Diagnostic failures cannot suppress the banner.
    }
  };
}
