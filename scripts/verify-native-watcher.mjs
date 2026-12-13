import assert from 'node:assert/strict';
import { Buffer } from 'node:buffer';
import { spawn, execFile as execFileCallback } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { readFile, unlink, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { join, resolve } from 'node:path';
import process from 'node:process';
import { createInterface } from 'node:readline';
import { clearTimeout, setTimeout } from 'node:timers';
import { setTimeout as delay } from 'node:timers/promises';
import { URL, pathToFileURL } from 'node:url';
import { promisify } from 'node:util';

const { AbortSignal, WebSocket, fetch } = globalThis;
const execFile = promisify(execFileCallback);
const version = '2025-11-25';
const throttle = { timeout: 18_000, windowsHide: true };
const tokenSetting = 'watcher_access_token_v1';
const instanceSetting = 'watcher_instance_id_v1';
const fixtureInstance = 'df0c21b9-fc2b-4f42-975b-1fa0b22af842';

export function assertWatcherRuntimeVersion(actual) {
  const { version: expected } = createRequire(import.meta.url)('../package.json');
  assert.ok(typeof expected === 'string' && expected.length > 0, 'Missing package version');
  assert.equal(actual, expected, 'Watcher reported a different runtime version');
}

export async function makeLegacyWatcherFixture(profile, repository) {
  assert.equal(process.platform, 'win32', 'This fixture uses actual Windows Electron encryption');
  const require = createRequire(join(repository, 'apps/desktop/package.json'));
  const electron = require('electron');
  const token = randomBytes(32).toString('base64url');
  const input = join(profile, 'synthetic-watcher-token');
  const encoded = join(profile, 'synthetic-watcher-envelope');
  const probe = join(profile, 'encrypt-watcher-fixture.cjs');
  await writeFile(input, token, { mode: 0o600, flag: 'wx' });
  await writeFile(probe, [
    "const { app, safeStorage } = require('electron');",
    "const { readFileSync, writeFileSync } = require('node:fs');",
    "const { join } = require('node:path');",
    "app.setPath('userData', __dirname);",
    'app.whenReady().then(async () => {',
    "  const token = readFileSync(join(__dirname, 'synthetic-watcher-token'), 'utf8');",
    '  if (!(await safeStorage.isAsyncEncryptionAvailable())) throw Error("Safe storage unavailable");',
    '  const encrypted = await safeStorage.encryptStringAsync(token);',
    '  if ((await safeStorage.decryptStringAsync(encrypted)).result !== token) throw Error("Round trip failed");',
    '  const body = { v: 1, purpose: "watcher_access_token", payload: encrypted.toString("base64") };',
    '  const envelope = "safe:v1:" + Buffer.from(JSON.stringify(body)).toString("base64");',
    '  writeFileSync(join(__dirname, "synthetic-watcher-envelope"), envelope, { mode: 0o600, flag: "wx" });',
    '  app.quit();',
    '}).catch(() => app.exit(1));',
    '',
  ].join('\n'));
  try {
    const environment = { ...process.env };
    delete environment.ELECTRON_RUN_AS_NODE;
    await execFile(electron, [probe], { ...throttle, env: environment });
    const envelope = await readFile(encoded, 'utf8');
    const body = JSON.parse(Buffer.from(envelope.slice('safe:v1:'.length), 'base64').toString('utf8'));
    assert.equal(body.purpose, 'watcher_access_token');
    assert.equal(Buffer.from(body.payload, 'base64').subarray(0, 3).toString(), 'v10');
    await readFile(join(profile, 'Local State'));
    return { token, envelope, tokenSetting, instanceSetting, instanceId: fixtureInstance };
  } finally {
    await unlink(input);
  }
}

export async function verifyNativeWatcher(binary, data, workspace, fixture, { exercise } = {}) {
  const companion = process.env.LNWJUD_WATCHER_COMPANION;
  assert.ok(companion, 'Supply the source-verified Watcher v0.2.9 transport module for this check');
  const { HttpWatcherTransport } = await import(pathToFileURL(resolve(companion)).href);
  const originalWindow = globalThis.window;
  if (originalWindow === undefined) {
    globalThis.window = {
      setTimeout: globalThis.setTimeout.bind(globalThis),
      clearTimeout: globalThis.clearTimeout.bind(globalThis),
    };
  }
  try {
    await verifyHost(binary, data, workspace, fixture, HttpWatcherTransport, exercise);
  } finally {
    if (originalWindow === undefined) delete globalThis.window;
  }
}

async function verifyHost(binary, data, workspace, fixture, HttpWatcherTransport, exercise) {
  const environment = { ...process.env, LNWJUD_WATCHER_PORT: '0', LNWJUD_WATCHER_PAIR_PORT: '0' };
  const desktop = lineHost(binary, ['--desktop-ipc', '--data-path', data], environment);
  try {
    let watcher;
    for (let turn = 0; turn < 50; turn += 1) {
      watcher = (await desktop.rpc({ command: 'snapshot' })).value.watcher;
      if (watcher.phase !== 'starting') break;
      await delay(50);
    }
    assert.equal(watcher.phase, 'ready');
    const snapshot = new URL('/api/v1/snapshot', watcher.endpoint);
    const pair = new URL(watcher.pairingUrl);
    pair.searchParams.set('format', 'json');
    const pairResponse = await fetch(pair);
    assert.equal(pairResponse.status, 200);
    assert.equal(pairResponse.headers.get('cache-control'), 'no-store');
    const paired = await pairResponse.json();
    assert.equal(paired.protocolVersion, 1);
    assert.equal(paired.endpoint, watcher.endpoint);
    assert.equal(hash(paired.token), hash(fixture.token), 'Watcher pairing credential changed');
    const transport = new HttpWatcherTransport(watcher.endpoint, fixture.token);
    const status = await transport.getSnapshot();
    assert.equal(status.instance.id, fixture.instanceId);
    assertWatcherRuntimeVersion(status.runtime.version);
    assert.deepEqual(status.workspaces.map(({ id }) => id), ['recorded-workspace']);
    if (!exercise) return;

    assert.equal((await fetch(snapshot)).status, 401);
    assert.equal((await fetch(snapshot, { headers: { Authorization: 'Bearer ' + 'b'.repeat(48) } })).status, 401);
    const preflight = await fetch(snapshot, {
      method: 'OPTIONS',
      headers: { Origin: 'https://watcher.example', 'Access-Control-Request-Method': 'GET', 'Access-Control-Request-Headers': 'authorization' },
    });
    assert.equal(preflight.status, 204);
    assert.equal(preflight.headers.get('access-control-allow-origin'), '*');
    assert.equal((await fetch(pair, { headers: { 'x-forwarded-host': 'watcher.example' } })).status, 403);
    assert.equal((await fetch(pair, { headers: { Origin: 'https://watcher.example' } })).status, 403);
    assert.equal((await fetch(new URL('/api/v1/pair', watcher.endpoint))).status, 404);
    const page = await fetch(watcher.pairingUrl, { headers: { Accept: 'text/html' } });
    assert.equal(page.status, 200);
    assert.match(page.headers.get('content-security-policy'), /frame-ancestors 'none'/);
    assert.match(await page.text(), /type="password"/);
    await rejectsWrongToken(watcher.endpoint);

    const activity = [];
    let connected = false;
    const unsubscribe = transport.subscribe((event) => activity.push(event), (state) => {
      if (state === 'connected') connected = true;
    });
    try {
      await until(() => connected, 'The actual Watcher transport did not authenticate');
      const mcp = lineHost(binary, ['--mcp-stdio', '--data-path', data, '--workspace', workspace], environment, true);
      try {
        const initialize = await mcp.rpc({ method: 'initialize', params: {
          clientInfo: { name: 'watcher acceptance fixture', version: '1.0.0' },
          protocolVersion: version,
          capabilities: {},
        } });
        assert.equal(initialize.result.protocolVersion, version);
        mcp.notify('notifications/initialized');
        const goal = await mcp.call('run_goal', {
          goalKey: 'watcher-fixture',
          objective: 'Review the active project with API_KEY=fixture-value',
          plan: { steps: [{ id: 'review', title: 'Review the changes' }] },
          acceptanceCriteria: [{ id: 'ready', title: 'Verify the result' }],
        });
        const checkpoint = await mcp.call('checkpoint_goal', {
          goalId: goal.goalId, expectedRevision: goal.revision,
          currentPhase: 'Review ready', summary: 'Fixture checkpoint',
          blockers: [], nextAction: 'Verify the result', evidence: [],
          stepUpdates: [{ stepId: 'review', status: 'completed' }],
        });
        assert.equal(checkpoint.status, 'active');
        await until(() => activity.some((event) => event.kind === 'checkpoint_goal' && event.status === 'done'),
          'Watcher did not receive a completed tool event');
        assert.ok(activity.some((event) => event.kind === 'run_goal' && event.status === 'running'));
        const updated = await transport.getSnapshot();
        assert.equal(updated.goal.id, goal.goalId);
        assert.equal(updated.goal.lifecycle, 'active');
        assert.equal(updated.goal.completionReady, false);
        assert.equal(updated.goal.milestones[0].status, 'completed');
        assert.equal(updated.goal.acceptanceCriteria[0].status, 'pending');
        assert.match(updated.goal.objective, /\[REDACTED]/);
        assert.ok(!updated.goal.objective.includes('fixture-value'));
        assert.ok(updated.activity.some((event) => event.kind === 'goal.checkpoint'));
        assert.ok(!JSON.stringify(updated).includes(data), 'Native profile path leaked to Watcher');
      } finally {
        await mcp.close();
      }
      const disabled = await desktop.rpc({ command: 'setWatcherEnabled', enabled: false });
      assert.equal(disabled.value, true);
      assert.equal((await desktop.rpc({ command: 'snapshot' })).value.watcher.phase, 'disabled');
      await assert.rejects(fetch(snapshot, { signal: AbortSignal.timeout(3000) }));
    } finally {
      unsubscribe();
    }
  } finally {
    await desktop.close();
  }
}

function hash(token) {
  return createHash('sha256').update(token).digest('hex');
}

async function rejectsWrongToken(endpoint) {
  const url = new URL('/api/v1/events', endpoint);
  url.protocol = 'ws:';
  const socket = new WebSocket(url);
  const closed = new Promise((done) => socket.addEventListener('close', done, { once: true }));
  socket.addEventListener('open', () => {
    socket.send(JSON.stringify({ type: 'auth', token: 'c'.repeat(48) }));
  }, { once: true });
  const event = await Promise.race([closed, delay(4000).then(() => { throw Error('Invalid Watcher token was not refused'); })]);
  assert.equal(event.code, 4401);
}

async function until(predicate, failure) {
  for (let attempt = 0; attempt < 100; attempt += 1) {
    if (predicate()) return;
    await delay(30);
  }
  throw Error(failure);
}

function lineHost(binary, args, env, mcp = false) {
  const child = spawn(binary, args, { env, windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'] });
  const stopped = once(child, 'exit');
  const readers = createInterface({ input: child.stdout });
  const lines = readers[Symbol.asyncIterator]();
  let sequence = 0;
  let diagnostics = '';
  child.stderr.on('data', (chunk) => { diagnostics = (diagnostics + chunk).slice(-4096); });
  const deadline = setTimeout(() => child.kill(), 25_000);
  deadline.unref();

  async function rpc(fields) {
    const id = ++sequence;
    const frame = mcp ? { jsonrpc: '2.0', id, ...fields } : { requestId: id, ...fields };
    child.stdin.write(JSON.stringify(frame) + '\n');
    for (;;) {
      const line = await lines.next();
      assert.equal(line.done, false, diagnostics || 'Native fixture exited unexpectedly');
      const reply = JSON.parse(line.value);
      if ((mcp ? reply.id : reply.requestId) !== id) continue;
      assert.equal(reply.error, undefined);
      return reply;
    }
  }

  return {
    rpc,
    notify(method) {
      child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method }) + '\n');
    },
    async call(name, args) {
      const { result } = await rpc({ method: 'tools/call', params: { name, arguments: args } });
      assert.ok(!result.isError, name + ' returned a tool error');
      return result.structuredContent;
    },
    async close() {
      child.stdin.end();
      try {
        const [code] = await stopped;
        assert.equal(code, 0, diagnostics || 'Native fixture could not stop cleanly');
      } finally {
        clearTimeout(deadline);
        readers.close();
      }
    },
  };
}
