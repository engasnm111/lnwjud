import { afterEach, describe, expect, it, vi } from 'vitest';
import { appError, err, ok } from '@lnwjud/domain';
import { permissionProfiles } from '@lnwjud/permissions';
import { ToolRegistry, type McpApplicationServices } from './tool-registry.js';

const actor = { clientId: 'client-1', clientName: 'test', sessionId: 'session-a' };

describe('workspace operations with a scheduled goal', () => {
  afterEach(() => { vi.useRealTimers(); });

  function fixture(): {
    registry: ToolRegistry;
    workspaceWriterLease: Record<'begin' | 'heartbeat' | 'end', ReturnType<typeof vi.fn>>;
    start: ReturnType<typeof vi.fn>;
    writeFile: ReturnType<typeof vi.fn>;
    run: () => ReturnType<ToolRegistry['invoke']>;
  } {
    const workspaceWriterLease = {
      begin: vi.fn().mockResolvedValue(ok({ required: true, generation: 3 })),
      heartbeat: vi.fn().mockResolvedValue(undefined),
      end: vi.fn().mockResolvedValue(undefined),
    };
    const start = vi.fn().mockResolvedValue(ok({ processId: 'process-1' }));
    const writeFile = vi.fn().mockResolvedValue(ok({ path: 'src/file.ts', bytesWritten: 1 }));
    const services = {
      workspaceWriterLease, process: { start }, file: { writeFile },
    } as unknown as McpApplicationServices;
    const registry = new ToolRegistry(services, actor, {
      profileProvider: (): typeof permissionProfiles.full => permissionProfiles.full,
      maxToolDurationMs: 100,
    });
    const run = (): ReturnType<ToolRegistry['invoke']> => registry.invoke('process_start', {
      workspaceId: 'workspace-1', executable: 'node', args: ['--version'],
    });
    return { registry, workspaceWriterLease, start, writeFile, run };
  }

  it('runs authorized writes without scheduler credentials', async () => {
    const { registry, workspaceWriterLease, writeFile } = fixture();
    const response = await registry.invoke('write_file', {
      workspaceId: 'workspace-1', path: 'src/file.ts', content: 'x',
    });
    expect(response.isError).not.toBe(true);
    expect(writeFile).toHaveBeenCalledOnce();
    expect(workspaceWriterLease.begin).toHaveBeenCalledOnce();
    expect(workspaceWriterLease.end).toHaveBeenCalledOnce();
  });

  it('preserves managed-writer admission before a process can start', async () => {
    const { run, start, workspaceWriterLease } = fixture();
    workspaceWriterLease.begin.mockResolvedValue(err(appError('CONFLICT', 'Writer is already owned', true)));
    const response = await run();
    expect(response.structuredContent).toMatchObject({ error: { code: 'CONFLICT', message: 'Writer is already owned' } });
    expect(start).not.toHaveBeenCalled();
    expect(workspaceWriterLease.end).not.toHaveBeenCalled();
  });

  it('retains managed-writer ownership until the underlying process invocation settles', async () => {
    vi.useFakeTimers();
    const { run, start, workspaceWriterLease } = fixture();
    let settle!: () => void;
    start.mockImplementation(() => new Promise((resolve) => { settle = (): void => resolve(ok({ processId: 'process-1' })); }));
    const invocation = run();
    await vi.advanceTimersByTimeAsync(100);
    expect((await invocation).structuredContent).toMatchObject({ error: { code: 'PROCESS_TIMEOUT' } });
    expect(start).toHaveBeenCalledOnce();
    expect(workspaceWriterLease.end).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(20_000);
    expect(workspaceWriterLease.heartbeat).toHaveBeenCalledTimes(2);
    settle();
    await vi.advanceTimersByTimeAsync(0);
    expect(workspaceWriterLease.end).toHaveBeenCalledOnce();
    await vi.advanceTimersByTimeAsync(30_000);
    expect(workspaceWriterLease.heartbeat).toHaveBeenCalledTimes(2);
    expect(workspaceWriterLease.end).toHaveBeenCalledOnce();
  });
});
