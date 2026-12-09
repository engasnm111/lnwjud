import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { createDiffRequestGuard } from '../src/renderer/features/git/diff-request-guard.js';

const GIT_PAGE_SOURCE = path.resolve(
  import.meta.dirname, '..', 'src', 'renderer', 'features', 'git', 'GitPage.tsx',
);

describe('file diff request ordering', () => {
  it('only lets the newest request publish its result', () => {
    const guard = createDiffRequestGuard();
    const slow = guard.begin();
    const fast = guard.begin();
    expect(guard.isCurrent(slow)).toBe(false);
    expect(guard.isCurrent(fast)).toBe(true);
  });

  it('keeps a request current until another one begins', () => {
    const guard = createDiffRequestGuard();
    const token = guard.begin();
    expect(guard.isCurrent(token)).toBe(true);
    expect(guard.isCurrent(token)).toBe(true);
  });

  it('drops an in-flight request when the workspace changes', () => {
    const guard = createDiffRequestGuard();
    const inFlight = guard.begin();
    guard.invalidate();
    expect(guard.isCurrent(inFlight)).toBe(false);
    // The very next request still becomes current.
    const next = guard.begin();
    expect(guard.isCurrent(next)).toBe(true);
  });

  it('guards both the resolved diff and the workspace reset in the page', async () => {
    const source = await readFile(GIT_PAGE_SOURCE, 'utf8');
    expect(source).toContain('const [diffGuard] = useState(createDiffRequestGuard);');
    expect(source).toContain('const requestToken = diffGuard.begin();');
    expect(source.split('if (!diffGuard.isCurrent(requestToken)) return;').length - 1).toBe(2);
    expect(source).toContain('diffGuard.invalidate(); setSelectedFile(null); setDiffData(null);');
  });
});
