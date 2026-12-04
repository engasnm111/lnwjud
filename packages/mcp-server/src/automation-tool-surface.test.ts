import { describe, expect, it, vi } from 'vitest';
import { ok } from '@lnwjud/domain';
import { AUTOMATION_TOOL_NAMES } from './tools/automation-tools.js';
import { ToolRegistry, type McpApplicationServices } from './tool-registry.js';

const actor = { clientId: 'automation-owner', clientName: 'Automation owner', sessionId: 'session-a' };

describe('public automation tool surface', () => {
  it('appends six public tools after the unchanged base and batch surface', () => {
    const names = new ToolRegistry({}, actor).listAll().map((tool) => tool.name);
    expect(names.slice(-AUTOMATION_TOOL_NAMES.length)).toEqual([...AUTOMATION_TOOL_NAMES]);
    expect(names.at(-(AUTOMATION_TOOL_NAMES.length + 1))).toBe('tool_batch');
    expect(names.filter((name) => name.startsWith('automation_'))).toEqual([...AUTOMATION_TOOL_NAMES]);
    expect(names).not.toEqual(expect.arrayContaining([
      'automation_observe', 'automation_verify', 'automation_resolve', 'automation_recover',
    ]));
  });

  it('keeps automation out of generic batch dispatch', async () => {
    const status = vi.fn(async () => ok({ status: 'active' }));
    const registry = new ToolRegistry({ automation: { status } as unknown as NonNullable<McpApplicationServices['automation']> }, actor);
    const response = await registry.invoke('tool_batch', {
      calls: [{ id: 'read-run', tool: 'automation_status', arguments: { workspaceId: 'workspace-1', runId: 'run-1' } }],
    });
    expect(response.isError).toBe(true);
    expect(JSON.stringify(response.structuredContent)).toContain('not eligible for tool_batch');
    expect(status).not.toHaveBeenCalled();
  });

  it('dispatches automation with an explicit Goal and preserves the current run revision', async () => {
    const createRun = vi.fn(async () => ok({ run: { id: 'run-1' } }));
    const status = vi.fn(async () => ok({ run: { id: 'run-1' } }));
    const advance = vi.fn(async () => ok({ run: { id: 'run-1', revision: 8 } }));
    const services = {
      automation: { createRun, status, advance },
    } as unknown as McpApplicationServices;
    const registry = new ToolRegistry(services, actor, {
      authorizationModeProvider: (): 'full_bypass' => 'full_bypass',
      activeWorkspaceScopeProvider: async (): Promise<{ workspaceId: string; rootPath: string }> => ({ workspaceId: 'workspace-1', rootPath: 'E:\\project' }),
    });
    const mutation = {
      workspaceId: 'workspace-1', goalId: 'goal-1',
      plan: { milestones: [{
        id: 'build', title: 'Build', goalStepId: 'build', dependsOn: [], provider: 'shell', role: 'blocking_job', cancelWithGoal: true,
        dispatch: { executable: 'node', arguments: ['--version'], cwd: 'E:\\project', timeoutSeconds: 60, maxOutputBytes: 1024, includeStdout: false, includeStderr: true },
        verification: [{ id: 'exit', kind: 'command_exit', expectedExitCode: 0 }],
      }] },
    };

    const missing = await registry.invoke('automation_create', { ...mutation, goalId: undefined });
    expect(missing).toMatchObject({ isError: true, structuredContent: { error: { code: 'INVALID_INPUT' } } });
    expect(createRun).not.toHaveBeenCalled();

    const valid = await registry.invoke('automation_create', mutation);
    expect(valid.isError).not.toBe(true);
    expect(createRun).toHaveBeenCalledWith(actor, mutation);

    const request = { workspaceId: 'workspace-1', goalId: 'goal-1', runId: 'run-1', expectedRevision: 7 };
    const result = await registry.invoke('automation_run', request);
    expect(result.isError).not.toBe(true);
    expect(advance).toHaveBeenCalledWith(actor, request);

    const read = await registry.invoke('automation_status', { workspaceId: 'workspace-1', runId: 'run-1' });
    expect(read.isError).not.toBe(true);
    expect(status).toHaveBeenCalledTimes(1);
  });
});
