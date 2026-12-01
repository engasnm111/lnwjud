import { afterEach, describe, expect, it, vi } from 'vitest';
import { z } from 'zod';
import { mkdir, mkdtemp, realpath, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { appError, err, ok, type Result, type ScheduledContinuationWorkerLiveness } from '@lnwjud/domain';
import { LocalCapabilityService, ShellCapabilityBackend, SqliteWorkspaceWriterLease } from '@lnwjud/capabilities';
import { permissionProfiles, type PermissionProfile } from '@lnwjud/permissions';
import { DEFAULT_DESTRUCTIVE_AUTO_APPROVAL_POLICY, DEFAULT_ENGINEERING_HARNESS_SETTINGS, type DestructiveAutoApprovalPolicy, type EngineeringHarnessSettings, type ToolAvailabilitySnapshot } from '@lnwjud/shared';
import { ActivityTracker, type ActivitySinkEvent } from './activity-tracker.js';
import { CODEX_DELEGATION_TOOL_NAMES, isCodexDelegationTool, ToolRegistry, type McpApplicationServices, type ToolRegistryOptions, type WorkspaceScope } from './tool-registry.js';
import { EngineeringPreparationService, GoalContinuationService, GoalRequestCancellationService, RepositoryImportService, engineeringGoalMetadata } from '@lnwjud/application';
import { SqliteDatabase } from '../../storage/src/database.js';
import { SqliteGoalRepository } from '../../storage/src/goal-repository.js';
import { SqliteWorkspaceRepository } from '../../storage/src/workspace-repository.js';
import { CODEX_TOOL_NAMES } from './tools/codex-tools.js';
import { AUTOMATION_TOOL_NAMES } from './tools/automation-tools.js';
import { isAdvertisedDeliveryState } from './tool-delivery-contract.js';
import { UPGRADE_TOOL_CATALOG } from './upgrade-catalog.js';

const actor = { clientId: 'client-1', clientName: 'test' };
const approveMutation: NonNullable<ToolRegistryOptions['hostMutationApprovalProvider']> = async () => true;

afterEach(() => {
  vi.useRealTimers();
});

describe('MCP tool registry', () => {
  it('prevents lease takeover while a previously unleased MCP mutation remains in flight', async () => {
    const root = await mkdtemp(path.join(tmpdir(), 'lnwjud-mcp-unleased-race-'));
    try {
      const lease = new SqliteWorkspaceWriterLease(path.join(root, 'leases.sqlite'));
      let entered!: () => void;
      let finish!: () => void;
      const started = new Promise<void>((resolve) => { entered = resolve; });
      const gate = new Promise<void>((resolve) => { finish = resolve; });
      const registry = new ToolRegistry({
        workspaceWriterLease: lease,
        file: { async editFile(): Promise<ReturnType<typeof ok>> {
          entered();
          await gate;
          return ok({ path: 'file.ts', replacements: 1, bytesWritten: 1 });
        } } as never,
      }, actor, {
        sessionId: 'first-session', profileProvider: (): typeof permissionProfiles.full => permissionProfiles.full,
        authorizationModeProvider: (): 'full_bypass' => 'full_bypass',
      });
      const mutation = registry.invoke('edit_file', {
        workspaceId: 'workspace-a', path: 'file.ts', oldText: 'a', newText: 'b',
      });
      const dispatch = await Promise.race([
        started.then(() => ({ entered: true as const })),
        mutation.then((response) => ({ entered: false as const, response })),
      ]);
      expect(dispatch).toEqual({ entered: true });
      expect(await lease.acquire('workspace-a', 'other-client', 'other-session', 120))
        .toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
      finish();
      expect((await mutation).isError).not.toBe(true);
      expect(await lease.acquire('workspace-a', 'other-client', 'other-session', 120))
        .toMatchObject({ ok: true });
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  }, 20_000);
  it('routes a strict five-field safe import through the authorized dedicated use-case, not generic Git', async () => {
    const runtimeCalls: unknown[] = [];
    const repositoryImport = new RepositoryImportService({
      async get(): Promise<{ realRootPath: string }> { return { realRootPath: 'C:\\\\verified-project' }; },
    } as never, {
      async start(input): Promise<ReturnType<typeof ok>> {
        runtimeCalls.push(input);
        return ok({ taskId: 'git-import-123', state: 'running' });
      },
      async status(): Promise<ReturnType<typeof ok>> { return ok({ state: 'running' }); },
      async cancel(): Promise<ReturnType<typeof ok>> { return ok({ state: 'cancelled' }); },
    });
    const registry = new ToolRegistry({ repositoryImport }, actor, {
      sessionId: 'git-import-session',
      profileProvider: (): typeof permissionProfiles.full => permissionProfiles.full,
      authorizationModeProvider: (): 'full_bypass' => 'full_bypass',
    });
    const input = {
      workspaceId: 'workspace-a',
      requestId: 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa',
      url: 'https://github.com/octocat/Hello-World',
      destination: 'imported-project',
      commit: '7fd1a60b01f91b314f59955a4e4d4e80d8edf11d',
    };
    const response = await registry.invoke('git_clone_safe', input);
    expect(response.isError).not.toBe(true);
    expect(runtimeCalls).toHaveLength(1);
    expect(runtimeCalls[0]).toMatchObject({
      request: input,
      owner: { clientId: actor.clientId, sessionId: 'git-import-session', workspaceId: input.workspaceId },
    });
    expect((await registry.invoke('git_clone_safe', { ...input, arbitraryGitArgs: ['--force'] })).isError).toBe(true);
    expect((await registry.invoke('git_clone_safe', { ...input, url: 'https://user:secret@github.com/repo.git' })).isError).toBe(true);
    expect(runtimeCalls).toHaveLength(1);
  });

  it('enforces durable workspace writer lease across registry clients including Full Bypass', async () => {
    const root = await mkdtemp(path.join(tmpdir(), 'lnwjud-mcp-writer-fence-'));
    try {
      const lease = new SqliteWorkspaceWriterLease(path.join(root, 'leases.sqlite'));
      const edits: string[] = [];
      const file = { async editFile(actor: { clientId: string }): Promise<ReturnType<typeof ok>> {
        edits.push(actor.clientId);
        return ok({ path: 'file.ts', replacements: 1, bytesWritten: 1 });
      } } as never;
      const opts = (sessionId: string): ToolRegistryOptions => ({
        sessionId,
        profileProvider: () => permissionProfiles.full,
        authorizationModeProvider: () => 'full_bypass',
      });
      const first = new ToolRegistry({ file, workspaceWriterLease: lease }, actor, opts('session-a'));
      const other = new ToolRegistry({ file, workspaceWriterLease: lease }, { clientId: 'client-other', clientName: 'other' }, opts('session-b'));
      const acquired = await lease.acquire('workspace-a', actor.clientId, 'session-a', 120);
      expect(acquired.ok).toBe(true);
      if (!acquired.ok) return;
      const request = { workspaceId: 'workspace-a', path: 'file.ts', oldText: 'a', newText: 'b' };
      expect(await other.invoke('edit_file', request)).toMatchObject({ isError: true, structuredContent: { error: { code: 'CONFLICT' } } });
      expect(await first.invoke('edit_file', request)).toMatchObject({ isError: true, structuredContent: { error: { code: 'CONFLICT' } } });
      expect(edits).toEqual([]);
      const allowed = await first.invoke('edit_file', { ...request, writerLease: acquired.value });
      if (allowed.isError) throw new Error(JSON.stringify(allowed));
      expect(edits).toEqual([actor.clientId]);
      expect(await lease.release('workspace-a', actor.clientId, 'session-a', acquired.value)).toMatchObject({ ok: true });
      expect((await other.invoke('edit_file', request)).isError).not.toBe(true);
      expect(edits).toEqual([actor.clientId, 'client-other']);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  }, 20_000);

  it('requires explicit confirmation when the same client recovers an idle older MCP session', async () => {
    const root = await mkdtemp(path.join(tmpdir(), 'lnwjud-mcp-recover-fence-'));
    try {
      let time = 100_000;
      const lease = new SqliteWorkspaceWriterLease(path.join(root, 'leases.sqlite'), () => time);
      const first = await lease.acquire('workspace-a', actor.clientId, 'old-session', 600);
      if (!first.ok) throw new Error('lease setup failed');
      const registry = new ToolRegistry({ workspaceWriterLease: lease }, actor, {
        sessionId: 'new-session',
        profileProvider: (): typeof permissionProfiles.full => permissionProfiles.full,
        authorizationModeProvider: (): 'full_bypass' => 'full_bypass',
      });
      time += 61_000;
      const input = { workspaceId: 'workspace-a', ttlSeconds: 600, recoverAbandoned: true };
      expect(await registry.invoke('workspace_writer_lease_acquire', input))
        .toMatchObject({ isError: true, structuredContent: { error: { code: 'CONFLICT' } } });
      expect((await registry.invoke('workspace_writer_lease_acquire', { ...input, userConfirmed: true })).isError).not.toBe(true);
      expect(await lease.inspect('workspace-a')).toMatchObject({ ok: true, value: { generation: 2, state: 'active' } });
      expect(await lease.begin('workspace-a', actor.clientId, 'old-session', 'stale', first.value))
        .toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });

  it('does not block goal lifecycle tools (claim_scheduled_continuation, run_goal) behind workspace writer lease', async () => {
    const root = await mkdtemp(path.join(tmpdir(), 'lnwjud-mcp-goal-tools-unblocked-'));
    try {
      const lease = new SqliteWorkspaceWriterLease(path.join(root, 'leases.sqlite'));
      // Pre-acquire an active writer lease with a different session ID
      const priorLease = await lease.acquire('workspace-a', actor.clientId, 'dead-worker-session', 600);
      expect(priorLease.ok).toBe(true);

      const claimCalled = vi.fn(async () => ok({
        outcome: 'recurring_acquired' as const,
        continuation: { continuationId: 'cont-1', goalId: 'goal-1', status: 'scheduled' } as never,
        goal: { goalId: 'goal-1', status: 'active', revision: 1 } as never,
        leaseToken: 'token-123',
        leaseGeneration: 1,
        acquisition: 'normal' as const,
        runKey: 'run-key-1',
        nextRequiredAction: 'continue_work_with_existing_recurring_watchdog' as const,
        currentWakeMayReturn: false as const,
      }));
      const runGoalCalled = vi.fn(async () => ok({
        goalId: 'goal-1',
        goalKey: 'gk-1',
        revision: 1,
        status: 'active' as const,
        acquired: true,
        leaseToken: 'lease-token-1',
        leaseGeneration: 1,
        leaseExpiresAt: new Date(Date.now() + 600_000).toISOString(),
        plan: { steps: [] },
      }));

      const registry = new ToolRegistry({
        workspaceWriterLease: lease,
        scheduledContinuations: {
          claimScheduledContinuation: claimCalled,
          getScheduledContinuation: async () => null,
        } as never,
        goals: { runGoal: runGoalCalled } as never,
        file: {
          readFile: async () => err(appError('FILE_NOT_FOUND', 'not found')),
          editFile: async () => ok({ path: 'file.ts', replacements: 1, bytesWritten: 1 }),
        } as never,
      }, actor, {
        sessionId: 'new-chat-wake-session',
        profileProvider: (): typeof permissionProfiles.full => permissionProfiles.full,
        authorizationModeProvider: (): 'full_bypass' => 'full_bypass',
      });

      // 1. claim_scheduled_continuation must succeed and reach service, NOT be rejected by writer lease
      const claimResult = await registry.invoke('claim_scheduled_continuation', {
        continuationId: 'cont-1',
        workspaceId: 'workspace-a',
        goalId: 'goal-1',
      });
      expect(claimResult.isError).not.toBe(true);
      expect(claimCalled).toHaveBeenCalledTimes(1);

      // 2. run_goal must succeed and reach service, NOT be rejected by writer lease
      const runResult = await registry.invoke('run_goal', {
        workspaceId: 'workspace-a',
        goalKey: 'gk-1',
        objective: 'Test unblocked run_goal',
      });
      expect(runResult.isError).not.toBe(true);
      expect(runGoalCalled).toHaveBeenCalledTimes(1);

      // 3. BUT actual workspace mutation (edit_file) WITHOUT writer lease proof is still blocked by writer lease!
      const editResult = await registry.invoke('edit_file', {
        workspaceId: 'workspace-a',
        path: 'file.ts',
        oldText: 'a',
        newText: 'b',
      });
      expect(editResult.isError).toBe(true);
      expect(editResult).toMatchObject({
        structuredContent: { error: { code: 'CONFLICT' } },
      });
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });

  it('fences workspace indexing mutations as well as file writes across independent clients', async () => {
    const root = await mkdtemp(path.join(tmpdir(), 'lnwjud-writer-lease-index-'));
    try {
      const lease = new SqliteWorkspaceWriterLease(path.join(root, 'leases.sqlite'));
      const indexed = vi.fn(async (): Promise<ReturnType<typeof ok>> => ok({ status: 'ready' }));
      const services: McpApplicationServices = {
        workspaceWriterLease: lease,
        workspaceIndex: { indexWorkspace: indexed } as never,
      };
      const options = (sessionId: string): ToolRegistryOptions => ({
        sessionId,
        authorizationModeProvider: (): 'full_bypass' => 'full_bypass',
        profileProvider: (): typeof permissionProfiles.full => permissionProfiles.full,
      });
      const owner = new ToolRegistry(services, actor, options('owner-session'));
      const another = new ToolRegistry(services, { clientId: 'another-client', clientName: 'another' }, options('another-session'));
      const acquired = await lease.acquire('workspace-a', actor.clientId, 'owner-session', 120);
      expect(acquired.ok).toBe(true);
      if (!acquired.ok) return;
      const target = { workspaceId: 'workspace-a' };
      expect(await another.invoke('workspace_index', target))
        .toMatchObject({ isError: true, structuredContent: { error: { code: 'CONFLICT' } } });
      expect(indexed).not.toHaveBeenCalled();
      expect((await owner.invoke('workspace_index', { ...target, writerLease: acquired.value })).isError).not.toBe(true);
      expect(indexed).toHaveBeenCalledTimes(1);
      expect(await lease.release('workspace-a', actor.clientId, 'owner-session', acquired.value)).toMatchObject({ ok: true });
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  }, 30_000);

  it('omits every unvalidated import input from direct and nested batch audit persistence', async () => {
    const persisted: unknown[] = [];
    const tracker = new ActivityTracker(undefined, undefined, {
      async record(event, detail): Promise<void> { persisted.push({ event, detail }); },
    });
    const registry = new ToolRegistry({}, actor, { activityTracker: tracker });
    const marker = ['unvalidated', 'sentinel'].join('-');
    for (const prefix of ['https://', 'https:/', 'https:', 'not a URL ']) {
      const input = { operation: 'start', url: prefix + marker + '@example.invalid/repo.git', [marker]: marker };
      await registry.invoke('git_clone_safe', input);
      await registry.invoke('tool_batch', { calls: [{ tool: 'git_clone_safe', arguments: input }] });
    }
    const serialized = JSON.stringify(persisted);
    expect(serialized.includes(marker)).toBe(false);
    expect(serialized.includes('git_clone_safe')).toBe(true);
  });

  it('attaches Goal audit attribution only after verifying a current lease and never executes with a stale proof', async () => {
    const captured: ActivitySinkEvent[] = [];
    const tracker = new ActivityTracker(undefined, undefined, { async record(event): Promise<void> { captured.push(event); } });
    const editFile = vi.fn(async (): Promise<ReturnType<typeof ok>> => ok({ path: 'src/app.ts', replacements: 1, bytesWritten: 2, checkpointId: 'cp-1' }));
    let valid = true;
    const validateGoalLease = vi.fn(async (): Promise<ReturnType<typeof ok> | ReturnType<typeof err>> => valid
      ? ok({ goalId: 'goal-verified', workspaceId: 'workspace-a', status:'active', revision:3, leaseGeneration:8 } as never)
      : err(appError('CONFLICT', 'Lease is stale', true)));
    const registry = new ToolRegistry({
      file: { editFile } as never,
      goals: { validateGoalLease } as never,
    }, actor, {
      activityTracker: tracker,
      profileProvider: (): typeof permissionProfiles.full => permissionProfiles.full,
      authorizationModeProvider: (): 'full_bypass' => 'full_bypass',
    });
    const input = { workspaceId:'workspace-a', path:'src/app.ts', oldText:'old', newText:'new',
      goalLease: { goalId:'goal-verified', leaseToken:'current', leaseGeneration:8 } };
    await expect(registry.invoke('edit_file', input)).resolves.not.toMatchObject({ isError: true });
    expect(editFile).toHaveBeenCalledTimes(1);
    const successes = captured.filter((entry) => entry.phase === 'completed' && entry.resultCode === 'SUCCESS');
    expect(successes).toHaveLength(1);
    expect(successes[0]?.goalId).toBe('goal-verified');
    expect(captured.find((entry) => entry.phase === 'started')?.goalId).toBeUndefined();
    const staleGeneration = await registry.invoke('edit_file', { ...input, goalLease: { ...input.goalLease, leaseGeneration: 7 } });
    expect(staleGeneration).toMatchObject({ isError: true, structuredContent: { error: { code: 'CONFLICT' } } });
    expect(editFile).toHaveBeenCalledTimes(1);
    valid = false;
    const denied = await registry.invoke('edit_file', input);
    expect(denied).toMatchObject({ isError: true, structuredContent: { error: { code: 'CONFLICT' } } });
    expect(editFile).toHaveBeenCalledTimes(1);
    expect(captured.filter((entry) => entry.phase === 'completed').at(-1)?.goalId).toBeUndefined();
  });


  it('fails closed before dispatch when a runtime invocation guard reports stale security policy', async () => {
    let executed = false;
    const registry = new ToolRegistry({ capabilities: { async execute(): Promise<ReturnType<typeof ok>> {
      executed = true;
      return ok({ accepted: true });
    } } }, actor, {
      invocationGuardProvider: (): string => 'Direct STDIO security settings changed. Reconnect Direct STDIO before using tools.',
    });
    const response = await registry.invoke('shell', { operation: 'run', executable: 'node', arguments: ['--version'] });
    expect(response.isError).toBe(true);
    expect(JSON.stringify(response)).toContain('Reconnect Direct STDIO');
    expect(executed).toBe(false);
  });

  it.each([
    ['/tmp/Project', '/tmp/Project/src'],
    ['E:\\Project', 'E:\\Project\\src'],
    ['\\\\server\\share\\Project', '\\\\server\\share\\Project\\src'],
  ])('preserves command path syntax for %s', async (rootPath, expectedCwd) => {
    const calls: unknown[] = [];
    const registry = new ToolRegistry({ capabilities: { async execute(tool, input): Promise<ReturnType<typeof ok>> {
      calls.push({ tool, input }); return ok({ accepted: true });
    } } }, actor, {
      activeWorkspaceScopeProvider: async (): Promise<WorkspaceScope> => ({ workspaceId: 'workspace-a', rootPath }),
      hostMutationApprovalProvider: approveMutation,
    });
    for (const cwd of [undefined, 'src', expectedCwd]) {
      const result = await registry.invoke('shell', {
        workspaceId: 'workspace-a', operation: 'run', executable: 'node', arguments: ['--version'], cwd,
      });
      expect(result.isError).not.toBe(true);
      expect(calls.at(-1)).toMatchObject({ tool: 'shell', input: {
        cwd: cwd === undefined ? rootPath : expectedCwd,
        metadata: { 'lnwjud.activeWorkspaceRoot.v1': rootPath },
      } });
    }
  });

  it('keeps POSIX activity attribution case-sensitive', async () => {
    const events: ActivitySinkEvent[] = [];
    const registry = new ToolRegistry({
      workspaceInfo: {
        async info(): Promise<ReturnType<typeof err>> { return err(appError('WORKSPACE_NOT_FOUND', 'not used')); },
        async list(): Promise<ReturnType<typeof ok>> { return ok([
          { id: 'upper', rootPath: '/tmp/Project', realRootPath: '/tmp/Project' },
          { id: 'lower', rootPath: '/tmp/project', realRootPath: '/tmp/project' },
        ]); },
      },
      capabilities: { async execute(): Promise<ReturnType<typeof ok>> { return ok({ accepted: true }); } },
    }, actor, {
      activity: { async record(event): Promise<void> { events.push(event); } },
      hostMutationApprovalProvider: approveMutation,
    });
    for (const cwd of ['/tmp/Project/src', '/tmp/project/src', '/tmp/PROJECT/src']) {
      await registry.invoke('shell', { operation: 'run', executable: 'node', arguments: ['--version'], cwd });
    }
    expect(events.filter((event) => event.phase === 'started').map((event) => event.workspaceId))
      .toEqual(['upper', 'lower', undefined]);
  });

  it('requires approval for a case-distinct POSIX sibling and strips its workspace metadata', async () => {
    const calls: unknown[] = [];
    const approval = vi.fn(async () => false);
    const registry = new ToolRegistry({ capabilities: { async execute(tool, input): Promise<ReturnType<typeof ok>> {
      calls.push({ tool, input }); return ok({ accepted: true });
    } } }, actor, {
      activeWorkspaceScopeProvider: async (): Promise<WorkspaceScope> => ({ workspaceId: 'workspace-a', rootPath: '/tmp/Project' }),
      hostMutationApprovalProvider: approval,
    });
    const input = { workspaceId: 'workspace-a', operation: 'run', executable: 'node', arguments: ['--version'],
      cwd: '/tmp/project', userConfirmed: true, metadata: { 'lnwjud.activeWorkspaceRoot.v1': '/tmp/Project' } };
    expect((await registry.invoke('shell', input)).isError).toBe(true);
    expect(calls).toHaveLength(0);
    approval.mockResolvedValue(true);
    expect((await registry.invoke('shell', input)).isError).not.toBe(true);
    expect(calls).toEqual([{ tool: 'shell', input: expect.objectContaining({ cwd: '/tmp/project',
      metadata: expect.not.objectContaining({ 'lnwjud.activeWorkspaceRoot.v1': expect.anything() }) }) }]);
  });

  it('returns the exact deterministic tool order', () => {
    const registry = new ToolRegistry({}, actor);
    expect(registry.list().map((tool) => tool.name)).toEqual([
      'workspace_list', 'workspace_path_preflight', 'workspace_writer_lease_acquire', 'workspace_writer_lease_status', 'workspace_writer_lease_renew', 'workspace_writer_lease_release', 'workspace_register', 'workspace_info', 'workspace_tree', 'project_snapshot', 'engineering_prepare_task', 'engineering_start_task', 'engineering_get_status', 'engineering_build_artifact', 'engineering_complete_build', 'engineering_upload_worker', 'read_file', 'read_files',
      'search_files', 'search_text', 'git_status', 'git_diff', 'git_log', 'git_clone_safe', 'git_clone_status', 'git_clone_cancel', 'git', 'write_file', 'write_file_status',
      'apply_patch', 'edit_file', 'move_file', 'copy_file', 'delete_file', 'list_recovery_items', 'restore_deleted_file', 'list_checkpoints', 'restore_checkpoint', 'process_start', 'process_list', 'process_status',
      'process_logs', 'process_stop', 'project_dev', 'project_test', 'project_lint',
      'project_typecheck', 'project_build', 'shell', 'dom_cdp', 'computer_use', 'accessibility', 'input_event', 'vision', 'vision_annotated_capture', 'ui_target_action', 'window', 'health',
      'system_info', 'notification', 'file_dialog', 'clipboard', 'web_fetch',
      'audio', 'screen_record', 'office', 'scheduler',
      'wsl_exec', 'wsl_fs',
      'skills_list', 'skills_read', 'mcp_list', 'mcp_describe', 'mcp_call',
      'workspace_context', 'workspace_context_continue', 'workspace_full_scan', 'workspace_full_scan_continue',
      'workspace_snapshot', 'search_all', 'read_many_files',
      'read_file_page', 'read_file_page_continue',
      'workspace_index', 'workspace_index_status', 'workspace_index_watch', 'workspace_index_stop',
      'session_handoff', 'verify_incremental',
      'recover_blocked_goal', 'run_goal', 'get_goal', 'get_goal_plan', 'update_goal_plan', 'update_goal_acceptance', 'revise_goal_intent',
      'create_context_capsule', 'get_context_capsule', 'list_context_capsules', 'context_pressure', 'record_delivery_receipt', 'list_delivery_receipts', 'advance_goal_iteration',
      'checkpoint_goal', 'checkpoint_goal_engineering', 'finish_goal', 'cancel_goal', 'reconcile_goals', 'list_goals',
      'resource_snapshot', 'call_history', 'goal_result', 'workflow_templates', 'workflow_prepare', 'workflow_start',
      'prepare_scheduled_continuation', 'record_scheduled_continuation_receipt', 'claim_scheduled_continuation', 'get_scheduled_continuation', 'expedite_scheduled_continuation', 'cancel_scheduled_continuation',
      ...UPGRADE_TOOL_CATALOG
        .filter((entry) => !isCodexDelegationTool(entry.name)
          && !entry.name.startsWith('ecc_')
          && !AUTOMATION_TOOL_NAMES.includes(entry.name as typeof AUTOMATION_TOOL_NAMES[number])
          && isAdvertisedDeliveryState(entry.deliveryState))
        .map((entry) => entry.name),
      'tool_batch',
      ...AUTOMATION_TOOL_NAMES,
    ]);
  });

  it('adds a registry-level confirmation envelope to every advertised tool schema', () => {
    const registry = new ToolRegistry({}, actor);
    for (const tool of registry.list()) {
      if (tool.inputSchema instanceof z.ZodObject) {
        expect(tool.inputSchema.shape, tool.name).toHaveProperty('userConfirmed');
        continue;
      }
      expect(tool.inputSchema, tool.name).toBeInstanceOf(z.ZodUnion);
      if (tool.inputSchema instanceof z.ZodUnion) {
        for (const option of tool.inputSchema.options) {
          expect(option, tool.name).toBeInstanceOf(z.ZodObject);
          if (option instanceof z.ZodObject) {
            expect(option.shape, tool.name).toHaveProperty('userConfirmed');
          }
        }
      }
    }
  });

  it('hides every Codex-backed delegation front door by default and exposes them only when explicitly enabled', () => {
    const services = {
      agentSwarm: {
        async start(): Promise<ReturnType<typeof ok>> { return ok({ swarmId: '00000000-0000-4000-8000-000000000001', state: 'running', tasks: [] }); },
        async status(): Promise<ReturnType<typeof ok>> { return ok({ swarmId: '00000000-0000-4000-8000-000000000001', state: 'running', tasks: [] }); },
        async result(): Promise<ReturnType<typeof ok>> { return ok({ swarmId: '00000000-0000-4000-8000-000000000001', taskId: 'a', state: 'completed', text: '', eof: true, outputTruncated: false }); },
        async cancel(): Promise<ReturnType<typeof ok>> { return ok({ swarmId: '00000000-0000-4000-8000-000000000001', state: 'cancelled', tasks: [] }); },
        async list(): Promise<ReturnType<typeof ok>> { return ok({ items: [] }); },
      },
    } as unknown as McpApplicationServices;
    const hidden = new ToolRegistry(services, actor);
    const enabled = new ToolRegistry(services, actor, { codexToolsEnabled: true });
    const hiddenNames = hidden.list().map((tool) => tool.name);
    const enabledNames = enabled.list().map((tool) => tool.name);
    for (const name of CODEX_DELEGATION_TOOL_NAMES) expect(hiddenNames).not.toContain(name);
    expect(enabled.list().filter((tool) => tool.name.startsWith('codex_')).map((tool) => tool.name)).toEqual([...CODEX_TOOL_NAMES]);
    for (const name of CODEX_DELEGATION_TOOL_NAMES) expect(enabledNames).toContain(name);
    expect(enabled.list()).toHaveLength(hidden.list().length + CODEX_DELEGATION_TOOL_NAMES.length);
  });

  it('keeps Codex delegation system-ineligible when per-tool overrides try to enable it', async () => {
    const overrides = Object.fromEntries(
      CODEX_DELEGATION_TOOL_NAMES.map((name) => [name, 'enabled' as const]),
    ) as Record<string, 'enabled' | 'disabled'>;
    const registry = new ToolRegistry({}, actor, {
      codexToolsEnabled: false,
      toolAvailabilitySnapshotProvider: (): ToolAvailabilitySnapshot => ({ version: 1, generation: 1, overrides }),
    });
    const advertised = registry.list().map((tool) => tool.name);
    for (const name of CODEX_DELEGATION_TOOL_NAMES) {
      expect(advertised).not.toContain(name);
      await expect(registry.invoke(name, {})).resolves.toMatchObject({
        isError: true,
        structuredContent: { error: { code: 'INVALID_INPUT', message: 'Unknown MCP tool' } },
      });
    }
  });

  it('applies live per-tool availability overrides to list and invoke without rebuilding the registry', async () => {
    let snapshot = { version: 1 as const, generation: 0, overrides: {} as Record<string, 'enabled' | 'disabled'> };
    let reads = 0;
    const registry = new ToolRegistry({
      file: {
        async readFile() {
          reads += 1;
          return ok({ path: 'file.txt', content: 'ok', truncated: false });
        },
      },
    } as unknown as McpApplicationServices, actor, {
      codexToolsEnabled: false,
      toolAvailabilitySnapshotProvider: () => snapshot,
    } as ToolRegistryOptions);

    expect(registry.list().map((tool) => tool.name)).toContain('read_file');
    expect(registry.list().map((tool) => tool.name)).not.toContain('codex_run');
    expect((await registry.invoke('read_file', { workspaceId: 'workspace-1', path: 'file.txt' })).isError).not.toBe(true);
    expect(reads).toBe(1);

    snapshot = { version: 1, generation: 1, overrides: { read_file: 'disabled', codex_run: 'enabled' } };
    expect(registry.list().map((tool) => tool.name)).not.toContain('read_file');
    expect(registry.list().map((tool) => tool.name)).not.toContain('codex_run');
    expect((await registry.invoke('read_file', { workspaceId: 'workspace-1', path: 'file.txt' })).isError).toBe(true);
    expect((await registry.invoke('codex_run', {})).isError).toBe(true);
    expect(reads).toBe(1);
    expect(registry.listAll().map((tool) => tool.name)).toContain('read_file');
  });

  it('lets an already-started call settle after disable while blocking future calls', async () => {
    let snapshot = { version: 1 as const, generation: 0, overrides: {} as Record<string, 'enabled' | 'disabled'> };
    let releaseRead!: () => void;
    let startedRead!: () => void;
    const started = new Promise<void>((resolve) => { startedRead = resolve; });
    const released = new Promise<void>((resolve) => { releaseRead = resolve; });
    let reads = 0;
    const registry = new ToolRegistry({
      file: {
        async readFile() {
          reads += 1;
          startedRead();
          await released;
          return ok({ path: 'file.txt', content: 'ok', truncated: false });
        },
      },
    } as unknown as McpApplicationServices, actor, {
      toolAvailabilitySnapshotProvider: (): ReturnType<NonNullable<ToolRegistryOptions['toolAvailabilitySnapshotProvider']>> => snapshot,
    });

    const inFlight = registry.invoke('read_file', { workspaceId: 'workspace-1', path: 'file.txt' });
    await started;
    snapshot = { version: 1, generation: 1, overrides: { read_file: 'disabled' } };
    releaseRead();
    expect((await inFlight).isError).not.toBe(true);
    expect(reads).toBe(1);

    expect((await registry.invoke('read_file', { workspaceId: 'workspace-1', path: 'file.txt' })).isError).toBe(true);
    expect(reads).toBe(1);
  });

  it('does not advertise a fixed drive letter in workspace registration metadata', () => {
    const registry = new ToolRegistry({}, actor);
    const registration = registry.list().find((tool) => tool.name === 'workspace_register');
    expect(registration?.description).not.toContain('E:\\');
  });

  it('marks workspace discovery as a genuine read-only operation', () => {
    const registry = new ToolRegistry({}, actor);
    const workspaceList = registry.list().find((tool) => tool.name === 'workspace_list');
    expect(workspaceList).toMatchObject({
      permission: 'READ',
      annotations: { readOnlyHint: true, destructiveHint: false },
    });
    expect(permissionProfiles.safe.defaults.READ).toBe('ALLOW');
    expect(permissionProfiles.balanced.defaults.READ).toBe('ALLOW');
    expect(permissionProfiles.full.defaults.READ).toBe('ALLOW');
  });

  it('lists workspaces without mutation approval in every built-in profile', async () => {
    const list = vi.fn(async () => ok([{ id: 'workspace-1', displayName: 'Project', rootPath: 'D:\\Project', realRootPath: 'D:\\Project' }]));
    const approval = vi.fn(async () => true);
    const services = { workspaceInfo: { list } } as unknown as McpApplicationServices;
    for (const profile of [permissionProfiles.safe, permissionProfiles.balanced, permissionProfiles.full]) {
      const registry = new ToolRegistry(services, actor, {
        profileProvider: (): typeof profile => profile,
        hostMutationApprovalProvider: approval,
      });
      await expect(registry.invoke('workspace_list', {})).resolves.toMatchObject({
        structuredContent: { value: [{ id: 'workspace-1' }] },
      });
    }
    expect(list).toHaveBeenCalledTimes(3);
    expect(approval).not.toHaveBeenCalled();
  });

  it('exposes the local desktop capability contract', () => {
    const registry = new ToolRegistry({}, actor);
    const byName = new Map(registry.list().map((tool) => [tool.name, tool]));
    expect(byName.get('shell')?.parse({ operation: 'run', executable: 'node', arguments: [] })).toMatchObject({ ok: true });
    const domCdp = byName.get('dom_cdp');
    expect(domCdp?.parse({ action: 'query', parameters: { selector: '#app' } })).toMatchObject({ ok: false });
    expect(domCdp?.parse({ action: 'query', tab_id: 'tab-1', parameters: { selector: '#app' } })).toMatchObject({ ok: true });
    expect(domCdp?.parse({ action: 'list_tabs' })).toMatchObject({ ok: true });
    expect(domCdp?.parse({ action: 'new_tab', parameters: { url: 'about:blank' } })).toMatchObject({ ok: true });
    expect(domCdp?.parse({
      tab_id: 'tab-1',
      steps: [{ action: 'query', parameters: { selector: 'body', tab_id: 'tab-2' } }],
    })).toMatchObject({ ok: false });
    expect(byName.get('computer_use')?.parse({ workspaceId: 'workspace-1', action: 'click', target: { x: 10, y: 20 }, userConfirmed: true })).toMatchObject({ ok: true });
    expect(byName.get('accessibility')?.parse({})).toMatchObject({ ok: false, error: { code: 'INVALID_INPUT' } });
    expect(byName.get('input_event')?.parse({ operation: 'click', parameters: { x: 1, y: 2 } })).toMatchObject({ ok: true });
    expect(byName.get('vision')?.parse({ action: 'capture_display' })).toMatchObject({ ok: true });
    expect(byName.get('window')?.parse({ operation: 'list' })).toMatchObject({ ok: true });
    expect(byName.get('window')?.parse({ operation: 'set_window_frame', parameters: { title: 'Editor', x: 0, y: 0, width: 800, height: 600 } })).toMatchObject({ ok: true });
    expect(byName.get('health')?.parse({ operation: 'check_all' })).toMatchObject({ ok: true });
    expect(byName.get('wsl_exec')?.parse({ workspaceId: 'workspace-1', executable: 'node', arguments: ['--version'] })).toMatchObject({ ok: true });
    expect(byName.get('wsl_fs')?.parse({ operation: 'translate', workspaceId: 'workspace-1', direction: 'windows_to_wsl', path: 'C:\\workspace' })).toMatchObject({ ok: true });
  });

  it('forces MCP command execution to return immediately and caps follow-up waits', async () => {
    const calls: Array<{ tool: string; input: unknown }> = [];
    const registry = new ToolRegistry({
      capabilities: {
        async execute(tool, input): Promise<ReturnType<typeof ok>> {
          calls.push({ tool, input });
          return ok({ accepted: true });
        },
      },
    }, actor, { hostMutationApprovalProvider: approveMutation });
    const byName = new Map(registry.list().map((tool) => [tool.name, tool]));
    expect(byName.get('shell')?.description).toContain('ALWAYS forced to execution=background');
    expect(byName.get('shell')?.parse({ operation: 'run', executable: 'node', arguments: [] })).toMatchObject({ ok: true, value: { execution: 'background' } });
    expect(byName.get('wsl_exec')?.parse({ operation: 'run', workspaceId: 'workspace-1', executable: 'true', arguments: [] })).toMatchObject({ ok: true, value: { execution: 'background' } });
    await registry.invoke('shell', { operation: 'run', executable: 'node', arguments: ['--version'], execution: 'foreground', userConfirmed: true });
    await registry.invoke('shell', { operation: 'wait', task_id: 'task-1', timeout_seconds: 60 });
    await registry.invoke('wsl_exec', { operation: 'run', workspaceId: 'workspace-1', executable: 'true', arguments: [], execution: 'foreground', userConfirmed: true });
    await registry.invoke('wsl_exec', { operation: 'wait', workspaceId: 'workspace-1', task_id: 'task-2', timeout_seconds: 60 });
    expect(calls).toHaveLength(4);
    expect(calls[0]).toMatchObject({ tool: 'shell', input: { operation: 'run', execution: 'background' } });
    expect(calls[1]).toMatchObject({ tool: 'shell', input: { operation: 'wait', timeout_seconds: 5 } });
    expect(calls[2]).toMatchObject({ tool: 'wsl_exec', input: { operation: 'run', execution: 'background' } });
    expect(calls[3]).toMatchObject({ tool: 'wsl_exec', input: { operation: 'wait', timeout_seconds: 5 } });
  });

  it('uses the live configured MCP poll window and clamps it to the supported 5-60 second range', async () => {
    const waits: number[] = [];
    let configured = 30;
    const registry = new ToolRegistry({
      runtimeTiming: (): { mcpPollWaitSeconds: number } => ({ mcpPollWaitSeconds: configured }),
      capabilities: {
        async execute(_tool, input): Promise<ReturnType<typeof ok>> {
          const request = input as { operation?: string; timeout_seconds?: number };
          if (request.operation === 'wait' && request.timeout_seconds !== undefined) waits.push(request.timeout_seconds);
          return ok({ accepted: true });
        },
      },
    }, actor);
    await registry.invoke('shell', { operation: 'wait', task_id: 'task-1', timeout_seconds: 60 });
    configured = 1;
    await registry.invoke('shell', { operation: 'wait', task_id: 'task-1', timeout_seconds: 60 });
    configured = 999;
    await registry.invoke('wsl_exec', { operation: 'wait', workspaceId: 'workspace-1', task_id: 'task-2', timeout_seconds: 60 });
    expect(waits).toEqual([30, 5, 60]);
    const shellDescription = registry.list().find((tool) => tool.name === 'shell')?.description ?? '';
    const wslDescription = registry.list().find((tool) => tool.name === 'wsl_exec')?.description ?? '';
    expect(wslDescription).toContain('cwd accepts either an absolute Windows workspace path or an absolute WSL path');
    for (const description of [shellDescription, wslDescription]) {
      expect(description).toContain('When the user requires babysitting until completion, keep using bounded waits');
      expect(description).toContain('do not report completion until the terminal result is inspected');
      expect(description).not.toContain('do not keep polling in the same chat turn');
    }
  });

  it('blocks dangerous capability execution under the safe profile before reaching the backend', async () => {
    let executed = false;
    const registry = new ToolRegistry({ capabilities: { async execute(): Promise<ReturnType<typeof ok>> { executed = true; return ok({ executed: true }); } } }, actor, {
      profileProvider: (): typeof permissionProfiles.safe => permissionProfiles.safe,
    });
    const response = await registry.invoke('dom_cdp', { action: 'type', tab_id: 'tab-1', parameters: { selector: 'input', text: 'unsafe' } });
    expect(response).toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_DENIED' } } });
    expect(executed).toBe(false);
  });

  it('uses action-level permission for mixed tools so Safe can read without allowing mutations', async () => {
    const calls: Array<{ tool: string; input: unknown }> = [];
    const registry = new ToolRegistry({ capabilities: { async execute(tool, input): Promise<ReturnType<typeof ok>> { calls.push({ tool, input }); return ok({ executed: true }); } } }, actor, {
      profileProvider: (): typeof permissionProfiles.safe => permissionProfiles.safe,
    });
    const read = await registry.invoke('web_fetch', { url: 'https://example.com', method: 'GET' });
    expect(read.isError).not.toBe(true);
    await expect(registry.invoke('web_fetch', { url: 'https://example.com', method: 'POST', userConfirmed: true })).resolves.toMatchObject({
      isError: true, structuredContent: { error: { code: 'PERMISSION_DENIED' } },
    });
    const clipboardRead = await registry.invoke('clipboard', { action: 'get_text' });
    expect(clipboardRead.isError).not.toBe(true);
    expect(calls.map((call) => call.tool)).toEqual(['web_fetch', 'clipboard']);
  });

  it('lets explicit confirmation satisfy ASK without overriding a profile DENY', async () => {
    const calls: string[] = [];
    const services: McpApplicationServices = {
      capabilities: { async execute(tool): Promise<ReturnType<typeof ok>> { calls.push(tool); return ok({ executed: true }); } },
    };
    const balanced = new ToolRegistry(services, actor, {
      profileProvider: (): typeof permissionProfiles.balanced => permissionProfiles.balanced,
      hostMutationApprovalProvider: approveMutation,
    });
    const safe = new ToolRegistry(services, actor, {
      profileProvider: (): typeof permissionProfiles.safe => permissionProfiles.safe,
      hostMutationApprovalProvider: approveMutation,
    });
    const allowed = await balanced.invoke('web_fetch', { url: 'https://example.com/item/1', method: 'DELETE', userConfirmed: true });
    expect(allowed.isError).not.toBe(true);
    await expect(safe.invoke('web_fetch', { url: 'https://example.com/item/1', method: 'DELETE', userConfirmed: true })).resolves.toMatchObject({
      isError: true, structuredContent: { error: { code: 'PERMISSION_DENIED' } },
    });
    expect(calls).toEqual(['web_fetch']);
  });

  it('rejects invalid workspace IDs, line ranges, oversized results, and process log queries at the schema boundary', async () => {
    const registry = new ToolRegistry({}, actor);
    await expect(registry.invoke('read_file', { workspaceId: '', path: 'src\\file.ts' })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'INVALID_INPUT' } } });
    await expect(registry.invoke('read_file', { workspaceId: 'workspace-1', path: 'src\\file.ts', startLine: 10, endLine: 2 })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'INVALID_INPUT' } } });
    await expect(registry.invoke('search_text', { workspaceId: 'workspace-1', query: 'x', maxResults: 501 })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'INVALID_INPUT' } } });
    await expect(registry.invoke('process_logs', { workspaceId: 'workspace-1', processId: 'process-1', tailLines: 10001 })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'INVALID_INPUT' } } });
  });

  it('marks read-only and destructive annotations accurately and excludes forbidden tools', () => {
    const registry = new ToolRegistry({}, actor);
    const byName = new Map(registry.list().map((tool) => [tool.name, tool]));
    expect(byName.get('read_file')?.annotations).toMatchObject({ readOnlyHint: true, destructiveHint: false });
    const searchText = byName.get('search_text');
    expect(searchText?.inputSchema).toBeInstanceOf(z.ZodObject);
    if (searchText?.inputSchema instanceof z.ZodObject) expect(searchText.inputSchema.parse({ query: 'failureLegacyBotName()' })).toMatchObject({ query: 'failureLegacyBotName()', regex: false });
    expect(byName.get('delete_file')?.annotations).toMatchObject({ readOnlyHint: false, destructiveHint: true });
    expect(byName.get('git')?.annotations).toMatchObject({ readOnlyHint: false, destructiveHint: true });
    expect(byName.get('write_file')?.annotations).toMatchObject({ readOnlyHint: false, destructiveHint: false });
    expect(byName.get('edit_file')?.annotations).toMatchObject({ readOnlyHint: false, destructiveHint: false });
    expect(byName.get('list_recovery_items')?.annotations).toMatchObject({ readOnlyHint: true, destructiveHint: false });
    expect(byName.get('list_checkpoints')?.annotations).toMatchObject({ readOnlyHint: true, destructiveHint: false });
    expect(byName.get('restore_checkpoint')?.annotations).toMatchObject({ readOnlyHint: false, destructiveHint: true });
    expect(byName.get('skills_list')?.annotations).toMatchObject({ readOnlyHint: true, destructiveHint: false });
    expect(byName.get('mcp_call')?.permission).toBe('DANGEROUS');
    expect(byName.get('tool_batch')?.permission).toBe('EXECUTE');
    expect(byName.get('tool_batch')?.annotations).toMatchObject({ readOnlyHint: false, destructiveHint: true });
    expect(byName.get('workspace_context')?.annotations).toMatchObject({ readOnlyHint: true, destructiveHint: false });
    expect(byName.get('read_file_page')?.annotations).toMatchObject({ readOnlyHint: true, destructiveHint: false });
    expect(registry.list().some((tool) => ['run_shell', 'powershell', 'cmd', 'git_reset', 'git_clean', 'kill_pid'].includes(tool.name))).toBe(false);
  });

  it('maps application errors without exposing internal details', async () => {
    const services: McpApplicationServices = { file: { async readFile(): Promise<ReturnType<typeof err>> { return err(appError('INTERNAL_ERROR', 'internal stack must not escape', true)); } } };
    const response = await new ToolRegistry(services, actor).invoke('read_file', { workspaceId: 'workspace-1', path: 'src\\file.ts' });
    expect(response).toMatchObject({ isError: true, structuredContent: { error: { code: 'INTERNAL_ERROR', recoverable: true } } });
    expect(response.content[0]?.text).not.toContain('stack');
  });

  it('does not impose a default 90-second response cutoff on long-running tools', async () => {
    vi.useFakeTimers();
    const services: McpApplicationServices = { search: {
      async searchText() { await new Promise((resolve) => setTimeout(resolve, 95_000)); return ok({ matches: [], truncated: false }); },
      async searchFiles() { return ok({ paths: [], truncated: false }); },
    } };
    const registry = new ToolRegistry(services, actor);
    let settled = false;
    const pending = registry.invoke('search_text', { workspaceId: 'workspace-1', query: 'slow-but-valid' });
    void pending.then(() => { settled = true; });
    await vi.advanceTimersByTimeAsync(90_001);
    await Promise.resolve();
    expect(settled).toBe(false);
    await vi.advanceTimersByTimeAsync(4_999);
    await expect(pending).resolves.toMatchObject({ structuredContent: { matches: [], truncated: false } });
  });

  it('returns a recoverable timeout before a slow tool can outlive the MCP response budget', async () => {
    let backendSettled = false;
    let abortObserved = false;
    let settleBackend: (() => void) | undefined;
    const services: McpApplicationServices = { search: {
      async searchText(_actor, _workspaceId, _request, signal) {
        return await new Promise<ReturnType<typeof ok>>((resolve) => {
          settleBackend = (): void => { backendSettled = true; resolve(ok({ matches: [], truncated: false })); };
          signal?.addEventListener('abort', () => { abortObserved = true; }, { once: true });
        });
      },
      async searchFiles() { return ok({ paths: [], truncated: false }); },
    } };
    const registry = new ToolRegistry(services, actor, { maxToolDurationMs: 10 });
    const response = await registry.invoke('search_text', { workspaceId: 'workspace-1', query: 'slow' });
    expect(response).toMatchObject({ isError: true, structuredContent: { error: { code: 'PROCESS_TIMEOUT', recoverable: true } } });
    expect(abortObserved).toBe(true);
    expect(backendSettled).toBe(false);
    settleBackend?.();
    await Promise.resolve();
    expect(backendSettled).toBe(true);
  });

  it('aborts a timed-out invocation before allowing the next MCP call to succeed', async () => {
    let firstInvocationAborted = false;
    const services: McpApplicationServices = { search: {
      async searchText(_actor, _workspaceId, request, signal) {
        if (request.query === 'fast') return ok({ matches: [], truncated: false });
        return new Promise<ReturnType<typeof ok>>((resolve) => {
          signal?.addEventListener('abort', () => { firstInvocationAborted = true; resolve(ok({ matches: [], truncated: true })); }, { once: true });
        });
      },
      async searchFiles() { return ok({ paths: [], truncated: false }); },
    } };
    const registry = new ToolRegistry(services, actor, { maxToolDurationMs: 15 });
    await expect(registry.invoke('search_text', { workspaceId: 'workspace-1', query: 'slow' })).resolves.toMatchObject({
      isError: true, structuredContent: { error: { code: 'PROCESS_TIMEOUT', recoverable: true } },
    });
    expect(firstInvocationAborted).toBe(true);
    const followUp = await registry.invoke('search_text', { workspaceId: 'workspace-1', query: 'fast' });
    expect(followUp.isError).not.toBe(true);
    expect(followUp.structuredContent).toMatchObject({ matches: [], truncated: false });
  });

  it('maps thrown application exceptions to INTERNAL_ERROR and persists redacted diagnostics', async () => {
    const diagnostics: unknown[] = [];
    const auditDetails: unknown[] = [];
    const services: McpApplicationServices = { search: {
      async searchText(): Promise<never> { throw new Error('Authorization: Bearer secret-token'); },
      async searchFiles() { return ok({ paths: [], truncated: false }); },
    } };
    const activityTracker = new ActivityTracker(undefined, undefined, {
      async record(event, detail): Promise<void> {
        if (event.phase === 'completed') auditDetails.push(detail);
      },
    });
    const response = await new ToolRegistry(services, actor, {
      diagnostic: (event: unknown): void => { diagnostics.push(event); },
      activityTracker,
    }).invoke('search_text', { workspaceId: 'workspace-1', query: 'needle' });
    expect(response).toMatchObject({ isError: true, structuredContent: { error: { code: 'INTERNAL_ERROR', message: 'Operation failed' } } });
    expect(response.content[0]?.text).not.toContain('secret-token');
    expect(JSON.stringify(diagnostics)).not.toContain('secret-token');
    expect(diagnostics).toHaveLength(1);
    expect(auditDetails).toHaveLength(1);
    expect(JSON.stringify(auditDetails)).not.toContain('secret-token');
    expect(JSON.stringify(auditDetails)).toContain('[REDACTED]');
    expect(JSON.stringify(auditDetails)).toContain('name=Error');
  });

  it('records activity sink events for successful tool calls', async () => {
    const events: Array<{ phase: string; toolName: string; resultCode: string }> = [];
    const services: McpApplicationServices = { file: {
      async readFile() { return ok({ path: 'src\\file.ts', content: 'hello', truncated: false }); },
      async readFiles() { return ok({ files: [] }); },
      async writeFile() { return ok({ path: 'x' }); },
      async applyPatch() { return ok({ paths: [] }); },
      async moveFile() { return ok({ from: 'a', to: 'b' }); },
      async copyFile() { return ok({ sourcePath: 'a', destinationPath: 'b' }); },
      async deleteFile() { return ok({ path: 'x' }); },
    } };
    const response = await new ToolRegistry(services, actor, { activity: { async record(event: ActivitySinkEvent): Promise<void> { events.push({ phase: event.phase, toolName: event.toolName, resultCode: event.resultCode }); } } }).invoke('read_file', { workspaceId: 'workspace-1', path: 'src\\file.ts' });
    expect(response.isError).not.toBe(true);
    expect(events).toEqual([
      { phase: 'started', toolName: 'read_file', resultCode: 'STARTED' },
      { phase: 'completed', toolName: 'read_file', resultCode: 'SUCCESS' },
    ]);
  });

  it('attributes shell cwd and task follow-ups to the matching registered workspace for activity logs', async () => {
    const events: ActivitySinkEvent[] = [];
    let taskSequence = 0;
    const registry = new ToolRegistry({
      workspaceInfo: {
        async info(): Promise<ReturnType<typeof err>> { return err(appError('WORKSPACE_NOT_FOUND', 'not used')); },
        async list(): Promise<ReturnType<typeof ok>> { return ok([
          { id: 'machine-root', displayName: 'E', rootPath: 'E:\\', realRootPath: 'E:\\' },
          { id: 'workspace-project', displayName: 'lnwjud', rootPath: 'E:\\lnwjud', realRootPath: 'E:\\lnwjud' },
        ]); },
      },
      capabilities: { async execute(tool, input): Promise<ReturnType<typeof ok>> {
        expect(tool).toBe('shell');
        const request = input as { operation?: string; task_id?: string };
        if (request.operation === 'run') { taskSequence += 1; return ok({ task_id: `task-${taskSequence}`, state: 'running' }); }
        return ok({ task_id: request.task_id, state: 'completed', exit_code: 0 });
      } },
    }, actor, {
      activity: { async record(event: ActivitySinkEvent): Promise<void> { events.push(event); } },
      hostMutationApprovalProvider: approveMutation,
    });
    await registry.invoke('shell', { operation: 'run', executable: 'node', arguments: ['--version'], cwd: 'E:\\lnwjud\\packages\\mcp-server', userConfirmed: true });
    await registry.invoke('shell', { operation: 'wait', task_id: 'task-1' });
    await registry.invoke('shell', { operation: 'run', executable: 'node', arguments: ['--version'], cwd: 'C:\\outside', userConfirmed: true });
    expect(events[0]?.targetSummary).toBe('node --version');
    expect(events[2]?.targetSummary).toBe('node --version');
    expect(events.slice(0, 4).map((event) => ({ phase: event.phase, workspaceId: event.workspaceId }))).toEqual([
      { phase: 'started', workspaceId: 'workspace-project' },
      { phase: 'completed', workspaceId: 'workspace-project' },
      { phase: 'started', workspaceId: 'workspace-project' },
      { phase: 'completed', workspaceId: 'workspace-project' },
    ]);
    expect(events.slice(4).every((event) => event.workspaceId === undefined)).toBe(true);
  });

  it('executes tool_batch children through the registry and records each child activity', async () => {
    const events: Array<{ phase: string; toolName: string; resultCode: string }> = [];
    const registry = new ToolRegistry({ file: { async readFile(input): Promise<ReturnType<typeof ok>> { return ok({ path: input.path, content: `content:${input.path}`, truncated: false }); } } }, actor, {
      activity: { async record(event: ActivitySinkEvent): Promise<void> { events.push({ phase: event.phase, toolName: event.toolName, resultCode: event.resultCode }); } },
    });
    const response = await registry.invoke('tool_batch', { parallel: true, calls: [
      { id: 'read-a', tool: 'read_file', arguments: { workspaceId: 'workspace-1', path: 'a.txt' } },
      { id: 'read-b', tool: 'read_file', arguments: { workspaceId: 'workspace-1', path: 'b.txt' } },
    ] });
    expect(response.isError).not.toBe(true);
    expect(response.structuredContent).toMatchObject({ summary: { total: 2, succeeded: 2, failed: 0 } });
    expect(events.filter((event) => event.phase === 'started').map((event) => event.toolName)).toEqual(['tool_batch', 'read_file', 'read_file']);
    expect(events.filter((event) => event.phase === 'completed').map((event) => event.toolName).sort()).toEqual(['read_file', 'read_file', 'tool_batch']);
  });

  it('blocks a user-disabled tool_batch child before the child backend executes', async () => {
    let reads = 0;
    const snapshot = { version: 1 as const, generation: 1, overrides: { read_file: 'disabled' as const } };
    const registry = new ToolRegistry({
      file: { async readFile(): Promise<ReturnType<typeof ok>> { reads += 1; return ok({ path: 'file.txt', content: 'unexpected', truncated: false }); } },
    } as unknown as McpApplicationServices, actor, {
      toolAvailabilitySnapshotProvider: (): ReturnType<NonNullable<ToolRegistryOptions['toolAvailabilitySnapshotProvider']>> => snapshot,
    });
    const response = await registry.invoke('tool_batch', { calls: [
      { id: 'disabled-read', tool: 'read_file', arguments: { workspaceId: 'workspace-1', path: 'file.txt' } },
    ] });
    expect(response.isError).toBe(true);
    expect(response.structuredContent).toMatchObject({ summary: { total: 1, succeeded: 0, failed: 1 }, results: [
      { id: 'disabled-read', status: 'failed' },
    ] });
    expect(reads).toBe(0);
  });

  it('keeps successful batch siblings when one child returns an MCP error', async () => {
    const registry = new ToolRegistry({ file: { async readFile(input): Promise<ReturnType<typeof ok>> { return ok({ path: input.path, content: 'ok', truncated: false }); } } }, actor);
    const response = await registry.invoke('tool_batch', { parallel: true, calls: [
      { id: 'good-a', tool: 'read_file', arguments: { workspaceId: 'workspace-1', path: 'a.txt' } },
      { id: 'bad', tool: 'does_not_exist', arguments: {} },
      { id: 'good-b', tool: 'read_file', arguments: { workspaceId: 'workspace-1', path: 'b.txt' } },
    ] });
    expect(response.isError).not.toBe(true);
    expect(response.structuredContent).toMatchObject({ summary: { total: 3, succeeded: 2, failed: 1 }, results: [
      { id: 'good-a', status: 'succeeded' },
      { id: 'bad', status: 'failed', error: { code: 'INVALID_INPUT' } },
      { id: 'good-b', status: 'succeeded' },
    ] });
  });

  it('requires explicit confirmation before recoverable Git mutations reach the backend', async () => {
    let executed = 0;
    const registry = new ToolRegistry({ git: { async run(): Promise<ReturnType<typeof ok>> { executed += 1; return ok({ exitCode: 0, stdout: '', stderr: '' }); } } }, actor, {
      profileProvider: (): PermissionProfile => permissionProfiles.balanced,
      hostMutationApprovalProvider: approveMutation,
    });
    const blocked = await registry.invoke('git', { workspaceId: 'workspace-1', args: ['add', '--', 'src/file.ts'] });
    expect(blocked).toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    expect(executed).toBe(0);
    const allowed = await registry.invoke('git', { workspaceId: 'workspace-1', args: ['add', '--', 'src/file.ts'], userConfirmed: true });
    expect(allowed.isError).not.toBe(true);
    expect(executed).toBe(1);
  });

  it('allows only scoped delete_file to bypass chat confirmation when the AI delete policy is enabled', async () => {
    let deletes = 0;
    const registry = new ToolRegistry({
      file: { async deleteFile(): Promise<ReturnType<typeof ok>> { deletes += 1; return ok(undefined); } } as McpApplicationServices['file'],
      capabilities: { async execute(): Promise<ReturnType<typeof ok>> { return ok({ ok: true }); } },
    }, actor, {
      allowAiDeleteProvider: (): boolean => true,
      activeWorkspaceScopeProvider: async (): Promise<WorkspaceScope | null> => ({ workspaceId: 'workspace-1', rootPath: path.resolve(tmpdir(), 'lnwjud-policy-fixture') }),
    });
    const deleted = await registry.invoke('delete_file', { workspaceId: 'workspace-1', path: 'tmp.txt' });
    expect(deleted.isError).not.toBe(true);
    expect(deletes).toBe(1);
    await expect(registry.invoke('shell', { operation: 'run', executable: 'rm', arguments: ['tmp.txt'] })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
  });

  it('auto-approves enabled exact scoped destructive command families but keeps broad or escaped forms interactive', async () => {
    const capabilityInputs: unknown[] = [];
    const capabilityAuthorizations: unknown[] = [];
    let gitRuns = 0;
    const registry = new ToolRegistry({
      capabilities: { async execute(_tool, input, _signal, authorization): Promise<ReturnType<typeof ok>> { capabilityInputs.push(input); capabilityAuthorizations.push(authorization); return ok({ ok: true }); } },
      git: { async run(): Promise<ReturnType<typeof ok>> { gitRuns += 1; return ok({ exitCode: 0, stdout: '', stderr: '' }); } } as McpApplicationServices['git'],
    }, actor, {
      destructivePolicyProvider: (): DestructiveAutoApprovalPolicy => ({ ...DEFAULT_DESTRUCTIVE_AUTO_APPROVAL_POLICY, approvals: { ...DEFAULT_DESTRUCTIVE_AUTO_APPROVAL_POLICY.approvals, git_rm: true, shell_rm_unlink: true } }),
      activeWorkspaceScopeProvider: async (): Promise<WorkspaceScope | null> => ({ workspaceId: 'workspace-1', rootPath: path.resolve(tmpdir(), 'lnwjud-policy-fixture') }),
    });

    await expect(registry.invoke('git', { workspaceId: 'workspace-1', args: ['rm', '--', 'src/old.ts'] })).resolves.not.toMatchObject({ isError: true });
    await expect(registry.invoke('shell', { workspaceId: 'workspace-1', operation: 'run', executable: 'rm', arguments: ['src/old.tmp'] })).resolves.not.toMatchObject({ isError: true });
    expect(gitRuns).toBe(1);
    expect(capabilityInputs).toHaveLength(1);
    expect(capabilityInputs[0]).not.toMatchObject({ userConfirmed: true });
    expect(capabilityAuthorizations[0]).toMatchObject({ applicationApproved: true, source: 'scoped_policy' });

    await expect(registry.invoke('shell', { workspaceId: 'workspace-1', operation: 'run', executable: 'rm', arguments: [path.join('..', 'outside.tmp')] })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    await expect(registry.invoke('shell', { workspaceId: 'workspace-1', operation: 'run', executable: 'rm', arguments: ['-rf', 'src'] })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    await expect(registry.invoke('git', { workspaceId: 'workspace-1', args: ['clean', '-fd'] })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    expect(gitRuns).toBe(1);
    expect(capabilityInputs).toHaveLength(1);
  });

  it('binds mutation authority to the host active workspace instead of request workspaceId', async () => {
    const rootPath = path.resolve(tmpdir(), 'lnwjud-policy-fixture');
    let deletes = 0;
    let projectStarts = 0;
    const registry = new ToolRegistry({
      file: { async deleteFile(): Promise<ReturnType<typeof ok>> { deletes += 1; return ok(undefined); } } as McpApplicationServices['file'],
      process: { async startProjectCommand(): Promise<ReturnType<typeof ok>> { projectStarts += 1; return ok({ processId: 'process-1', executable: 'pnpm', args: ['test'], cwd: rootPath, state: 'running', startedAt: new Date(0).toISOString() }); } } as McpApplicationServices['process'],
    }, actor, {
      destructivePolicyProvider: (): DestructiveAutoApprovalPolicy => ({ ...DEFAULT_DESTRUCTIVE_AUTO_APPROVAL_POLICY, approvals: { ...DEFAULT_DESTRUCTIVE_AUTO_APPROVAL_POLICY.approvals, delete_file: true } }),
      activeWorkspaceScopeProvider: async (): Promise<WorkspaceScope | null> => ({ workspaceId: 'workspace-a', rootPath }),
    });
    const deletedA = await registry.invoke('delete_file', { workspaceId: 'workspace-a', path: 'tmp-a.txt' });
    expect(deletedA.isError).not.toBe(true);
    expect(deletes).toBe(1);
    await expect(registry.invoke('delete_file', { workspaceId: 'workspace-b', path: 'tmp-b.txt', userConfirmed: true })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_DENIED' } } });
    await expect(registry.invoke('delete_file', { path: 'no-workspace.txt' })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_DENIED' } } });
    await expect(registry.invoke('project_test', { workspaceId: 'workspace-b', userConfirmed: true })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_DENIED' } } });
    expect(deletes).toBe(1);
    expect(projectStarts).toBe(0);
  });

  it.each(['shell', 'wsl_exec', 'task_create', 'process_start'])('rejects an explicit %s workspace conflict before creating an inaccessible owned handle', async (toolName) => {
    const rootA = path.join(tmpdir(), 'lnwjud-explicit-owner-a');
    const rootB = path.join(tmpdir(), 'lnwjud-explicit-owner-b');
    const calls: Array<{ tool: string; input: unknown }> = [];
    const registry = new ToolRegistry({
      capabilities: {
        async execute(tool, input): Promise<ReturnType<typeof ok<{ task_id: string; state: string }>>> {
          calls.push({ tool, input });
          return ok({ task_id: 'owned-task', state: 'running' });
        },
      },
    }, actor, {
      activeWorkspaceScopesProvider: async (): Promise<Array<{ workspaceId: string; rootPath: string }>> => [
        { workspaceId: 'workspace-a', rootPath: rootA },
        { workspaceId: 'workspace-b', rootPath: rootB },
      ],
      hostMutationApprovalProvider: approveMutation,
      authorizationModeProvider: (): 'full_bypass' => 'full_bypass',
    });

    const response = await registry.invoke(toolName, {
      workspaceId: 'workspace-a', executable: 'node.exe', cwd: rootB,
      ...(toolName === 'process_start'
        ? { args: ['--version'] }
        : { ...(toolName === 'task_create' ? {} : { operation: 'run' }), arguments: ['--version'] }),
    });
    expect(response).toMatchObject({
      isError: true,
      structuredContent: { error: { code: 'INVALID_INPUT' } },
    });
    expect(calls).toEqual([]);
  });

  it('routes default and explicit shell cwd to the registered linked checkout across authorization modes', async () => {
    const root = path.join(tmpdir(), 'lnwjud-worktree-routing');
    const linked = path.join(root, '.worktrees', 'candidate');
    const fallback = path.join(tmpdir(), 'lnwjud-default-checkout');
    const calls = vi.fn<NonNullable<McpApplicationServices['capabilities']>['execute']>(async () => ok({ task_id: 'task', state: 'running' }));
    let active = false;
    let bypass = false;
    const registry = new ToolRegistry({
      capabilities: { execute: calls },
      workspaceInfo: { info: async () => ok({ id: 'candidate', realRootPath: linked }) } as never,
    }, actor, {
      profileProvider: (): PermissionProfile => permissionProfiles.full,
      authorizationModeProvider: (): 'full_bypass' | 'standard' => bypass ? 'full_bypass' : 'standard',
      activeWorkspaceScopesProvider: async (): Promise<WorkspaceScope[]> => [
        { workspaceId: 'default', rootPath: fallback }, { workspaceId: 'parent', rootPath: root },
        ...(active ? [{ workspaceId: 'candidate', rootPath: linked }] : []),
      ],
    });
    const command = { workspaceId: 'candidate', operation: 'run', executable: 'git', arguments: ['rev-parse', 'HEAD'] };
    await expect(registry.invoke('shell', command)).resolves.toMatchObject({
      isError: true, structuredContent: { error: { message: expect.stringContaining('Activate this workspace') } },
    });
    await registry.invoke('shell', { ...command, dry_run: true });
    expect(calls.mock.lastCall?.[1]).toMatchObject({ cwd: linked });
    bypass = true;
    for (const args of [command, { ...command, cwd: linked }]) {
      await expect(registry.invoke('shell', args)).resolves.not.toMatchObject({ isError: true });
      expect(calls.mock.lastCall?.[1]).toMatchObject({ workspaceId: 'candidate', cwd: linked });
    }
    active = true;
    bypass = false;
    await expect(registry.invoke('shell', command)).resolves.not.toMatchObject({ isError: true });
    expect(calls.mock.lastCall?.[1]).toMatchObject({ workspaceId: 'candidate', cwd: linked });
    await expect(registry.invoke('shell', { ...command, cwd: fallback })).resolves.toMatchObject({
      isError: true, structuredContent: { error: { code: 'INVALID_INPUT' } },
    });
  });

  it('routes absolute file, database, and command targets to any matching member of the active workspace set', async () => {
    const rawRootA = await mkdtemp(path.join(tmpdir(), 'lnwjud-active-a-'));
    const rawRootB = await mkdtemp(path.join(tmpdir(), 'lnwjud-active-b-'));
    const rootA = await realpath(rawRootA);
    const rootB = await realpath(rawRootB);
    try {
      const databasePath = path.join(rootB, 'state.sqlite');
      const database = new DatabaseSync(databasePath);
      database.exec("CREATE TABLE probe (value TEXT NOT NULL); INSERT INTO probe (value) VALUES ('ok');");
      database.close();

      const fileWrites: Array<{ workspaceId: string | undefined; path: string }> = [];
      const capabilityCalls: Array<{ tool: string; input: Record<string, unknown> }> = [];
      const services = {
        workspaceInfo: {
          info: async (_actor: unknown, workspaceId: string) => {
            if (workspaceId === 'workspace-a') return ok({ id: workspaceId, realRootPath: rootA, rootPath: rootA });
            if (workspaceId === 'workspace-b') return ok({ id: workspaceId, realRootPath: rootB, rootPath: rootB });
            return err(appError('WORKSPACE_NOT_FOUND', 'missing workspace'));
          },
        },
        file: {
          async writeFile(_actor: unknown, workspaceId: string | undefined, request: { path: string }): Promise<ReturnType<typeof ok>> {
            fileWrites.push({ workspaceId, path: request.path });
            return ok({ path: request.path, bytesWritten: 1 });
          },
        } as McpApplicationServices['file'],
        capabilities: {
          async execute(tool: string, input: unknown): Promise<ReturnType<typeof ok>> {
            capabilityCalls.push({ tool, input: input as Record<string, unknown> });
            return ok({ accepted: true });
          },
        },
      } as unknown as McpApplicationServices;
      const registry = new ToolRegistry(services, actor, {
        activeWorkspaceScopesProvider: async (): Promise<readonly WorkspaceScope[]> => [
          { workspaceId: 'workspace-a', rootPath: rootA },
          { workspaceId: 'workspace-b', rootPath: rootB },
        ],
        hostMutationApprovalProvider: approveMutation,
      });

      const absoluteFile = path.join(rootB, 'note.txt');
      const write = await registry.invoke('write_file', { workspaceId: 'workspace-a', path: absoluteFile, content: 'x' });
      expect(write.isError).not.toBe(true);
      expect(fileWrites).toEqual([{ workspaceId: 'workspace-b', path: absoluteFile }]);

      const queried = await registry.invoke('db_query', {
        workspaceId: 'workspace-a',
        target: databasePath,
        sql: 'SELECT value FROM probe',
      });
      expect(queried).toMatchObject({ structuredContent: { result: [{ value: 'ok' }] } });

      const command = await registry.invoke('shell', {
        operation: 'run',
        executable: 'node.exe',
        arguments: ['--version'],
        cwd: rootB,
      });
      expect(command.isError).not.toBe(true);
      expect(capabilityCalls.at(-1)).toMatchObject({
        tool: 'shell',
        input: {
          workspaceId: 'workspace-b',
          cwd: rootB,
          metadata: { 'lnwjud.activeWorkspaceRoot.v1': rootB },
        },
      });
      const matching = await registry.invoke('shell', {
        workspaceId: 'workspace-b', operation: 'run',
        executable: 'node.exe', arguments: ['--version'], cwd: rootB,
      });
      expect(matching.isError).not.toBe(true);
    } finally {
      await Promise.all([rm(rootA, { recursive: true, force: true }), rm(rootB, { recursive: true, force: true })]);
    }
  });

  it('allows explicitly absolute Shell and WSL working directories outside the host active workspace root after approval', async () => {
    const capabilityCalls: unknown[] = [];
    const registry = new ToolRegistry({ capabilities: { async execute(tool, input): Promise<ReturnType<typeof ok>> { capabilityCalls.push({ tool, input }); return ok({ accepted: true }); } } }, actor, {
      activeWorkspaceScopeProvider: async (): Promise<WorkspaceScope | null> => ({ workspaceId: 'workspace-a', rootPath: 'E:\\project-a' }),
      hostMutationApprovalProvider: approveMutation,
    });
    await expect(registry.invoke('shell', { workspaceId: 'workspace-a', operation: 'run', executable: 'node.exe', arguments: ['script.js'], cwd: 'E:\\project-b', userConfirmed: true })).resolves.not.toMatchObject({ isError: true });
    await expect(registry.invoke('wsl_exec', { workspaceId: 'workspace-a', operation: 'run', executable: 'node', arguments: ['script.js'], cwd: 'E:\\project-b', userConfirmed: true })).resolves.not.toMatchObject({ isError: true });
    expect(capabilityCalls).toHaveLength(2);
    expect(capabilityCalls[0]).toMatchObject({ tool: 'shell', input: { cwd: 'E:\\project-b' } });
    expect(capabilityCalls[1]).toMatchObject({ tool: 'wsl_exec', input: { cwd: 'E:\\project-b' } });
    expect((capabilityCalls[0] as { input: { metadata?: Record<string, unknown> } }).input.metadata).not.toHaveProperty('lnwjud.activeWorkspaceRoot.v1');
    expect((capabilityCalls[1] as { input: { metadata?: Record<string, unknown> } }).input.metadata).not.toHaveProperty('lnwjud.activeWorkspaceRoot.v1');
  });

  it('anchors missing and relative Shell or WSL cwd values to the host active workspace root', async () => {
    const capabilityCalls: Array<{ tool: string; input: Record<string, unknown> }> = [];
    const registry = new ToolRegistry({ capabilities: { async execute(tool, input): Promise<ReturnType<typeof ok>> { capabilityCalls.push({ tool, input: input as Record<string, unknown> }); return ok({ accepted: true }); } } }, actor, {
      activeWorkspaceScopeProvider: async (): Promise<WorkspaceScope | null> => ({ workspaceId: 'workspace-a', rootPath: 'E:\\project-a' }),
      hostMutationApprovalProvider: approveMutation,
    });
    await registry.invoke('shell', { workspaceId: 'workspace-a', operation: 'run', executable: 'node.exe', arguments: ['script.js'], cwd: 'src', userConfirmed: true });
    await registry.invoke('wsl_exec', { workspaceId: 'workspace-a', operation: 'run', executable: 'node', arguments: ['script.js'], userConfirmed: true });
    expect(capabilityCalls).toHaveLength(2);
    expect(capabilityCalls[0]).toMatchObject({ tool: 'shell', input: { cwd: 'E:\\project-a\\src', metadata: { 'lnwjud.activeWorkspaceRoot.v1': 'E:\\project-a' } } });
    expect(capabilityCalls[1]).toMatchObject({ tool: 'wsl_exec', input: { cwd: 'E:\\project-a', metadata: { 'lnwjud.activeWorkspaceRoot.v1': 'E:\\project-a' } } });
  });

  it('lets a host-native exact-action approval veto risky execution while scoped recoverable auto-delete stays non-interactive', async () => {
    const rootPath = path.resolve(tmpdir(), 'lnwjud-policy-fixture');
    let hostApproved = false;
    let capabilityExecutions = 0;
    let deletes = 0;
    const approvalRequests: unknown[] = [];
    const registry = new ToolRegistry({
      capabilities: { async execute(): Promise<ReturnType<typeof ok>> { capabilityExecutions += 1; return ok({ accepted: true }); } },
      file: { async deleteFile(): Promise<ReturnType<typeof ok>> { deletes += 1; return ok({ path: 'tmp.txt', recoverable: true, recoveryId: 'recovery-1' }); } } as McpApplicationServices['file'],
    }, actor, {
      destructivePolicyProvider: (): DestructiveAutoApprovalPolicy => ({ ...DEFAULT_DESTRUCTIVE_AUTO_APPROVAL_POLICY, approvals: { ...DEFAULT_DESTRUCTIVE_AUTO_APPROVAL_POLICY.approvals, delete_file: true } }),
      activeWorkspaceScopeProvider: async (): Promise<WorkspaceScope | null> => ({ workspaceId: 'workspace-a', rootPath }),
      profileProvider: (): PermissionProfile => permissionProfiles.balanced,
      hostMutationApprovalProvider: async (request: unknown): Promise<boolean> => { approvalRequests.push(request); return hostApproved; },
    } as ToolRegistryOptions & { readonly hostMutationApprovalProvider: (request: unknown) => Promise<boolean> });
    const denied = await registry.invoke('shell', { workspaceId: 'workspace-a', operation: 'run', executable: 'node.exe', arguments: ['--eval', 'require("fs").rmSync("x")'], cwd: 'tools', userConfirmed: true });
    expect(denied).toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_DENIED' } } });
    expect(capabilityExecutions).toBe(0);
    expect(approvalRequests).toHaveLength(1);
    expect(approvalRequests[0]).toMatchObject({ toolName: 'shell', mutationKind: 'opaque_mutation', workspaceId: 'workspace-a', workspaceRoot: rootPath });
    expect((approvalRequests[0] as { summary?: string }).summary).toContain('executable = node.exe');
    hostApproved = true;
    const approved = await registry.invoke('shell', { workspaceId: 'workspace-a', operation: 'run', executable: 'node.exe', arguments: ['--eval', 'require("fs").rmSync("x")'], cwd: 'tools', userConfirmed: true });
    expect(approved.isError).not.toBe(true);
    expect(capabilityExecutions).toBe(1);
    expect(approvalRequests).toHaveLength(2);
    const autoDeleted = await registry.invoke('delete_file', { workspaceId: 'workspace-a', path: 'tmp.txt' });
    expect(autoDeleted.isError).not.toBe(true);
    expect(deletes).toBe(1);
    expect(approvalRequests).toHaveLength(2);
  });

  it('backs up and normalizes mutating Office targets inside the host active workspace', async () => {
    const preparedInputs: unknown[] = [];
    const capabilityInputs: unknown[] = [];
    const registry = new ToolRegistry({
      file: { async prepareExternalFileMutation(_actor, workspaceId, request): Promise<ReturnType<typeof ok>> {
        preparedInputs.push({ workspaceId, request });
        return ok({ sourcePaths: [], targetPath: 'E:\\project-a\\report.docx', targetRelativePath: 'report.docx', replacementBackup: { recoveryId: 'backup-1', recoveryPath: 'E:\\recovery\\backup-1\\payload' } });
      } } as McpApplicationServices['file'],
      capabilities: { async execute(tool, input): Promise<ReturnType<typeof ok>> { capabilityInputs.push({ tool, input }); return ok({ replaced: true }); } },
    }, actor, {
      activeWorkspaceScopeProvider: async (): Promise<WorkspaceScope | null> => ({ workspaceId: 'workspace-a', rootPath: 'E:\\project-a' }),
      profileProvider: (): PermissionProfile => permissionProfiles.balanced,
      hostMutationApprovalProvider: approveMutation,
    });
    await expect(registry.invoke('office', { workspaceId: 'workspace-a', app: 'word', action: 'replace', file_path: 'report.docx', find: 'old', replace_with: 'new' })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    await expect(registry.invoke('office', { workspaceId: 'workspace-b', app: 'word', action: 'replace', file_path: 'report.docx', find: 'old', replace_with: 'new', userConfirmed: true })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_DENIED' } } });
    const replaced = await registry.invoke('office', { workspaceId: 'workspace-a', app: 'word', action: 'replace', file_path: 'report.docx', find: 'old', replace_with: 'new', userConfirmed: true });
    expect(replaced).toMatchObject({ structuredContent: { replaced: true, replacementBackup: { recoveryId: 'backup-1', recoveryPath: 'E:\\recovery\\backup-1\\payload' } } });
    expect(preparedInputs).toEqual([{ workspaceId: 'workspace-a', request: { sourcePaths: [], targetPath: 'report.docx', userConfirmed: true } }]);
    expect(capabilityInputs).toEqual([{ tool: 'office', input: expect.objectContaining({ workspaceId: 'workspace-a', file_path: 'E:\\project-a\\report.docx', userConfirmed: true }) }]);
  });

  it.each([
    ['audio', { action: 'record', output_path: 'capture.wav' }, 'E:\\project-a\\capture.wav'],
    ['screen_record', { action: 'start', output_path: 'capture.mp4' }, 'E:\\project-a\\capture.mp4'],
  ] as const)('backs up and scopes %s output replacement to the host active workspace', async (tool, request, normalizedTarget) => {
    const preparedInputs: unknown[] = [];
    const capabilityInputs: unknown[] = [];
    const registry = new ToolRegistry({
      file: { async prepareExternalFileMutation(_actor, workspaceId, mutation): Promise<ReturnType<typeof ok>> {
        preparedInputs.push({ workspaceId, mutation });
        return ok({ sourcePaths: [], targetPath: normalizedTarget, targetRelativePath: path.win32.basename(normalizedTarget), replacementBackup: { recoveryId: 'media-backup-1', recoveryPath: 'E:\\recovery\\media-backup-1\\payload' } });
      } } as McpApplicationServices['file'],
      capabilities: { async execute(capability, input): Promise<ReturnType<typeof ok>> { capabilityInputs.push({ capability, input }); return ok({ started: true }); } },
    }, actor, {
      activeWorkspaceScopeProvider: async (): Promise<WorkspaceScope | null> => ({ workspaceId: 'workspace-a', rootPath: 'E:\\project-a' }),
      hostMutationApprovalProvider: approveMutation,
    });
    await expect(registry.invoke(tool, { ...request, userConfirmed: true })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'INVALID_INPUT' } } });
    await expect(registry.invoke(tool, { ...request, workspaceId: 'workspace-b', userConfirmed: true })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_DENIED' } } });
    const response = await registry.invoke(tool, { ...request, workspaceId: 'workspace-a', userConfirmed: true });
    expect(response).toMatchObject({ structuredContent: { started: true, replacementBackup: { recoveryId: 'media-backup-1', recoveryPath: 'E:\\recovery\\media-backup-1\\payload' } } });
    expect(preparedInputs).toEqual([{ workspaceId: 'workspace-a', mutation: { sourcePaths: [], targetPath: request.output_path, userConfirmed: true } }]);
    expect(capabilityInputs).toEqual([{ capability: tool, input: expect.objectContaining({ workspaceId: 'workspace-a', output_path: normalizedTarget, userConfirmed: true }) }]);
  });

  it('blocks parser-bypass Git and interpreter invocations before any backend call', async () => {
    const calls: string[] = [];
    const registry = new ToolRegistry({
      git: { async run(): Promise<ReturnType<typeof ok>> { calls.push('git'); return ok({ exitCode: 0, stdout: '', stderr: '' }); } } as McpApplicationServices['git'],
      capabilities: { async execute(tool): Promise<ReturnType<typeof ok>> { calls.push(tool); return ok({ ok: true }); } },
    }, actor);
    await expect(registry.invoke('git', { workspaceId: 'workspace-1', args: ['-C', 'E:\\outside', 'clean', '-fd'] })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_DENIED' } } });
    await expect(registry.invoke('git', { workspaceId: 'workspace-1', args: ['-c', 'alias.wipe=!rm -rf .', 'wipe'] })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_DENIED' } } });
    await expect(registry.invoke('git', { workspaceId: 'workspace-1', args: ['clean', '-fd'], userConfirmed: true })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_DENIED' } } });
    await expect(registry.invoke('shell', { operation: 'run', executable: 'pwsh.exe', arguments: ['-EncodedCommand', 'VwByAGkAdABlAC0ATwB1AHQAcAB1AHQA'] })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    await expect(registry.invoke('shell', { workspaceId: 'workspace-1', operation: 'run', executable: 'rm', arguments: ['victim.txt'], userConfirmed: true })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_DENIED' } } });
    await expect(registry.invoke('wsl_exec', { workspaceId: 'workspace-1', operation: 'run', executable: 'cp', arguments: ['a', 'b'] })).resolves.not.toMatchObject({ isError: true });
    await expect(registry.invoke('shell', { operation: 'run', executable: 'node.exe', arguments: ['cleanup.js'] })).resolves.not.toMatchObject({ isError: true });
    expect(calls).toEqual(['wsl_exec', 'shell']);
  });

  it('allows Full profile ordinary mutations without forging caller confirmation while always-confirm families still prompt', async () => {
    const calls: string[] = [];
    const fileCalls: Array<{ readonly tool: string; readonly input: unknown; readonly authorization: unknown }> = [];
    const registry = new ToolRegistry({
      file: {
        async writeFile(_actor, _workspaceId, input, _signal, authorization): Promise<ReturnType<typeof ok>> { fileCalls.push({ tool: 'write_file', input, authorization }); return ok({ path: 'a.txt', bytesWritten: 1 }); },
        async applyPatch(_actor, _workspaceId, input, _signal, authorization): Promise<ReturnType<typeof ok>> { fileCalls.push({ tool: 'apply_patch', input, authorization }); return ok({ paths: ['a.txt'] }); },
        async deleteFile(): Promise<ReturnType<typeof ok>> { calls.push('delete_file'); return ok({ path: 'a.txt', recoverable: true }); },
      } as McpApplicationServices['file'],
      git: { async run(): Promise<ReturnType<typeof ok>> { calls.push('git'); return ok({ exitCode: 0, stdout: '', stderr: '' }); } } as McpApplicationServices['git'],
      process: { async start(): Promise<ReturnType<typeof ok>> { calls.push('process_start'); return ok({ processId: 'p1' }); } } as McpApplicationServices['process'],
      capabilities: { async execute(tool): Promise<ReturnType<typeof ok>> { calls.push(tool); return ok({ ok: true }); } },
    }, actor);

    await expect(registry.invoke('write_file', { workspaceId: 'workspace-1', path: 'a.txt', content: 'x' })).resolves.not.toMatchObject({ isError: true });
    await expect(registry.invoke('apply_patch', { workspaceId: 'workspace-1', files: [{ path: 'a.txt', content: 'y' }] })).resolves.not.toMatchObject({ isError: true });
    await expect(registry.invoke('git', { workspaceId: 'workspace-1', args: ['add', '--', 'a.txt'] })).resolves.not.toMatchObject({ isError: true });
    await expect(registry.invoke('process_start', { workspaceId: 'workspace-1', executable: 'powershell.exe', args: ['-Command', 'Get-Item .'] })).resolves.not.toMatchObject({ isError: true });
    await expect(registry.invoke('shell', { workspaceId: 'workspace-1', operation: 'run', executable: 'node.exe', arguments: ['-e', 'console.log(1)'] })).resolves.not.toMatchObject({ isError: true });
    await expect(registry.invoke('delete_file', { workspaceId: 'workspace-1', path: 'a.txt' })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    await expect(registry.invoke('mcp_call', { server: 'child', tool: 'delete_file', arguments: { path: 'a.txt' } })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    await expect(registry.invoke('web_fetch', { url: 'https://example.com/item/1', method: 'POST' })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    await expect(registry.invoke('scheduler', { action: 'run', task_name: 'Task' })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    expect(fileCalls).toEqual([
      { tool: 'write_file', input: expect.not.objectContaining({ userConfirmed: true }), authorization: expect.objectContaining({ mode: 'standard', applicationApproved: true, source: 'profile' }) },
      { tool: 'apply_patch', input: expect.not.objectContaining({ userConfirmed: true }), authorization: expect.objectContaining({ mode: 'standard', applicationApproved: true, source: 'profile' }) },
    ]);
    expect(calls).toEqual(['git', 'process_start', 'shell']);
  });

  it('registers fenced MCP requests and aborts them when their goal is cancelled', async () => {
    const cancellation = new GoalRequestCancellationService({ waitMs: 100 });
    let started = false;
    let aborted = false;
    const services: McpApplicationServices = {
      goalRequestCancellation: cancellation,
      goals: { async validateGoalLease() { return ok({workspaceId:'workspace-1', leaseGeneration: 1}); } } as unknown as NonNullable<McpApplicationServices['goals']>,
      file: {
        async writeFile(_actor, _workspaceId, _request, signal) {
          started = true;
          return new Promise((resolve) => {
            signal?.addEventListener('abort', () => {
              aborted = true;
              resolve(ok({ path: 'src/file.ts', bytesWritten: 0 }));
            }, { once: true });
          });
        },
      },
    };
    const registry = new ToolRegistry(services, actor);
    const pending = registry.invoke('write_file', {
      workspaceId: 'workspace-1',
      path: 'src/file.ts',
      content: 'cancel me',
      goalLease: { goalId: 'goal-cancel', leaseToken: 'lease-token', leaseGeneration: 1 },
    });

    for (let attempt = 0; attempt < 20 && !started; attempt += 1) await Promise.resolve();
    expect(started).toBe(true);
    await expect(cancellation.cancelForGoal('goal-cancel', 1)).resolves.toMatchObject({
      goalId: 'goal-cancel', requested: 1, stopped: 1, remaining: 0, timedOut: false,
    });
    expect(aborted).toBe(true);
    await expect(pending).resolves.toMatchObject({ structuredContent: { path: 'src/file.ts' } });
  });

  it.each(['validated lease', 'mutation fence', 'validated read'])('admits a recovered goal after real lease reacquisition through %s', async (validation) => {
    const root = await mkdtemp(path.join(tmpdir(), 'lnwjud-mcp-recovered-goal-'));
    const database = new SqliteDatabase(path.join(root, 'state.sqlite'));
    try {
      const source = path.join(root, 'project');
      await mkdir(source);
      await writeFile(path.join(source, 'package.json'), '{"name":"recovery-fixture","scripts":{"test":"node test.js"}}');
      await writeFile(path.join(source, 'test.js'), 'console.log("pass");');
      const workspaces = new SqliteWorkspaceRepository(database);
      const now = new Date('2026-11-11T00:00:00Z');
      await workspaces.insert({ id: 'workspace', displayName: 'Fixture', rootPath: source, realRootPath: source, createdAt: now.toISOString() });
      const repository = new SqliteGoalRepository(database);
      const cancellation = new GoalRequestCancellationService({ waitMs: 1 });
      const preparation = new EngineeringPreparationService(workspaces, {
        globalSettingsProvider: (): EngineeringHarnessSettings => ({ ...DEFAULT_ENGINEERING_HARNESS_SETTINGS, enabled: true, allowNoGit: true, hostedCi: 'local_only' }),
      });
      const goals = new GoalContinuationService(workspaces, repository, {
        requestCancellation: cancellation,
        engineeringPreparation: preparation,
        now: (): Date => now,
        workerLiveness: { async observe(goalId): Promise<ScheduledContinuationWorkerLiveness> {
          const goal = await repository.getById(goalId);
          if (goal === null) throw new Error('Missing fixture goal');
          return { trustworthy: true, observedAt: now.toISOString(), leaseGeneration: goal.leaseGeneration, leaseActivitySeq: goal.leaseActivitySeq, liveFencedCallCount: 0, blockingTaskStates: [] };
        } },
      });
      const prepared = await preparation.prepare('workspace', 'Fix source behavior');
      if (!prepared.ok) throw new Error(prepared.error.message);
      const started = await goals.runGoal(actor, { workspaceId: 'workspace', goalKey: 'recovered', objective: 'Fix source behavior', plan: { steps: [] }, engineering: engineeringGoalMetadata(prepared.value.policy.policyDigest, prepared.value.workflow) });
      if (!started.ok || started.value.leaseToken === undefined) throw new Error('Goal fixture did not acquire a lease');
      const blocked = await goals.finishGoal(actor, { goalId: started.value.goalId, leaseToken: started.value.leaseToken, expectedRevision: started.value.revision, status: 'blocked', summary: 'Await trusted recovery', evidence: [] });
      if (!blocked.ok) throw new Error(blocked.error.message);
      const recovered = await goals.recoverBlockedGoal(actor, { goalId: started.value.goalId, expectedRevision: blocked.value.revision, reason: 'Resume authorized work', userConfirmed: true });
      if (!recovered.ok || recovered.value.leaseToken === undefined) throw new Error('Recovery failed');
      const released = await goals.checkpointGoal(actor, { goalId: recovered.value.goalId, leaseToken: recovered.value.leaseToken, expectedRevision: recovered.value.revision, currentPhase: 'handoff', summary: 'Release current lease', stepUpdates: [], nextAction: 'Reacquire', blockers: [], evidence: [], trackedTasks: [], releaseLease: true });
      if (!released.ok) throw new Error(released.error.message);
      const reacquired = await goals.runGoal(actor, { workspaceId: 'workspace', goalKey: 'recovered' });
      if (!reacquired.ok || reacquired.value.leaseToken === undefined) throw new Error('Reacquisition failed');
      expect(reacquired.value.leaseGeneration).toBeGreaterThan(recovered.value.leaseGeneration);
      const editFile = vi.fn(async () => ok({ path: 'file.ts', replacements: 1, bytesWritten: 1 }));
      const execute = vi.fn(async () => ok({ tasks: [] }));
      const registry = new ToolRegistry({
        goals,
        goalRequestCancellation: cancellation,
        file: { editFile } as never,
        capabilities: { execute } as never,
        ...(validation === 'mutation fence' ? { goalMutationFence: {
          async inspectWorkspaceFence(): Promise<Result<{ goalId: string; leaseGeneration: number }>> { return ok({ goalId: reacquired.value.goalId, leaseGeneration: reacquired.value.leaseGeneration }); },
          async begin(_actor, _workspaceId, _callId, proof): Promise<Result<{ goalId: string; leaseGeneration: number }>> {
            const validated = await goals.validateGoalLease(actor, { goalId: proof.goalId, leaseToken: proof.leaseToken });
            return validated.ok && validated.value.leaseGeneration === proof.leaseGeneration
              ? ok({ goalId: proof.goalId, leaseGeneration: proof.leaseGeneration })
              : err(appError('CONFLICT', 'Stale goal lease'));
          },
          async heartbeat(): Promise<void> {},
          async end(): Promise<void> {},
        } satisfies NonNullable<McpApplicationServices['goalMutationFence']> } : {}),
      }, actor, { profileProvider: (): typeof permissionProfiles.full => permissionProfiles.full, authorizationModeProvider: (): 'full_bypass' => 'full_bypass' });
      const input = { workspaceId: 'workspace', path: 'file.ts', oldText: 'a', newText: 'b', goalLease: { goalId: reacquired.value.goalId, leaseToken: reacquired.value.leaseToken, leaseGeneration: reacquired.value.leaseGeneration } };
      if (validation === 'validated read') {
        const read = { workspaceId: 'workspace', operation: 'list', goalLease: input.goalLease };
        await expect(registry.invoke('shell', read)).resolves.toMatchObject({ structuredContent: { tasks: [] } });
        expect(execute).toHaveBeenCalledTimes(1);
        await expect(registry.invoke('shell', { ...read, goalLease: { goalId: recovered.value.goalId, leaseToken: recovered.value.leaseToken, leaseGeneration: recovered.value.leaseGeneration } })).resolves.toMatchObject({ isError: true });
        expect(execute).toHaveBeenCalledTimes(1);
      }
      const stale = await registry.invoke('edit_file', { ...input, goalLease: { goalId: recovered.value.goalId, leaseToken: recovered.value.leaseToken, leaseGeneration: recovered.value.leaseGeneration } });
      expect(stale).toMatchObject({ isError: true });
      expect(editFile).not.toHaveBeenCalled();
      await expect(registry.invoke('edit_file', input)).resolves.toMatchObject({ structuredContent: { path: 'file.ts', replacements: 1, bytesWritten: 1 } });
      await cancellation.cancelForGoal(reacquired.value.goalId, recovered.value.leaseGeneration);
      await expect(registry.invoke('edit_file', input)).resolves.not.toMatchObject({ isError: true });
      expect(editFile).toHaveBeenCalledTimes(2);
      const cancelled = await goals.cancelGoal(actor, { goalId: reacquired.value.goalId, expectedRevision: reacquired.value.revision, summary: 'Stop authorized work', evidence: [] });
      expect(cancelled.ok).toBe(true);
      await expect(registry.invoke('edit_file', input)).resolves.toMatchObject({ isError: true });
      expect(editFile).toHaveBeenCalledTimes(2);
    } finally {
      database.close();
      await rm(root, { recursive: true, force: true });
    }
    // Real SQLite, workspace preparation and goal recovery share a loaded Windows
    // runner; keep bounded headroom over Vitest's 5s default without weakening any
    // assertion or verification boundary.
  }, 20_000);

  it('does not reopen request admission when cancellation races validated dispatch', async () => {
    const cancellation = new GoalRequestCancellationService({ waitMs: 1 });
    await cancellation.cancelForGoal('goal-race', 7);
    expect(cancellation.admitRecoveredGeneration('goal-race', 8)).toBe(true);
    const editFile = vi.fn(async () => ok({ path: 'file.ts', replacements: 1, bytesWritten: 1 }));
    const registry = new ToolRegistry({
      goalRequestCancellation: cancellation,
      goals: { async validateGoalLease(): Promise<ReturnType<typeof ok>> {
        await cancellation.cancelForGoal('goal-race', 9);
        return ok({ workspaceId: 'workspace', leaseGeneration: 9 });
      } } as never,
      file: { editFile } as never,
    }, actor, { profileProvider: (): typeof permissionProfiles.full => permissionProfiles.full, authorizationModeProvider: (): 'full_bypass' => 'full_bypass' });
    const input = { workspaceId: 'workspace', path: 'file.ts', oldText: 'a', newText: 'b', goalLease: { goalId: 'goal-race', leaseToken: 'current', leaseGeneration: 9 } };
    await expect(registry.invoke('edit_file', input)).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'CONFLICT' } } });
    await expect(registry.invoke('edit_file', input)).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'CONFLICT' } } });
    expect(editFile).not.toHaveBeenCalled();
  });

  it('propagates task_create goalLease identity and rejects a terminal goal before shell launch', async () => {
    let capabilityCalls = 0;
    const registry = new ToolRegistry({
      goals: {
        async getGoal() {
          return ok({ status: 'completed', workspaceId: 'workspace-1' });
        },
      },
      capabilities: {
        async execute() {
          capabilityCalls += 1;
          return ok({ started: true });
        },
      },
    } as unknown as McpApplicationServices, actor);

    const response = await registry.invoke('task_create', {
      workspaceId: 'workspace-1',
      executable: 'node.exe',
      goalLease: { goalId: 'terminal-goal', leaseToken: 'lease-token', leaseGeneration: 1 },
    });

    expect(response).toMatchObject({ isError: true, structuredContent: { error: { code: 'CONFLICT', recoverable: true } } });
    expect(capabilityCalls).toBe(0);
  });

  it('honors Custom ALLOW for ordinary replacement and opaque operations instead of silently converting it to ASK', async () => {
    const customAllow: PermissionProfile = {
      name: 'custom',
      defaults: { READ: 'ALLOW', WRITE: 'ALLOW', EXECUTE: 'ALLOW', DANGEROUS: 'ALLOW' },
      allowedProjectExecutables: permissionProfiles.custom.allowedProjectExecutables,
    };
    const hostApproval = vi.fn(async () => true);
    const applyPatch = vi.fn(async () => ok({ paths: ['a.txt'] }));
    const capabilityExecute = vi.fn(async () => ok({ shown: true }));
    const registry = new ToolRegistry({
      file: { applyPatch } as unknown as McpApplicationServices['file'],
      capabilities: { execute: capabilityExecute },
    }, actor, {
      profileProvider: (): PermissionProfile => customAllow,
      hostMutationApprovalProvider: hostApproval,
    });

    await expect(registry.invoke('apply_patch', { workspaceId: 'workspace-1', files: [{ path: 'a.txt', content: 'next' }] })).resolves.not.toMatchObject({ isError: true });
    await expect(registry.invoke('notification', { title: 'Done', message: 'Finished' })).resolves.not.toMatchObject({ isError: true });
    expect(applyPatch).toHaveBeenCalledTimes(1);
    expect(capabilityExecute).toHaveBeenCalledTimes(1);
    expect(hostApproval).not.toHaveBeenCalled();
  });

  it('allows non-destructive git commands without confirmation', async () => {
    let executed = 0;
    const registry = new ToolRegistry({ git: { async run(): Promise<ReturnType<typeof ok>> { executed += 1; return ok({ exitCode: 0, stdout: '', stderr: '' }); } } }, actor);
    const response = await registry.invoke('git', { workspaceId: 'workspace-1', args: ['status', '--short'] });
    expect(response.isError).not.toBe(true);
    expect(executed).toBe(1);
  });

  it('keeps direct external MCP and batched child results semantically identical with explicit host approval', async () => {
    const calls: string[] = [];
    const registry = new ToolRegistry({
      extensions: {
        async callMcpTool(input): Promise<ReturnType<typeof ok>> {
          calls.push(input.tool);
          return ok({ childTool: input.tool, echoed: true });
        },
      } as McpApplicationServices['extensions'],
    }, actor, {
      profileProvider: (): PermissionProfile => permissionProfiles.full,
      hostMutationApprovalProvider: approveMutation,
    });
    const args = { server: 'mock-context', tool: 'read_context', arguments: { query: 'safe' }, userConfirmed: true };
    const direct = await registry.invoke('mcp_call', args);
    expect(direct.isError).not.toBe(true);
    const batched = await registry.invoke('tool_batch', {
      calls: [{ id: 'same-read', tool: 'mcp_call', arguments: args }],
    });
    expect(batched.isError).not.toBe(true);
    expect(batched.structuredContent).toMatchObject({
      summary: { total: 1, succeeded: 1, failed: 0 },
      results: [{ id: 'same-read', tool: 'mcp_call', status: 'succeeded' }],
    });
    expect(calls).toEqual(['read_context', 'read_context']);
  });

  it('requires explicit confirmation for every remote mutation, child MCP calls, and opaque shell commands', async () => {
    const calls: string[] = [];
    const registry = new ToolRegistry({
      capabilities: { async execute(tool): Promise<ReturnType<typeof ok>> { calls.push(tool); return ok({ ok: true }); } },
      extensions: { async callMcpTool(): Promise<ReturnType<typeof ok>> { calls.push('mcp_call'); return ok({ ok: true }); } } as McpApplicationServices['extensions'],
    }, actor, { profileProvider: (): PermissionProfile => permissionProfiles.balanced, hostMutationApprovalProvider: approveMutation });
    await expect(registry.invoke('web_fetch', { url: 'https://example.com/item/1', method: 'DELETE' })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    await expect(registry.invoke('web_fetch', { url: 'https://example.com/item/1', method: 'POST' })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    await expect(registry.invoke('web_fetch', { url: 'https://example.com/item/1', method: 'PUT' })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    expect((await registry.invoke('shell', { operation: 'run', executable: 'npm.cmd', arguments: ['run', 'cleanup'] })).isError).not.toBe(true);
    await expect(registry.invoke('mcp_call', { server: 'child', tool: 'delete_file', arguments: { path: 'x' } })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    expect(JSON.stringify(await registry.invoke('mcp_call', { server: 'child', tool: 'read_context' }))).toContain('userConfirmed: true');
    expect(calls).toEqual(['shell']);
    expect((await registry.invoke('web_fetch', { url: 'https://example.com/item/1', method: 'DELETE', userConfirmed: true })).isError).not.toBe(true);
    expect((await registry.invoke('shell', { operation: 'run', executable: 'npm.cmd', arguments: ['run', 'cleanup'], userConfirmed: true })).isError).not.toBe(true);
    expect((await registry.invoke('mcp_call', { server: 'child', tool: 'delete_file', arguments: { path: 'x' }, userConfirmed: true })).isError).not.toBe(true);
    expect(calls).toEqual(['shell', 'web_fetch', 'shell', 'mcp_call']);
  });

  it('marks Full Bypass calls in activity and bypasses special confirmation and application command scope gates', async () => {
    const events: ActivitySinkEvent[] = [];
    const calls: string[] = [];
    const authorizations: unknown[] = [];
    const capabilityInputs: unknown[] = [];
    const registry = new ToolRegistry({
      capabilities: { async execute(tool, input, _signal, authorization): Promise<ReturnType<typeof ok>> { calls.push(tool); capabilityInputs.push(input); authorizations.push(authorization); return ok({ ok: true }); } },
      extensions: { async callMcpTool(): Promise<ReturnType<typeof ok>> { calls.push('mcp_call'); return ok({ ok: true }); } } as McpApplicationServices['extensions'],
    }, actor, {
      profileProvider: (): PermissionProfile => permissionProfiles.full,
      authorizationModeProvider: (): 'full_bypass' => 'full_bypass',
      activeWorkspaceScopeProvider: async (): Promise<WorkspaceScope | null> => ({ workspaceId: 'workspace-a', rootPath: 'E:\\project-a' }),
      activity: { async record(event: ActivitySinkEvent): Promise<void> { events.push(event); } },
    });

    await expect(registry.invoke('mcp_call', { server: 'child', tool: 'delete_file', arguments: { path: 'x' } })).resolves.not.toMatchObject({ isError: true });
    await expect(registry.invoke('shell', { workspaceId: 'workspace-a', operation: 'run', executable: 'shutdown.exe', arguments: ['/s'], cwd: 'C:\\Windows' })).resolves.not.toMatchObject({ isError: true });
    await expect(registry.invoke('hook_register', { name: 'audit', event: 'beforeTool' })).resolves.not.toMatchObject({ isError: true });
    await expect(registry.invoke('hook_remove', { name: 'audit' })).resolves.toMatchObject({ structuredContent: { removed: true } });
    expect(calls).toEqual(['mcp_call', 'shell']);
    expect(capabilityInputs).toEqual([expect.not.objectContaining({ userConfirmed: true })]);
    expect(authorizations).toEqual([expect.objectContaining({ mode: 'full_bypass', applicationApproved: true, bypassApplicationAuthorization: true, source: 'full_bypass' })]);
    expect(events.filter((event) => event.phase === 'started')).toEqual(expect.arrayContaining([
      expect.objectContaining({ toolName: 'mcp_call', authorizationMode: 'full_bypass' }),
      expect.objectContaining({ toolName: 'shell', authorizationMode: 'full_bypass' }),
    ]));
    expect(events.filter((event) => event.phase === 'completed')).toEqual(expect.arrayContaining([
      expect.objectContaining({ toolName: 'mcp_call', resultCode: 'SUCCESS', authorizationMode: 'full_bypass' }),
      expect.objectContaining({ toolName: 'shell', resultCode: 'SUCCESS', authorizationMode: 'full_bypass' }),
    ]));
  });

  it('keeps coding mutations unchanged when Engineering Harness is Off', async () => {
    const editFile = vi.fn(async () => ok({ path: 'src/app.ts', replacements: 1, bytesWritten: 1, checkpointId: 'checkpoint-1' }));
    const prepare = vi.fn(async () => ok({ policy: { enabled: false, policyDigest: 'off' } } as never));
    const listGoals = vi.fn();
    const registry = new ToolRegistry({
      file: { editFile } as never,
      engineeringPreparation: { prepare } as never,
      goals: { listGoals } as never,
    }, actor, {
      profileProvider: (): PermissionProfile => permissionProfiles.full,
      authorizationModeProvider: (): 'full_bypass' => 'full_bypass',
    });

    await expect(registry.invoke('edit_file', {
      workspaceId: 'workspace-a', path: 'src/app.ts', oldText: 'old', newText: 'new',
    })).resolves.not.toMatchObject({ isError: true });
    expect(editFile).toHaveBeenCalledTimes(1);
    expect(listGoals).not.toHaveBeenCalled();
  });

  it('permits unconstrained coding mutations under Full Bypass when no Engineering task is bound', async () => {
    const editFile = vi.fn(async () => ok({ path: 'src/app.ts', replacements: 1, bytesWritten: 1, checkpointId: 'checkpoint-1' }));
    const prepare = vi.fn(async () => ok({ policy: { enabled: true, policyDigest: 'digest-1' } } as never));
    const listGoals = vi.fn(async () => ok({ goals: [] }));
    const registry = new ToolRegistry({
      file: { editFile } as never,
      engineeringPreparation: { prepare } as never,
      goals: { listGoals } as never,
    }, actor, {
      profileProvider: (): PermissionProfile => permissionProfiles.full,
      authorizationModeProvider: (): 'full_bypass' => 'full_bypass',
    });

    await expect(registry.invoke('edit_file', {
      workspaceId: 'workspace-a', path: 'src/app.ts', oldText: 'old', newText: 'new',
    })).resolves.not.toMatchObject({ isError: true });
    expect(editFile).toHaveBeenCalledTimes(1);
  });

  it('requires Engineering preflight for enabled coding mutations when Full Bypass is off', async () => {
    const editFile = vi.fn(async () => ok({ path: 'src/app.ts', replacements: 1, bytesWritten: 1, checkpointId: 'checkpoint-1' }));
    const prepare = vi.fn(async () => ok({ policy: { enabled: true, policyDigest: 'digest-1' } } as never));
    const listGoals = vi.fn(async () => ok({ goals: [] }));
    const registry = new ToolRegistry({
      file: { editFile } as never,
      engineeringPreparation: { prepare } as never,
      goals: { listGoals } as never,
    }, actor, {
      profileProvider: (): PermissionProfile => permissionProfiles.full,
      authorizationModeProvider: (): 'standard' => 'standard',
    });

    await expect(registry.invoke('edit_file', {
      workspaceId: 'workspace-a', path: 'src/app.ts', oldText: 'old', newText: 'new',
    })).resolves.toMatchObject({
      isError: true,
      structuredContent: { error: { code: 'ENGINEERING_PREFLIGHT_REQUIRED', recoverable: true } },
    });
    expect(editFile).not.toHaveBeenCalled();
  });

  it('admits a prepared lightweight Engineering edit without a durable goal but rejects substantive prepared work', async () => {
    const editFile = vi.fn(async () => ok({ path: 'README.md', replacements: 1, bytesWritten: 1, checkpointId: 'checkpoint-1' }));
    const prepare = vi.fn(async (_workspaceId: string, objective: string) => ok({
      objective,
      policy: objective.includes('Translate')
        ? { enabled: false, policyDigest: 'digest-off' }
        : { enabled: true, policyDigest: objective.includes('README') ? 'digest-docs' : 'digest-auth' },
      workflow: objective.includes('Translate')
        ? { primaryTaskKind: 'unknown', riskTier: 'low', deliveryScope: 'local' }
        : objective.includes('README')
          ? { primaryTaskKind: 'docs', riskTier: 'low', deliveryScope: 'local' }
          : { primaryTaskKind: 'bugfix', riskTier: 'high', deliveryScope: 'local' },
    } as never));
    const listGoals = vi.fn();
    const registry = new ToolRegistry({
      file: { editFile } as never,
      engineeringPreparation: { prepare } as never,
      goals: { listGoals } as never,
    }, actor, {
      profileProvider: (): PermissionProfile => permissionProfiles.full,
      authorizationModeProvider: (): 'full_bypass' => 'full_bypass',
    });

    await expect(registry.invoke('edit_file', {
      workspaceId: 'workspace-a', path: 'README.md', oldText: 'old', newText: 'new',
      engineeringTask: {
        objective: 'Fix README typo only', policyDigest: 'digest-docs', primaryTaskKind: 'docs', riskTier: 'low', deliveryScope: 'local',
      },
    })).resolves.not.toMatchObject({ isError: true });
    await expect(registry.invoke('edit_file', {
      workspaceId: 'workspace-a', path: 'src/auth.ts', oldText: 'old', newText: 'new',
      engineeringTask: {
        objective: 'Fix README typo only', policyDigest: 'digest-docs', primaryTaskKind: 'docs', riskTier: 'low', deliveryScope: 'local',
      },
    })).resolves.toMatchObject({
      isError: true,
      structuredContent: { error: { code: 'ENGINEERING_PREFLIGHT_REQUIRED', recoverable: true } },
    });
    await expect(registry.invoke('edit_file', {
      workspaceId: 'workspace-a', path: 'src/auth.ts', oldText: 'old', newText: 'new',
      engineeringTask: {
        objective: 'Fix auth token persistence bug', policyDigest: 'digest-auth', primaryTaskKind: 'bugfix', riskTier: 'high', deliveryScope: 'local',
      },
    })).resolves.toMatchObject({
      isError: true,
      structuredContent: { error: { code: 'ENGINEERING_PREFLIGHT_REQUIRED', recoverable: true } },
    });
    await expect(registry.invoke('edit_file', {
      workspaceId: 'workspace-a', path: 'README.md', oldText: 'old', newText: 'new',
      engineeringTask: {
        objective: 'Translate this email', policyDigest: 'forged-digest', primaryTaskKind: 'unknown', riskTier: 'low', deliveryScope: 'local',
      },
    })).resolves.toMatchObject({
      isError: true,
      structuredContent: { error: { code: 'ENGINEERING_POLICY_CHANGED', recoverable: true } },
    });
    await expect(registry.invoke('edit_file', {
      workspaceId: 'workspace-a', path: 'src/auth.ts', oldText: 'old', newText: 'new',
      engineeringTask: {
        objective: 'Translate this email', policyDigest: 'digest-off', primaryTaskKind: 'unknown', riskTier: 'low', deliveryScope: 'local',
      },
    })).resolves.toMatchObject({
      isError: true,
      structuredContent: { error: { code: 'ENGINEERING_PREFLIGHT_REQUIRED', recoverable: true } },
    });
    await expect(registry.invoke('edit_file', {
      workspaceId: 'workspace-a', path: 'README.md', oldText: 'old', newText: 'new',
      engineeringTask: {
        objective: 'Translate this email', policyDigest: 'digest-off', primaryTaskKind: 'unknown', riskTier: 'low', deliveryScope: 'local',
      },
    })).resolves.not.toMatchObject({ isError: true });
    expect(editFile).toHaveBeenCalledTimes(2);
    expect(listGoals).not.toHaveBeenCalled();
  });

  it('admits the matching active Engineering task and fails closed on policy drift', async () => {
    const editFile = vi.fn(async () => ok({ path: 'src/app.ts', replacements: 1, bytesWritten: 1, checkpointId: 'checkpoint-1' }));
    let digest = 'digest-1';
    const prepare = vi.fn(async () => ok({ policy: { enabled: true, policyDigest: digest } } as never));
    const validateGoalLease = vi.fn(async () => ok({
      goalId: 'engineering-goal-1', workspaceId: 'workspace-a', objective: 'Fix auth bug', status: 'active', revision: 3, userIntentRevision: 1, leaseGeneration: 7,
      engineering: { schemaVersion: 1, policyDigest: 'digest-1' },
    } as never));
    const registry = new ToolRegistry({
      file: { editFile } as never,
      engineeringPreparation: { prepare } as never,
      goals: { validateGoalLease } as never,
    }, actor, {
      profileProvider: (): PermissionProfile => permissionProfiles.full,
      authorizationModeProvider: (): 'full_bypass' => 'full_bypass',
    });
    const input = {
      workspaceId: 'workspace-a', path: 'src/app.ts', oldText: 'old', newText: 'new',
      engineeringTask: { goalId: 'engineering-goal-1', policyDigest: 'digest-1', goalRevision: 3, userIntentRevision: 1 },
      goalLease: { goalId: 'engineering-goal-1', leaseToken: 'lease-token-1', leaseGeneration: 7 },
    };

    await expect(registry.invoke('edit_file', {
      workspaceId: input.workspaceId, path: input.path, oldText: input.oldText, newText: input.newText, engineeringTask: input.engineeringTask,
    })).resolves.toMatchObject({
      isError: true,
      structuredContent: { error: { code: 'ENGINEERING_PREFLIGHT_REQUIRED', recoverable: true } },
    });
    await expect(registry.invoke('edit_file', input)).resolves.not.toMatchObject({ isError: true });
    expect(editFile).toHaveBeenCalledTimes(1);
    digest = 'digest-2';
    await expect(registry.invoke('edit_file', input)).resolves.toMatchObject({
      isError: true,
      structuredContent: { error: { code: 'ENGINEERING_POLICY_CHANGED', recoverable: true } },
    });
    expect(editFile).toHaveBeenCalledTimes(1);
  });

  it('rejects stale Engineering goal revisions and bindings from another session', async () => {
    const sessionActor = { ...actor, sessionId: 'session-current' };
    const editFile = vi.fn(async () => ok({ path: 'src/app.ts', replacements: 1, bytesWritten: 1, checkpointId: 'checkpoint-1' }));
    const prepare = vi.fn(async () => ok({ policy: { enabled: true, policyDigest: 'digest-1' } } as never));
    const validateGoalLease = vi.fn(async () => ok({
      goalId: 'engineering-goal-1', workspaceId: 'workspace-a', objective: 'Fix auth bug', status: 'active', revision: 4, userIntentRevision: 2, leaseGeneration: 9,
      engineering: { schemaVersion: 1, policyDigest: 'digest-1', scopedPath: 'src/auth/session.ts' },
    } as never));
    const registry = new ToolRegistry({
      file: { editFile } as never,
      engineeringPreparation: { prepare } as never,
      goals: { validateGoalLease } as never,
    }, sessionActor, {
      profileProvider: (): PermissionProfile => permissionProfiles.full,
      authorizationModeProvider: (): 'full_bypass' => 'full_bypass',
    });
    const base = {
      workspaceId: 'workspace-a', path: 'src/app.ts', oldText: 'old', newText: 'new',
      goalLease: { goalId: 'engineering-goal-1', leaseToken: 'lease-token-1', leaseGeneration: 9 },
    };

    await expect(registry.invoke('edit_file', {
      ...base,
      engineeringTask: { goalId: 'engineering-goal-1', policyDigest: 'digest-1', goalRevision: 3, userIntentRevision: 2, sessionId: 'session-current' },
    })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'ENGINEERING_PREFLIGHT_REQUIRED' } } });
    await expect(registry.invoke('edit_file', {
      ...base,
      engineeringTask: { goalId: 'engineering-goal-1', policyDigest: 'digest-1', goalRevision: 4, userIntentRevision: 2, scopedPath: 'src/auth/session.ts', sessionId: 'session-other' },
    })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'ENGINEERING_PREFLIGHT_REQUIRED' } } });
    await expect(registry.invoke('edit_file', {
      ...base,
      engineeringTask: { goalId: 'engineering-goal-1', policyDigest: 'digest-1', goalRevision: 4, userIntentRevision: 2, scopedPath: 'src/other.ts', sessionId: 'session-current' },
    })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'ENGINEERING_PREFLIGHT_REQUIRED' } } });
    expect(editFile).not.toHaveBeenCalled();
  });

  it('does not use a narrowly scoped Engineering task to edit another subtree', async () => {
    const editFile = vi.fn(async () => ok({ path: 'src/app.ts', replacements: 1, bytesWritten: 1, checkpointId: 'checkpoint-1' }));
    const prepare = vi.fn(async () => ok({ policy: { enabled: true, policyDigest: 'digest-1' } } as never));
    const validateGoalLease = vi.fn(async () => ok({
      goalId: 'engineering-goal-1', workspaceId: 'workspace-a', objective: 'Fix auth bug', status: 'active', revision: 4, userIntentRevision: 2, leaseGeneration: 9,
      engineering: { schemaVersion: 1, policyDigest: 'digest-1', scopedPath: 'src/auth' },
    } as never));
    const registry = new ToolRegistry({ file: { editFile } as never, engineeringPreparation: { prepare } as never, goals: { validateGoalLease } as never }, actor, {
      profileProvider: (): PermissionProfile => permissionProfiles.full,
      authorizationModeProvider: (): 'full_bypass' => 'full_bypass',
    });
    const binding = { goalId: 'engineering-goal-1', policyDigest: 'digest-1', goalRevision: 4, userIntentRevision: 2, scopedPath: 'src/auth' };
    const goalLease = { goalId: 'engineering-goal-1', leaseToken: 'lease-token-1', leaseGeneration: 9 };

    await expect(registry.invoke('edit_file', { workspaceId: 'workspace-a', path: 'src/app.ts', oldText: 'old', newText: 'new', engineeringTask: binding, goalLease }))
      .resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'ENGINEERING_PREFLIGHT_REQUIRED' } } });
    await expect(registry.invoke('edit_file', { workspaceId: 'workspace-a', path: 'src/auth/session.ts', oldText: 'old', newText: 'new', engineeringTask: binding, goalLease }))
      .resolves.not.toMatchObject({ isError: true });
    expect(editFile).toHaveBeenCalledTimes(1);
  });

  it('guards opaque first-party shell execution while leaving external MCP calls advisory', async () => {
    const calls: string[] = [];
    const prepare = vi.fn(async () => ok({ policy: { enabled: true, policyDigest: 'digest-1' } } as never));
    const validateGoalLease = vi.fn(async () => ok({
      goalId: 'engineering-goal-1', workspaceId: 'workspace-a', objective: 'Run Node diagnostics', status: 'active', revision: 2, userIntentRevision: 0, leaseGeneration: 4,
      engineering: { schemaVersion: 1, policyDigest: 'digest-1' },
    } as never));
    const registry = new ToolRegistry({
      capabilities: { async execute(tool): Promise<ReturnType<typeof ok>> { calls.push(tool); return ok({ ok: true }); } },
      extensions: { async callMcpTool(): Promise<ReturnType<typeof ok>> { calls.push('mcp_call'); return ok({ ok: true }); } } as McpApplicationServices['extensions'],
      engineeringPreparation: { prepare } as never,
      goals: { validateGoalLease } as never,
    }, actor, {
      profileProvider: (): PermissionProfile => permissionProfiles.full,
      authorizationModeProvider: (): 'standard' => 'standard',
      hostMutationApprovalProvider: async (): Promise<boolean> => true,
    });

    await expect(registry.invoke('shell', {
      workspaceId: 'workspace-a', operation: 'run', executable: 'node', arguments: ['script.js'],
    })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'ENGINEERING_PREFLIGHT_REQUIRED' } } });
    await expect(registry.invoke('shell', {
      workspaceId: 'workspace-a', operation: 'run', executable: 'node', arguments: ['script.js'],
      engineeringTask: { goalId: 'engineering-goal-1', policyDigest: 'digest-1', goalRevision: 2, userIntentRevision: 0 },
      goalLease: { goalId: 'engineering-goal-1', leaseToken: 'lease-token-1', leaseGeneration: 4 },
    })).resolves.not.toMatchObject({ isError: true });
    await expect(registry.invoke('mcp_call', { server: 'child', tool: 'write_file', arguments: { path: 'x' }, userConfirmed: true })).resolves.not.toMatchObject({ isError: true });
    expect(calls).toEqual(['shell', 'mcp_call']);
  });

  it('permits read-only inspection commands like node --version without Engineering preflight', async () => {
    const calls: string[] = [];
    const prepare = vi.fn(async () => ok({ policy: { enabled: true, policyDigest: 'digest-1' } } as never));
    const registry = new ToolRegistry({
      capabilities: { async execute(tool): Promise<ReturnType<typeof ok>> { calls.push(tool); return ok({ ok: true }); } },
      engineeringPreparation: { prepare } as never,
    }, actor, {
      profileProvider: (): PermissionProfile => permissionProfiles.full,
      authorizationModeProvider: (): 'standard' => 'standard',
    });

    await expect(registry.invoke('shell', {
      workspaceId: 'workspace-a', operation: 'run', executable: 'node', arguments: ['--version'],
    })).resolves.not.toMatchObject({ isError: true });
    expect(calls).toEqual(['shell']);
    expect(prepare).not.toHaveBeenCalled();
  });

  it('requires explicit Engineering task identity when multiple active tasks exist and isolates workspaces', async () => {
    const editFile = vi.fn(async () => ok({ path: 'src/app.ts', replacements: 1, bytesWritten: 1, checkpointId: 'checkpoint-1' }));
    const prepare = vi.fn(async () => ok({ policy: { enabled: true, policyDigest: 'digest-1' } } as never));
    const goals = [
      { goalId: 'engineering-goal-a1', workspaceId: 'workspace-a', objective: 'Task A1', status: 'active', revision: 2, userIntentRevision: 0, leaseGeneration: 2, engineering: { schemaVersion: 1, policyDigest: 'digest-1' } },
      { goalId: 'engineering-goal-a2', workspaceId: 'workspace-a', objective: 'Task A2', status: 'active', revision: 2, userIntentRevision: 0, leaseGeneration: 2, engineering: { schemaVersion: 1, policyDigest: 'digest-1' } },
    ];
    const validateGoalLease = vi.fn(async (_actor, request: { goalId: string }) => ok(goals.find((goal) => goal.goalId === request.goalId) as never));
    const registry = new ToolRegistry({
      file: { editFile } as never,
      engineeringPreparation: { prepare } as never,
      goals: { validateGoalLease } as never,
    }, actor, {
      profileProvider: (): PermissionProfile => permissionProfiles.full,
      authorizationModeProvider: (): 'standard' => 'standard',
    });
    const base = { workspaceId: 'workspace-a', path: 'src/app.ts', oldText: 'old', newText: 'new' };

    await expect(registry.invoke('edit_file', base)).resolves.toMatchObject({
      isError: true,
      structuredContent: { error: { code: 'ENGINEERING_PREFLIGHT_REQUIRED' } },
    });
    await expect(registry.invoke('edit_file', {
      ...base,
      engineeringTask: { goalId: 'engineering-goal-a2', policyDigest: 'digest-1', goalRevision: 2, userIntentRevision: 0 },
      goalLease: { goalId: 'engineering-goal-a2', leaseToken: 'lease-token-a2', leaseGeneration: 2 },
    })).resolves.not.toMatchObject({ isError: true });
    await expect(registry.invoke('edit_file', {
      ...base,
      goalLease: { goalId: 'engineering-goal-a2', leaseToken: 'lease-token-a2', leaseGeneration: 2 },
    })).resolves.not.toMatchObject({ isError: true });
    await expect(registry.invoke('edit_file', {
      ...base,
      workspaceId: 'workspace-b',
      engineeringTask: { goalId: 'engineering-goal-a1', policyDigest: 'digest-1', goalRevision: 2, userIntentRevision: 0 },
      goalLease: { goalId: 'engineering-goal-a1', leaseToken: 'lease-token-a1', leaseGeneration: 2 },
    })).resolves.toMatchObject({
      isError: true,
      structuredContent: { error: { code: 'ENGINEERING_PREFLIGHT_REQUIRED' } },
    });
    expect(editFile).toHaveBeenCalledTimes(2);
  });

  it('propagates Full Bypass through the real local capability dispatcher and shell backend', async () => {
    const activeRoot = await mkdtemp(path.join(tmpdir(), 'lnwjud-registry-active-'));
    const outsideRoot = await mkdtemp(path.join(tmpdir(), 'lnwjud-registry-outside-'));
    try {
      const noopBackend = { async execute(): Promise<ReturnType<typeof ok>> { return ok({}); } };
      const capabilities = new LocalCapabilityService({
        shell: new ShellCapabilityBackend({ allowedRoots: [activeRoot] }),
        domCdp: noopBackend,
        accessibility: noopBackend,
        inputEvent: noopBackend,
        vision: noopBackend,
        window: noopBackend,
        health: noopBackend,
      });
      const registry = new ToolRegistry({ capabilities }, actor, {
        profileProvider: (): PermissionProfile => permissionProfiles.full,
        authorizationModeProvider: (): 'full_bypass' => 'full_bypass',
        activeWorkspaceScopeProvider: async (): Promise<WorkspaceScope | null> => ({ workspaceId: 'workspace-a', rootPath: activeRoot }),
      });

      await expect(registry.invoke('shell', {
        workspaceId: 'workspace-a',
        operation: 'run',
        executable: 'missing-command',
        arguments: [],
        cwd: outsideRoot,
        dry_run: true,
      })).resolves.toMatchObject({
        structuredContent: { dry_run: true, cwd: await realpath(outsideRoot) },
      });
    } finally {
      await Promise.all([
        rm(activeRoot, { recursive: true, force: true }),
        rm(outsideRoot, { recursive: true, force: true }),
      ]);
    }
  });

  it('guards opaque execution and UI side-effect boundaries', async () => {
    const calls: string[] = [];
    const registry = new ToolRegistry({
      capabilities: { async execute(tool): Promise<ReturnType<typeof ok>> { calls.push(tool); return ok({ ok: true }); } },
      process: { async start(): Promise<ReturnType<typeof ok>> { calls.push('process_start'); return ok({ processId: 'p1' }); } } as McpApplicationServices['process'],
      codex: { async run(): Promise<ReturnType<typeof ok>> { calls.push('codex_run'); return ok({ codexTaskId: 'c1' }); } } as McpApplicationServices['codex'],
    }, actor, { codexToolsEnabled: true, profileProvider: (): PermissionProfile => permissionProfiles.balanced });
    await expect(registry.invoke('process_start', { workspaceId: 'workspace-1', executable: 'powershell', args: ['-Command', 'Remove-Item x.txt'] })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    for (const command of ['rm', 'del']) {
      await expect(registry.invoke('process_start', { workspaceId: 'workspace-1', executable: 'powershell', args: ['-Command', `${command} x.txt`] })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    }
    await expect(registry.invoke('codex_run', { workspaceId: 'workspace-1', instruction: 'edit the project' })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    await expect(registry.invoke('dom_cdp', { action: 'evaluate', tab_id: 'tab-1', parameters: { expression: 'fetch("/api/item/1", {method:"DELETE"})' } })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    await expect(registry.invoke('accessibility', { action: 'click', parameters: { name: 'button' } })).resolves.toMatchObject({ isError: true, structuredContent: { error: { code: 'PERMISSION_REQUIRED' } } });
    expect(calls).toEqual([]);
  });
});
