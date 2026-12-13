import { mkdtemp, open, readdir, rename, rm } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { afterEach, expect, it, vi } from 'vitest';
import { ok } from '@lnwjud/domain';
import { FileWriteOperationJournal, type FileWriteOperationReceipt } from './file-write-operation-journal.js';

vi.mock('node:fs/promises', { spy: true });

const actor = { clientId: 'writer', clientName: 'test' };
const id = '123e4567-e89b-42d3-a456-426614174478';
const request = { path: 'late.txt', content: 'done' };
const result = ok({ path: request.path, bytesWritten: 4 });
let root: string;

afterEach(async () => {
  vi.mocked(rename).mockReset();
  await rm(root, { recursive: true, force: true });
});

async function startWrite(): Promise<{ journal: FileWriteOperationJournal; receipt: FileWriteOperationReceipt }> {
  root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-journal-'));
  const journal = new FileWriteOperationJournal(root);
  const { receipt } = await journal.begin(id, actor, 'workspace', request);
  return { journal, receipt };
}

it('keeps a committed write verifiable while clients continuously check its status', async () => {
  const { journal, receipt } = await startWrite();
  let polling = true;
  const readers = Array.from({ length: 8 }, async () => {
    while (polling) {
      const status = await journal.status(id, actor, 'workspace');
      expect(status?.state).toMatch(/^(pending|settled)$/);
    }
  });
  try {
    await journal.settle(receipt, result);
  } finally {
    polling = false;
    await Promise.all(readers);
  }
  const reopened = new FileWriteOperationJournal(root);
  await expect(reopened.begin(id, actor, 'workspace', request)).resolves.toMatchObject({
    fresh: false, receipt: { state: 'settled', result },
  });
});

it.runIf(process.platform === 'win32')('publishes a receipt after a Windows reader releases the pending file', async () => {
  const { journal, receipt } = await startWrite();
  const fs = await vi.importActual<typeof import('node:fs/promises')>('node:fs/promises');
  // Reproduce a real open handle for the first replacement only, without timing a sleep.
  vi.mocked(rename).mockImplementationOnce(async (from, to) => {
    const reader = await open(to, 'r');
    try {
      await fs.rename(from, to);
    } finally {
      await reader.close();
    }
  });
  await journal.settle(receipt, result);
  await expect(journal.status(id, actor, 'workspace')).resolves.toMatchObject({ state: 'settled', result });
  expect(await readdir(root)).toEqual([`${id}.json`]);
});

it('preserves the pending receipt and refuses replay when publication fails', async () => {
  const { journal, receipt } = await startWrite();
  const failure = Object.assign(new Error('cannot replace receipt'), { code: 'EPERM' });
  vi.mocked(rename).mockRejectedValue(failure);
  await expect(journal.settle(receipt, result)).rejects.toBe(failure);
  await expect(journal.begin(id, actor, 'workspace', request)).resolves.toEqual({ fresh: false, receipt });
  expect(await readdir(root)).toEqual([`${id}.json`]);
});
