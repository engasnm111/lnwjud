import type { ProcessSummary } from '@lnwjud/ipc-contracts';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import { createNativeDesktopApi } from '../src/renderer/native-desktop-api.js';
import { LiveProcessControls, confirmProcessStop } from '../src/renderer/features/live/LiveProcessControls.js';

const job: ProcessSummary = {
  id: 'job-1', executable: 'node', workspaceId: 'work-1', sessionId: 'session-1',
  state: 'running', args: ['do-not-display-argv'], logSummary: 'tests started',
};

function render(rows: readonly ProcessSummary[], locale: 'th' | 'en' = 'en'): string {
  return renderToStaticMarkup(createElement(LiveProcessControls, {
    locale, inventory: { status: 'ready', rows }, refresh: () => undefined,
    scope: { workspaceId: 'work-1', sessionId: 'session-1' }, workspaces: [],
  }));
}

describe('Live Logs process controls', () => {
  it('limits stop targets to active jobs in the selected workspace and session, even with identical executables', () => {
    const markup = render([
      job, { ...job, id: 'other-session', sessionId: 'session-2' },
      { ...job, id: 'other-workspace', workspaceId: 'work-2' },
      { ...job, id: 'finished', state: 'exited' },
    ]);
    expect(markup).toContain('job-1');
    expect(markup).not.toContain('tests started');
    expect(markup).not.toMatch(/do-not-display-argv|other-session|other-workspace|finished/);
    expect(markup.match(/<button /g)).toHaveLength(1);
    expect(markup).not.toContain('Confirm stop');
    expect(render([{ ...job, state: 'termination_unverified' }], 'th')).toContain('หยุดงาน');
    expect(render([])).not.toContain('<button ');
  });

  it('refreshes the exact target and sends just its stable processId to native stopProcess', async () => {
    const calls: unknown[] = [];
    const { api } = createNativeDesktopApi(async <T>(command: string, fields?: unknown) => {
      calls.push([command, fields]);
      return (command === 'listProcesses' ? [{ ...job, logSummary: 'new output' }] : { stopped: true }) as T;
    });
    expect(await confirmProcessStop(api, job)).toBe('stopped');
    expect(calls).toEqual([['listProcesses', undefined], ['stopProcess', { processId: job.id }]]);
  });

  it('refuses stale, terminal and reassigned job handles', async () => {
    const stopProcess = vi.fn();
    for (const update of [{ id: 'replacement' }, { sessionId: 'other' }, { workspaceId: 'other' }, { executable: 'other' }, { state: 'failed' as const }]) {
      const listProcesses = async (): Promise<ProcessSummary[]> => [{ ...job, ...update }];
      expect(await confirmProcessStop({ listProcesses, stopProcess }, job)).toBe('stale');
    }
    expect(stopProcess).not.toHaveBeenCalled();
  });

  it('distinguishes a missing target from an unverified stop and a disconnected listing', async () => {
    const listProcesses = async (): Promise<ProcessSummary[]> => [job];
    const stopProcess = async (): Promise<{ stopped: boolean }> => ({ stopped: false });
    expect(await confirmProcessStop({ listProcesses, stopProcess }, job)).toBe('stale');
    expect(await confirmProcessStop({ listProcesses, stopProcess: async () => { throw new Error(); } }, job)).toBe('unverified');
    expect(await confirmProcessStop({ listProcesses: async () => { throw new Error(); }, stopProcess }, job)).toBe('unavailable');
  });
});
