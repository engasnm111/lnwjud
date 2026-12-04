import { describe, expect, it, vi } from 'vitest';
import type { ScheduledContinuationRepository } from '@lnwjud/domain';
import { GoalTaskLivenessService } from './goal-task-liveness-service.js';

function repository(): ScheduledContinuationRepository {
  return {
    observeGoalFencedMutations: async () => ({ workspaceId: 'workspace-1', liveFencedCallCount: 0 }),
  } as unknown as ScheduledContinuationRepository;
}

describe('tracked task liveness', () => {
  it('marks liveness untrustworthy when any managed task state is unknown', async (): Promise<void> => {
    const read = vi.fn(async (_workspaceId: string, taskId: string): Promise<'running' | 'unknown'> => (
      taskId === 'running' ? 'running' : 'unknown'
    ));
    const service = new GoalTaskLivenessService(repository(), {
      now: (): Date => new Date('2026-08-27T10:00:00.000Z'),
      taskStateReader: { read },
    });
    await expect(service.observe('goal-1', ['running', 'unknown'])).resolves.toMatchObject({
      trustworthy: false,
      activeTaskStates: [
        { taskId: 'running', state: 'running' },
        { taskId: 'unknown', state: 'unknown' },
      ],
    });
    expect(read).toHaveBeenNthCalledWith(1, 'workspace-1', 'running');
    expect(read).toHaveBeenNthCalledWith(2, 'workspace-1', 'unknown');
  });

  it('bounds a stalled managed-task liveness read so scheduled claims fail closed instead of hanging', async (): Promise<void> => {
    vi.useFakeTimers();
    try {
      const read = vi.fn(async (): Promise<'running'> => new Promise(() => undefined));
      const service = new GoalTaskLivenessService(repository(), {
        now: (): Date => new Date('2026-08-27T10:00:00.000Z'),
        taskStateReader: { read: read as never },
      });
      const observed = service.observe('goal-1', [
        { taskId: 'stalled-shell-task', provider: 'shell', role: 'blocking_job', cancelWithGoal: true },
      ] as never);

      await vi.advanceTimersByTimeAsync(7_000);
      await expect(observed).resolves.toMatchObject({
        trustworthy: false,
        liveFencedCallCount: 0,
        blockingTaskStates: [{ taskId: 'stalled-shell-task', provider: 'shell', state: 'unknown' }],
      });
      expect(read).toHaveBeenCalledOnce();
    } finally {
      vi.useRealTimers();
    }
  });

  it('treats an empty process/task view with no live fenced calls as trustworthy inactivity', async (): Promise<void> => {
    const read = vi.fn();
    const service = new GoalTaskLivenessService(repository(), {
      now: (): Date => new Date('2026-08-27T10:00:00.000Z'),
      taskStateReader: { read: read as never },
    });

    await expect(service.observe('goal-1', [])).resolves.toMatchObject({
      trustworthy: true,
      liveFencedCallCount: 0,
      blockingTaskStates: [],
      activeTaskStates: [],
    });
    expect(read).not.toHaveBeenCalled();
  });

  it('observes only blocking goal tasks for continuation liveness', async (): Promise<void> => {
    const read = vi.fn(async (_workspaceId: string, task: { taskId: string }): Promise<'running' | 'terminal'> => (
      task.taskId === 'job-1' ? 'running' : 'terminal'
    ));
    const service = new GoalTaskLivenessService(repository(), {
      taskStateReader: { read: read as never },
    });

    await expect(service.observe('goal-1', [
      { taskId: 'job-1', provider: 'shell', role: 'blocking_job', cancelWithGoal: true },
      { taskId: 'db-1', provider: 'shell', role: 'supporting_service', cancelWithGoal: false },
    ] as never)).resolves.toMatchObject({
      trustworthy: true,
      blockingTaskStates: [{ taskId: 'job-1', provider: 'shell', state: 'running' }],
    });
    expect(read).toHaveBeenCalledTimes(1);
  });
});
