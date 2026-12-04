import { describe, expect, it } from 'vitest';
import { err, type Result } from '@lnwjud/domain';
import { UPGRADE_TOOL_CATALOG } from './upgrade-catalog.js';
import { ToolRegistry } from './tool-registry.js';
import { withNativeDiagnosticFixture } from './native-diagnostic-test-fixture.js';
import {
  PHASE_5_TO_18_TOOL_RUNTIME_FIXTURES,
  PHASE_19_TO_33_TOOL_RUNTIME_FIXTURES,
  PHASE_34_TO_46_TOOL_RUNTIME_FIXTURES,
  NATIVE_AUTOMATION_TOOL_RUNTIME_FIXTURES,
  TOOL_RUNTIME_FIXTURES,
  type ToolRuntimeFixture,
} from './tool-runtime-fixtures.js';
import type { McpApplicationServices } from './tools/tool-types.js';
import { createRuntimeSuccessServices as successServices, runtimeRecord as record } from './tool-runtime-test-harness.js';

const actor = { clientId: 'runtime-contract-test', clientName: 'runtime-contract-test' };

const PHASE_5_TO_18_TOOL_NAMES = UPGRADE_TOOL_CATALOG
  .filter((entry) => entry.phase >= 5 && entry.phase <= 18)
  .map((entry) => entry.name)
  .sort();

const PHASE_19_TO_33_TOOL_NAMES = UPGRADE_TOOL_CATALOG
  .filter((entry) => entry.phase >= 19 && entry.phase <= 33)
  .map((entry) => entry.name)
  .sort();

const PHASE_34_TO_46_TOOL_NAMES = UPGRADE_TOOL_CATALOG
  .filter((entry) => entry.phase >= 34 && entry.phase <= 46)
  .map((entry) => entry.name)
  .sort();

const NATIVE_AUTOMATION_TOOL_NAMES = UPGRADE_TOOL_CATALOG
  .filter((entry) => entry.phase === 49)
  .map((entry) => entry.name)
  .sort();

const COMPOUND_CONTEXT_TOOL_NAMES = [
  'debug_context', 'review_context', 'change_context', 'symbol_context',
  'test_context', 'git_context', 'frontend_context', 'backend_context',
] as const;

async function executeDefinition(
  registry: ToolRegistry,
  name: string,
  input: Readonly<Record<string, unknown>>,
): Promise<Result<unknown>> {
  const tool = registry.listAll().find((candidate) => candidate.name === name);
  expect(tool, `missing ${name}`).toBeDefined();
  if (tool === undefined) throw new Error(`missing ${name}`);
  const parsed = tool.parse(input);
  expect(parsed, `${name} representative input`).toMatchObject({ ok: true });
  if (!parsed.ok) throw new Error(`${name} representative input did not parse`);
  return withNativeDiagnosticFixture(name, () => tool.execute(parsed.value, new AbortController().signal));
}

async function preparedInput(
  registry: ToolRegistry,
  name: string,
  fixture: ToolRuntimeFixture,
): Promise<Readonly<Record<string, unknown>>> {
  switch (fixture.prepare) {
    case 'workspace_context': {
      const result = await executeDefinition(registry, 'workspace_context', { workspaceId: 'workspace-1', query: 'smoke', pageSize: 1 });
      if (!result.ok) throw new Error(result.error.message);
      return { continuationToken: record(result.value).continuationToken };
    }
    case 'workspace_full_scan': {
      const result = await executeDefinition(registry, 'workspace_full_scan', { workspaceId: 'workspace-1', pageSize: 1 });
      if (!result.ok) throw new Error(result.error.message);
      return { continuationToken: record(result.value).continuationToken };
    }
    case 'read_file_page': {
      const result = await executeDefinition(registry, 'read_file_page', { workspaceId: 'workspace-1', path: 'paged.txt', pageSize: 1 });
      if (!result.ok) throw new Error(result.error.message);
      return { continuationToken: record(result.value).continuationToken };
    }
    case 'vision_annotated_capture': {
      const result = await executeDefinition(registry, 'vision_annotated_capture', { workspaceId: 'workspace-1', capture: 'display' });
      if (!result.ok) throw new Error(result.error.message);
      const observation = record(result.value);
      return { workspaceId: 'workspace-1', observationId: observation.observationId, observationHash: observation.observationHash, markId: 'm1', action: 'click', userConfirmed: true };
    }
    case 'hook_register':
      await executeDefinition(registry, 'hook_register', { name: 'runtime-contract', event: 'beforeTool' });
      return fixture.input;
    case 'session_checkpoint':
      await executeDefinition(registry, 'session_checkpoint', { summary: 'prepared checkpoint' });
      return fixture.input;
    case 'git_worktree_spawn': {
      const result = await executeDefinition(registry, 'git_worktree_spawn', {
        workspaceId: 'workspace-1', worktreePath: '.worktrees/runtime-contract', ref: 'HEAD', dryRun: false, userConfirmed: true,
      });
      if (!result.ok) throw new Error(result.error.message);
      return fixture.input;
    }
    case 'ecc_memory_save': {
      const result = await executeDefinition(registry, 'ecc_memory_save', {
        workspaceId: 'ecc-workspace', title: 'Runtime contract memory', body: 'runtime contract memory body', kind: 'note', sourceHarness: 'lnwjud-test',
      });
      if (!result.ok) throw new Error(result.error.message);
      const memory = record(record(result.value).memory);
      const id = typeof memory.id === 'string' ? memory.id : undefined;
      if (id === undefined) throw new Error('ecc_memory_save preparation did not return a memory id');
      return { ...fixture.input, workspaceId: 'ecc-workspace', id };
    }
    case 'cache_seed':
      return fixture.input;
    case undefined:
      return fixture.input;
  }
}

