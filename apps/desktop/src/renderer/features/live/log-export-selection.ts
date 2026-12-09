import type { LiveLogExportReference, LogLine } from '@lnwjud/ipc-contracts';

/**
 * The most log lines one export request may carry. Both `renderLogExport`
 * (`native/runtime/src/host/logs.rs`) and `export_logs`
 * (`native/desktop/src/shell.rs`) reject an empty or larger selection with
 * `INVALID_INPUT`, so the panel has to stay inside this bound itself.
 */
export const MAX_EXPORT_LINES = 1_000;

/** The detail lookup that the copied or exported text of a line can resolve. */
export function detailRefForLine(line: LogLine): string | null {
  return line.targetDetail?.detailRef ?? (line.correlation?.kind === 'mcp' ? line.correlation.callId : null);
}

/**
 * The export references for an already newest-first line list.
 *
 * The desktop retains up to 30 000 lines while the runtime keeps 1 100 in its
 * ring buffer and accepts at most 1 000 per export, so sending everything the
 * panel shows failed outright instead of exporting the recent evidence.
 */
export function selectLogExportReferences(
  lines: readonly LogLine[],
  maxLines: number = MAX_EXPORT_LINES,
): readonly LiveLogExportReference[] {
  const limit = Number.isFinite(maxLines) ? Math.max(0, Math.floor(maxLines)) : 0;
  return lines.slice(0, limit).map((line) => ({ lineId: line.id, correlationRef: detailRefForLine(line) }));
}
