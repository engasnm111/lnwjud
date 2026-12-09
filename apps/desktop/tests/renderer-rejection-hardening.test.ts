import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { describe, expect, it, vi } from 'vitest';
import { copyTextToClipboard } from '../src/renderer/clipboard.js';

const RENDERER = path.resolve(import.meta.dirname, '..', 'src', 'renderer');
const SETTINGS_SOURCE = path.join(RENDERER, 'features', 'settings', 'SettingsPage.tsx');
const CONTROL_CENTER_SOURCE = path.join(RENDERER, 'features', 'home', 'ControlCenterPage.tsx');
const APP_SOURCE = path.join(RENDERER, 'App.tsx');

interface FakeTextarea {
  value: string;
  style: Record<string, string>;
  setAttribute(name: string, value: string): void;
  select(): void;
  remove(): void;
}

function stubClipboardHost(execCommand: () => boolean): FakeTextarea {
  const textarea: FakeTextarea = {
    value: '',
    style: {},
    setAttribute: () => undefined,
    select: () => undefined,
    remove: () => undefined,
  };
  vi.stubGlobal('document', {
    createElement: () => textarea,
    body: { appendChild: () => undefined },
    execCommand,
  });
  return textarea;
}

describe('clipboard helper', () => {
  it('reports ordinary clipboard writes as success', async () => {
    vi.stubGlobal('navigator', { clipboard: { writeText: async () => undefined } });
    try {
      await expect(copyTextToClipboard('scope-1')).resolves.toBe(true);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('resolves false instead of rejecting when the copy path refuses the write', async () => {
    vi.stubGlobal('navigator', { clipboard: { writeText: async () => { throw new Error('denied'); } } });
    const textarea = stubClipboardHost(() => { throw new Error('execCommand blocked'); });
    try {
      // The legacy fallback used to reject into a `void` click handler, which
      // surfaced as an unhandled rejection with no operator feedback.
      await expect(copyTextToClipboard('scope-1')).resolves.toBe(false);
      expect(textarea.value).toBe('scope-1');
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('uses the DOM fallback result when the async clipboard is unavailable', async () => {
    vi.stubGlobal('navigator', {});
    stubClipboardHost(() => true);
    try {
      await expect(copyTextToClipboard('scope-1')).resolves.toBe(true);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe('settings page async handlers', () => {
  it('owns failures from saving the tunnel API key instead of leaving a floating promise', async () => {
    const source = await readFile(SETTINGS_SOURCE, 'utf8');
    expect(source).toContain('async function saveTunnelApiKey(): Promise<void> {');
    expect(source).toContain('await props.onSaveTunnelApiKey(apiKey);');
    expect(source).not.toContain('props.onSaveTunnelApiKey(apiKey).then(');
    expect(source).toContain('void saveTunnelApiKey();');
  });

  it('reports tunnel start and OAuth cancellation failures', async () => {
    const source = await readFile(SETTINGS_SOURCE, 'utf8');
    expect(source).toContain('async function startTunnel(): Promise<void> {');
    expect(source).toContain('await props.onStartTunnel();');
    expect(source).not.toContain('void props.onStartTunnel();');
    expect(source).toContain('void startTunnel();');
    expect(source).toContain('async function cancelOAuthLogin(): Promise<void> {');
    expect(source).toContain('setOauthLogin(await props.onCancelTunnelOAuthLogin());');
    expect(source).not.toContain('props.onCancelTunnelOAuthLogin().then(setOauthLogin)');
    expect(source).toContain('void cancelOAuthLogin();');
  });

  it('routes every external setup link through one guarded handler', async () => {
    const source = await readFile(SETTINGS_SOURCE, 'utf8');
    expect(source).toContain('async function openExternalSetupPage(target: ExternalSetupTarget, report: (message: string) => void): Promise<void> {');
    expect(source).toContain('report(failureMessage(cause, t(\'error.openExternalPage\')));');
    expect(source).not.toContain('void props.onOpenExternalSetupPage(');
    expect(source.split("void openExternalSetupPage('").length - 1).toBe(4);
  });

  it('copies the remote MCP URL through the shared helper and reports failure', async () => {
    const source = await readFile(SETTINGS_SOURCE, 'utf8');
    expect(source).toContain('copyTextToClipboard(value)');
    expect(source).toContain("setRemoteMcpMessage(t('error.copyFailed'));");
    expect(source).not.toContain('navigator.clipboard');
  });

  it('polls OAuth status without tearing down the interval on every parent render', async () => {
    const source = await readFile(SETTINGS_SOURCE, 'utf8');
    expect(source).toContain('oauthPollRef.current.poll()');
    expect(source).toContain('oauthPollRef.current.refresh()');
    expect(source).toContain('}, [oauthLogin?.state]);');
    // The effect previously depended on the whole props object, which a
    // dashboard refresh replaced on every one-second poll.
    expect(source).not.toContain('[oauthLogin?.state, props]');
  });
});

describe('control center copy button', () => {
  it('uses the shared clipboard helper instead of the raw browser API', async () => {
    const source = await readFile(CONTROL_CENTER_SOURCE, 'utf8');
    expect(source).toContain("import { copyTextToClipboard } from '../../clipboard.js';");
    expect(source).toContain('await copyTextToClipboard(value)');
    expect(source).not.toContain('navigator.clipboard');
  });
});

describe('locale change failures', () => {
  it('cannot reject into the void-returning menu and select handlers', async () => {
    const source = await readFile(APP_SOURCE, 'utf8');
    expect(source).toContain('async function changeLocale(next: UiLocale): Promise<void> {');
    expect(source).toContain("reportError(errorMessage(cause, t('error.localeChange')));");
  });
});
