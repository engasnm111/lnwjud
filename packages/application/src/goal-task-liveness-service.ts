import type {
  GoalTrackedTask,
  ScheduledContinuationRepository,
  ScheduledContinuationWorkerLiveness,
  ScheduledContinuationWorkerLivenessPort,
} from '@lnwjud/domain';

// Keep liveness bounded without pre-empting the durable shell provider's own bounded process/finalization probes.
const TASK_STATE_READ_TIMEOUT_MS = 7_000;

export type ManagedGoalTaskState = 'running' | 'terminal' | 'absent' | 'unknown';

export interface GoalManagedTaskStateReader {
  read(workspaceId: string, task: GoalTrackedTask | string): Promise<ManagedGoalTaskState>;
}

export interface GoalTaskLivenessServiceOptions {
  readonly now?: () => Date;
  readonly taskStateReader?: GoalManagedTaskStateReader;
}

export class GoalTaskLivenessService implements ScheduledContinuationWorkerLivenessPort {
  private readonly now: () => Date;
  private readonly taskStateReader: GoalManagedTaskStateReader | undefined;

  public constructor(
    private readonly repository: ScheduledContinuationRepository,
    options: GoalTaskLivenessServiceOptions = {},
  ) {
    this.now = options.now ?? ((): Date => new Date());
    this.taskStateReader = options.taskStateReader;
  }

  public async observe(goalId: string, trackedTasks: readonly (GoalTrackedTask | string)[]): Promise<ScheduledContinuationWorkerLiveness> {
    const observedAt = this.now().toISOString();
    const durable = await this.repository.observeGoalFencedMutations(goalId);
    const normalizedTasks = trackedTasks
      .map((task) => ({ original: task, binding: typeof task === 'string' ? legacyTrackedTask(task) : task }))
      .filter((entry) => entry.binding.role === 'blocking_job');
    const blockingTaskStates = await Promise.all(normalizedTasks.map(async ({ original, binding }) => ({
      taskId: binding.taskId,
      provider: binding.provider,
      state: await this.readTaskState(durable.workspaceId, typeof original === 'string' ? original : binding),
    })));
    return {
      trustworthy: blockingTaskStates.every((entry) => entry.state !== 'unknown'),
      observedAt,
      liveFencedCallCount: durable.liveFencedCallCount,
      blockingTaskStates,
      activeTaskStates: blockingTaskStates.map(({ taskId, state }) => ({ taskId, state })),
    };
  }

  private async readTaskState(workspaceId: string, task: GoalTrackedTask | string): Promise<ManagedGoalTaskState> {
    if (this.taskStateReader === undefined) return 'unknown';
    let timeout: ReturnType<typeof setTimeout> | undefined;
    try {
      return await Promise.race([
        this.taskStateReader.read(workspaceId, task),
        new Promise<ManagedGoalTaskState>((resolve) => {
          timeout = setTimeout(() => resolve('unknown'), TASK_STATE_READ_TIMEOUT_MS);
          timeout.unref?.();
        }),
      ]);
    } catch {
      return 'unknown';
    } finally {
      if (timeout !== undefined) clearTimeout(timeout);
    }
  }
}

function legacyTrackedTask(taskId: string): GoalTrackedTask {
  return { taskId, provider: 'legacy_auto', role: 'blocking_job', cancelWithGoal: true };
}
