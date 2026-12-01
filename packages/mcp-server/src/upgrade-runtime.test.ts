import { describe, expect, it } from 'vitest';
import { mkdtemp, rm } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { appError, err, ok } from '@lnwjud/domain';
import type { FileActor } from '@lnwjud/application';
import { UpgradeRuntimeService } from './upgrade-runtime.js';
import { UPGRADE_TOOL_CATALOG } from './upgrade-catalog.js';
import { ToolRegistry } from './tool-registry.js';
import type { McpApplicationServices } from './tools/tool-types.js';

const actor: FileActor = { clientId: 'test', clientName: 'test' };
const fullBypassAuthorization = {
  mode: 'full_bypass',
  applicationApproved: true,
  bypassApplicationAuthorization: true,
  source: 'full_bypass',
} as const;

describe('upgrade runtime', () => {
  it('requests only an exact goal-tracked terminal receipt in a new session', async () => {
    const services = {
      goals: {
        async authorizeTrackedShellTask(requestActor: FileActor, goalId: string, taskId: string) {
          return requestActor.clientId === 'test' && goalId === 'goal-1' && taskId === 'task-1'
            ? ok({ workspaceId: 'ws-1' }) : err(appError('PERMISSION_DENIED', 'Task is not tracked here'));
        },
      },
      goalShellTasks: {
        async terminalReceiptForGoal(clientId: string, workspaceId: string, taskId: string) {
          expect([clientId, workspaceId, taskId]).toEqual(['test', 'ws-1', 'task-1']);
          return ok({ task_id: taskId, state: 'completed', exit_code: 0, receipt_source: 'native_containment' });
        },
      },
    } as unknown as McpApplicationServices;
    const runtime = new UpgradeRuntimeService(services, { ...actor, sessionId: 'resumed-session' });
    const input = { goalId: 'goal-1', workspaceId: 'ws-1', taskId: 'task-1' };
    await expect(runtime.execute('task_result', input)).resolves.toEqual({
      ok: true, value: { task_id: 'task-1', state: 'completed', exit_code: 0, receipt_source: 'native_containment' },
    });
    for (const denied of [{ ...input, workspaceId: 'foreign' }, { ...input, taskId: 'untracked' }]) {
      await expect(runtime.execute('task_result', denied)).resolves.toMatchObject({ ok: false, error: { code: 'PERMISSION_DENIED' } });
    }
  });

  it('has deterministic coverage for the roadmap tool catalog', () => {
    expect(UPGRADE_TOOL_CATALOG.length).toBeGreaterThan(100);
    expect(new Set(UPGRADE_TOOL_CATALOG.map((entry) => entry.name)).size).toBe(UPGRADE_TOOL_CATALOG.length);
    expect(UPGRADE_TOOL_CATALOG.some((entry) => entry.name === 'dev_context')).toBe(true);
    expect(UPGRADE_TOOL_CATALOG.some((entry) => entry.name === 'handoff_context')).toBe(true);
    expect(UPGRADE_TOOL_CATALOG.some((entry) => entry.name === 'context_economy_stats')).toBe(true);
  });

  // Keep this catalog/registry smoke deterministic: verify operational tools
  // cross the normal input-validation boundary, while dependency-gated optional
  // tools stay undisclosed until their provider is configured. Focused tests cover
  // the actual host/provider execution paths without coupling this smoke to CI load.
  it('keeps every phase tool on the deterministic registry boundary', async () => {
    const registry = new ToolRegistry({}, actor);
    const registeredNames = new Set(registry.list().map((tool) => tool.name));
    for (const entry of UPGRADE_TOOL_CATALOG) {
      const response = await registry.invoke(entry.name, { __registrySmokeUnexpected: true });
      expect(response.isError).toBe(true);
      if (registeredNames.has(entry.name)) {
        expect(response.structuredContent).toMatchObject({
          error: { code: 'INVALID_INPUT', message: 'Tool input is invalid' },
        });
      } else {
        if (entry.name.startsWith('ecc_')) {
          // Retained compatibility implementation is deliberately not exposed by v6 default providers.
          expect(registry.listAll().some((tool) => tool.name === entry.name)).toBe(false);
        } else {
          expect(entry.availability).toBe('optional');
        }
        expect(response.structuredContent).toMatchObject({
          error: { code: 'INVALID_INPUT', message: 'Unknown MCP tool' },
        });
      }
    }
  });

  it('publishes strict upgrade schemas and rejects silently ignored arguments', async () => {
    const registry = new ToolRegistry({}, actor);
    const invalid = await registry.invoke('live_logs_query', { level: 'error' });
    expect(invalid.isError).toBe(true);
    expect(invalid.structuredContent).toMatchObject({ error: { code: 'INVALID_INPUT' } });

    const valid = await registry.invoke('live_logs_query', { toolName: 'shell', phase: 'completed', limit: 10 });
    expect(valid.structuredContent).toBeDefined();

    const runtime = new UpgradeRuntimeService({}, actor);
    const described = await runtime.execute('tool_describe', { name: 'live_logs_query' });
    expect(described).toMatchObject({ ok: true, value: {
      found: true,
      contractSource: 'upgrade-tool-contracts',
      inputSchema: { type: 'object', additionalProperties: false },
      outputSchema: { type: 'object' },
      annotations: {
        readOnlyHint: true,
        destructiveHint: false,
        idempotentHint: true,
        openWorldHint: false,
      },
      execution: { taskSupport: 'forbidden' },
    } });
  });

  it('routes prompts and searches capabilities without an LLM', async () => {
    const runtime = new UpgradeRuntimeService({}, actor);
    const route = await runtime.execute('route_intent', { prompt: 'Live Logs MCP activity ไม่ขึ้น' });
    expect(route).toMatchObject({ ok: true, value: { route: 'debug', domain: 'desktop/mcp/logging' } });
    const substringRoute = await runtime.execute('route_intent', { prompt: 'build the project package' });
    expect(substringRoute).toMatchObject({ ok: true, value: { route: 'workspace', reasonCodes: ['fallback:workspace'] } });
    const search = await runtime.execute('tool_search', { query: 'postgres schema inspection' });
    expect(search.ok).toBe(true);
    if (search.ok) expect(search.value).toHaveProperty('matches');
  });

  it('discovers and describes engineering preflight tools with accurate input schema', async () => {
    const runtime = new UpgradeRuntimeService({}, actor);
    const search = await runtime.execute('tool_search', { query: 'engineering preflight prepare', limit: 10 });
    expect(search).toMatchObject({ ok: true });
    if (search.ok) {
      const names = search.value.matches.map((m: { name: string }) => m.name);
      expect(names).toContain('engineering_prepare_task');
      expect(names).toContain('engineering_start_task');
      expect(names).toContain('engineering_get_status');
    }

    const described = await runtime.execute('tool_describe', { tool: 'engineering_prepare_task' });
    expect(described).toMatchObject({
      ok: true,
      value: {
        found: true,
        name: 'engineering_prepare_task',
        contractSource: 'primitive-registry',
        inputSchema: {
          type: 'object',
          properties: {
            workspaceId: { type: 'string' },
            objective: { type: 'string' },
            scopedPath: { type: 'string' },
          },
          required: ['workspaceId', 'objective'],
        },
      },
    });

    const startDescribed = await runtime.execute('tool_describe', { tool: 'engineering_start_task' });
    expect(startDescribed).toMatchObject({
      ok: true,
      value: {
        found: true,
        name: 'engineering_start_task',
        contractSource: 'primitive-registry',
        inputSchema: {
          type: 'object',
          properties: {
            workspaceId: { type: 'string' },
            goalKey: { type: 'string' },
            objective: { type: 'string' },
          },
          required: ['workspaceId', 'goalKey', 'objective'],
        },
      },
    });
  });

  it('ranks primitive and upgrade tools with deterministic reasons without granting authorization', async () => {
    const runtime = new UpgradeRuntimeService({}, actor);
    const search = await runtime.execute('tool_dynamic_filter', { query: 'run a Linux WSL developer command', limit: 20, reranker: 'local' });

    expect(search).toMatchObject({ ok: true, value: {
      selectedModel: 'deterministic',
      reranker: {
        requested: 'local',
        disposition: 'unavailable',
        localExecutionPerformed: false,
        deterministicFallbackApplied: true,
      },
      fallbackReason: 'local_model_not_configured',
      primitiveToolsRemainAvailable: true,
      authorizationUnchanged: true,
      rankedCandidates: expect.arrayContaining([
        expect.objectContaining({
          name: 'wsl_exec',
          permission: 'EXECUTE',
          reasonCodes: expect.any(Array),
          rankingSignals: expect.objectContaining({
            readiness: 'operational',
            telemetrySamples: 0,
            successRate: null,
            p95LatencyMs: null,
          }),
        }),
      ]),
    } });
    if (search.ok) expect(search.value.rankedCandidates[0]?.name).toBe('wsl_exec');
  });

  it('exposes bounded readiness, risk, and schema-fit ranking signals without changing authorization', async () => {
    const runtime = new UpgradeRuntimeService({}, actor);
    const search = await runtime.execute('tool_dynamic_filter', {
      query: 'database sql params query',
      limit: 30,
    });

    expect(search).toMatchObject({ ok: true, value: { authorizationUnchanged: true, rankedCandidates: expect.any(Array) } });
    if (search.ok) {
      const dbQuery = search.value.rankedCandidates.find((candidate) => candidate.name === 'db_query');
      expect(dbQuery).toMatchObject({
        permission: 'READ',
        rankingSignals: {
          readiness: 'dependency_gated',
          schemaMatchedFields: expect.arrayContaining(['database', 'sql', 'params']),
          telemetrySamples: 0,
          successRate: null,
          p95LatencyMs: null,
        },
      });
      expect(dbQuery?.reasonCodes).toEqual(expect.arrayContaining([
        'readiness:dependency-gated',
        'schema-field:database',
        'schema-field:sql',
        'schema-field:params',
      ]));
    }
  });

  it('excludes user-disabled tools from dynamic discovery, ranking, describe, and category counts', async () => {
    const baseline = new UpgradeRuntimeService({}, actor);
    const beforeCategories = await baseline.execute('tool_categories', {});
    const runtime = new UpgradeRuntimeService({}, actor, undefined, (name) => name !== 'read_file');
    const search = await runtime.execute('tool_search', { query: 'read file', limit: 100 });
    const dynamic = await runtime.execute('tool_dynamic_filter', { query: 'read file', limit: 100 });
    const described = await runtime.execute('tool_describe', { name: 'read_file' });
    const afterCategories = await runtime.execute('tool_categories', {});

    expect(search).toMatchObject({ ok: true, value: { matches: expect.any(Array), rankedCandidates: expect.any(Array) } });
    expect(dynamic).toMatchObject({ ok: true, value: { matches: expect.any(Array), rankedCandidates: expect.any(Array) } });
    if (search.ok) {
      expect(search.value.matches.map((entry) => entry.name)).not.toContain('read_file');
      expect(search.value.rankedCandidates.map((entry) => entry.name)).not.toContain('read_file');
    }
    if (dynamic.ok) {
      expect(dynamic.value.matches.map((entry) => entry.name)).not.toContain('read_file');
      expect(dynamic.value.rankedCandidates.map((entry) => entry.name)).not.toContain('read_file');
    }
    expect(described).toEqual({ ok: true, value: { found: false, name: 'read_file' } });
    if (beforeCategories.ok && afterCategories.ok) {
      expect(afterCategories.value.categories).toEqual(beforeCategories.value.categories);
    }
  });

  it('ranks guarded exact file editing ahead of shell for source repairs', async () => {
    const runtime = new UpgradeRuntimeService({}, actor);
    const search = await runtime.execute('tool_function_find', {
      prompt: 'replace exact text in a TypeScript source file without a shell script',
      limit: 10,
    });

    expect(search).toMatchObject({ ok: true, value: { rankedCandidates: expect.any(Array) } });
    if (search.ok) {
      const names = search.value.rankedCandidates.map((candidate) => candidate.name);
      expect(names[0]).toBe('edit_file');
      const shellIndex = names.indexOf('shell');
      if (shellIndex >= 0) expect(names.indexOf('edit_file')).toBeLessThan(shellIndex);
    }
  });

  it('advertises guarded file editing as the preferred alternative to shell rewriting', () => {
    const registry = new ToolRegistry({}, actor);
    const byName = new Map(registry.list().map((tool) => [tool.name, tool.description]));
    expect(byName.get('edit_file')).toContain('First choice');
    expect(byName.get('edit_file')).toContain('instead of shell');
    expect(byName.get('shell')).toContain('Never use shell as a source/config/text editor');
    expect(byName.get('shell')).toContain('call edit_file first');
    expect(byName.get('shell')).toContain('rejected before native approval');
  });

  it('returns route reason codes and a measurable deterministic model selection', async () => {
    const runtime = new UpgradeRuntimeService({}, actor);
    const route = await runtime.execute('route_intent', { prompt: 'debug the WSL task timeout and inspect live logs' });

    expect(route).toMatchObject({ ok: true, value: {
      route: 'debug',
      selectedModel: 'deterministic',
      reasonCodes: expect.arrayContaining(['keyword:debug', 'keyword:wsl']),
      authorizationUnchanged: true,
    } });
  });

  it('keeps action classes advisory without inventing host permission decisions', async () => {
    const runtime = new UpgradeRuntimeService({}, actor);
    const read = await runtime.execute('permission_check', { action: 'filesystem.read' });
    const remove = await runtime.execute('permission_check', { action: 'filesystem.delete' });
    expect(read).toMatchObject({ ok: true, value: { decision: 'unknown', advisory: true, sideEffectsStarted: false } });
    expect(remove).toMatchObject({ ok: true, value: { decision: 'unknown', advisory: true, sideEffectsStarted: false } });
  });

  it('keeps hooks create-only and makes plugin mutations persistent when runtime state is configured', async () => {
    const runtime = new UpgradeRuntimeService({}, actor);

    await expect(runtime.execute('hook_register', { name: 'audit', event: 'beforeTool' }))
      .resolves.toMatchObject({ ok: true, value: { registered: true } });
    await expect(runtime.execute('hook_register', { name: 'audit', event: 'afterTool' }))
      .resolves.toMatchObject({ ok: false, error: { code: 'INVALID_INPUT' } });

    await expect(runtime.execute('plugin_list', {})).resolves.toMatchObject({
      ok: true,
      value: { tool: 'plugin_list', status: 'ready', available: true, ready: true, executed: true, plugins: [], persistence: 'memory_only' },
    });
    for (const [name, input] of [
      ['plugin_install', { name: 'safe-plugin' }],
      ['plugin_enable', { name: 'safe-plugin' }],
      ['plugin_disable', { name: 'safe-plugin' }],
      ['plugin_remove', { name: 'safe-plugin', userConfirmed: true }],
    ] as const) {
      await expect(runtime.execute(name, input)).resolves.toMatchObject({
        ok: true,
        value: { tool: name, status: 'needs_setup', available: false, ready: false, executed: false, requirements: ['persistent runtime state path'] },
      });
    }

    const directory = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-plugin-registry-'));
    try {
      const persistent = new UpgradeRuntimeService({ runtimeStatePath: path.join(directory, 'runtime.json') }, actor);
      await expect(persistent.execute('plugin_install', { name: 'safe-plugin', source: 'local-test-registry', version: '1.2.3' })).resolves.toMatchObject({
        ok: true, value: {
          tool: 'plugin_install', status: 'ready', executed: true, name: 'safe-plugin', enabled: true,
          source: 'local-test-registry', version: '1.2.3', trustTier: 'external', namespace: 'plugin:safe-plugin',
          persistence: 'shared_locked_state',
        },
      });
      await expect(persistent.execute('plugin_list', {})).resolves.toMatchObject({
        ok: true, value: {
          status: 'ready',
          plugins: [{ name: 'safe-plugin', enabled: true, source: 'local-test-registry', version: '1.2.3', trustTier: 'external', namespace: 'plugin:safe-plugin' }],
          persistence: 'shared_locked_state',
        },
      });
      await expect(persistent.execute('plugin_disable', { name: 'safe-plugin' })).resolves.toMatchObject({
        ok: true, value: { status: 'ready', executed: true, enabled: false, previousEnabled: true },
      });
      await expect(persistent.execute('plugin_enable', { name: 'safe-plugin' })).resolves.toMatchObject({
        ok: true, value: { status: 'ready', executed: true, enabled: true, previousEnabled: false },
      });
      await expect(persistent.execute('plugin_remove', { name: 'safe-plugin', userConfirmed: true })).resolves.toMatchObject({
        ok: true, value: { status: 'ready', executed: true, removed: true },
      });
    } finally {
      await rm(directory, { recursive: true, force: true });
    }
  });

  it('shares context economy telemetry between workspace context and the stats tool', async () => {
    const registry = new ToolRegistry({
      workspaceInfo: { async list(): Promise<ReturnType<typeof ok>> { return ok([{ id: 'workspace-1' }]); } },
      search: {
        async searchText(): Promise<ReturnType<typeof ok>> { return ok({ matches: [{ path: 'src/app.ts', line: 1, text: 'login' }], truncated: false }); },
        async searchFiles(): Promise<ReturnType<typeof ok>> { return ok({ paths: ['src/app.ts'], truncated: false }); },
      },
      file: { async readFile(): Promise<ReturnType<typeof ok>> { return ok({ path: 'src/app.ts', content: 'export function login() {}\n', startLine: 1, endLine: 1, encoding: 'utf8' as const, byteLength: 28 }); } },
      git: { async status(): Promise<ReturnType<typeof ok>> { return ok({ entries: [] }); } },
    }, actor);

    const context = await registry.invoke('workspace_context', { query: 'login', workspaceId: 'workspace-1' });
    expect(context.isError).not.toBe(true);
    const stats = await registry.invoke('context_economy_stats', {});
    expect(stats.isError).not.toBe(true);
    expect(stats).toMatchObject({ structuredContent: { filesDiscovered: 1, filesDelivered: 1 } });
  });

  it('persists redacted session state and reports task execution unavailable truthfully', async () => {
    const directory = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-runtime-'));
    const statePath = path.join(directory, 'runtime.json');
    const first = new UpgradeRuntimeService({ runtimeStatePath: statePath }, actor);
    await first.execute('session_checkpoint', { summary: 'inspect logs', token: 'must-not-be-retained' });
    const second = new UpgradeRuntimeService({ runtimeStatePath: statePath }, actor);
    const resumed = await second.execute('session_context', {});
    expect(resumed).toMatchObject({ ok: true, value: { checkpoints: [{ summary: 'inspect logs' }] } });
    const task = await second.execute('task_create', { instruction: 'run tests' });
    expect(task).toMatchObject({
      ok: true,
      value: {
        tool: 'task_create', status: 'needs_setup', available: false, ready: false, executed: false,
        requirements: ['local shell task runtime'],
      },
    });
  });

  it('rejects task_create bound to a terminal goal before starting a shell task', async () => {
    const calls: unknown[] = [];
    const services = {
      capabilities: {
        async execute(tool: string, input: unknown): Promise<ReturnType<typeof ok>> {
          calls.push({ tool, input });
          return ok({ started: true });
        },
      },
      goals: {
        async getGoal() {
          return ok({ status: 'completed' });
        },
      },
    } as unknown as McpApplicationServices;
    const runtime = new UpgradeRuntimeService(services, actor);
    const taskTool = new ToolRegistry(services, actor).listAll().find((tool) => tool.name === 'task_create');
    expect(taskTool).toBeDefined();
    expect(taskTool?.parse({
      goalId: 'terminal-goal',
      executable: 'node.exe',
      goalLease: { goalId: 'terminal-goal', leaseToken: 'lease-token', leaseGeneration: 1 },
    })).toMatchObject({ ok: true });

    await expect(runtime.execute('task_create', { goalId: 'terminal-goal', executable: 'node.exe' }))
      .resolves.toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
    expect(calls).toEqual([]);
  });

  it('rejects an ambiguous task_create command string instead of treating the whole line as an executable path', async () => {
    const calls: unknown[] = [];
    const services = {
      capabilities: {
        async execute(tool: string, input: unknown): Promise<ReturnType<typeof ok>> {
          calls.push({ tool, input });
          return ok({ started: true });
        },
      },
    } as unknown as McpApplicationServices;
    const runtime = new UpgradeRuntimeService(services, actor);

    await expect(runtime.execute('task_create', { command: 'echo noop' }))
      .resolves.toMatchObject({
        ok: false,
        error: { code: 'INVALID_INPUT', message: expect.stringContaining('executable') },
      });
    expect(calls).toEqual([]);
  });

  it('bounds task_status output polling while task_result remains the full-result path', async () => {
    const calls: Array<{ tool: string; input: Record<string, unknown> }> = [];
    const longOutput = `prefix-${'x'.repeat(40_000)}-tail`;
    const services = {
      capabilities: {
        async execute(tool: string, input: Record<string, unknown>): Promise<ReturnType<typeof ok>> {
          calls.push({ tool, input });
          return ok({ task_id: 'task-1', state: 'running', stdout: longOutput });
        },
      },
    } as unknown as McpApplicationServices;
    const runtime = new UpgradeRuntimeService(services, actor);

    const status = await runtime.execute('task_status', { workspaceId: 'ws-1', taskId: 'task-1' });
    const result = await runtime.execute('task_result', { workspaceId: 'ws-1', taskId: 'task-1' });

    expect(status).toMatchObject({ ok: true, value: { status_output_truncated: true } });
    if (status.ok) {
      const value = status.value as Record<string, unknown>;
      expect(value.stdout).toHaveLength(32_768);
      expect(value.stdout).toEqual(expect.stringMatching(/-tail$/));
    }
    expect(result).toMatchObject({ ok: true, value: { stdout: longOutput } });

    expect(calls).toHaveLength(2);
    expect(calls[0]).toMatchObject({
      tool: 'shell',
      input: { operation: 'status', task_id: 'task-1', tail_lines: 80, include_stdout: true, include_stderr: true },
    });
    expect(calls[1]).toMatchObject({
      tool: 'shell',
      input: { operation: 'result', task_id: 'task-1', include_stdout: true, include_stderr: true },
    });
    expect(calls[1]?.input).not.toHaveProperty('tail_lines');
  });

  it('keeps Git worktree spawning path-scoped and dry-run first', async () => {
    const calls: unknown[] = [];
    const runtime = new UpgradeRuntimeService({
      platform: 'win32',
      git: {
        async run(_actor, request): Promise<ReturnType<typeof ok>> {
          calls.push(request);
          return ok({ exitCode: 0, stdout: 'worktree ready', stderr: '' });
        },
      },
    }, actor);

    await expect(runtime.execute('git_worktree_spawn', { workspaceId: 'ws-1', worktreePath: '.worktrees/agent-1', ref: 'main' })).resolves.toMatchObject({ ok: true, value: { dryRun: true, sideEffectsStarted: false } });
    await expect(runtime.execute('git_worktree_spawn', { workspaceId: 'ws-1', worktreePath: '..\\outside', ref: 'main', dryRun: false, userConfirmed: true })).resolves.toMatchObject({ ok: false, error: { code: 'PATH_OUTSIDE_WORKSPACE' } });
    await expect(runtime.execute('git_worktree_spawn', { workspaceId: 'ws-1', worktreePath: '.worktrees/agent-1', ref: 'main', dryRun: false })).resolves.toMatchObject({ ok: false, error: { code: 'PERMISSION_REQUIRED' } });
    await expect(runtime.execute('git_worktree_spawn', { workspaceId: 'ws-1', worktreePath: '.worktrees/agent-1', ref: 'main', dryRun: false, userConfirmed: true })).resolves.toMatchObject({ ok: true, value: { status: 'completed', sideEffectsStarted: true } });
    expect(calls).toEqual([{ workspaceId: 'ws-1', args: ['worktree', 'add', '--detach', '.worktrees/agent-1', 'main'] }]);

    await expect(runtime.execute('git_worktree_remove', { workspaceId: 'ws-1', worktreePath: '.worktrees/unknown' })).resolves.toMatchObject({ ok: false, error: { code: 'PROCESS_NOT_FOUND' } });
    await expect(runtime.execute('git_worktree_remove', { workspaceId: 'ws-1', worktreePath: '.worktrees/agent-1' })).resolves.toMatchObject({ ok: true, value: { dryRun: true } });
    await expect(runtime.execute('git_worktree_remove', { workspaceId: 'ws-1', worktreePath: '.worktrees/agent-1', dryRun: false })).resolves.toMatchObject({ ok: false, error: { code: 'PERMISSION_REQUIRED' } });
    await expect(runtime.execute('git_worktree_remove', { workspaceId: 'ws-1', worktreePath: '.worktrees/agent-1', dryRun: false, userConfirmed: true })).resolves.toMatchObject({ ok: true, value: { status: 'completed' } });
    expect(calls.at(-1)).toMatchObject({ args: ['worktree', 'remove', '.worktrees/agent-1'] });
    await expect(runtime.execute('git_worktree_remove', { workspaceId: 'ws-1', worktreePath: '.worktrees/agent-1', dryRun: false, userConfirmed: true })).resolves.toMatchObject({ ok: false, error: { code: 'PROCESS_NOT_FOUND' } });

    await expect(runtime.execute('git_worktree_spawn', {
      workspaceId: 'ws-1', worktreePath: 'E:\\outside\\agent-1', ref: 'main', dryRun: false,
    }, undefined, fullBypassAuthorization)).resolves.toMatchObject({ ok: true, value: { status: 'completed', worktreePath: 'E:/outside/agent-1' } });
    expect(calls.at(-1)).toMatchObject({ args: ['worktree', 'add', '--detach', 'E:/outside/agent-1', 'main'] });
  });

  it('uses POSIX worktree syntax without rewriting foreign Windows paths', async () => {
    const calls: unknown[] = [];
    const runtime = new UpgradeRuntimeService({
      platform: 'linux',
      git: {
        async run(_actor, request): Promise<ReturnType<typeof ok>> {
          calls.push(request);
          return ok({ exitCode: 0, stdout: 'worktree ready', stderr: '' });
        },
      },
    }, actor);

    await expect(runtime.execute('git_worktree_spawn', {
      workspaceId: 'ws-linux', worktreePath: '..\\outside', ref: 'main', dryRun: false, userConfirmed: true,
    })).resolves.toMatchObject({ ok: false, error: { code: 'INVALID_INPUT' } });
    await expect(runtime.execute('git_worktree_spawn', {
      workspaceId: 'ws-linux', worktreePath: '../outside', ref: 'main', dryRun: false, userConfirmed: true,
    })).resolves.toMatchObject({ ok: false, error: { code: 'PATH_OUTSIDE_WORKSPACE' } });
    await expect(runtime.execute('git_worktree_spawn', {
      workspaceId: 'ws-linux', worktreePath: '.worktrees/agent-1', ref: 'main', dryRun: false, userConfirmed: true,
    })).resolves.toMatchObject({ ok: true, value: { status: 'completed', worktreePath: '.worktrees/agent-1' } });
    expect(calls).toEqual([{ workspaceId: 'ws-linux', args: ['worktree', 'add', '--detach', '.worktrees/agent-1', 'main'] }]);
    await expect(runtime.execute('git_worktree_remove', {
      workspaceId: 'ws-linux', worktreePath: '.worktrees\\agent-1', dryRun: false, userConfirmed: true,
    })).resolves.toMatchObject({ ok: false, error: { code: 'INVALID_INPUT' } });
  });

  it('validates persisted project profiles with the same rules as new profiles', async () => {
    let persisted = '{"ponytail":{"mode":"inherit"}}';
    const runtime = new UpgradeRuntimeService({
      file: {
        async readFile() {
          return ok({ path: '.lnwjud/project-profile.json', content: persisted, startLine: 1, endLine: 1, encoding: 'utf8', byteLength: Buffer.byteLength(persisted) });
        },
        async writeFile(): Promise<ReturnType<typeof ok>> { return ok({ path: '.lnwjud/project-profile.json' }); },
      } as McpApplicationServices['file'],
    }, actor);

    await expect(runtime.execute('project_profile_set', {
      workspaceId: 'workspace-1', profile: { language: 'typescript', ponytail: { mode: 'full' } },
    })).resolves.toMatchObject({
      ok: true, value: { dryRun: true, executed: false, profile: { ponytail: { mode: 'full' } } },
    });
    await expect(runtime.execute('project_profile_set', {
      workspaceId: 'workspace-1', profile: { ponytail: { mode: 'inherit' } },
    })).resolves.toMatchObject({ ok: false, error: { code: 'INVALID_INPUT' } });
    await expect(runtime.execute('project_profile_set', {
      workspaceId: 'workspace-1', profile: { ponytail: 'full' },
    })).resolves.toMatchObject({ ok: false, error: { code: 'INVALID_INPUT' } });
    await expect(runtime.execute('project_profile_get', { workspaceId: 'workspace-1' }))
      .resolves.toMatchObject({ ok: false, error: { code: 'INVALID_INPUT' } });
    persisted = '{"language":"typescript","custom":{"kept":true},"ponytail":{"mode":"full"}}';
    await expect(runtime.execute('project_profile_get', { workspaceId: 'workspace-1' }))
      .resolves.toMatchObject({ ok: true, value: { profile: { language: 'typescript', custom: { kept: true }, ponytail: { mode: 'full' } } } });
    persisted = '{"language":"typescript"}';
    await expect(runtime.execute('project_profile_get', { workspaceId: 'workspace-1' }))
      .resolves.toMatchObject({ ok: true, value: { profile: { language: 'typescript' } } });
  });

  it('uses trusted Full Bypass for inner always-confirm upgrade mutations', async () => {
    const runtime = new UpgradeRuntimeService({}, actor);
    await runtime.execute('hook_register', { name: 'audit', event: 'beforeTool' });

    await expect(runtime.execute('hook_remove', { name: 'audit' }, undefined, fullBypassAuthorization))
      .resolves.toMatchObject({ ok: true, value: { removed: true } });
    await expect(runtime.execute('permission_check', { action: 'filesystem.delete' }, undefined, fullBypassAuthorization))
      .resolves.toMatchObject({ ok: true, value: { decision: 'unknown', advisory: true, sideEffectsStarted: false } });
    await expect(runtime.execute('permission_profile', {}, undefined, fullBypassAuthorization))
      .resolves.toMatchObject({ ok: false, error: { code: 'INTERNAL_ERROR', message: 'Host permission profile is unavailable' } });
  });

  it('routes PowerPoint and Outlook upgrade tools into the Office capability', async () => {
    const calls: Record<string, unknown>[] = [];
    const runtime = new UpgradeRuntimeService({
      platform: 'win32',
      capabilities: {
        async execute(tool: string, request: Record<string, unknown>): Promise<ReturnType<typeof ok>> {
          expect(tool).toBe('office');
          calls.push(request);
          return ok({ app: request.app, action: request.action, ok: true });
        },
      },
      file: {
        async prepareExternalFileMutation(_actor, _workspaceId, request): Promise<ReturnType<typeof ok>> {
          return ok({
            sourcePaths: [...(request.sourcePaths ?? [])],
            targetPath: request.targetPath,
            targetRelativePath: 'copy.pptx',
            replacementBackup: { recoveryId: 'backup-1', recoveryPath: 'C:\\recovery\\backup-1\\payload' },
          });
        },
      } as McpApplicationServices['file'],
    }, actor);

    await expect(runtime.execute('office_ppt', { action: 'read', file_path: 'C:\\work\\deck.pptx' })).resolves.toMatchObject({
      ok: true, value: { executed: true, action: 'read' },
    });
    await expect(runtime.execute('office_ppt', { action: 'save_as', file_path: 'C:\\work\\deck.pptx', target_path: 'C:\\work\\copy.pptx' })).resolves.toMatchObject({
      ok: true, value: { dryRun: true, executed: false },
    });
    await expect(runtime.execute('office_ppt', {
      workspaceId: 'ws-1', action: 'save_as', file_path: 'C:\\work\\deck.pptx', target_path: 'C:\\work\\copy.pptx', dryRun: false, userConfirmed: true,
    })).resolves.toMatchObject({
      ok: true,
      value: { dryRun: false, executed: true, replacementBackup: { recoveryId: 'backup-1' } },
    });
    await expect(runtime.execute('office_outlook', { action: 'list_messages', folder: '\\Mailbox\\Inbox', max_messages: 250 })).resolves.toMatchObject({
      ok: true, value: { available: true, action: 'list_messages' },
    });
    expect(calls).toEqual([
      { app: 'powerpoint', action: 'read', file_path: 'C:\\work\\deck.pptx' },
      { app: 'powerpoint', action: 'save_as', file_path: 'C:\\work\\deck.pptx', target_path: 'C:\\work\\copy.pptx', userConfirmed: true },
      { app: 'outlook', action: 'list_messages', folder: '\\Mailbox\\Inbox', max_messages: 100, timeout_seconds: 60 },
    ]);
  });

  it('keeps the 50-prompt routing golden set in the top-20 with a local p95 budget', async () => {
    const templates = [
      ['run a Linux WSL developer command', 'wsl_exec'],
      ['capture a numbered native UI observation', 'vision_annotated_capture'],
      ['control a native desktop app with mouse and keyboard', 'computer_use'],
      ['read Thai and English text with offline OCR', 'vision'],
      ['detonate an artifact offline in Windows Sandbox', 'sandbox_exec'],
      ['watch an allowlisted ETW event provider', 'event_watch'],
      ['show TypeScript compiler diagnostics from LSP', 'lsp_diagnostics'],
      ['rename a symbol with a cross-file LSP edit plan', 'lsp_rename'],
      ['attach to an owned DAP debug adapter', 'debug_attach'],
      ['step the debugger and inspect locals', 'debug_step'],
      ['spawn an isolated Git worktree', 'git_worktree_spawn'],
      ['inspect the local database schema', 'db_inspect'],
      ['run a bounded local SQL database query', 'db_query'],
      ['create a PowerPoint slide through Office', 'office_ppt'],
      ['draft an Outlook message through Office', 'office_outlook'],
      ['extract tables from a PDF', 'pdf_extract_tables'],
      ['merge DOCX documents after approval', 'docx_merge'],
      ['plan a safe reversible self-healing fix', 'self_heal_plan'],
      ['import a compatible local agent skill', 'skills_import'],
      ['plan an owned parallel agent swarm', 'agent_swarm_run'],
      ['discover connected MCP servers in the hub', 'mcp_hub'],
      ['run a bounded shell process', 'shell'],
      ['act on a revalidated marked UI control', 'ui_target_action'],
      ['translate a registered Windows path to WSL', 'wsl_fs'],
      ['inspect context economy telemetry', 'context_economy_stats'],
      ['discover project tests', 'discover_tests'],
    ] as const;
    const golden = Array.from({ length: 50 }, (_, index) => ({ query: `${templates[index % templates.length]![0]} ${index}`, target: templates[index % templates.length]![1] }));
    const runtime = new UpgradeRuntimeService({}, actor);
    const latencies: number[] = [];
    for (const prompt of golden) {
      const started = performance.now();
      const result = await runtime.execute('tool_dynamic_filter', { query: prompt.query, limit: 20 });
      latencies.push(performance.now() - started);
      expect(result).toMatchObject({ ok: true, value: { rankedCandidates: expect.any(Array), primitiveToolsRemainAvailable: true } });
      if (result.ok) expect(result.value.rankedCandidates.map((candidate) => candidate.name)).toContain(prompt.target);
    }
    const sorted = [...latencies].sort((left, right) => left - right);
    const p95 = sorted[Math.min(sorted.length - 1, Math.ceil(sorted.length * 0.95) - 1)] ?? Number.POSITIVE_INFINITY;
    expect(p95).toBeLessThan(50);
  });

describe('self-healing (Wave 8)', () => {
  it('plans a safe rebuild while retaining old running tasks for explicit review', async () => {
    const staleStart = new Date(Date.now() - 48 * 60 * 60 * 1_000).toISOString();
    const runtime = new UpgradeRuntimeService({
      workspaceIndex: {
        async status(): Promise<ReturnType<typeof ok>> { return ok({ indexed: false, snapshot: null }); },
        async indexWorkspace(): Promise<ReturnType<typeof ok>> { return ok({ entries: [] }); },
      },
      capabilities: {
        async execute(_tool: string, request: { operation?: string }): Promise<ReturnType<typeof ok>> {
          if (request.operation === 'list') {
            return ok({ tasks: [
              { task_id: 'stale-1', state: 'running', durable: true, started_at: staleStart },
              { task_id: 'fresh-1', state: 'running', durable: true, started_at: new Date().toISOString() },
              { task_id: 'done-1', state: 'completed', durable: true, started_at: staleStart },
            ] });
          }
          expect(request.operation).toBe('cancel');
          return ok({ task_id: request.task_id, state: 'cancelled' });
        },
      },
    }, actor);

    const plan = await runtime.execute('self_heal_plan', { workspaceId: 'ws-1' });
    expect(plan).toMatchObject({ ok: true, value: {
      tool: 'self_heal_plan', applied: false, planId: expect.any(String), mutationRequired: false, automaticDestructiveRetry: false,
      evidence: { index: { indexed: false }, durableTasks: { total: 3, running: 2 } },
      safeReversibleFixes: [
        expect.objectContaining({ id: 'reindex-workspace', kind: 'reindex_workspace', requiresConfirmation: false }),
      ],
      manualIssues: [expect.objectContaining({ taskId: 'stale-1' }), expect.objectContaining({ taskId: 'fresh-1' })],
    } });

    await expect(runtime.execute('self_heal_apply', { workspaceId: 'ws-1' })).resolves.toMatchObject({ ok: true, value: { dryRun: true, applied: [] } });
    await expect(runtime.execute('self_heal_apply', { workspaceId: 'ws-1', dryRun: false })).resolves.toMatchObject({ ok: false, error: { code: 'PERMISSION_REQUIRED' } });
    await expect(runtime.execute('self_heal_apply', { workspaceId: 'ws-1', dryRun: false, userConfirmed: true })).resolves.toMatchObject({ ok: false, error: { code: 'PERMISSION_REQUIRED' } });
    if (!plan.ok) throw new Error('plan should be available');
    const planId = String((plan.value as { planId: string }).planId);
    const applied = await runtime.execute('self_heal_apply', { workspaceId: 'ws-1', planId, dryRun: false, userConfirmed: true, fixIds: ['reindex-workspace'] });
    expect(applied).toMatchObject({ ok: true, value: {
      dryRun: false, automaticDestructiveRetry: false,
      applied: [expect.objectContaining({ id: 'reindex-workspace', ok: true })],
    } });
  });

  it('reports an empty plan with partial observations when providers are absent', async () => {
    const runtime = new UpgradeRuntimeService({}, actor);
    const plan = await runtime.execute('self_heal_plan', {});
    expect(plan).toMatchObject({ ok: true, value: { safeReversibleFixes: [], mutationRequired: false, observationState: 'partial' } });
  });
});
});
