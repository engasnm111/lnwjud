import assert from 'node:assert/strict';
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, readFile, realpath, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { basename, dirname, join, resolve } from 'node:path';
import { performance } from 'node:perf_hooks';
import process from 'node:process';
import { DatabaseSync } from 'node:sqlite';
import { setTimeout as delay } from 'node:timers/promises';
import { URL, fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const project = fileURLToPath(new URL('..', import.meta.url));
const verifier = fileURLToPath(new URL('./verify-native-desktop-package.mjs', import.meta.url));

function command(executable, args, input) {
  return execFileSync(executable, args, { cwd: project, encoding: 'utf8', input, windowsHide: true, timeout: 30_000 }).trim();
}

function requestWindowsClose(child, desktop) {
  const close = spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', `
$owned = Get-Process -Id $env:LNWJUD_SMOKE_APP_PID -ErrorAction Stop
if ($owned.Path -ine $env:LNWJUD_SMOKE_APP_PATH -or !$owned.CloseMainWindow()) { exit 1 }
`], {
    env: { ...process.env, LNWJUD_SMOKE_APP_PID: String(child.pid), LNWJUD_SMOKE_APP_PATH: desktop },
    stdio: 'ignore',
    windowsHide: true,
    timeout: 5000,
  });
  return close.status === 0;
}

async function verifyFirstLaunch(desktop, runtime) {
  const temporary = await realpath(tmpdir());
  const fixture = await mkdtemp(join(temporary, 'lnwjud-native-candidate-'));
  const data = join(fixture, 'profile');
  const readyFile = join(fixture, 'renderer-ready');
  const windows = process.platform === 'win32';
  let child;
  let exited;
  let started = false;
  let stderr = '';
  try {
    if (windows) {
      const input = `${JSON.stringify({ command: 'snapshot', requestId: 1 })}\n`;
      const snapshot = JSON.parse(command(runtime, ['--desktop-ipc', '--data-path', data], input));
      assert.ok(snapshot.value, 'Could not initialize the isolated Windows profile.');
      const database = new DatabaseSync(join(data, 'lnwjud.sqlite'));
      try {
        database.prepare(`INSERT INTO settings (key, value) VALUES ('close_behavior', 'quit')
          ON CONFLICT(key) DO UPDATE SET value = excluded.value`).run();
      } finally {
        database.close();
      }
    }
    child = spawn(desktop, ['--data-path', data, '--ready-file', readyFile], {
      cwd: fixture,
      stdio: ['ignore', 'ignore', 'pipe'],
      windowsHide: true,
    });
    child.stderr.setEncoding('utf8').on('data', (chunk) => { stderr = (stderr + chunk).slice(-4000); });
    exited = once(child, 'exit').then(() => true, () => true);
    await once(child, 'spawn');
    const deadline = performance.now() + 30_000;
    while (performance.now() < deadline) {
      assert.ok(child.exitCode === null && child.signalCode === null, `The native desktop exited before renderer readiness. ${stderr}`);
      const ready = await readFile(readyFile, 'utf8').catch((error) => {
        if (error.code === 'ENOENT') return '';
        throw error;
      });
      if (ready === 'ready') {
        assert.ok((await stat(join(data, 'lnwjud.sqlite'))).isFile(), 'The desktop did not initialize its isolated profile.');
        started = true;
        return;
      }
      await delay(100);
    }
    assert.fail(`The original React renderer did not report readiness. ${stderr}`);
  } finally {
    let graceful = false;
    if (child?.pid && child.exitCode === null && child.signalCode === null) {
      if (started && windows) graceful = requestWindowsClose(child, desktop);
      if (!graceful) child.kill();
      if (!await Promise.race([exited, delay(5000, false, { ref: false })])) {
        graceful = false;
        child.kill('SIGKILL');
        assert.ok(await Promise.race([exited, delay(5000, false, { ref: false })]), 'The isolated desktop did not exit.');
      }
    }
    child?.stderr.destroy();
    const resolved = await realpath(fixture);
    assert.equal(dirname(resolved), temporary);
    assert.ok(basename(resolved).startsWith('lnwjud-native-candidate-'));
    await rm(resolved, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
    if (started && windows) assert.ok(graceful && child.exitCode === 0, 'The isolated Windows desktop did not quit cleanly.');
  }
}

async function main() {
  const { values } = parseArgs({ options: {
    desktop: { type: 'string' },
    runtime: { type: 'string' },
    output: { type: 'string' },
    evidence: { type: 'string' },
  } });
  assert.ok(values.desktop && values.runtime && values.output, 'Supply --desktop, --runtime, and --output.');
  const desktop = resolve(values.desktop);
  const runtime = resolve(values.runtime);
  const sourceCommit = command('git', ['rev-parse', 'HEAD']);
  const sourceDirty = command('git', ['status', '--porcelain=v1', '--untracked-files=normal']).length > 0;
  if (process.env.GITHUB_ACTIONS === 'true') {
    assert.equal(sourceCommit, process.env.GITHUB_SHA, 'Candidate evidence must bind the workflow commit.');
    assert.equal(sourceDirty, false, 'Candidate CI requires a clean checked-out source tree.');
  }
  const proof = values.evidence ? ['--evidence', resolve(values.evidence)] : ['--fixture'];
  const build = JSON.parse(command(process.execPath, [verifier, '--desktop', desktop, '--runtime', runtime, ...proof]));
  assert.equal(command(runtime, ['--version']), `lnwjud-runtime ${build.version}`);
  if (process.platform === 'win32') {
    const containment = JSON.parse(command(runtime, ['--describe-windows-containment']));
    assert.ok(containment, 'The standalone Rust runtime must report its Windows containment pins.');
    assert.deepEqual(build.windowsContainment, containment, 'The desktop and standalone Rust runtime must pin the same containment payload.');
  }
  await verifyFirstLaunch(desktop, runtime);

  const report = {
    schemaVersion: 1,
    mode: 'native-candidate',
    sourceCommit,
    sourceDirty,
    platform: process.platform,
    architecture: process.arch,
    rendererStarted: true,
    releaseParityVerified: Boolean(values.evidence),
    build,
  };
  await writeFile(resolve(values.output), `${JSON.stringify(report, null, 2)}\n`, { flag: 'wx' });
  process.stdout.write(`Verified native renderer startup for ${process.platform}/${process.arch}.\n`);
}

await main();
