import assert from 'node:assert/strict';
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, readFile, realpath, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { basename, dirname, join, resolve } from 'node:path';
import { performance } from 'node:perf_hooks';
import process from 'node:process';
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
$ErrorActionPreference = 'Stop'
$deadline = [DateTimeOffset]::UtcNow.AddSeconds(8)
do {
    $owned = Get-Process -Id $env:LNWJUD_SMOKE_APP_PID -ErrorAction Stop
    try {
        if ($owned.Path -ine $env:LNWJUD_SMOKE_APP_PATH) {
            Write-Error 'The smoke PID does not identify the expected desktop.'
        }
        $owned.Refresh()
        if ($owned.MainWindowHandle -ne [IntPtr]::Zero -and $owned.MainWindowTitle -eq 'lnwjud') {
            if ($owned.CloseMainWindow()) { exit 0 }
        }
    } finally { $owned.Dispose() }
    Start-Sleep -Milliseconds 100
} while ([DateTimeOffset]::UtcNow -lt $deadline)
Write-Error 'No close request was accepted by the owned lnwjud main window.'
`], {
    env: { ...process.env, LNWJUD_SMOKE_APP_PID: String(child.pid), LNWJUD_SMOKE_APP_PATH: desktop },
    stdio: ['ignore', 'pipe', 'pipe'],
    encoding: 'utf8',
    windowsHide: true,
    timeout: 12_000,
  });
  return { accepted: close.status === 0, detail: close.error?.message ?? close.stderr?.trim() ?? '' };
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
      const input = `${JSON.stringify({ command: 'setUserSettings', requestId: 1,
        settings: { closeBehavior: 'quit', startMinimized: false, updateAutoCheck: false } })}\n`;
      const saved = JSON.parse(command(runtime, ['--desktop-ipc', '--data-path', data], input));
      assert.equal(saved.value?.settings?.closeBehavior, 'quit', 'Could not configure the isolated Windows profile to quit.');
      assert.equal(saved.value.settings.startMinimized, false);
      assert.equal(saved.value.settings.updateAutoCheck, false);
    }
    child = spawn(desktop, ['--data-path', data, '--ready-file', readyFile], {
      cwd: fixture,
      stdio: ['ignore', 'ignore', 'pipe'],
      // This is a GUI launch, not a hidden console command.
      windowsHide: false,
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
    let closeDetail = '';
    if (child?.pid && child.exitCode === null && child.signalCode === null) {
      if (started && windows) {
        const close = requestWindowsClose(child, desktop);
        graceful = close.accepted;
        closeDetail = close.detail;
      }
      if (!graceful) child.kill();
      // The runtime's orderly tunnel shutdown alone has an 18-second
      // deadline. Allow it to complete, without accepting a forced exit.
      if (!await Promise.race([exited, delay(graceful ? 30_000 : 5000, false, { ref: false })])) {
        closeDetail = 'The accepted window-close request did not complete orderly shutdown.';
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
    if (started && windows) assert.ok(graceful && child.exitCode === 0,
      `The isolated Windows desktop did not quit cleanly (exit=${child.exitCode}, signal=${child.signalCode}). ${closeDetail} ${stderr}`);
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
