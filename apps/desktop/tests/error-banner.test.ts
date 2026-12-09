import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import type { UiLocale } from '@lnwjud/ipc-contracts';
import { ErrorBanner } from '../src/renderer/features/shell/ErrorBanner.js';
import {
  releasesFallbackVisible,
  updateHandoffActive,
  type ErrorBannerState,
} from '../src/renderer/features/shell/error-banner.js';
import { en, th } from '../src/renderer/i18n/messages.js';

const APP_SOURCE = path.resolve(import.meta.dirname, '..', 'src', 'renderer', 'App.tsx');

const noop = (): void => undefined;

function renderBanner(error: ErrorBannerState | null, locale: UiLocale = 'en'): string {
  return renderToStaticMarkup(createElement(ErrorBanner, {
    locale,
    error,
    onDismiss: noop,
    onOpenReleases: noop,
  }));
}

function lineOf(source: string, needle: string): number {
  const lines = source.split(/\r?\n/);
  const index = lines.findIndex((line) => line.includes(needle));
  if (index < 0) throw new Error(`missing: ${needle}`);
  return index;
}

function firstStatementAfter(source: string, index: number): string {
  const lines = source.split(/\r?\n/);
  for (let cursor = index + 1; cursor < lines.length; cursor += 1) {
    const line = lines[cursor].trim();
    if (line.length > 0) return line;
  }
  throw new Error('no statement found');
}

// Every user gesture clears the banner it may be about to replace. A handler
// that skips this leaves a stale message (and, before the source split, a
// stale releases button) on screen after the operator moved on.
const CLEARING_HANDLERS = [
  'async function clearLogSource(source: LogSource, scope: LogScopeSelection): Promise<void> {',
  'async function clearAllLogs(): Promise<void> {',
  'async function exportLogSource(source: LogSource, scope: LogScopeSelection, query: string, lines: readonly LiveLogExportReference[]): Promise<void> {',
  'async function popOutLogViewer(): Promise<void> {',
  'async function selectWorkspace(workspaceId: string): Promise<void> {',
  'async function setPermissionProfile(profile: PermissionProfileName): Promise<void> {',
  'async function setUnrestrictedMode(enabled: boolean): Promise<boolean> {',
  'async function setDestructiveDeletePolicy(policy: DestructiveDeletePolicy): Promise<void> {',
  'async function setStdioPolicy(profile: PermissionProfileName, strictRoots: boolean, allowedRoots: readonly string[]): Promise<boolean> {',
  'async function stopMcp(): Promise<void> {',
  'async function restartMcp(): Promise<void> {',
  'async function clearWorkLog(scope: LogScopeSelection): Promise<void> {',
  'async function loadLogSessionHistory(scope: LogScopeSelection): Promise<readonly WorkLogEntry[]> {',
  'async function exportWorkLog(rowIds: readonly string[]): Promise<void> {',
  'function startTunnelWithStatus(): Promise<TunnelStatus> {',
  'function stopTunnel(): Promise<void> {',
  'async function factoryReset(): Promise<{ readonly accepted: boolean }> {',
  'async function setUserSettings(settings: UserSettings): Promise<boolean> {',
  'async function loadToolCatalog(forceRequirementIds?: readonly string[]): Promise<void> {',
  'async function runDoctor(): Promise<void> {',
  'async function handleUpdateAction(): Promise<void> {',
];