async function cacheGeneration(registry: ToolRegistry): Promise<number> {
  const result = await executeDefinition(registry, 'cache_stats', {});
  if (!result.ok) throw new Error(result.error.message);
  const generation = record(result.value).generation;
  return typeof generation === 'number' ? generation : 0;
}

describe('tool runtime delivery contract', () => {
  it('tracks an exact runtime fixture for every first-party definition', () => {
    const registry = new ToolRegistry({ eccEnabledProvider: (): boolean => true }, actor, { ponytailModeProvider: (): 'off' => 'off' });
    expect(PHASE_5_TO_18_TOOL_NAMES).toHaveLength(53);
    expect(PHASE_19_TO_33_TOOL_NAMES).toHaveLength(46);
    expect(PHASE_34_TO_46_TOOL_NAMES).toHaveLength(56);
    expect(NATIVE_AUTOMATION_TOOL_NAMES).toHaveLength(6);
    expect(Object.keys(PHASE_5_TO_18_TOOL_RUNTIME_FIXTURES).sort()).toEqual(PHASE_5_TO_18_TOOL_NAMES);
    expect(Object.keys(PHASE_19_TO_33_TOOL_RUNTIME_FIXTURES).sort()).toEqual(PHASE_19_TO_33_TOOL_NAMES);
    expect(Object.keys(PHASE_34_TO_46_TOOL_RUNTIME_FIXTURES).sort()).toEqual(PHASE_34_TO_46_TOOL_NAMES);
    expect(Object.keys(NATIVE_AUTOMATION_TOOL_RUNTIME_FIXTURES).sort()).toEqual(NATIVE_AUTOMATION_TOOL_NAMES);
    expect(Object.keys(TOOL_RUNTIME_FIXTURES).sort()).toEqual(registry.listAll().map((definition) => definition.name).sort());
    expect(Object.keys(TOOL_RUNTIME_FIXTURES)).toHaveLength(registry.listAll().length);
  });

  it('keeps complete inventory separate from currently advertised tools', () => {
    const registry = new ToolRegistry({}, actor);
    const allNames = registry.listAll().map((tool) => tool.name);
    const advertisedNames = registry.list().map((tool) => tool.name);

    expect(allNames).toEqual(expect.arrayContaining([
      'codex_status', 'codex_run', 'codex_task_list', 'codex_task_status', 'codex_task_logs', 'codex_stop',
      'agent_swarm_run', 'plugin_install', 'plugin_list', 'plugin_enable', 'plugin_disable', 'plugin_remove',
    ]));
    expect(advertisedNames).not.toContain('codex_status');
    expect(advertisedNames).not.toContain('agent_swarm_run');
    expect(advertisedNames).not.toContain('delegate');
    expect(advertisedNames).not.toContain('parallel_delegate');
    expect(allNames.some((name) => name.startsWith('ecc_') || name === 'ponytail_session')).toBe(false);
    for (const pluginName of ['plugin_install', 'plugin_list', 'plugin_enable', 'plugin_disable', 'plugin_remove']) {
      expect(advertisedNames).toContain(pluginName);
    }
  });

  it('assigns an explicit delivery state to every upgrade definition', () => {
    expect(UPGRADE_TOOL_CATALOG.every((entry) => (
      entry.deliveryState === 'operational'
      || entry.deliveryState === 'dependency_gated'
      || entry.deliveryState === 'feature_disabled'
      || entry.deliveryState === 'planned'
    ))).toBe(true);
  });

  it('advertises plugin registry operations as operational runtime tools', () => {
    const pluginEntries = UPGRADE_TOOL_CATALOG.filter((entry) => entry.phase === 16);
    expect(pluginEntries).toHaveLength(5);
    expect(pluginEntries.every((entry) => entry.deliveryState === 'operational')).toBe(true);
    expect(pluginEntries.every((entry) => entry.requirements === undefined || entry.requirements.length === 0)).toBe(true);
  });

  it.each(COMPOUND_CONTEXT_TOOL_NAMES)('%s reports each missing backing service truthfully', async (name) => {
    for (const [missingService, requirement] of [
      ['search', 'workspace search service'],
      ['file', 'workspace file service'],
    ] as const) {
      const calls: string[] = [];
      const services = { ...successServices(calls), [missingService]: undefined } as McpApplicationServices;
      const registry = new ToolRegistry(services, actor, { codexToolsEnabled: true });
      const result = await executeDefinition(registry, name, { workspaceId: 'workspace-1', query: 'smoke' });
      expect(result, `${name} without ${missingService}`).toMatchObject({
        ok: true,
        value: {
          tool: name,
          status: 'needs_setup',
          available: false,
          ready: false,
          executed: false,
          requirements: [requirement],
        },
      });
    }

    const allMissing = await executeDefinition(
      new ToolRegistry({}, actor, { codexToolsEnabled: true }),
      name,
      { workspaceId: 'workspace-1', query: 'smoke' },
    );
    expect(allMissing).toMatchObject({
      ok: true,
      value: {
        requirements: ['workspace search service', 'workspace file service'],
      },
    });
  });

  it.each(COMPOUND_CONTEXT_TOOL_NAMES)('%s preserves useful context without a Git provider', async (name) => {
    const services = { ...successServices([]), git: undefined } as McpApplicationServices;
    const result = await executeDefinition(new ToolRegistry(services, actor), name, { workspaceId: 'workspace-1', query: 'smoke' });
    expect(result).toMatchObject({ ok: true, value: { tool: name, ready: false, status: 'partial', context: { files: expect.any(Array) },
      context_observation: { status: 'partial' }, git: null, git_observation: { status: 'unavailable' } } });
  });

  it('keeps compound-context evidence when independent search or Git providers fail', async () => {
    const calls: string[] = [];
    const serviceFailure = { code: 'INTERNAL_ERROR' as const, message: 'runtime contract service failure', recoverable: true };
    const failingSearch = {
      async searchText() { calls.push('search.searchText'); return err(serviceFailure); },
      async searchFiles() { calls.push('search.searchFiles'); return err(serviceFailure); },
    } as unknown as NonNullable<McpApplicationServices['search']>;
    const searchRegistry = new ToolRegistry({ ...successServices(calls), search: failingSearch }, actor, { codexToolsEnabled: true });
    const searchResult = await executeDefinition(searchRegistry, 'debug_context', { workspaceId: 'workspace-1', query: 'smoke' });
    expect(searchResult).toMatchObject({ ok: true, value: { status: 'partial', ready: false, context: { files: [], completeness: 'partial' },
      context_observation: { status: 'partial', errors: [{ code: 'INTERNAL_ERROR' }] }, git: { entries: expect.any(Array) }, git_observation: { status: 'ready' } } });
    expect(JSON.stringify(searchResult)).not.toContain(serviceFailure.message);

    const failingGit = {
      async status() { calls.push('git.status'); return err(serviceFailure); },
    } as unknown as NonNullable<McpApplicationServices['git']>;
    const gitRegistry = new ToolRegistry({ ...successServices(calls), git: failingGit }, actor, { codexToolsEnabled: true });
    const gitResult = await executeDefinition(gitRegistry, 'debug_context', { workspaceId: 'workspace-1', query: 'smoke' });
    expect(gitResult).toMatchObject({ ok: true, value: { status: 'partial', ready: false, context: { files: expect.any(Array) },
      context_observation: { status: 'partial' }, git: null, git_observation: { status: 'unavailable', errors: [{ code: 'INTERNAL_ERROR' }] } } });
    expect(JSON.stringify(gitResult)).not.toContain(serviceFailure.message);
  });

  it.each(['throw', 'malformed'])('keeps compound-context data while marking %s Git observations unknown', async (mode) => {
    const git = { async status() { if (mode === 'throw') throw new Error('secret=do-not-publish'); return { ok: true, value: { entries: 'malformed-secret' } }; } } as unknown as NonNullable<McpApplicationServices['git']>;
    const result = await executeDefinition(new ToolRegistry({ ...successServices([]), git }, actor), 'debug_context', { workspaceId: 'workspace-1', query: 'smoke' });
    expect(result).toMatchObject({ ok: true, value: { status: 'partial', ready: false, git: null, git_observation: { status: 'unknown' }, context: { files: expect.any(Array) } } });
    expect(JSON.stringify(result)).not.toContain('do-not-publish');
    expect(JSON.stringify(result)).not.toContain('malformed-secret');
  });

  it.each(Object.entries(TOOL_RUNTIME_FIXTURES))('%s produces its declared runtime evidence', async (name, fixture) => {
    const calls: string[] = [];
    const registry = new ToolRegistry({ ...successServices(calls), eccEnabledProvider: (): boolean => true }, actor, { codexToolsEnabled: true, ponytailModeProvider: (): 'off' => 'off' });
    const input = await preparedInput(registry, name, fixture);
    const generationBefore = fixture.prepare === 'cache_seed' ? await cacheGeneration(registry) : undefined;
    const callsBefore = calls.length;
    const result = await executeDefinition(registry, name, input);

    expect(result, `${name} runtime result`).toMatchObject({ ok: true });
    if (!result.ok) return;

    if (fixture.evidence.kind === 'service_dispatch') {
      expect(calls.slice(callsBefore), `${name} returned success without ${fixture.evidence.serviceCall}`).toContain(fixture.evidence.serviceCall);
      return;
    }

    const output = record(result.value);
    if (fixture.evidence.kind === 'truthful_unavailable') {
      expect(output).toMatchObject({
        status: fixture.evidence.unavailableStatus,
        available: false,
        ready: false,
        executed: false,
        requirements: expect.any(Array),
      });
      expect(output.requirements).not.toHaveLength(0);
      expect(calls).toHaveLength(callsBefore);
      return;
    }

    const oracle = fixture.oracle;
    expect(oracle, `${name} deterministic fixture lacks an output/state oracle`).toBeDefined();
    if (oracle === undefined) return;
    expect(output, `${name} did not produce its tool-specific deterministic output`).toMatchObject(oracle.expected);
    for (const key of oracle.requiredKeys ?? []) expect(output, `${name} omitted ${key}`).toHaveProperty(key);
    expect(calls, `${name} deterministic operation dispatched a backing service`).toHaveLength(callsBefore);

    if (oracle.alternate !== undefined) {
      const alternate = await executeDefinition(registry, name, oracle.alternate.input);
      expect(alternate).toMatchObject({ ok: true });
      if (alternate.ok) expect(record(alternate.value)).toMatchObject(oracle.alternate.expected);
    }

    if (oracle.state === 'cache_generation') {
      expect(generationBefore).toBeTypeOf('number');
      expect(await cacheGeneration(registry)).toBeGreaterThan(generationBefore ?? -1);
    }
    if (oracle.state === 'hook_registered' || oracle.state === 'hook_removed') {
      const listed = await executeDefinition(registry, 'hook_list', {});
      expect(listed).toMatchObject({ ok: true });
      const hooks = listed.ok && Array.isArray(record(listed.value).hooks) ? record(listed.value).hooks : [];
      if (oracle.state === 'hook_registered') expect(hooks).toEqual(expect.arrayContaining([{ name: 'runtime-contract', event: 'beforeTool' }]));
      else expect(hooks).not.toEqual(expect.arrayContaining([{ name: 'runtime-contract', event: 'beforeTool' }]));
    }
    if (oracle.state === 'session_checkpoint') {
      const history = await executeDefinition(registry, 'session_history', {});
      expect(history).toMatchObject({ ok: true });
      const checkpointValue = history.ok ? record(history.value).checkpoints : undefined;
      const checkpoints: unknown[] = Array.isArray(checkpointValue) ? checkpointValue : [];
      expect(checkpoints.length).toBeGreaterThan(0);
      expect(checkpoints.every((checkpoint) => (
        typeof checkpoint === 'object' && checkpoint !== null
        && typeof record(checkpoint).id === 'string'
        && typeof record(checkpoint).summary === 'string'
      ))).toBe(true);
    }
  }, 35_000);

  it.each(Object.entries(PHASE_5_TO_18_TOOL_RUNTIME_FIXTURES).filter(([, fixture]) => fixture.evidence.kind === 'service_dispatch'))(
    '%s reports needs_setup instead of successful placeholder data when its service is absent',
    async (name, fixture) => {
      const registry = new ToolRegistry({}, actor, { codexToolsEnabled: true });
      const result = await executeDefinition(registry, name, fixture.input);
      expect(result).toMatchObject({
        ok: true,
        value: {
          tool: name,
          status: 'needs_setup',
          available: false,
          ready: false,
          executed: false,
          requirements: expect.any(Array),
        },
      });
      if (result.ok) expect(record(result.value).requirements).not.toHaveLength(0);
    },
  );
});
