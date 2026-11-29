import { createHash, randomUUID } from 'node:crypto';
import { mkdtemp, mkdir, readFile, readdir, realpath, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { WindowsNativeAuthority } from '@lnwjud/process';
import type { NativeAttemptBinding, WindowsContainmentServiceClient, WindowsContainmentRpcRequest } from '../../process/src/windows-native-authority.js';
import { SharedManagedWriterAdmission } from './shared-managed-writer-admission.js';
import { DurableShellTaskIndex } from './durable-shell-task-index.js';

const roots: string[] = [];
afterEach(async () => { await Promise.all(roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))); });

async function fixture(onRegister?: (binding: NativeAttemptBinding) => Promise<unknown>): Promise<{
  root: string; authority: WindowsNativeAuthority; taskDirectory: string; admission: SharedManagedWriterAdmission;
  taskId: string; receiptPath: string; commands: string[];
  input: { actorClientId: string; actorSessionId: string; workspaceId: string; kind: 'contained_process'; nativeTaskId: string; nativeReceiptPath: string };
}> {
  const root = await realpath(await mkdtemp(path.join(os.tmpdir(), 'managed-writer-proof-')));
  roots.push(root);
  const taskDirectory = path.join(root, 'tasks');
  const commands: string[] = [];
  const aborted = new Map<string, NativeAttemptBinding>();
  const client: WindowsContainmentServiceClient = {
    async request<T>(request: WindowsContainmentRpcRequest): Promise<T> {
      commands.push(request.command);
      if (request.command === 'register_managed_writer') {
        return (await onRegister?.(request.identity)
          ?? { identity: request.identity, phase: 6, reservationHeld: false }) as T;
      }
      const existing = aborted.get(request.identity.attemptId);
      if (existing !== undefined && JSON.stringify(existing) !== JSON.stringify(request.identity)) throw new Error('SERVICE_IDENTITY_MISMATCH');
      if (request.command === 'abort') aborted.set(request.identity.attemptId, request.identity);
      else if (request.command === 'inspect' && existing === undefined) throw new Error('SERVICE_RECOVERY_NATIVE_EVIDENCE_MISSING');
      else if (request.command !== 'inspect' || existing === undefined) throw new Error('SERVICE_ATTEMPT_UNAVAILABLE');
      const response: unknown = { identity: request.identity, phase: 2, reservationHeld: false };
      return response as T;
    },
    async startWatcher(): Promise<void> { throw new Error('Unit fixture never launches a process'); },
  };
  const authority = new WindowsNativeAuthority({ helper: { executable: path.join(root, 'helper.exe'), sha256: 'a'.repeat(64), buildId: 'lnwjud-containment-v2' }, pin: { modulePath: path.join(root, 'pin.node'), sha256: 'a'.repeat(64) }, profileDirectory: path.join(root, 'profile') }, client);
  const admission = new SharedManagedWriterAdmission(taskDirectory, authority);
  const taskId = randomUUID();
  const receiptPath = path.join(root, 'native', taskId, 'containment.receipt.json');
  const input = { actorClientId: 'client', actorSessionId: 'session', workspaceId: 'workspace', kind: 'contained_process' as const, nativeTaskId: taskId, nativeReceiptPath: receiptPath };
  return { root, authority, taskDirectory, admission, taskId, receiptPath, input, commands };
}

