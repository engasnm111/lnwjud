export interface RestoreScheduleResult {
  readonly scheduled: boolean;
  readonly restartRequired: boolean;
}

export type RestoreScheduleOutcome = 'not-scheduled' | 'scheduled' | 'scheduled-restart';

/**
 * The host asks for its own confirmation before it queues a database restore,
 * so a declined dialog still resolves the request normally: it answers
 * `{ scheduled: false, restartRequired: false }` because nothing was queued.
 * The Settings page therefore cannot treat a resolved promise as success; the
 * `scheduled` flag is the only statement of what actually happened.
 */
export function restoreScheduleOutcome(result: RestoreScheduleResult): RestoreScheduleOutcome {
  if (!result.scheduled) return 'not-scheduled';
  return result.restartRequired ? 'scheduled-restart' : 'scheduled';
}
