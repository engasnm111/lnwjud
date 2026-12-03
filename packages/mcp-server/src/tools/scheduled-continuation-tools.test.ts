import { describe, expect, it } from 'vitest';
import { ok } from '@lnwjud/domain';
import { ContextEconomyRuntime } from '../context-economy.js';
import { ToolRegistry } from '../tool-registry.js';
import { scheduledContinuationTools } from './scheduled-continuation-tools.js';
import type { McpApplicationServices, McpToolContext } from './tool-types.js';

const actor = { clientId: 'chatgpt-web-client', clientName: 'ChatGPT Web', sessionId: 'session-a' };

function context(services: McpApplicationServices = {}): McpToolContext {
  return { actor, services, contextEconomy: new ContextEconomyRuntime() };
}

describe('scheduled continuation MCP tools', () => {
  it('publishes exactly six strict tools with the intended permission metadata', () => {
    const tools = scheduledContinuationTools(context());
    const byName = new Map(tools.map((tool) => [tool.name, tool]));
    expect([...byName.keys()]).toEqual([
      'prepare_scheduled_continuation',
      'record_scheduled_continuation_receipt',
      'claim_scheduled_continuation',
      'get_scheduled_continuation',
      'expedite_scheduled_continuation',
      'cancel_scheduled_continuation',
    ]);
    for (const name of ['prepare_scheduled_continuation', 'record_scheduled_continuation_receipt', 'claim_scheduled_continuation', 'expedite_scheduled_continuation']) {
      expect(byName.get(name)).toMatchObject({ permission: 'WRITE', annotations: { readOnlyHint: false, destructiveHint: false } });
    }
    expect(byName.get('cancel_scheduled_continuation')).toMatchObject({ permission: 'WRITE', annotations: { readOnlyHint: false, destructiveHint: true } });
    expect(byName.get('get_scheduled_continuation')).toMatchObject({ permission: 'READ', annotations: { readOnlyHint: true, destructiveHint: false } });

    const validPrepare = {
      goalId: 'goal-1', expectedRevision: 0, currentPhase: 'implement', summary: 'checkpoint',
      stepUpdates: [], nextAction: 'continue', blockers: [], evidence: [], activeTaskIds: [],
    };
    const parsedDefaultPrepare = byName.get('prepare_scheduled_continuation')?.parse(validPrepare);
    expect(parsedDefaultPrepare).toMatchObject({ ok: true, value: { executionPreference: 'cloud' } });
    if (parsedDefaultPrepare?.ok) expect(parsedDefaultPrepare.value).not.toHaveProperty('successorDelayMinutes');
    const advertisedPrepare = new ToolRegistry({}, actor).describeInputJsonSchema('prepare_scheduled_continuation');
    expect(advertisedPrepare).not.toHaveProperty('properties.connectorMention.pattern');
    expect(byName.get('prepare_scheduled_continuation')?.parse({ ...validPrepare, connectorMention: '@custom-lnwjud_42' }))
      .toMatchObject({ ok: true, value: { connectorMention: '@custom-lnwjud_42' } });
    expect(byName.get('prepare_scheduled_continuation')?.parse({ ...validPrepare, connectorMention: '@ปลั๊กอิน_ทีม' }))
      .toMatchObject({ ok: true, value: { connectorMention: '@ปลั๊กอิน_ทีม' } });
    const appMention = `[$custom-tools](app://asdk_app_${'a'.repeat(32)})`;
    expect(byName.get('prepare_scheduled_continuation')?.parse({ ...validPrepare, connectorMention: appMention }))
      .toMatchObject({ ok: true, value: { connectorMention: appMention } });
    expect(byName.get('prepare_scheduled_continuation')?.parse({ ...validPrepare, connectorMention: `[$custom-tools](app://asdk_app_${'x'.repeat(32)})` })).toMatchObject({ ok: false });
    expect(byName.get('prepare_scheduled_continuation')?.parse({ ...validPrepare, connectorMention: '[$custom-tools](https://example.com/)' })).toMatchObject({ ok: false });
    expect(byName.get('prepare_scheduled_continuation')?.parse({ ...validPrepare, connectorMention: 'custom-lnwjud_42' })).toMatchObject({ ok: false });
    expect(byName.get('prepare_scheduled_continuation')?.parse({ ...validPrepare, connectorMention: '@connector name' })).toMatchObject({ ok: false });
    expect(byName.get('prepare_scheduled_continuation')?.parse({
      ...validPrepare,
      activeTaskIds: undefined,
      trackedTasks: [{ taskId: 'job-1', provider: 'shell', role: 'blocking_job', cancelWithGoal: true }],
      resumeContext: {
        changedFiles: ['src/app.ts'],
        commands: [{ command: 'pnpm test', status: 'passed', exitCode: 0, result: '42 passed' }],
        decisions: ['Keep current transport.'], failedAttempts: [], pendingValidation: ['Run release gate.'],
        resumePrerequisites: ['Reuse current dev branch.'], stateFacts: [], artifacts: [],
      },
    })).toMatchObject({ ok: true, value: { resumeContext: { pendingValidation: ['Run release gate.'] } } });
    expect(byName.get('prepare_scheduled_continuation')?.parse({ ...validPrepare, successorDelayMinutes: 2 })).toMatchObject({ ok: true, value: { successorDelayMinutes: 2 } });
    expect(byName.get('prepare_scheduled_continuation')?.parse({ ...validPrepare, successorDelayMinutes: 5 })).toMatchObject({ ok: true, value: { successorDelayMinutes: 5 } });
    expect(byName.get('prepare_scheduled_continuation')?.parse({ ...validPrepare, successorDelayMinutes: 24 })).toMatchObject({ ok: true, value: { successorDelayMinutes: 24 } });
    expect(byName.get('prepare_scheduled_continuation')?.parse({ ...validPrepare, successorDelayMinutes: 1 })).toMatchObject({ ok: false });
    expect(byName.get('prepare_scheduled_continuation')?.parse({ ...validPrepare, successorDelayMinutes: 2.5 })).toMatchObject({ ok: false });
    expect(byName.get('prepare_scheduled_continuation')?.parse({ ...validPrepare, successorDelayMinutes: 26 })).toMatchObject({ ok: false });
    expect(byName.get('prepare_scheduled_continuation')?.parse({ ...validPrepare, executionPreference: 'auto' })).toMatchObject({ ok: false });
    expect(byName.get('prepare_scheduled_continuation')?.parse({ ...validPrepare, executionPreference: 'local' })).toMatchObject({ ok: false });
    expect(byName.get('prepare_scheduled_continuation')?.parse({ ...validPrepare, delayMinutes: 2 })).toMatchObject({ ok: false });
    expect(byName.get('prepare_scheduled_continuation')?.parse({ ...validPrepare, releaseLease: true })).toMatchObject({ ok: false });

    expect(byName.get('record_scheduled_continuation_receipt')?.parse({ continuationId: 'c-1', expectedVersion: 0, outcome: 'created' })).toMatchObject({ ok: false });
    expect(byName.get('record_scheduled_continuation_receipt')?.parse({ continuationId: 'c-1', expectedVersion: 0, outcome: 'created', nativeTaskId: 'native-1' })).toMatchObject({ ok: false });
    expect(byName.get('record_scheduled_continuation_receipt')?.parse({ continuationId: 'c-1', expectedVersion: 0, outcome: 'created', nativeTaskId: 'native-1', runsOn: 'cloud' })).toMatchObject({ ok: false });
    expect(byName.get('record_scheduled_continuation_receipt')?.parse({ continuationId: 'c-1', expectedVersion: 0, outcome: 'created', nativeTaskId: 'native-1', dueAt: '2026-08-27T17:25:00+07:00', runsOn: 'cloud' })).toMatchObject({ ok: true });
    expect(byName.get('record_scheduled_continuation_receipt')?.parse({ continuationId: 'c-1', expectedVersion: 0, outcome: 'created', nativeTaskId: 'native-1', dueAt: '2026-08-27T17:25:00+07:00', runsOn: 'unverified' })).toMatchObject({ ok: true });
    expect(byName.get('record_scheduled_continuation_receipt')?.parse({ continuationId: 'c-1', expectedVersion: 0, outcome: 'created', nativeTaskId: 'native-1', dueAt: '2026-08-27T17:25:00+07:00', runsOn: 'local' })).toMatchObject({ ok: false });
    expect(byName.get('record_scheduled_continuation_receipt')?.parse({ continuationId: 'c-1', expectedVersion: 1, outcome: 'rescheduled', nativeTaskId: 'native-1', dueAt: '2026-08-27T10:27:00.000Z' })).toMatchObject({ ok: true });
    expect(byName.get('record_scheduled_continuation_receipt')?.parse({ continuationId: 'c-1', expectedVersion: 2, outcome: 'consumed' })).toMatchObject({ ok: false });
    expect(byName.get('record_scheduled_continuation_receipt')?.parse({
      continuationId: 'c-1',
      expectedVersion: 2,
      outcome: 'consumed',
      nativeRunReceipt: {
        provider: 'chatgpt_scheduled_task',
        operation: 'run',
        nativeTaskId: 'native-1',
        state: 'consumed',
        observedAt: '2026-08-27T10:12:00.000Z',
      },
    })).toMatchObject({ ok: true });
    expect(byName.get('record_scheduled_continuation_receipt')?.parse({ continuationId: 'c-1', expectedVersion: 2, outcome: 'cancelled', nativeTaskId: 'native-1' })).toMatchObject({ ok: false });
    expect(byName.get('record_scheduled_continuation_receipt')?.parse({
      continuationId: 'c-1',
      expectedVersion: 2,
      outcome: 'cancelled',
      nativeCancellationReceipt: {
        provider: 'chatgpt_scheduled_task',
        operation: 'delete',
        nativeTaskId: 'native-1',
        state: 'deleted',
        observedAt: '2026-08-27T10:12:00.000Z',
      },
    })).toMatchObject({ ok: true });
    expect(byName.get('record_scheduled_continuation_receipt')?.parse({
      continuationId: 'c-1',
      expectedVersion: 2,
      outcome: 'cancelled',
      nativeCancellationReceipt: {
        provider: 'chatgpt_scheduled_task',
        operation: 'disable',
        nativeTaskId: 'native-1',
        state: 'disabled',
        observedAt: '2026-08-27T10:12:00.000Z',
      },
    })).toMatchObject({ ok: true });
    expect(byName.get('record_scheduled_continuation_receipt')?.parse({
      continuationId: 'c-1',
      expectedVersion: 2,
      outcome: 'cancelled',
      userCancellationReceipt: {
        source: 'user_confirmation',
        nativeTaskId: 'native-1',
        action: 'deleted_in_chatgpt_scheduled_tasks_ui',
        observedAt: '2026-08-27T10:12:00.000Z',
      },
    })).toMatchObject({ ok: true });
    expect(byName.get('expedite_scheduled_continuation')?.parse({ goalId: 'g-1', continuationId: 'c-1', expectedGoalRevision: 3, expectedContinuationVersion: 4, reason: 'host_budget_warning' })).toMatchObject({ ok: true });
    expect(byName.get('claim_scheduled_continuation')?.parse({ continuationId: 'c-1' })).toMatchObject({ ok: true, value: { continuationId: 'c-1' } });
    expect(byName.get('claim_scheduled_continuation')?.parse({ continuationId: 'c-1', goalId: 'g-1', workspaceId: 'w-1' }))
      .toMatchObject({ ok: true, value: { goalId: 'g-1', workspaceId: 'w-1' } });
    expect(byName.get('claim_scheduled_continuation')?.parse({ continuationId: 'c-1', leaseSeconds: 600 })).toMatchObject({ ok: false });
    expect(byName.get('get_scheduled_continuation')?.parse({})).toMatchObject({ ok: false });
    expect(byName.get('get_scheduled_continuation')?.parse({ continuationId: 'c-1', goalId: 'g-1', latest: true })).toMatchObject({ ok: false });
    expect(byName.get('get_scheduled_continuation')?.parse({ goalId: 'g-1', latest: true })).toMatchObject({ ok: true });
    expect(byName.get('cancel_scheduled_continuation')?.parse({ continuationId: 'c-1', expectedVersion: 2 })).toMatchObject({ ok: true });
    expect(byName.get('cancel_scheduled_continuation')?.parse({ goalId: 'g-1', latest: true, expectedVersion: 2 })).toMatchObject({ ok: true });
    expect(byName.get('cancel_scheduled_continuation')?.parse({ continuationId: 'c-1', goalId: 'g-1', latest: true, expectedVersion: 2 })).toMatchObject({ ok: false });
  });

  it('passes explicit user confirmation through for user-attested manual Scheduled Task deletion', async () => {
    const received: unknown[] = [];
    const services = {
      scheduledContinuations: {
        async recordScheduledContinuationReceipt(_actor: unknown, request: unknown) {
          received.push(request);
          return ok({ continuationId: 'c-1', status: 'cancelled' });
        },
      },
    } as unknown as McpApplicationServices;
    const registry = new ToolRegistry(services, actor);
    const response = await registry.invoke('record_scheduled_continuation_receipt', {
      continuationId: 'c-1',
      expectedVersion: 2,
      outcome: 'cancelled',
      userConfirmed: true,
      userCancellationReceipt: {
        source: 'user_confirmation',
        nativeTaskId: 'native-1',
        action: 'deleted_in_chatgpt_scheduled_tasks_ui',
        observedAt: '2026-08-27T10:12:00.000Z',
      },
    });
    expect(response.isError).not.toBe(true);
    expect(received).toEqual([expect.objectContaining({
      userConfirmed: true,
      userCancellationReceipt: expect.objectContaining({
        source: 'user_confirmation',
        nativeTaskId: 'native-1',
      }),
    })]);
  });

  it('records continuation state without invoking process, capability, shell, or Windows scheduler backends', async () => {
    const calls = { scheduled: 0, process: 0, capability: 0 };
    const services = {
      scheduledContinuations: {
        async prepareScheduledContinuation() {
          calls.scheduled += 1;
          return ok({
            outcome: 'prepared', currentRunMayContinue: true, handoffReady: false, nativeTaskConfirmationRequired: true,
            nextRequiredAction: 'create_native_task_and_record_receipt_before_yield', handoffDeadlineAt: '2026-08-27T10:02:00.000Z',
            goal: { goalId: 'g-1' }, continuation: { continuationId: 'c-1' },
            scheduleRequest: { provider: 'chatgpt_scheduled_task', occurrence: 'once', destination: 'current_chat' },
          });
        },
      },
      process: { async start() { calls.process += 1; return ok({}); } },
      capabilities: { async execute() { calls.capability += 1; return ok({}); } },
    } as unknown as McpApplicationServices;
    const prepare = scheduledContinuationTools(context(services)).find((tool) => tool.name === 'prepare_scheduled_continuation');
    if (prepare === undefined) throw new Error('prepare tool missing');
    const result = await prepare.execute({
      goalId: 'g-1', expectedRevision: 0, currentPhase: 'implement', summary: 'checkpoint',
      stepUpdates: [], nextAction: 'continue', blockers: [], evidence: [], activeTaskIds: [], successorDelayMinutes: 25, executionPreference: 'cloud',
    }, new AbortController().signal);
    expect(result).toMatchObject({ ok: true });
    expect(calls).toEqual({ scheduled: 1, process: 0, capability: 0 });
  });
});