describe('SharedManagedWriterAdmission authenticated release', () => {
  it('waits for exact protected Windows registration before publishing a reservation', async () => {
    const requested = Promise.withResolvers<void>();
    const registration = Promise.withResolvers<void>();
    const f = await fixture(async (identity) => {
      requested.resolve();
      await registration.promise;
      return { identity, phase: 6, reservationHeld: false };
    });
    const admission = new SharedManagedWriterAdmission(f.taskDirectory, f.authority, 'win32');
    const attempt = admission.enter(f.input);
    try {
      await expect(Promise.race([requested.promise.then(() => 'registering'), attempt.then(() => 'admitted')]))
        .resolves.toBe('registering');
      const exclusive = await admission.holdExclusiveProbe(f.input.workspaceId);
      if (!exclusive.ok) throw new Error(exclusive.error.message);
      await exclusive.value.releaseAfterVerifiedTermination();
    } finally {
      registration.resolve();
      const admitted = await attempt;
      if (admitted.ok) await admitted.value.abortBeforeLaunch?.();
    }
  });

  it('leaves the Windows index empty when the service cannot attest the exact registration', async () => {
    const f = await fixture(async (identity) => ({
      identity: { ...identity, ownerSessionId: 'another-session' }, phase: 6, reservationHeld: false,
    }));
    const admission = new SharedManagedWriterAdmission(f.taskDirectory, f.authority, 'win32');
    await expect(admission.enter(f.input)).resolves.toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
    const exclusive = await admission.holdExclusiveProbe(f.input.workspaceId);
    if (!exclusive.ok) throw new Error(exclusive.error.message);
    await exclusive.value.releaseAfterVerifiedTermination();
  });

  it('preserves a legacy Windows reservation when the service reports missing original evidence', async () => {
    const f = await fixture();
    const { actorClientId, actorSessionId, workspaceId } = f.input;
    const reservationId = 'managed-writer-' + randomUUID();
    const requestDigest = createHash('sha256').update(JSON.stringify([reservationId, actorClientId, actorSessionId, workspaceId])).digest('hex');
    const index = new DurableShellTaskIndex(f.taskDirectory, { maxConcurrentTasks: 16, inspectTask: async (): Promise<'missing'> => 'missing' });
    const seeded = await index.reserve({
      taskId: reservationId, requestDigest, capacityClass: 'managed_writer', mutationKind: 'opaque_contained_process',
      ownerClientId: actorClientId, ownerWorkspaceId: workspaceId, nativeReceiptPath: f.receiptPath,
      nativeBinding: { taskId: f.taskId, reservationId, attemptId: randomUUID(), generation: 1, requestDigest,
        ownerClientId: actorClientId, ownerSessionId: actorSessionId, workspaceId },
    });
    if (!seeded.ok) throw new Error(seeded.error.message);
    const original = await readFile(seeded.value.markerPath);
    const reopened = new SharedManagedWriterAdmission(f.taskDirectory, f.authority, 'win32');
    await expect(reopened.holdExclusiveProbe(workspaceId)).resolves.toMatchObject({
      ok: false,
      error: { code: 'CONFLICT', recoverable: false, details: {
        native_reason: 'SERVICE_RECOVERY_NATIVE_EVIDENCE_MISSING', recovery_requirement: 'manual_review',
        next_action: expect.stringContaining('independent-environment migration'),
      } },
    });
    expect(f.commands).toEqual(['inspect']);
    expect(await readFile(seeded.value.markerPath)).toEqual(original);
  });

  it('separates simultaneous lease probes only for independently resolved project roots', async () => {
    const { root, taskDirectory } = await fixture();
    const first = path.join(root, 'first');
    const second = path.join(root, 'second');
    const nested = path.join(first, 'nested');
    await Promise.all([mkdir(nested, { recursive: true }), mkdir(second)]);
    const rootsById = new Map([['first', first], ['second', second], ['nested', nested]]);
    const admission = new SharedManagedWriterAdmission(taskDirectory, undefined, process.platform, undefined,
      async (workspaceId) => rootsById.get(workspaceId));
    const one = await admission.holdExclusiveProbe('first');
    if (!one.ok) throw new Error(one.error.message);
    try {
      const two = await admission.holdExclusiveProbe('second');
      if (!two.ok) throw new Error(two.error.message);
      await two.value.releaseAfterVerifiedTermination();
      await expect(admission.holdExclusiveProbe('nested')).resolves.toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
      await writeFile(path.join(second, '.git'), 'gitdir: registered shared checkout metadata');
      await expect(admission.holdExclusiveProbe('second')).resolves.toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
      await expect(admission.enter({ actorClientId: 'client', workspaceId: 'second', kind: 'synchronous_mutation' }))
        .resolves.toMatchObject({ ok: false, error: { code: 'CONFLICT' } });
    } finally {
      await one.value.releaseAfterVerifiedTermination();
    }
  });

  it.skipIf(process.platform === 'darwin')('persists distinct process and reservation identity and the actual owner session', async () => {
    const f = await fixture();
    const admitted = await f.admission.enter(f.input);
    expect(admitted.ok).toBe(true); if (!admitted.ok) return;
    expect(admitted.value.nativeBinding).toMatchObject({ taskId: f.taskId, reservationId: admitted.value.id, ownerSessionId: 'session' });
    expect(admitted.value.id).not.toBe(f.taskId);
    const markers = path.join(f.taskDirectory, '.index', 'v1', 'active');
    const files = await readdir(markers);
    expect(files).toHaveLength(1);
    expect(JSON.parse(await readFile(path.join(markers, files[0]!), 'utf8'))).toMatchObject({ nativeBinding: admitted.value.nativeBinding });
    const diagnostics = await new DurableShellTaskIndex(f.taskDirectory, {
      maxConcurrentTasks: 16, inspectTask: async (): Promise<'missing'> => 'missing',
    }).diagnostics();
    expect(diagnostics.blockers).toMatchObject([{
      marker_origin: 'native_attempt_recorded_unverified',
      owner_binding: 'native_attempt_recorded_unverified',
      terminal_proof: 'not_observed',
      recovery_requirement: 'trusted_termination_evidence',
    }]);
    expect(JSON.stringify(diagnostics)).not.toContain(f.taskId);
    expect(JSON.stringify(diagnostics)).not.toContain(f.receiptPath);
  });

  it.skipIf(process.platform === 'darwin')('retains forged terminal proof across restart and releases only after an exclusive authenticated abort', async () => {
    const f = await fixture(); const admitted = await f.admission.enter(f.input);
    expect(admitted.ok).toBe(true); if (!admitted.ok) return;
    await mkdir(path.dirname(f.receiptPath), { recursive: true });
    await writeFile(f.receiptPath, JSON.stringify({ kind: 'windows_job_v1', activeProcesses: 0, outcome: 'completed', exitCode: 0 }));
    await expect(admitted.value.releaseAfterVerifiedTermination()).rejects.toThrow('MANAGED_WRITER_RELEASE_UNVERIFIED');
    const reopened = new SharedManagedWriterAdmission(f.taskDirectory, f.authority);
    expect(await reopened.holdExclusiveProbe('workspace')).toMatchObject({ ok: false });
    await admitted.value.abortBeforeLaunch?.();
    const probe = await reopened.holdExclusiveProbe('workspace');
    expect(probe.ok).toBe(true); if (probe.ok) await probe.value.releaseAfterVerifiedTermination();
  });

  it.skipIf(process.platform === 'darwin')('refuses another session proof even when process and reservation IDs match', async () => {
    const f = await fixture(); const admitted = await f.admission.enter(f.input);
    expect(admitted.ok).toBe(true); if (!admitted.ok || admitted.value.nativeBinding === undefined) return;
    await f.authority.abortBeforeLaunch({ directory: path.dirname(f.receiptPath), binding: { ...admitted.value.nativeBinding, ownerSessionId: 'other-session' } });
    await expect(admitted.value.releaseAfterVerifiedTermination()).rejects.toThrow('MANAGED_WRITER_RELEASE_UNVERIFIED');
    expect(await new SharedManagedWriterAdmission(f.taskDirectory, f.authority).holdExclusiveProbe('workspace')).toMatchObject({ ok: false });
  });

  it.skipIf(process.platform === 'darwin')('requires full native identity and canonical receipt path before reserving', async () => {
    const f = await fixture();
    const missingSession = { ...f.input };
    Reflect.deleteProperty(missingSession, 'actorSessionId');
    expect(await f.admission.enter(missingSession)).toMatchObject({ ok: false, error: {
      code: 'INVALID_INPUT', message: 'Contained writer native attempt or session identity is invalid',
    } });
    expect(await f.admission.enter({ ...f.input, nativeReceiptPath: path.join(f.root, 'receipt.json') })).toMatchObject({ ok: false, error: {
      code: 'INVALID_INPUT', message: 'Contained writer receipt path does not match native attempt identity',
    } });
    expect(await new SharedManagedWriterAdmission(f.taskDirectory).enter(f.input)).toMatchObject({ ok: false, error: {
      code: 'INVALID_INPUT', message: 'Contained writer trusted native authority is unavailable',
    } });
  });

  it('denies new macOS process writers before reservation but still permits bounded synchronous mutations', async () => {
    const f = await fixture();
    const admission = new SharedManagedWriterAdmission(f.taskDirectory, f.authority, 'darwin');
    for (const input of [f.input, { actorClientId: 'owner', workspaceId: 'workspace', kind: 'uncontained_process' as const }]) {
      expect(await admission.enter(input)).toMatchObject({
        ok: false, error: { code: 'CONFLICT' },
      });
    }
    const synchronous = await admission.enter({ actorClientId: 'owner', workspaceId: 'workspace', kind: 'synchronous_mutation' });
    expect(synchronous.ok).toBe(true);
    if (synchronous.ok) {
      const activeDirectory = path.join(f.taskDirectory, '.index', 'v1', 'active');
      const [markerName] = await readdir(activeDirectory);
      expect(markerName).toBeDefined();
      const marker = JSON.parse(await readFile(path.join(activeDirectory, markerName!), 'utf8')) as Record<string, unknown>;
      expect(marker).toMatchObject({ mutationKind: 'synchronous_mutation', launcherPid: process.pid });
      await synchronous.value.releaseAfterVerifiedTermination();
    }
    const probe = await admission.holdExclusiveProbe('workspace');
    expect(probe.ok).toBe(true);
    if (probe.ok) await probe.value.releaseAfterVerifiedTermination();
  });

  it.skipIf(process.platform === 'darwin')('retains an old uncontained reservation after restart rather than inferring descendants are gone', async () => {
    const f = await fixture();
    expect(await f.admission.enter({ actorClientId: 'old-host', workspaceId: 'workspace', kind: 'uncontained_process' })).toMatchObject({ ok: true });
    expect(await new SharedManagedWriterAdmission(f.taskDirectory, f.authority).holdExclusiveProbe('workspace')).toMatchObject({ ok: false });
  });
});
