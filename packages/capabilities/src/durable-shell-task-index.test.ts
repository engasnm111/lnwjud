import { createHash } from 'node:crypto';
import { mkdir, mkdtemp, open, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { DurableShellTaskIndex } from './durable-shell-task-index.js';

const temporaryRoots: string[] = [];

afterEach(async () => {
  await Promise.all(temporaryRoots.splice(0).map((root) => rm(root, {
    recursive: true,
    force: true,
    maxRetries: process.platform === 'win32' ? 5 : 0,
    retryDelay: 100,
  })));
});

describe('DurableShellTaskIndex', () => {
  it('reconciles verified markers even when a separate unbound reservation still denies acquisition', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-mixed-recovery-'));
    temporaryRoots.push(root);
    const [first, second] = ['prior-task-a', 'prior-task-b'].map((id) => ({
      id, hash: createHash('sha256').update(id).digest('hex'),
    })).sort((left, right) => left.hash.localeCompare(right.hash));
    let terminal = false;
    const index = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 16,
      inspectTask: async (id): Promise<'unknown' | 'terminal'> => terminal && id === second!.id ? 'terminal' : 'unknown',
    });
    for (const row of [first!, second!]) {
      await expect(index.reserve({ taskId: row.id, requestDigest: row.hash, ownerClientId: 'owner' })).resolves.toMatchObject({ ok: true });
    }
    terminal = true;
    await expect(index.reserve({
      taskId: 'probe', requestDigest: 'f'.repeat(64), mutationKind: 'repository_import', ownerClientId: 'owner',
    })).resolves.toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
    expect(await index.diagnostics()).toMatchObject({
      unresolved_reservations: 1, blockers: [{ reservation_id: first!.hash }], exclusive_writer_blocked: true,
    });
  });

  it('preserves the safe index lock contention cause for the caller', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-index-contention-diagnostic-'));
    temporaryRoots.push(root);
    const index = new DurableShellTaskIndex(root, { maxConcurrentTasks: 1, inspectTask: async () => 'active' as const });
    await index.initialize();
    await writeFile(path.join(root, '.index', 'v1', 'index.lock'), JSON.stringify({
      version: 1, pid: process.pid, acquiredAt: new Date().toISOString(),
    }));

    const start = Date.now();
    let ticks = 0;
    const clock = vi.spyOn(Date, 'now').mockImplementation(() => start + (ticks++ * 10_001));
    try {
      expect(await index.reserve({
        taskId: 'blocked', requestDigest: 'a'.repeat(64), ownerClientId: 'owner',
      })).toMatchObject({
        ok: false,
        error: { code: 'INTERNAL_ERROR', message: 'Durable task index lock is busy', recoverable: true },
      });
    } finally {
      clock.mockRestore();
    }
    expect(await index.hasReservation('blocked', 'a'.repeat(64))).toBe(false);
  });

  it('keeps index diagnostics available while another reservation waits for native/task observation', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-index-nonblocking-inspection-'));
    temporaryRoots.push(root);
    const first = new DurableShellTaskIndex(root, { maxConcurrentTasks: 4, inspectTask: async () => 'active' as const });
    expect(await first.reserve({ taskId: 'existing', requestDigest: 'a'.repeat(64), ownerClientId: 'owner' })).toMatchObject({ ok: true });

    let entered!: () => void;
    let resume!: () => void;
    const started = new Promise<void>((resolve): void => { entered = resolve; });
    const stalled = new Promise<void>((resolve): void => { resume = resolve; });
    const second = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 4,
      inspectTask: async (): Promise<'active'> => { entered(); await stalled; return 'active'; },
    });
    const pending = second.reserve({ taskId: 'next', requestDigest: 'b'.repeat(64), ownerClientId: 'owner' });
    await started;
    try {
      expect((await second.diagnostics()).unresolved_reservations).toBe(1);
    } finally {
      resume();
    }
    expect(await pending).toMatchObject({ ok: true, value: { created: true } });
  });

  it('keeps index diagnostics available while native termination proof is in flight', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-index-native-inspection-'));
    temporaryRoots.push(root);
    const nativeReceiptPath = path.join(root, 'native.receipt.json');
    const initial = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 4,
      inspectTask: async () => 'active' as const,
      verifyContainedTermination: async (): Promise<boolean> => false,
    });
    expect(await initial.reserve({
      taskId: 'native-existing', requestDigest: 'a'.repeat(64), ownerClientId: 'owner',
      ownerWorkspaceId: 'workspace',
      mutationKind: 'opaque_contained_process', nativeReceiptPath,
      nativeBinding: {
        taskId: 'native-existing', reservationId: 'native-existing', attemptId: 'native-existing-attempt',
        generation: 1, requestDigest: 'a'.repeat(64), ownerClientId: 'owner', ownerSessionId: 'session', workspaceId: 'workspace',
      },
    })).toMatchObject({ ok: true });

    let entered!: () => void;
    let resume!: () => void;
    const started = new Promise<void>((resolve): void => { entered = resolve; });
    const stalled = new Promise<void>((resolve): void => { resume = resolve; });
    const second = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 4,
      inspectTask: async () => 'active' as const,
      verifyContainedTermination: async (): Promise<boolean> => { entered(); await stalled; return false; },
    });
    const pending = second.reserve({ taskId: 'next', requestDigest: 'b'.repeat(64), ownerClientId: 'owner' });
    await started;
    try {
      expect((await second.diagnostics()).unresolved_reservations).toBe(1);
    } finally {
      resume();
    }
    expect(await pending).toMatchObject({ ok: true, value: { created: true } });
  });

  it('admits ordinary writers without probing a mixed native and legacy backlog', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-index-missing-service-'));
    temporaryRoots.push(root);
    const initial = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 10_000, inspectTask: async () => 'unknown' as const,
      verifyContainedTermination: async (): Promise<boolean> => false,
    });
    for (let index = 0; index < 29; index += 1) {
      const taskId = `held-${index}`;
      const requestDigest = createHash('sha256').update(taskId).digest('hex');
      expect(await initial.reserve({
        taskId, requestDigest, ownerClientId: 'owner', ownerWorkspaceId: 'workspace',
        capacityClass: index < 16 ? 'durable_shell' : 'managed_writer',
        mutationKind: 'opaque_contained_process',
        nativeReceiptPath: path.join(root, `${taskId}.receipt.json`),
        nativeBinding: {
          taskId, reservationId: taskId, attemptId: `attempt-${index}`, generation: 1,
          requestDigest, ownerClientId: 'owner', ownerSessionId: 'session', workspaceId: 'workspace',
        },
      })).toMatchObject({ ok: true, value: { created: true } });
    }
    // One legacy/uncontained marker makes the backlog mixed; native probes
    // must still be deferred while capacity is available.
    expect(await initial.reserve({
      taskId: 'legacy-held', requestDigest: 'e'.repeat(64), ownerClientId: 'owner',
      ownerWorkspaceId: 'workspace', capacityClass: 'durable_shell',
      mutationKind: 'opaque_uncontained',
    })).toMatchObject({ ok: true, value: { created: true } });
    const verifyNative = vi.fn(async () => false);
    const inspectTask = vi.fn(async () => 'unknown' as const);
    const writer = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 10_000, capacityClass: 'managed_writer',
      inspectTask, verifyContainedTermination: verifyNative,
    });
    // A non-import background operation must not incur 29 slow native RPCs
    // when it has spare capacity; no held marker may be reclaimed without proof.
    expect(await writer.reserve({
      taskId: 'background', requestDigest: 'd'.repeat(64), ownerClientId: 'writer',
      capacityClass: 'durable_shell', mutationKind: 'opaque',
    })).toMatchObject({ ok: true, value: { created: true } });
    expect(await writer.reserve({
      taskId: 'write', requestDigest: 'b'.repeat(64), ownerClientId: 'writer',
      capacityClass: 'managed_writer', mutationKind: 'synchronous_mutation',
    })).toMatchObject({ ok: true, value: { created: true } });
    expect(verifyNative).not.toHaveBeenCalled();
    expect(inspectTask).not.toHaveBeenCalled();
    expect(await writer.diagnostics()).toMatchObject({
      durable_shell_reservations: 18, managed_writer_reservations: 14,
      unresolved_reservations: 32, unreadable_reservations: 0,
    });
    expect(await writer.reserve({
      taskId: 'exclusive-import', requestDigest: 'c'.repeat(64),
      ownerClientId: 'import', mutationKind: 'repository_import',
    })).toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
    expect(verifyNative).toHaveBeenCalled();
  }, 15_000);

  it('does not reclaim a marker replaced while terminal evidence is in flight', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-index-terminal-race-'));
    temporaryRoots.push(root);
    const first = new DurableShellTaskIndex(root, { maxConcurrentTasks: 4, inspectTask: async () => 'active' as const });
    expect(await first.reserve({ taskId: 'original', requestDigest: 'a'.repeat(64), ownerClientId: 'owner' })).toMatchObject({ ok: true });
    let entered!: () => void;
    let resume!: () => void;
    const started = new Promise<void>((resolve): void => { entered = resolve; });
    const stalled = new Promise<void>((resolve): void => { resume = resolve; });
    const second = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 4,
      inspectTask: async (): Promise<'terminal'> => { entered(); await stalled; return 'terminal'; },
    });
    const pending = second.reserve({ taskId: 'next', requestDigest: 'b'.repeat(64), ownerClientId: 'owner' });
    await started;
    const marker = path.join(root, '.index', 'v1', 'active', createHash('sha256').update('original').digest('hex') + '.json');
    const original = JSON.parse(await readFile(marker, 'utf8')) as Record<string, unknown>;
    await writeFile(marker, JSON.stringify({ ...original, requestDigest: 'c'.repeat(64) }));
    resume();
    expect(await pending).toMatchObject({ ok: true });
    expect(JSON.parse(await readFile(marker, 'utf8'))).toMatchObject({ requestDigest: 'c'.repeat(64) });
  });

  it('upgrades mixed legacy markers in place while baseline readers fail closed to current records', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-index-v2-migration-'));
    temporaryRoots.push(root);
    const active = path.join(root, '.index', 'v1', 'active');
    const oldTaskId = 'legacy-import';
    const oldPath = path.join(active, createHash('sha256').update(oldTaskId).digest('hex') + '.json');
    await mkdir(path.dirname(oldPath), { recursive: true });
    await mkdir(path.join(root, oldTaskId));
    const oldMarker = {
      version: 1, taskId: oldTaskId, requestDigest: 'a'.repeat(64), mutationKind: 'repository_import',
      ownerClientId: 'legacy-owner', ownerWorkspaceId: 'legacy-workspace', reservedAt: new Date().toISOString(),
    };
    await writeFile(oldPath, JSON.stringify(oldMarker));
    await writeFile(path.join(root, '.index', 'v1', 'ready.json'), JSON.stringify({ version: 1, readyAt: new Date().toISOString() }));
    const index = new DurableShellTaskIndex(root, { maxConcurrentTasks: 10, inspectTask: async (): Promise<'unknown'> => 'unknown' });
    await index.initialize();

    const upgraded = JSON.parse(await readFile(oldPath, 'utf8')) as Record<string, unknown>;
    expect(upgraded).toMatchObject({ ...oldMarker, version: 2, legacy: true });
    expect((await index.diagnostics()).blockers).toMatchObject([{
      marker_origin: 'legacy_unbound', owner_binding: 'owner_metadata_only',
      terminal_proof: 'not_observed', recovery_requirement: 'independent_terminal_observation',
    }]);
    expect(JSON.parse(await readFile(path.join(root, '.index', 'v1', 'ready.json'), 'utf8')))
      .toMatchObject({ version: 1, markerFormatVersion: 2 });
    expect(upgraded.version).not.toBe(1);

    const legacyReaderAccepts = (marker: Record<string, unknown>): boolean => marker.version === 1 && typeof marker.taskId === 'string';
    expect(legacyReaderAccepts(upgraded)).toBe(false);
    expect(await index.reserve({ taskId: 'new-import', requestDigest: 'b'.repeat(64), ownerClientId: 'new-owner', mutationKind: 'repository_import' }))
      .toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
  });

  it('retains migrated legacy synchronous writers even if the old launcher PID disappeared', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-index-legacy-pid-'));
    temporaryRoots.push(root);
    const taskId = 'old-sync-writer';
    const active = path.join(root, '.index', 'v1', 'active');
    await mkdir(active, { recursive: true });
    await writeFile(path.join(active, `${createHash('sha256').update(taskId).digest('hex')}.json`), JSON.stringify({
      version: 1, taskId, requestDigest: 'a'.repeat(64), mutationKind: 'synchronous_mutation',
      ownerClientId: 'old-owner', ownerWorkspaceId: 'old-workspace', launcherPid: 4242,
      launcherStartedAt: '2026-09-20T09:00:00.000Z',
    }));
    const index = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 10, inspectTask: async (): Promise<'missing'> => 'missing', isProcessProvenGone: (): boolean => true,
    });
    await index.initialize();
    expect(await index.hasReservation(taskId, 'a'.repeat(64))).toBe(true);
    const reopened = new DurableShellTaskIndex(root, { maxConcurrentTasks: 10, inspectTask: async (): Promise<'terminal'> => 'terminal' });
    expect(await reopened.reserve({ taskId: 'another-import', requestDigest: 'b'.repeat(64), ownerClientId: 'new-owner', mutationKind: 'repository_import' }))
      .toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
    expect(await index.hasReservation(taskId, 'a'.repeat(64))).toBe(true);
    expect((await index.diagnostics()).blockers).toMatchObject([{
      marker_origin: 'legacy_unbound', terminal_proof: 'not_observed',
    }]);
  });

  it('rebuilds an absent index with v2 quarantine markers for legacy tasks whose status is insufficient', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-index-rebuild-v2-'));
    temporaryRoots.push(root);
    await mkdir(path.join(root, 'legacy-terminal'));
    const index = new DurableShellTaskIndex(root, { maxConcurrentTasks: 10, inspectTask: async (): Promise<'unknown'> => 'unknown' });
    await index.initialize();
    const marker = path.join(root, '.index', 'v1', 'active', createHash('sha256').update('legacy-terminal').digest('hex') + '.json');
    expect(JSON.parse(await readFile(marker, 'utf8')))
      .toMatchObject({ version: 2, taskId: 'legacy-terminal', requestDigest: null, legacy: true });
    expect((await index.diagnostics()).blockers).toMatchObject([{
      marker_origin: 'legacy_unbound', owner_binding: 'missing', terminal_proof: 'not_observed',
    }]);
  });

  it('keeps a vanished task root reserved until an independent terminal observation exists', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-index-vanished-root-'));
    temporaryRoots.push(root);
    const taskId = 'vanished-task';
    const active = path.join(root, '.index', 'v1', 'active');
    await mkdir(active, { recursive: true });
    const marker = path.join(active, createHash('sha256').update(taskId).digest('hex') + '.json');
    await writeFile(marker, JSON.stringify({ version: 1, taskId, requestDigest: 'c'.repeat(64), mutationKind: 'opaque',
      reservedAt: new Date(Date.now() - 60_000).toISOString(), launcherPid: 2_147_483_646, launcherStartedAt: '2020-01-01T00:00:00.000Z' }));
    const index = new DurableShellTaskIndex(root, { maxConcurrentTasks: 10, inspectTask: async (): Promise<'missing'> => 'missing' });
    expect(await index.reserve({ taskId: 'import', requestDigest: 'd'.repeat(64), ownerClientId: 'owner', mutationKind: 'repository_import' }))
      .toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
    expect(JSON.parse(await readFile(marker, 'utf8'))).toMatchObject({ version: 2, taskId, requestDigest: 'c'.repeat(64) });
  });

  it('treats malformed JSON paths as active unknown reservations', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-index-malformed-path-'));
    temporaryRoots.push(root);
    const active = path.join(root, '.index', 'v1', 'active');
    await mkdir(active, { recursive: true });
    await mkdir(path.join(active, 'malformed.json'));
    const index = new DurableShellTaskIndex(root, { maxConcurrentTasks: 10, inspectTask: async (): Promise<'terminal'> => 'terminal' });
    expect(await index.reserve({ taskId: 'new-import', requestDigest: 'e'.repeat(64), ownerClientId: 'owner', mutationKind: 'repository_import' }))
      .toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
  });

  it('retains a contained writer after restart when only a shape-valid legacy receipt exists', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-untrusted-native-receipt-'));
    temporaryRoots.push(root);
    const nativeReceiptPath = path.join(root, 'copied.receipt.json');
    const options = { maxConcurrentTasks: 10, inspectTask: async (): Promise<'terminal'> => 'terminal' };
    const first = new DurableShellTaskIndex(root, options);
    expect(await first.reserve({
      taskId: 'native-writer', requestDigest: 'a'.repeat(64), ownerClientId: 'owner', ownerWorkspaceId: 'workspace',
      mutationKind: 'opaque_contained_process', nativeReceiptPath,
    })).toMatchObject({ ok: true });
    await writeFile(nativeReceiptPath, JSON.stringify({ kind: 'windows_job_v1', activeProcesses: 0, exitCode: 0, outcome: 'completed' }));
    const restarted = new DurableShellTaskIndex(root, options);
    expect(await restarted.reserve({
      taskId: 'import', requestDigest: 'b'.repeat(64), ownerClientId: 'owner', ownerWorkspaceId: 'workspace',
      mutationKind: 'repository_import',
    })).toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
    expect(await restarted.hasReservation('native-writer', 'a'.repeat(64))).toBe(true);
  });

  it('does not release a contained writer from a caller notification without authenticated proof', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-native-release-proof-'));
    temporaryRoots.push(root);
    const index = new DurableShellTaskIndex(root, { maxConcurrentTasks: 10, inspectTask: async (): Promise<'terminal'> => 'terminal' });
    expect(await index.reserve({
      taskId: 'native-writer', requestDigest: 'a'.repeat(64), ownerClientId: 'owner', ownerWorkspaceId: 'workspace',
      mutationKind: 'opaque_contained_process', nativeReceiptPath: path.join(root, 'missing.receipt.json'),
    })).toMatchObject({ ok: true });
    await index.release('native-writer', 'a'.repeat(64));
    expect(await index.hasReservation('native-writer', 'a'.repeat(64))).toBe(true);
  });

  it('does not allow a different client or workspace to attach to another import reservation', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-import-owner-'));
    temporaryRoots.push(root);
    const index = new DurableShellTaskIndex(root, { maxConcurrentTasks: 10, inspectTask: async (): Promise<'active'> => 'active' });
    const owned = {
      taskId: 'same-request', requestDigest: 'f'.repeat(64),
      mutationKind: 'repository_import' as const,
      ownerClientId: 'owner-client', ownerWorkspaceId: 'owner-workspace',
    };
    expect(await index.reserve(owned)).toMatchObject({ ok: true, value: { created: true } });
    expect(await index.reserve(owned)).toMatchObject({ ok: true, value: { created: false } });
    expect(await index.reserve({ ...owned, ownerClientId: 'other-client' })).toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
    expect(await index.reserve({ ...owned, ownerWorkspaceId: 'other-workspace' })).toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
  });

  it('refuses to adopt a native reservation with changed receipt or attempt identity', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-native-reservation-identity-'));
    temporaryRoots.push(root);
    const index = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 10,
      inspectTask: async (): Promise<'active'> => 'active',
      verifyContainedTermination: async (): Promise<boolean> => false,
    });
    const nativeBinding = {
      taskId: 'same-native', reservationId: 'same-native', attemptId: 'attempt-1',
      generation: 1, requestDigest: 'a'.repeat(64), ownerClientId: 'owner',
      ownerSessionId: 'session-1', workspaceId: 'workspace',
    };
    const owned = {
      taskId: 'same-native', requestDigest: 'a'.repeat(64), ownerClientId: 'owner',
      ownerWorkspaceId: 'workspace', mutationKind: 'opaque_contained_process' as const,
      nativeReceiptPath: path.join(root, 'attempt-1.receipt.json'), nativeBinding,
    };
    expect(await index.reserve(owned)).toMatchObject({ ok: true, value: { created: true } });
    expect(await index.reserve(owned)).toMatchObject({ ok: true, value: { created: false } });
    expect(await index.reserve({ ...owned, nativeReceiptPath: path.join(root, 'other.receipt.json') }))
      .toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
    expect(await index.reserve({ ...owned, nativeBinding: { ...nativeBinding, attemptId: 'attempt-2' } }))
      .toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
    expect(await index.reserve({ ...owned, nativeBinding: { ...nativeBinding, ownerSessionId: 'session-2' } }))
      .toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
    expect(await index.hasReservation('same-native', 'a'.repeat(64))).toBe(true);
  });

  it.each(['active', 'unknown', 'missing'] as const)('blocks import across workspaces while an opaque writer is %s', async (state) => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-import-admission-'));
    temporaryRoots.push(root);
    const index = new DurableShellTaskIndex(root, { maxConcurrentTasks: 10, inspectTask: async (): Promise<typeof state> => state });
    expect(await index.reserve({ taskId: 'opaque', requestDigest: 'a'.repeat(64), ownerClientId: 'other-client', ownerWorkspaceId: 'other-workspace' })).toMatchObject({ ok: true });
    const restarted = new DurableShellTaskIndex(root, { maxConcurrentTasks: 10, inspectTask: async (): Promise<typeof state> => state });
    expect(await restarted.reserve({ taskId: 'import', requestDigest: 'b'.repeat(64), ownerClientId: 'import-client', ownerWorkspaceId: 'import-workspace', mutationKind: 'repository_import' })).toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
  });

  it('atomically excludes import and opaque launches across index instances', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-import-race-'));
    temporaryRoots.push(root);
    const options = { maxConcurrentTasks: 10, inspectTask: async (): Promise<'unknown'> => 'unknown' };
    const first = new DurableShellTaskIndex(root, options);
    const second = new DurableShellTaskIndex(root, options);
    const results = await Promise.all([
      first.reserve({ taskId: 'import', requestDigest: 'a'.repeat(64), ownerClientId: 'a', mutationKind: 'repository_import' }),
      second.reserve({ taskId: 'opaque', requestDigest: 'b'.repeat(64), ownerClientId: 'b' }),
    ]);
    expect(results.filter((result) => result.ok)).toHaveLength(1);
  });

  it('retains import exclusion across restart and permits writers after verified terminal observation', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-import-lifetime-'));
    temporaryRoots.push(root);
    let terminal = false;
    const options = { maxConcurrentTasks: 10, inspectTask: async (): Promise<'terminal' | 'unknown'> => terminal ? 'terminal' : 'unknown' };
    const first = new DurableShellTaskIndex(root, options);
    const reservation = { taskId: 'import', requestDigest: 'a'.repeat(64), ownerClientId: 'a', mutationKind: 'repository_import' as const };
    expect(await first.reserve(reservation)).toMatchObject({ ok: true, value: { created: true } });
    const restarted = new DurableShellTaskIndex(root, options);
    expect(await restarted.reserve(reservation)).toMatchObject({ ok: true, value: { created: false } });
    expect(await restarted.reserve({ ...reservation, mutationKind: 'opaque' })).toMatchObject({ ok: false });
    const writer = { taskId: 'writer', requestDigest: 'b'.repeat(64), ownerClientId: 'b' };
    expect(await restarted.reserve(writer)).toMatchObject({ ok: false });
    terminal = true;
    expect(await restarted.reserve(writer)).toMatchObject({ ok: true });
  });

  it('bootstraps legacy terminal and active history once, then reinspects only active markers', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-durable-index-bootstrap-'));
    temporaryRoots.push(root);
    await mkdir(path.join(root, 'history-terminal'));
    await mkdir(path.join(root, 'history-running'));
    await mkdir(path.join(root, 'history-unverified'));
    const firstInspector = vi.fn(async (taskId: string) => taskId === 'history-terminal' ? 'terminal' as const : 'active' as const);

    const first = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 3,
      inspectTask: firstInspector,
    });
    await first.initialize();

    expect(firstInspector.mock.calls.map(([taskId]) => taskId).sort()).toEqual([
      'history-running',
      'history-terminal',
      'history-unverified',
    ]);

    const warmInspector = vi.fn(async (taskId: string) => {
      expect(taskId).toBeTruthy();
      return 'active' as const;
    });
    const replacement = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 3,
      inspectTask: warmInspector,
    });
    await replacement.initialize();
    const reserved = await replacement.reserve({
      taskId: 'new-task',
      requestDigest: 'a'.repeat(64),
      ownerClientId: 'chatgpt',
      ownerWorkspaceId: 'workspace-a',
    });

    expect(reserved).toMatchObject({ ok: true, value: { activeTasks: 3 } });
    expect(warmInspector.mock.calls.map(([taskId]) => taskId).sort()).toEqual([
      'history-running',
      'history-unverified',
    ]);
    await replacement.release('new-task', 'a'.repeat(64));
  });

  it('retries transient lock-file deletion before another store instance acquires the index', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-durable-index-lock-release-'));
    temporaryRoots.push(root);
    let lockRemovalAttempts = 0;
    const index = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 1,
      inspectTask: async (): Promise<'terminal'> => 'terminal',
      removeFile: async (filename, options): Promise<void> => {
        if (path.basename(filename.toString()) === 'index.lock' && lockRemovalAttempts++ === 0) {
          throw Object.assign(new Error('lock is still busy'), { code: 'EPERM' });
        }
        await rm(filename, options);
      },
    });

    await index.initialize();
    expect(lockRemovalAttempts).toBeGreaterThanOrEqual(2);

    const replacement = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 1,
      inspectTask: async (): Promise<'terminal'> => 'terminal',
    });
    await expect(replacement.reserve({
      taskId: 'next-task',
      requestDigest: 'b'.repeat(64),
      ownerClientId: 'chatgpt',
      ownerWorkspaceId: 'workspace-a',
    })).resolves.toMatchObject({ ok: true, value: { activeTasks: 1, created: true } });
    await replacement.release('next-task', 'b'.repeat(64));
  });

  it('retries exclusive creation during lock removal and still observes the winning reservation', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-index-acquire-'));
    temporaryRoots.push(root);
    const opts = { maxConcurrentTasks: 1, inspectTask: async () => 'active' as const };
    const first = new DurableShellTaskIndex(root, opts);
    const faults = ['EPERM', 'EACCES', 'EBUSY'];
    const second = new DurableShellTaskIndex(root, {
      ...opts,
      openLockFile: async (filename, flags, mode): ReturnType<typeof open> => {
        expect(flags).toBe('wx');
        const code = faults.shift();
        if (code) throw Object.assign(new Error('pending deletion'), { code });
        return open(filename, flags, mode);
      },
    });
    const owner = { taskId: 'owner', ownerClientId: 'local', requestDigest: 'a'.repeat(64) };
    const contender = { ...owner, taskId: 'contender', requestDigest: 'b'.repeat(64) };
    expect((await first.reserve(owner)).ok).toBe(true);
    await expect(second.reserve(contender)).resolves.toMatchObject({
      ok: false, error: { code: 'CONFLICT', recoverable: true },
    });
    expect(faults).toHaveLength(0);
    expect(await second.hasReservation(contender.taskId, contender.requestDigest)).toBe(false);
    await first.release(owner.taskId, owner.requestDigest);
    expect((await second.reserve(contender)).ok).toBe(true);
    await second.release(contender.taskId, contender.requestDigest);
  });

  it('does not replay a completed operation if lock cleanup reports EEXIST', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-index-once-'));
    temporaryRoots.push(root);
    let releases = 0;
    const index = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 1,
      inspectTask: async (): Promise<'active'> => 'active',
      removeFile: async (filename, options): Promise<void> => {
        await rm(filename, options);
        if (path.basename(filename.toString()) === 'index.lock' && ++releases === 1) {
          throw Object.assign(new Error('cleanup failed'), { code: 'EEXIST' });
        }
      },
    });
    await expect(index.initialize()).rejects.toMatchObject({ code: 'EEXIST' });
    expect(releases).toBe(1);
  });

  it('serializes reservations across store instances so the active limit cannot be raced', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-durable-index-limit-'));
    temporaryRoots.push(root);
    const inspectTask = vi.fn(async () => 'active' as const);
    const first = new DurableShellTaskIndex(root, { maxConcurrentTasks: 1, inspectTask });
    const second = new DurableShellTaskIndex(root, { maxConcurrentTasks: 1, inspectTask });
    await first.initialize();
    await second.initialize();

    const results = await Promise.all([
      first.reserve({
        taskId: 'task-one',
        requestDigest: '1'.repeat(64),
        ownerClientId: 'chatgpt',
        ownerWorkspaceId: 'workspace-a',
      }),
      second.reserve({
        taskId: 'task-two',
        requestDigest: '2'.repeat(64),
        ownerClientId: 'chatgpt',
        ownerWorkspaceId: 'workspace-a',
      }),
    ]);

    expect(results.filter((result) => result.ok)).toHaveLength(1);
    expect(results.filter((result) => !result.ok)).toEqual([
      expect.objectContaining({ ok: false, error: expect.objectContaining({ code: 'CONFLICT', recoverable: true }) }),
    ]);

    const successfulTaskId = results[0]?.ok ? 'task-one' : 'task-two';
    const successfulDigest = successfulTaskId === 'task-one' ? '1'.repeat(64) : '2'.repeat(64);
    await first.release(successfulTaskId, successfulDigest);
  });

  it('counts an unreadable active marker as active instead of freeing capacity', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-durable-index-unknown-'));
    temporaryRoots.push(root);
    const owner = {
      taskId: 'uncertain-task',
      requestDigest: 'a'.repeat(64),
      ownerClientId: 'chatgpt',
      ownerWorkspaceId: 'workspace-a',
    } as const;
    const first = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 1,
      inspectTask: async (): Promise<'unknown'> => 'unknown',
    });
    await first.initialize();
    expect(await first.reserve(owner)).toMatchObject({ ok: true });
    const activeDirectory = path.join(root, '.index', 'v1', 'active');
    const [markerName] = await readdir(activeDirectory);
    expect(markerName).toBeDefined();
    await writeFile(path.join(activeDirectory, markerName!), '{not-json', 'utf8');

    const inspectTask = vi.fn(async () => 'terminal' as const);
    const replacement = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 1,
      inspectTask,
    });
    const blocked = await replacement.reserve({
      taskId: 'next-task',
      requestDigest: 'b'.repeat(64),
      ownerClientId: 'chatgpt',
      ownerWorkspaceId: 'workspace-a',
    });

    expect(blocked).toMatchObject({
      ok: false,
      error: { code: 'CONFLICT', recoverable: true },
    });
    expect(inspectTask).not.toHaveBeenCalled();
    expect(await replacement.hasReservation(owner.taskId, owner.requestDigest)).toBe(true);
  });

  it('keeps a missing pre-metadata reservation until independent terminal proof exists', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-durable-index-abandoned-'));
    temporaryRoots.push(root);
    const now = new Date('2026-09-20T10:00:00.000Z');
    const index = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 1,
      inspectTask: async (): Promise<'missing'> => 'missing',
      now: (): Date => now,
    });
    await index.initialize();
    const abandonedTaskId = 'abandoned-before-metadata';
    const markerName = `${createHash('sha256').update(abandonedTaskId).digest('hex')}.json`;
    await writeFile(path.join(root, '.index', 'v1', 'active', markerName), JSON.stringify({
      version: 1,
      taskId: abandonedTaskId,
      requestDigest: 'a'.repeat(64),
      reservedAt: '2026-09-20T09:58:00.000Z',
      launcherPid: 2_147_483_647,
      launcherStartedAt: '2026-09-20T09:00:00.000Z',
    }), 'utf8');

    const reserved = await index.reserve({
      taskId: 'replacement-task',
      requestDigest: 'b'.repeat(64),
      ownerClientId: 'chatgpt',
      ownerWorkspaceId: 'workspace-a',
    });

    expect(reserved).toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
    expect(await readFile(path.join(root, '.index', 'v1', 'active', markerName), 'utf8')).toContain('abandoned-before-metadata');
  });

  it('reclaims an in-process mutation reservation only after its owner process is proven gone', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-index-stale-sync-writer-'));
    temporaryRoots.push(root);
    const taskId = 'managed-writer-stale-sync';
    const active = path.join(root, '.index', 'v1', 'active');
    const markerPath = path.join(active, `${createHash('sha256').update(taskId).digest('hex')}.json`);
    await mkdir(active, { recursive: true });
    await writeFile(markerPath, JSON.stringify({
      version: 2,
      taskId,
      requestDigest: 'c'.repeat(64),
      mutationKind: 'synchronous_mutation',
      capacityClass: 'managed_writer',
      ownerClientId: 'old-client',
      ownerWorkspaceId: 'workspace',
      reservedAt: '2026-09-20T09:58:00.000Z',
      launcherPid: 4242,
      launcherStartedAt: '2026-09-20T09:00:00.000Z',
    }), 'utf8');

    const isProcessProvenGone = vi.fn((pid: number) => pid === 4242);
    const index = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 10,
      inspectTask: async (): Promise<'missing'> => 'missing',
      isProcessProvenGone,
    });
    await index.initialize();

    expect(isProcessProvenGone).toHaveBeenCalledWith(4242);
    expect(await index.hasReservation(taskId, 'c'.repeat(64))).toBe(false);
  });

  it('reports held reservation blockers without exposing task or workspace identities', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-index-blocker-diagnostics-'));
    temporaryRoots.push(root);
    const taskId = 'managed-writer-diagnostic-private-id';
    const active = path.join(root, '.index', 'v1', 'active');
    const markerPath = path.join(active, `${createHash('sha256').update(taskId).digest('hex')}.json`);
    await mkdir(active, { recursive: true });
    await writeFile(markerPath, JSON.stringify({
      version: 2,
      taskId,
      requestDigest: 'd'.repeat(64),
      mutationKind: 'synchronous_mutation',
      capacityClass: 'managed_writer',
      ownerClientId: 'private-client',
      ownerWorkspaceId: 'private-workspace',
      reservedAt: '2026-09-20T09:58:00.000Z',
      launcherPid: 4343,
      launcherStartedAt: '2026-09-20T09:00:00.000Z',
    }), 'utf8');
    const index = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 10,
      inspectTask: async (): Promise<'missing'> => 'missing',
      isProcessProvenGone: (): boolean => false,
    });

    const diagnostics = await index.diagnostics();

    expect(diagnostics).toMatchObject({
      unresolved_reservations: 1,
      managed_writer_reservations: 1,
      blockers: [{
        reservation_id: createHash('sha256').update(taskId).digest('hex'),
        mutation_kind: 'synchronous_mutation',
        capacity_class: 'managed_writer',
        state: 'held',
        marker_origin: 'v2_unbound',
        owner_binding: 'owner_metadata_only',
        terminal_proof: 'not_observed',
        recovery_requirement: 'owner_process_termination',
      }],
    });
    expect(JSON.stringify(diagnostics)).not.toContain(taskId);
    expect(JSON.stringify(diagnostics)).not.toContain('private-workspace');
    expect(JSON.stringify(diagnostics)).not.toContain('private-client');
  });

  it('refuses launch journal identities that disagree with reservation or native attempt ownership', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-index-journal-identity-'));
    temporaryRoots.push(root);
    const index = new DurableShellTaskIndex(root, { maxConcurrentTasks: 2, inspectTask: async () => 'active' as const });
    await index.initialize();
    const taskId = 'journal-identity';
    const requestDigest = 'a'.repeat(64);
    const launchRecord = {
      version: 1 as const, taskId, startedAt: '2026-11-09T00:00:00.000Z',
      ownerClientId: 'client-a', ownerSessionId: 'session-a', ownerWorkspaceId: 'workspace-a',
    };
    const reservation = { taskId, requestDigest, ownerClientId: 'client-a', ownerWorkspaceId: 'workspace-a', launchRecord };
    for (const mismatched of [
      { ...launchRecord, ownerClientId: 'client-b' },
      { ...launchRecord, ownerWorkspaceId: 'workspace-b' },
    ]) {
      expect(await index.reserve({ ...reservation, launchRecord: mismatched }))
        .toMatchObject({ ok: false, error: { code: 'INVALID_INPUT' } });
    }
    const nativeBinding = {
      taskId, reservationId: taskId, attemptId: 'attempt-a', generation: 1, requestDigest,
      ownerClientId: 'client-a', ownerSessionId: 'session-b', workspaceId: 'workspace-a',
    };
    expect(await index.reserve({ ...reservation, nativeBinding }))
      .toMatchObject({ ok: false, error: { code: 'INVALID_INPUT' } });
    expect(await index.hasReservation(taskId, requestDigest)).toBe(false);
    expect(await index.listLaunches({ limit: 10 })).toMatchObject({ ok: true, value: { records: [] } });
  });

  it('bootstraps and pages the compact launch journal without hydrating filtered histories', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-durable-index-journal-'));
    temporaryRoots.push(root);
    const records = new Map(Array.from({ length: 5 }, (_, offset) => {
      const ordinal = offset + 1;
      const taskId = `task-${ordinal}`;
      return [taskId, {
        version: 1 as const,
        taskId,
        startedAt: `2026-09-20T10:00:0${ordinal}.000Z`,
        ownerClientId: ordinal % 2 === 0 ? 'client-b' : 'client-a',
        ownerSessionId: ordinal % 2 === 0 ? 'session-b' : 'session-a',
        ownerWorkspaceId: 'workspace-a',
      }];
    }));
    await Promise.all([...records.keys()].map((taskId) => mkdir(path.join(root, taskId))));
    const loadLaunchRecord = vi.fn(async (taskId: string) => records.get(taskId));
    const index = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 2,
      inspectTask: async (): Promise<'terminal'> => 'terminal',
      loadLaunchRecord,
    });
    await index.initialize();
    expect(loadLaunchRecord).toHaveBeenCalledTimes(5);
    loadLaunchRecord.mockClear();

    const first = await index.listLaunches({
      limit: 2,
      accept: (record) => record.ownerClientId === 'client-a',
    });
    expect(first).toMatchObject({
      ok: true,
      value: { records: [{ taskId: 'task-5' }, { taskId: 'task-3' }], nextCursor: expect.any(String) },
    });
    if (!first.ok || first.value.nextCursor === undefined) return;
    const second = await index.listLaunches({
      limit: 2,
      cursor: first.value.nextCursor,
      accept: (record) => record.ownerClientId === 'client-a',
    });
    expect(second).toMatchObject({ ok: true, value: { records: [{ taskId: 'task-1' }] } });
    expect(loadLaunchRecord).not.toHaveBeenCalled();

    await expect(index.listLaunches({ limit: 2, cursor: 'malformed' })).resolves.toMatchObject({
      ok: false,
      error: { code: 'INVALID_INPUT' },
    });
  });

  it('rebuilds a missing or corrupt launch journal under the index lock', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-durable-index-journal-rebuild-'));
    temporaryRoots.push(root);
    await mkdir(path.join(root, 'task-a'));
    const record = {
      version: 1 as const,
      taskId: 'task-a',
      startedAt: '2026-09-20T10:00:00.000Z',
      ownerClientId: 'client-a',
      ownerSessionId: 'session-a',
      ownerWorkspaceId: 'workspace-a',
    };
    const index = new DurableShellTaskIndex(root, {
      maxConcurrentTasks: 1,
      inspectTask: async (): Promise<'terminal'> => 'terminal',
      loadLaunchRecord: async (): Promise<typeof record> => record,
    });
    await index.initialize();
    const journalPath = path.join(root, '.index', 'v1', 'launches.jsonl');
    await rm(journalPath);
    await expect(index.listLaunches({ limit: 1 })).resolves.toMatchObject({
      ok: true,
      value: { records: [{ taskId: 'task-a' }] },
    });

    await writeFile(journalPath, '{corrupt}\n', 'utf8');
    await expect(index.listLaunches({ limit: 1 })).resolves.toMatchObject({
      ok: false,
      error: { code: 'INTERNAL_ERROR', recoverable: true },
    });
    await expect(index.listLaunches({ limit: 1 })).resolves.toMatchObject({
      ok: true,
      value: { records: [{ taskId: 'task-a' }] },
    });
  });
});
