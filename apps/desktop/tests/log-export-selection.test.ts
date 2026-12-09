import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import type { LogLine, UiLocale } from '@lnwjud/ipc-contracts';
import { LogStreamPanel } from '../src/renderer/features/live/LogStreamPanel.js';
import {
  MAX_EXPORT_LINES,
  selectLogExportReferences,
} from '../src/renderer/features/live/log-export-selection.js';

function line(id: number, overrides: Partial<LogLine> = {}): LogLine {
  return {
    id,
    source: 'mcp',
    timestamp: '2026-12-01T00:00:00.000Z',
    level: 'info',
    text: `line ${id}`,
    workspaceId: 'workspace-1',
    sessionId: 'session-1',
    ...overrides,
  } as LogLine;
}

const noop = async (): Promise<void> => undefined;

function renderPanel(lines: readonly LogLine[], locale: UiLocale = 'en'): string {
  return renderToStaticMarkup(createElement(LogStreamPanel, {
    locale,
    title: 'MCP activity',
    source: 'mcp',
    lines,
    tunnelLogPath: null,
    tunnelLogExists: false,
    pauseLabel: 'Pause',
    followLabel: 'Follow',
    filterPlaceholder: 'Filter logs',
    clearLabel: 'Clear',
    clearSessionLabel: 'Clear session',
    clearWorkspaceLabel: 'Clear workspace',
    exportLabel: 'Export',
    waitingLabel: 'Waiting for log lines',
    onClear: noop,
    onExport: noop,
  }));
}

/** The opening tag of the button whose visible text is `label`. */
function buttonControl(markup: string, label: string): string {
  const labelAt = markup.indexOf(`>${label}</button>`);
  expect(labelAt).toBeGreaterThan(-1);
  const start = markup.lastIndexOf('<button', labelAt);
  expect(start).toBeGreaterThan(-1);
  return markup.slice(start, markup.indexOf('>', start) + 1);
}

describe('selectLogExportReferences', () => {
  it('caps the selection at the newest lines the runtime still accepts', () => {
    // `renderLogExport` (host/logs.rs) and `export_logs` (shell.rs) both reject
    // more than 1000 references with INVALID_INPUT, and the panel used to send
    // every retained line, so any busy session could not be exported at all.
    const lines = Array.from({ length: 1_500 }, (_unused, index) => line(1_500 - index));
    const references = selectLogExportReferences(lines);
    expect(MAX_EXPORT_LINES).toBe(1_000);
    expect(references).toHaveLength(1_000);
    // The list is newest-first, so the head is the recent evidence.
    expect(references[0]).toEqual({ lineId: 1_500, correlationRef: null });
    expect(references.at(-1)).toEqual({ lineId: 501, correlationRef: null });
  });

  it('keeps the detail reference of each selected line', () => {
    const lines = [
      line(3, { correlation: { kind: 'mcp', phase: 'started', callId: 'call-3', toolName: 'read_file' } }),
      line(2, { targetDetail: { detailRef: 'detail-2', kind: 'files', itemCount: 1, preview: [] } as LogLine['targetDetail'] }),
      line(1),
    ];
    expect(selectLogExportReferences(lines)).toEqual([
      { lineId: 3, correlationRef: 'call-3' },
      { lineId: 2, correlationRef: 'detail-2' },
      { lineId: 1, correlationRef: null },
    ]);
  });

  it('selects nothing when nothing matches', () => {
    expect(selectLogExportReferences([])).toEqual([]);
  });
});

describe('LogStreamPanel export action', () => {
  it('disables Export while no line matches and enables it once one does', () => {
    // An empty selection is rejected with INVALID_INPUT, so the button only
    // produced an error banner and never a file.
    const empty = renderPanel([]);
    expect(buttonControl(empty, 'Export')).toContain('disabled');

    const withLine = renderPanel([line(7)]);
    expect(buttonControl(withLine, 'Export')).not.toContain('disabled');
  });

  it('sends the capped selection instead of every retained line', async () => {
    const source = await readFile(
      path.resolve(import.meta.dirname, '..', 'src', 'renderer', 'features', 'live', 'LogStreamPanel.tsx'),
      'utf8',
    );
    expect(source).toContain('selectLogExportReferences(matchingLines)');
    expect(source).not.toContain('matchingLines.map((line) => ({ lineId: line.id');
  });
});
