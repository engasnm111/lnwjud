import { spawn, execFileSync, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { once } from 'node:events';
import { mkdir, mkdtemp, readFile, realpath, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { setTimeout as delay } from 'node:timers/promises';
import type { ToolCatalogItem } from '@lnwjud/ipc-contracts';
import { describe, expect, it } from 'vitest';
import { createNativeDesktopApi, type NativeDesktopRequest } from '../src/renderer/native-desktop-api.js';

const executable = process.env.LNWJUD_NATIVE_RUNTIME_TEST_EXE;
type Reply = { requestId: number; value?: unknown; error?: { code: string; message: string } };

type Fixture = ReturnType<typeof createNativeDesktopApi> & { request: NativeDesktopRequest; close: () => Promise<void> };

async function startFixture(binary: string, profile: string): Promise<Fixture> {
  const child: ChildProcessWithoutNullStreams = spawn(binary, ['--desktop-ipc', '--data-path', profile], {
    windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'],
    env: { ...process.env, LNWJUD_WATCHER_PORT: '0', LNWJUD_WATCHER_PAIR_PORT: '0', LNWJUD_E2E_FIXTURE: '1', LNWJUD_E2E_NODE_PATH: process.execPath },
  });
  let stderr = '';
  child.stderr.setEncoding('utf8').on('data', chunk => { stderr = (stderr + String(chunk)).slice(-8192); });
  const exit = once(child, 'exit');
  const lines = createInterface({ input: child.stdout });
  const reader = lines[Symbol.asyncIterator]();
  await once(child, 'spawn');
  let sequence = 0;
  let queue: Promise<unknown> = Promise.resolve();
  const request: NativeDesktopRequest = <T>(command: string, fields: Readonly<Record<string, unknown>> = {}): Promise<T> => {
    // Desktop requests may be issued concurrently by the real adapter's
    // dashboard projection. Keep one request in flight on the line protocol.
    const work = queue.then(async () => {
      const id = ++sequence;
      child.stdin.write(JSON.stringify({ ...fields, command, requestId: id }) + '\n');
      const next = await reader.next();
      if (next.done) throw new Error('Native host closed: ' + stderr);
      const reply = JSON.parse(next.value) as Reply;
      expect(reply.requestId).toBe(id);
      if (reply.error) throw new Error(reply.error.code + ': ' + reply.error.message);
      return reply.value as T;
    });
    queue = work.catch(() => undefined);
    return work;
  };
  const close = async (): Promise<void> => {
    if (child.exitCode === null && child.signalCode === null) {
      child.stdin.end();
      if (!await Promise.race([exit.then(() => true), delay(5000, false, { ref: false })])) {
        child.kill();
        expect(await Promise.race([exit.then(() => true), delay(5000, false, { ref: false })])).toBe(true);
      }
    }
    lines.close();
  };
  return { ...createNativeDesktopApi(request), request, close };
}

async function connectMcp(endpoint: { url: string; accessToken: string }): Promise<<T>(name: string, args: Record<string, unknown>) => Promise<T>> {
  const protocol = '2025-11-25';
  let session: string | null = null;
  let sequence = 0;
  async function post<T>(method: string, params?: unknown, notification = false): Promise<T> {
    const response = await fetch(endpoint.url, {
      method: 'POST',
      headers: {
        'content-type': 'application/json', accept: 'application/json, text/event-stream',
        authorization: 'Bearer ' + endpoint.accessToken,
        ...(session === null ? {} : { 'mcp-session-id': session, 'mcp-protocol-version': protocol }),
      },
      body: JSON.stringify({ jsonrpc: '2.0', method, ...(params === undefined ? {} : { params }), ...(notification ? {} : { id: ++sequence }) }),
      signal: AbortSignal.timeout(10000),
    });
    expect(response.ok).toBe(true);
    session = response.headers.get('mcp-session-id') ?? session;
    const text = await response.text();
    if (notification) return undefined as T;
    const payloads = response.headers.get('content-type')?.startsWith('text/event-stream')
      ? text.split(/\r?\n\r?\n/).map(event => event.split(/\r?\n/).filter(line => line.startsWith('data:')).map(line => line.slice(5)).join('\n').trim()).filter(Boolean)
      : [text];
    const message = payloads.map(payload => JSON.parse(payload) as { id?: number; result: T; error?: unknown }).find(reply => reply.id === sequence);
    expect(message).toBeDefined();
    expect(message!.error).toBeUndefined();
    return message!.result;
  }
  const initialized = await post<{ protocolVersion: string }>('initialize', {
    protocolVersion: protocol, capabilities: {}, clientInfo: { name: 'renderer-native-fixture', version: '1.0.0' },
  });
  expect(initialized.protocolVersion).toBe(protocol);
  expect(session).toBeTruthy();
  await post('notifications/initialized', undefined, true);
  return async <T>(name: string, args: Record<string, unknown>): Promise<T> => {
    const response = await post<{ isError: boolean; structuredContent: T }>('tools/call', { name, arguments: args });
    if (response.isError) throw new Error(name + ': ' + JSON.stringify(response.structuredContent));
    return response.structuredContent;
  };
}

describe.skipIf(!executable)('renderer contract through the real native desktop runtime', () => {
  it('lists and stops owned MCP jobs independently of retained log lines', async () => {
    const root = await mkdtemp(join(await realpath(tmpdir()), 'lnwjud-live-process-'));
    const host = await startFixture(resolve(executable!), join(root, 'profile'));
    const { api } = host;
    try {
      const path = join(root, 'project');
      await mkdir(path);
      const { id: workspaceId } = await host.request<{ id: string }>('addProject', { path });
      const endpoint = await host.request<{ url: string; accessToken: string }>('startMcp', { workspaceId });
      const call = await connectMcp(endpoint);
      const foreign = await connectMcp(endpoint);
      const { processId } = await call<{ processId: string }>('process_start', {
        workspaceId, executable: process.execPath, args: ['-e', 'console.log("private-marker");console.error("private-marker-error");setTimeout(()=>{},30000)'],
      });
      try {
        expect(await foreign('process_status', { workspaceId, processId })).toMatchObject({ state: 'missing' });
        const row = (await api.listProcesses()).find(item => item.id === processId);
        expect(row).toMatchObject({ workspaceId, sessionId: expect.any(String), state: 'running', args: [], logSummary: '' });
        const scope = { source: 'process' as const, workspaceId, sessionId: row!.sessionId };
        // The running event precedes Node's first write. A later output event
        // belongs in the live log even if we already cleared the running line.
        await expect.poll(async () => (await api.getLogSnapshot()).lines.some(line =>
          line.source === 'process' && line.sessionId === row!.sessionId &&
          line.text.includes(processId) && line.text.includes('stdout output received'))).toBe(true);
        await expect.poll(async () => (await api.getLogSnapshot()).lines.some(line =>
          line.text.includes(processId) && line.text.includes('stderr output received'))).toBe(true);
        const snapshot = await api.getLogSnapshot();
        const lines = snapshot.lines.filter(line => line.source === 'process' && line.sessionId === row!.sessionId);
        expect(lines.some(line => line.text.includes(processId) && line.text.includes('running'))).toBe(true);
        expect(JSON.stringify(lines)).not.toContain('private-marker');
        expect(await api.clearLogBuffer(scope)).toEqual({ cleared: true });
        expect((await api.getLogSnapshot()).lines.some(line => line.text.includes(processId))).toBe(false);
        expect((await api.listProcesses()).find(item => item.id === processId)?.state).toBe('running');
      } finally {
        expect(await api.stopProcess({ processId })).toEqual({ stopped: true });
      }
      expect(await api.stopProcess({ processId })).toEqual({ stopped: false });
      expect(await call('process_status', { workspaceId, processId })).toMatchObject({ state: 'stopped', exitCode: null });
      expect((await api.getLogSnapshot()).lines.some(line =>
        line.source === 'process' && line.text.includes(processId) && line.text.includes('stopped'))).toBe(true);
    } finally {
      await host.close();
      await rm(root, { recursive: true, force: true, maxRetries: 4 });
    }
  }, 30000);

  it('activates optional tool groups and preserves a disabled tool after restart', async () => {
    const profile = await mkdtemp(join(await realpath(tmpdir()), 'lnwjud-renderer-groups-'));
    let host = await startFixture(resolve(executable!), profile);
    try {
      const { api } = host;
      const setGroup = api.setToolGroupEnabled;
      if (!setGroup) throw new Error('Missing native group controls');
      const catalog = async (): Promise<readonly ToolCatalogItem[]> => (await host.api.getToolCatalog({ locale: 'th' })).items;
      const initial = await catalog();
      for (const group of ['browser', 'office', 'codex', 'wsl', 'ecc'] as const) {
        const tools = initial.filter(item => item.toolGroup?.id === group);
        if (!tools.some(item => item.toolGroup?.supported)) {
          expect(tools.every(item => item.readiness === 'unsupported')).toBe(true);
          continue;
        }
        expect(tools.every(item => !item.toolGroup?.enabled && !item.effectiveExposed)).toBe(true);
        await setGroup({ group, enabled: true });
        const enabled = (await catalog()).filter(item => item.toolGroup?.id === group);
        expect(enabled).toHaveLength(tools.length);
        expect(enabled.every(item => item.toolGroup?.enabled && item.effectiveExposed)).toBe(true);
      }
      if (process.platform === 'win32') {
        expect(initial.filter(item => item.effectiveExposed)).toHaveLength(233);
        expect((await catalog()).filter(item => item.effectiveExposed)).toHaveLength(285);
      }
      await api.setToolAvailability({ name: 'codex_status', locale: 'th', enabled: false });
      await setGroup({ group: 'codex', enabled: false });
      expect((await catalog()).find(item => item.name === 'codex_run')).toMatchObject({ effectiveExposed: false });
      await setGroup({ group: 'codex', enabled: true });
      await host.close();
      host = await startFixture(resolve(executable!), profile);
      const saved = await catalog();
      expect(saved.find(item => item.name === 'codex_status')).toMatchObject({ userPreference: 'disabled', effectiveExposed: false });
      expect(saved.find(item => item.name === 'codex_run')).toMatchObject({ effectiveExposed: true });
    } finally {
      await host.close();
      await rm(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
    }
  }, 60_000);

  it('retains settings, active projects, backups, Git previews, workflow inputs and local MCP lifecycle across restart', async () => {
    const root = await mkdtemp(join(await realpath(tmpdir()), 'lnwjud-renderer-native-'));
    const profile = join(root, 'profile');
    const workspace = join(root, 'workspace');
    const second = join(root, 'second');
    let host: Awaited<ReturnType<typeof startFixture>> | undefined;
    try {
      await mkdir(workspace);
      await mkdir(second);
      await writeFile(join(workspace, 'package.json'), JSON.stringify({ name: 'renderer-contract', version: '1.2.3', scripts: { dev: 'node fixture-dev.cjs' } }));
      await writeFile(join(workspace, 'input.csv'), 'sku,quantity\nA001,2\n');
      await writeFile(join(workspace, 'tracked.txt'), 'original\n');
      await writeFile(join(workspace, 'fixture-dev.cjs'), "console.log('fixture-dev-completed');\n");
      const git = (...args: string[]): string => execFileSync('git', [
        '-C', workspace, '-c', 'user.name=fixture', '-c', 'user.email=fixture@invalid.example',
        '-c', 'commit.gpgSign=false', ...args,
      ], { encoding: 'utf8', windowsHide: true, env: { ...process.env, GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: join(root, 'gitconfig') } });
      git('init', '--initial-branch=main');
      git('add', '.');
      git('commit', '-m', 'Renderer fixture');
      await writeFile(join(workspace, 'tracked.txt'), 'modified\n');
      host = await startFixture(resolve(executable!), profile);
      const { api } = host;
      expect(await api.listWorkspaces()).toEqual([]);
      const project = await api.addWorkspace({ rootPath: workspace });
      const another = await api.addWorkspace({ rootPath: second });
      expect(project.id).not.toBe(another.id);
      expect((await api.listWorkspaces()).map(item => item.id)).toEqual(expect.arrayContaining([project.id, another.id]));
      expect(await api.stopMcp()).toMatchObject({ running: false, url: null });
      expect(await api.selectWorkspace({ workspaceId: project.id })).toMatchObject({ id: project.id });
      expect(await api.setWorkspaceActive({ workspaceId: another.id, active: false })).toMatchObject({ active: false, workspace: { id: another.id } });
      expect(await api.setWorkspaceArchived({ workspaceId: another.id, archived: true })).toMatchObject({ id: another.id, archivedAt: expect.any(String) });
      expect(await api.setWorkspaceArchived({ workspaceId: another.id, archived: false })).toMatchObject({ id: another.id });
      expect(await api.setWorkspaceArchived({ workspaceId: another.id, archived: true })).toMatchObject({ id: another.id });
      expect(await api.setLocale({ locale: 'th' })).toEqual({ locale: 'th' });
      expect(await api.setPermissionProfile({ profile: 'safe' })).toEqual({ profile: 'safe' });
      expect(await api.setStdioPolicy({ profile: 'balanced', strictRoots: true, allowedRoots: [workspace] })).toMatchObject({ profile: 'balanced', strictRoots: true });
      await expect(api.setStdioPolicy({ profile: 'full', strictRoots: true, allowedRoots: [] })).rejects.toThrow();
      expect(await api.setUnrestrictedMode({ enabled: false })).toMatchObject({ unrestricted: false });
      const initial = await api.getDashboard();
      expect(initial.selectedWorkspace?.id).toBe(project.id);
      expect(initial.activeWorkspaces.map(item => item.id)).not.toContain(another.id);
      expect(initial.gitSummary).toMatchObject({ branch: 'main', changedFiles: 1 });
      const policy = { ...initial.destructiveDeletePolicy, approvals: { ...initial.destructiveDeletePolicy.approvals, shell_rmdir: true, git_rm: true } };
      expect(await api.setAiDeletePolicy({ policy })).toMatchObject({ enabled: false, policy });
      const settings = { ...initial.settings, updateAutoCheck: false, updateIntervalMinutes: 45, tunnelAutoReconnect: false, launchAtStartup: false };
      expect(await api.setUserSettings({ settings })).toMatchObject({ settings: { updateAutoCheck: false, updateIntervalMinutes: 45 } });
      const backup = await api.createBackup();
      expect(backup.id).toBeTruthy();
      expect(backup.sizeBytes).toBeGreaterThan(0);
      const diff = await api.getGitDiff({ workspaceId: project.id, path: 'tracked.txt', staged: false });
      expect(diff.patch).toContain('-original');
      expect(diff.patch).toContain('+modified');
      // The renderer obtains project and file choices in separate requests.
      const projectChoices = await api.inspectWorkflowChoices({ workspaceId: project.id });
      expect(projectChoices).toMatchObject({ projectVersion: '1.2.3', branches: expect.arrayContaining(['main']), file: null });
      const choices = await api.inspectWorkflowChoices({ workspaceId: project.id, filePath: 'input.csv' });
      expect(choices.file).toMatchObject({ fileType: 'csv', sheets: [{ columns: ['sku', 'quantity'] }] });
      expect((await api.listWorkflowTemplates({ workspaceId: project.id })).map(item => item.id)).toContain('connection-check');
      const draft = await api.prepareWorkflow({ workspaceId: project.id, templateId: 'connection-check', inputs: { connection: 'tunnel' } });
      expect(draft).toMatchObject({ workspaceId: project.id, templateId: 'connection-check', inputs: { connection: 'tunnel' }, digest: expect.stringMatching(/^[a-f0-9]{64}$/) });
      expect((await api.prepareWorkflow({ workspaceId: project.id, templateId: 'connection-check', inputs: { connection: 'tunnel' } })).digest).toBe(draft.digest);
      expect(await api.startMcp({ workspaceId: project.id })).toMatchObject({ running: true, workspaceId: project.id, url: expect.stringMatching(/^http:\/\/127\.0\.0\.1:/) });
      expect(await api.restartMcp()).toMatchObject({ running: true, workspaceId: project.id });
      // The local token is retrieved by the isolated host fixture only, not
      // exposed by the public renderer API or written to test receipts.
      const endpoint = await host.request<{ url: string; accessToken: string }>('startMcp', { workspaceId: project.id });
      const call = await connectMcp(endpoint);
      expect(await call('read_file', { workspaceId: project.id, path: 'tracked.txt' })).toMatchObject({ content: 'modified\n' });
      await api.setPermissionProfile({ profile: 'balanced' });
      const goal = await call<{ goalId: string; revision: number }>('run_goal', {
        workspaceId: project.id, goalKey: 'renderer-fixture', objective: 'Verify desktop goal projection',
        scheduledContinuation: 'off', plan: { steps: [{ id: 'verify', title: 'Verify renderer' }] },
      });
      await call('checkpoint_goal', {
        goalId: goal.goalId, expectedRevision: goal.revision,
        currentPhase: 'Observed', summary: 'Native fixture checkpoint', nextAction: 'Inspect desktop result',
        blockers: [], evidence: [], stepUpdates: [{ stepId: 'verify', status: 'completed' }],
      });
      const history = await api.getCallHistory({ workspaceId: project.id, toolName: 'read_file', limit: 10 });
      expect(history.items).toEqual(expect.arrayContaining([expect.objectContaining({ toolName: 'read_file', outcome: 'success' })]));
      expect(await api.getDoctorGoals({ workspaceId: project.id, view: 'results' })).toEqual(expect.arrayContaining([expect.objectContaining({ goalId: goal.goalId, status: 'active' })]));
      expect(await api.getTaskResult({ workspaceId: project.id, goalId: goal.goalId })).toMatchObject({
        goalId: goal.goalId, goalRevision: goal.revision + 1, progress: { lastCheckpointSummary: 'Native fixture checkpoint', steps: [{ id: 'verify', status: 'completed' }] },
      });
      const observed = await api.getDashboard();
      const row = observed.workLog.find(item => item.toolName === 'read_file' && item.kind === 'result');
      expect(row?.sessionId).toBeTruthy();
      expect(row?.targetDetail?.detailRef).toBeTruthy();
      const detailRef = row!.targetDetail!.detailRef!;
      const sessionId = row!.sessionId!;
      const detail = await api.resolveActivityTargetDetail({ detailRef });
      expect(detail).toMatchObject({ status: 'complete', detail: { items: expect.arrayContaining(['tracked.txt']) } });
      expect(await api.searchActivityTargetDetails({ query: 'TRACKED.TXT', candidates: [
        { id: 'read-result', detailRef }, { id: 'unknown-result', detailRef: 'missing' },
      ] })).toEqual({ matchingIds: ['read-result'] });
      expect((await api.loadLogSessionHistory({ workspaceId: project.id, sessionId })).workLog.some(item => item.toolName === 'read_file')).toBe(true);
      const logLines = (await api.getLogSnapshot()).lines;
      const originalLines = logLines.filter(line => line.source === 'mcp' && line.workspaceId === project.id && line.sessionId === sessionId);
      expect(originalLines.length).toBeGreaterThan(0);
      expect(await api.clearLogBuffer({ source: 'mcp', workspaceId: project.id, sessionId })).toEqual({ cleared: true });
      const afterClear = new Set((await api.getLogSnapshot()).lines.map(line => line.id));
      expect(originalLines.every(line => !afterClear.has(line.id))).toBe(true);
      expect((await api.getCallHistory({ workspaceId: project.id, toolName: 'read_file' })).items).not.toHaveLength(0);
      expect(await api.clearWorkLog({ workspaceId: project.id, sessionId })).toEqual({ cleared: true });
      expect((await api.getDashboard()).workLog.some(item => item.sessionId === sessionId)).toBe(false);
      expect((await api.getCallHistory({ workspaceId: project.id, toolName: 'read_file' })).items).not.toHaveLength(0);
      await call('finish_goal', { goalId: goal.goalId, expectedRevision: goal.revision + 1, status: 'completed', summary: 'Fixture complete' });
      await api.setPermissionProfile({ profile: 'safe' });
      expect(await api.stopMcp()).toMatchObject({ running: false, url: null });
      const catalog = await api.getToolCatalog({ locale: 'th' });
      expect(catalog.items.some(item => item.name === 'read_file')).toBe(true);
      await api.setToolAvailability({ locale: 'th', name: 'read_file', enabled: false });
      expect((await api.getToolCatalog({ locale: 'th' })).items.find(item => item.name === 'read_file')).toMatchObject({ userPreference: 'disabled', effectiveExposed: false });
      await api.resetToolAvailability({ locale: 'th', name: 'read_file' });
      expect((await api.getToolCatalog({ locale: 'en' })).items.find(item => item.name === 'read_file')).toMatchObject({ userPreference: 'default', effectiveExposed: true });
      expect(await api.listProcesses()).toEqual([]);
      const processInfo = await api.startProcess({ workspaceId: project.id, mode: 'fixture' });
      expect(processInfo).toMatchObject({ workspaceId: project.id, state: 'running' });
      try {
        let ready = false;
        for (let attempt = 0; attempt < 40; attempt++) {
          if ((await api.listProcesses()).some(item => item.id === processInfo.id && item.logSummary.includes('fixture-ready'))) {
            ready = true; break;
          }
          await delay(100);
        }
        expect(ready).toBe(true);
      } finally {
        expect(await api.stopProcess({ processId: processInfo.id })).toEqual({ stopped: true });
      }
      expect((await api.listProcesses()).find(item => item.id === processInfo.id)?.state).toBe('stopped');
      const dev = await api.startProcess({ workspaceId: project.id, mode: 'project-dev' });
      let completed = false;
      for (let attempt = 0; attempt < 100; attempt++) {
        const item = (await api.listProcesses()).find(row => row.id === dev.id);
        if (item?.state === 'exited' && item.logSummary.includes('fixture-dev-completed')) {
          completed = true; break;
        }
        if (item?.state === 'failed') throw new Error('Project dev failed: ' + item.logSummary);
        await delay(100);
      }
      if (!completed) await api.stopProcess({ processId: dev.id });
      expect(completed).toBe(true);
      expect(await api.stopProcess({ processId: dev.id })).toEqual({ stopped: false });
      expect((await api.getLogSnapshot()).lines.some(line =>
        line.source === 'process' && line.text.includes(dev.id) && line.text.includes('exited exitCode=0'))).toBe(true);
      expect(await api.getCallHistory({ workspaceId: project.id, limit: 5 })).toMatchObject({ items: expect.any(Array) });
      expect(await api.getDoctorGoals({ workspaceId: project.id })).toEqual(expect.arrayContaining([expect.objectContaining({ goalId: goal.goalId, status: 'completed' })]));
      expect(await api.getResourceSnapshot({ workspaceId: project.id })).toMatchObject({ workspaceId: project.id });
      await expect(api.deleteWorkspace({ workspaceId: another.id, userConfirmed: false })).rejects.toThrow();

      const externalOrigin = 'https://proxy.fixture.invalid';
      await api.setRemoteMcpTransport({ transport: 'custom' });
      await expect(api.setRemoteMcpPublicOrigin({ publicOrigin: 'http://127.0.0.1' })).rejects.toThrow();
      expect(await api.setRemoteMcpPublicOrigin({ publicOrigin: externalOrigin })).toMatchObject({
        transport: 'custom', configuredPublicOrigin: externalOrigin, publicMcpUrl: null,
      });
      expect(await api.setRemoteMcpTransport({ transport: 'local' })).toMatchObject({
        transport: 'local', configuredPublicOrigin: null,
      });
      expect(await api.startRemoteMcp()).toMatchObject({
        state: 'running', transport: 'local', autoStartEnabled: true, publicMcpUrl: null,
      });
      await host.close();
      host = await startFixture(resolve(executable!), profile);
      const restarted = await host.api.getDashboard();
      // The restarted owner now detaches its automatic Remote MCP start so the
      // dashboard reply is not held by provider I/O. Poll the state the panel
      // would show until the start settles instead of assuming it already ran.
      let remoteMcp = await host.api.getRemoteMcpStatus();
      for (let attempt = 0; attempt < 100 && remoteMcp.state !== 'running'; attempt++) {
        await delay(100);
        remoteMcp = await host.api.getRemoteMcpStatus();
      }
      expect(remoteMcp).toMatchObject({
        state: 'running', transport: 'local', autoStartEnabled: true, publicMcpUrl: null,
        localMcpUrl: expect.stringMatching(/^http:\/\/127\.0\.0\.1:/),
      });
      expect(await host.api.stopRemoteMcp()).toMatchObject({ state: 'stopped', autoStartEnabled: false });
      expect(await host.api.setRemoteMcpTransport({ transport: 'custom' })).toMatchObject({
        configuredPublicOrigin: externalOrigin, publicMcpUrl: null,
      });
      expect(restarted.locale).toBe('th');
      expect(restarted.permissionProfile).toBe('safe');
      expect(restarted.stdioPermissionProfile).toBe('balanced');
      expect(restarted.stdioStrictRoots).toBe(true);
      expect(restarted.destructiveDeletePolicy).toEqual(policy);
      expect(restarted.settings.updateIntervalMinutes).toBe(45);
      expect(restarted.backups.map(item => item.id)).toContain(backup.id);
      expect(restarted.selectedWorkspace?.id).toBe(project.id);
      expect((await host.api.listWorkspaces()).find(item => item.id === another.id)?.archivedAt).toBeTruthy();
      const removed = await host.api.deleteWorkspace({ workspaceId: another.id, userConfirmed: true });
      expect(removed).toMatchObject({ deleted: true, workspaceId: another.id, backupId: expect.any(String) });
      expect((await host.api.listWorkspaces()).map(item => item.id)).not.toContain(another.id);
      expect(await realpath(second)).toBe(second);
      expect(await readFile(join(workspace, 'tracked.txt'), 'utf8')).toBe('modified\n');
    } finally {
      await host?.close();
      await rm(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
    }
  }, 90_000);
});