describe('update handoff latch', () => {
  it('keeps the handoff armed while the update is downloading', () => {
    // `installUpdate()` publishes `'downloading'` for the download, the
    // up-to-60s preparation loop and the staged launch wait. Dropping the
    // latch there lets background polling reach the host update guard, which
    // answers CONFLICT and flashes a red boot banner.
    expect(updateHandoffActive(true, 'downloading')).toBe(true);
  });

  it('does not invent a handoff from a download this renderer did not start', () => {
    expect(updateHandoffActive(false, 'downloading')).toBe(false);
    expect(updateHandoffActive(false, 'available')).toBe(false);
  });

  it('latches on installing and releases on a terminal phase', () => {
    expect(updateHandoffActive(false, 'installing')).toBe(true);
    expect(updateHandoffActive(true, 'installing')).toBe(true);
    expect(updateHandoffActive(true, 'error')).toBe(false);
    expect(updateHandoffActive(true, 'idle')).toBe(false);
    expect(updateHandoffActive(true, 'up-to-date')).toBe(false);
  });

  it('arms the handoff in both install paths and never re-derives it from one phase', async () => {
    const source = await readFile(APP_SOURCE, 'utf8');
    expect(source).toContain(
      'updateInstallTransitionRef.current = updateHandoffActive(updateInstallTransitionRef.current, status.phase);',
    );
    expect(source).not.toContain("updateInstallTransitionRef.current = status.phase === 'installing';");
    // One arm in handleUpdateAction, one in the operator confirm-install branch.
    expect(source.split('updateInstallTransitionRef.current = true;').length - 1).toBeGreaterThanOrEqual(2);
  });
});

describe('error banner fallback', () => {
  it('offers the releases page only for a failed in-app update', () => {
    expect(releasesFallbackVisible({ message: 'boom', source: 'update' })).toBe(true);
    expect(releasesFallbackVisible({ message: 'boom', source: 'general' })).toBe(false);
    expect(releasesFallbackVisible(null)).toBe(false);
  });

  it('renders the update fallback next to the failure it belongs to', () => {
    const markup = renderBanner({ message: 'In-app update to v6.0.4 failed', source: 'update' });
    expect(markup).toContain('role="alert"');
    expect(markup).toContain('In-app update to v6.0.4 failed');
    expect(markup).toContain(en['shell.openReleasesFallback']);
    expect(markup).toContain(en['action.dismiss']);
  });

  it('keeps an unrelated failure free of the update fallback', () => {
    const markup = renderBanner({ message: 'Log export failed', source: 'general' });
    expect(markup).toContain('Log export failed');
    expect(markup).not.toContain(en['shell.openReleasesFallback']);
    expect(markup).toContain(en['action.dismiss']);
  });

  it('localises the dismiss action and renders nothing without a message', () => {
    expect(renderBanner({ message: 'x', source: 'general' }, 'th')).toContain(th['action.dismiss']);
    expect(th['action.dismiss']).not.toBe(en['action.dismiss']);
    expect(renderBanner(null)).toBe('');
  });

  it('routes the fallback click through a caught handler and drops the phase gate', async () => {
    const source = await readFile(APP_SOURCE, 'utf8');
    // A rejected browser open must not leave an unhandled rejection behind a dead button.
    expect(source).toContain("openExternalSetupPage('lnwjud_releases').catch(");
    expect(source).toContain("reportError(errorMessage(cause, t('error.openExternalPage')), 'update');");
    // The old banner advertised the fallback from the live phase, so any error
    // raised while a stale `phase: 'error'` was current offered it too.
    expect(source).not.toContain("updateStatus?.phase === 'error'");
  });

  it('tags update failures with the update source', async () => {
    const source = await readFile(APP_SOURCE, 'utf8');
    expect(source).toContain("reportError(cause instanceof Error ? cause.message : String(cause), 'update');");
    expect(source).toContain("reportError(t('shell.updateInstallFailedBanner', { version, detail }), 'update');");
    expect(source).toContain("reportError(errorMessage(cause, t('app.updateCheckError')), 'update');");
  });

  it('shows a boot-screen log failure where the boot screen can still render it', async () => {
    const source = await readFile(APP_SOURCE, 'utf8');
    expect(source).toContain('if (dashboard === null) setBootError(message);');
    expect(source).toContain('else reportError(message);');
  });
});

describe('stale banner clearing', () => {
  it('clears the previous banner at the start of every user action', async () => {
    const source = await readFile(APP_SOURCE, 'utf8');
    const missing = CLEARING_HANDLERS.filter((signature) => {
      const index = lineOf(source, signature);
      return firstStatementAfter(source, index) !== 'clearError();';
    });
    expect(missing).toEqual([]);
  });

  it('clears the banner behind the incident busy guard', async () => {
    const source = await readFile(APP_SOURCE, 'utf8');
    const index = lineOf(source, 'if (incidentBusyRef.current) return;');
    expect(firstStatementAfter(source, index)).toBe('clearError();');
  });
});
