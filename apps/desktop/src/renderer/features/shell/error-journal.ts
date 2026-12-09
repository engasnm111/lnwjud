import type { ErrorSource } from './error-banner.js';

/** The subset of `Storage` the journal needs, so tests can inject a fake. */
export interface ErrorJournalStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

export interface ErrorJournalEntry {
  /** ISO-8601 instant the banner was raised. */
  readonly at: string;
  readonly source: ErrorSource;
  /** The screen the operator was looking at when the banner appeared. */
  readonly screen: string;
  readonly message: string;
  /**
   * The call site that raised the banner, as `function file:line`.
   *
   * A bare message cannot tell support which of the renderer's banner sites
   * fired: `NOT_FOUND: File operation failed` names no subsystem, and the
   * screen alone does not distinguish an action from a background refresh.
   */
  readonly site: string;
}

export const ERROR_JOURNAL_KEY = 'lnwjud.error-journal.v1';
export const ERROR_JOURNAL_LIMIT = 20;
export const ERROR_JOURNAL_MESSAGE_LIMIT = 2_000;

/** Frames belonging to the journal or to `reportError` itself are not sites. */
const INTERNAL_FRAME = /error-journal|\breportError\b/;

/**
 * Reduce a stack trace to the first caller outside this module.
 *
 * Renderer stacks in both Chromium and Node look like
 * `at loadLogSessionHistory (app.js:42:7)` or `at app.js:42:7`; either form
 * keeps the function name when there is one and the last path segment always.
 */
export function siteFromStack(stack: string | undefined): string {
  if (stack === undefined) return 'unknown';
  const lines = stack.split(/\r?\n/);
  for (const raw of lines) {
    const line = raw.trim();
    if (!line.startsWith('at ')) continue;
    if (INTERNAL_FRAME.test(line)) continue;
    const frame = line.slice(3).trim();
    if (frame.length === 0) continue;
    const withFunction = /^(.*?)\s+\((.*)\)$/.exec(frame);
    const functionName = withFunction?.[1]?.trim() ?? '';
    const location = withFunction?.[2]?.trim() ?? frame;
    const file = location.split(/[\\/]/).pop() ?? location;
    return functionName.length > 0 ? `${functionName} ${file}` : file;
  }
  return 'unknown';
}

function boundedText(value: unknown, limit: number): string | null {
  if (typeof value !== 'string') return null;
  return value.length <= limit ? value : `${value.slice(0, limit)}…`;
}

function entryFromUnknown(value: unknown): ErrorJournalEntry | null {
  if (typeof value !== 'object' || value === null) return null;
  const record = value as Record<string, unknown>;
  const at = boundedText(record.at, 64);
  const source = record.source === 'update' ? 'update' : record.source === 'general' ? 'general' : null;
  const screen = boundedText(record.screen, 64);
  const message = boundedText(record.message, ERROR_JOURNAL_MESSAGE_LIMIT);
  const site = boundedText(record.site, 256);
  if (at === null || source === null || screen === null || message === null || site === null) return null;
  return { at, source, screen, message, site };
}

/**
 * Read the persisted journal.
 *
 * A corrupt, truncated or foreign value costs the history, never the app:
 * the caller is an error path that is already rendering a failure.
 */
export function readErrorJournal(storage: ErrorJournalStorage | null): readonly ErrorJournalEntry[] {
  if (storage === null) return [];
  let raw: string | null;
  try {
    raw = storage.getItem(ERROR_JOURNAL_KEY);
  } catch {
    return [];
  }
  if (raw === null || raw.length === 0) return [];
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return [];
  }
  if (!Array.isArray(parsed)) return [];
  const entries: ErrorJournalEntry[] = [];
  for (const candidate of parsed) {
    const entry = entryFromUnknown(candidate);
    if (entry !== null) entries.push(entry);
  }
  return entries;
}

/**
 * Append one banner to the bounded journal.
 *
 * Operators report a single cropped screenshot; the journal is what turns the
 * next recurrence into a reconstructable event (when, on which screen, from
 * which call site). Storage failures (quota, disabled storage, private mode)
 * must never escalate into a second failure, so this function cannot throw.
 */
export function recordErrorJournal(
  storage: ErrorJournalStorage | null,
  entry: ErrorJournalEntry,
): readonly ErrorJournalEntry[] {
  if (storage === null) return [];
  const bounded = entryFromUnknown(entry);
  if (bounded === null) return readErrorJournal(storage);
  const next = [...readErrorJournal(storage), bounded].slice(-ERROR_JOURNAL_LIMIT);
  try {
    storage.setItem(ERROR_JOURNAL_KEY, JSON.stringify(next));
  } catch {
    return readErrorJournal(storage);
  }
  return next;
}

/**
 * Resolve the renderer's persistent storage.
 *
 * Accessing `localStorage` itself throws in a locked-down or storage-disabled
 * document, so the lookup is guarded instead of assumed.
 */
export function resolveErrorJournalStorage(candidate: unknown): ErrorJournalStorage | null {
  if (candidate === null || typeof candidate !== 'object') return null;
  const storage = candidate as Partial<ErrorJournalStorage>;
  if (typeof storage.getItem !== 'function' || typeof storage.setItem !== 'function') return null;
  return candidate as ErrorJournalStorage;
}

/** The window's `localStorage`, or `null` when the document denies it. */
export function browserErrorJournalStorage(): ErrorJournalStorage | null {
  try {
    return resolveErrorJournalStorage(globalThis.localStorage);
  } catch {
    return null;
  }
}
