import { describe, expect, it } from 'vitest';
import { MutationRevision, RefreshQueue } from '../src/renderer/refresh-queue.js';

describe('RefreshQueue', () => {
  it('runs a mutation refresh that arrives while a background poll is in flight', async () => {
    const queue = new RefreshQueue();
    const passes: string[] = [];
    let releasePoll!: () => void;
    const pollGate = new Promise<void>((resolve) => { releasePoll = resolve; });

    const poll = queue.run(async () => {
      passes.push('poll');
      await pollGate;
    });
    expect(queue.busy).toBe(true);

    // The mutation finishes while the poll is still awaiting the host. Its
    // refresh must not be dropped, and it must observe state after the poll.
    const mutation = queue.run(async () => { passes.push('mutation'); });
    expect(passes).toEqual(['poll']);

    releasePoll();
    await Promise.all([poll, mutation]);
    expect(passes).toEqual(['poll', 'mutation']);
    expect(queue.busy).toBe(false);
  });

  it('coalesces a burst of queued requests into one trailing pass', async () => {
    const queue = new RefreshQueue();
    const passes: number[] = [];
    let releaseFirst!: () => void;
    const firstGate = new Promise<void>((resolve) => { releaseFirst = resolve; });

    const first = queue.run(async () => {
      passes.push(1);
      await firstGate;
    });
    await Promise.all([
      queue.run(async () => { passes.push(2); }),
      queue.run(async () => { passes.push(2); }),
      queue.run(async () => { passes.push(2); }),
    ]);
    releaseFirst();
    await first;
    expect(passes).toEqual([1, 2]);
  });

  it('does not add a trailing pass when nothing was requested', async () => {
    const queue = new RefreshQueue();
    const passes: number[] = [];
    await queue.run(async () => { passes.push(1); });
    await queue.run(async () => { passes.push(2); });
    expect(passes).toEqual([1, 2]);
    expect(queue.busy).toBe(false);
  });

  it('releases the queue after a failure so the next request still runs', async () => {
    const queue = new RefreshQueue();
    const passes: string[] = [];
    await expect(queue.run(async () => {
      passes.push('failing');
      throw new Error('dashboard unavailable');
    })).rejects.toThrow('dashboard unavailable');
    expect(queue.busy).toBe(false);

    await queue.run(async () => { passes.push('retry'); });
    expect(passes).toEqual(['failing', 'retry']);
  });
});

describe('MutationRevision', () => {
  it('rejects a response that observed a value the operator replaced', () => {
    const revision = new MutationRevision();
    const beforeLocaleChange = revision.captureRevision();

    revision.recordMutation();

    expect(revision.isCurrent(beforeLocaleChange)).toBe(false);
    expect(revision.isCurrent(revision.captureRevision())).toBe(true);
  });
});
