import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import type { LogLine, LogSource } from '@lnwjud/ipc-contracts';
import { hasTunnelLogLines } from '../src/renderer/features/live/log-buffer.js';

const APP_SOURCE = path.resolve(import.meta.dirname, '..', 'src', 'renderer', 'App.tsx');
const VIEWER_SOURCE = path.resolve(
  import.meta.dirname, '..', 'src', 'renderer', 'features', 'live', 'StandaloneLogViewer.tsx',
);

function line(id: number, source: LogSource): LogLine {
  return { id, source, timestamp: '2026-12-08T00:00:00Z', level: 'info', text: `line ${id}`, workspaceId: null, sessionId: null };
}

describe('tunnel log presence in the live log view', () => {
  it('reports tunnel output that arrived in the snapshot even when the host flag is false', () => {
    // A tunnel that started before the viewer attached reports its rows only
    // through the snapshot lines, so the banner said "waiting" above them.
    expect(hasTunnelLogLines([line(1, 'mcp'), line(2, 'tunnel')], false)).toBe(true);
    expect(hasTunnelLogLines([line(1, 'tunnel')])).toBe(true);
  });

  it('keeps a true host flag authoritative even without retained lines', () => {
    expect(hasTunnelLogLines([], true)).toBe(true);
    expect(hasTunnelLogLines([line(1, 'process')], true)).toBe(true);
  });

  it('stays false when neither the flag nor the retained lines carry tunnel output', () => {
    expect(hasTunnelLogLines([], false)).toBe(false);
    expect(hasTunnelLogLines([line(1, 'mcp'), line(2, 'process')], false)).toBe(false);
  });

  it('derives the flag in both live-log surfaces', async () => {
    for (const file of [APP_SOURCE, VIEWER_SOURCE]) {
      const source = await readFile(file, 'utf8');
      expect(source).toContain('hasTunnelLogLines(snapshot.lines, snapshot.tunnelLogExists)');
      // The bare host flag was what hid snapshot-provided tunnel rows.
      expect(source).not.toContain('setTunnelLogExists(snapshot.tunnelLogExists)');
    }
  });
});
