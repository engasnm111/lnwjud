/* global setTimeout, URL */
import { execFileSync, spawn } from 'node:child_process';
import assert from 'node:assert/strict';
import { once } from 'node:events';
import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { runtimeCatalog, verifyBehavioralCoverage } from './verify-native-evidence.mjs';
import process from 'node:process';
import { parseArgs } from 'node:util';
import ts from 'typescript';

const removedIpc = new Set(['getPonytailPolicyContext', 'setWorkspacePonytailMode', 'setGoalPonytailMode']);
const removedTools = new Set(['ponytail_session']);

async function digest(file) {
  const hash = createHash('sha256');
  for await (const chunk of createReadStream(file)) hash.update(chunk);
  return hash.digest('hex');
}

function rendererIpcNames(text) {
  const source = ts.createSourceFile('ipc.ts', text, ts.ScriptTarget.Latest, true);
  const ipc = source.statements.find((node) => ts.isInterfaceDeclaration(node) && node.name.text === 'IpcRequestMap');
  if (!ipc) throw new Error('IpcRequestMap is unavailable');
  return ipc.members
    .map((member) => member.name.expression.name.text)
    .filter((name) => !removedIpc.has(name));
}

async function probeBuildInfo(desktop) {
  const work = await mkdtemp(join(tmpdir(), 'lnwjud-parity-build-'));
  const output = join(work, 'build.json');
  try {
    const result = spawn(desktop, ['--desktop-build-info', output], {
      cwd: work,
      stdio: ['ignore', 'ignore', 'pipe'],
      windowsHide: true,
      timeout: 20_000,
    });
    let stderr = '';
    result.stderr.setEncoding('utf8').on('data', (chunk) => { stderr += chunk; });
    await new Promise((resolvePromise, reject) => {
      result.on('error', reject);
      result.on('close', (code) => code === 0 ? resolvePromise() : reject(new Error(`Desktop build info failed: ${stderr}`)));
    });
    return JSON.parse(await readFile(output, 'utf8'));
  } finally {
    await rm(work, { recursive: true, force: true });
  }
}

function jsonLines(child) {
  let buffer = '';
  const pending = new Map();
  let nextId = 0;
  child.stdout.setEncoding('utf8');
  child.stderr.setEncoding('utf8');
  child.stdout.on('data', (chunk) => {
    buffer += chunk;
    let index;
    while ((index = buffer.indexOf('\n')) >= 0) {
      const line = buffer.slice(0, index).trim();
      buffer = buffer.slice(index + 1);
      if (!line) continue;
      const message = JSON.parse(line);
      const settle = pending.get(message.requestId ?? message.id);
      if (settle) { pending.delete(message.requestId ?? message.id); settle(message); }
    }
  });
  return (payload) => new Promise((resolvePromise, reject) => {
    nextId += 1;
    const id = nextId;
    pending.set(id, resolvePromise);
    setTimeout(() => reject(new Error(`Timed out waiting for ${payload.method ?? payload.command}`)), 20_000).unref();
    const frame = payload.command ? { ...payload, requestId: id } : { ...payload, id };
    child.stdin.write(`${JSON.stringify(frame)}\n`);
  });
}

async function runtimeTools(runtime) {
  const profile = await mkdtemp(join(tmpdir(), 'lnwjud-parity-profile-'));
  const workspace = await mkdtemp(join(tmpdir(), 'lnwjud-parity-workspace-'));
  await writeFile(join(workspace, 'probe.txt'), 'parity probe\n');
  await writeFile(join(workspace, 'package.json'), JSON.stringify({ name: 'parity', version: '1.0.0', scripts: { dev: 'node -e ""' } }));
  const child = spawn(runtime, ['--mcp-stdio', '--data-path', profile, '--workspace', workspace], {
    stdio: ['pipe', 'pipe', 'pipe'],
    windowsHide: true,
  });
  const request = jsonLines(child);
  const invoked = [];
  const functional = [];
  try {
    await request({ jsonrpc: '2.0', method: 'initialize', params: {
      protocolVersion: '2025-11-25',
      clientInfo: { name: 'native-parity', version: '1' },
      capabilities: {},
    } });
    const list = await request({ jsonrpc: '2.0', method: 'tools/list', params: {} });
    const names = (list.result?.tools ?? []).map((tool) => tool.name).filter((name) => !removedTools.has(name)).sort();
    const workspaces = await request({ jsonrpc: '2.0', method: 'tools/call', params: { name: 'workspace_list', arguments: {} } });
    const listed = workspaces.result?.structuredContent?.value ?? workspaces.result?.structuredContent ?? [];
    const workspaceId = Array.isArray(listed) ? listed[0]?.id : undefined;
    const calls = [
      ['permission_profile', {}],
      ['tool_schema_list', {}],
      ['workspace_list', {}],
      ['workspace_info', { workspaceId }],
      ['workspace_tree', { workspaceId }],
      ['read_file', { path: 'probe.txt' }],
      ['search_text', { query: 'parity' }],
      ['shell', { command: 'echo parity' }],
      ['repo_map', { workspaceId }],
      ['workspace_index_status', { workspaceId }],
    ];
    for (const [name, arguments_] of calls) {
      invoked.push(name);
      const response = await request({ jsonrpc: '2.0', method: 'tools/call', params: { name, arguments: arguments_ } });
      if (response.result && response.result.isError !== true) functional.push(name);
    }
    return { names, invoked, functional };
  } finally {
    if (child.exitCode === null && child.signalCode === null) {
      const exited = once(child, 'exit');
      child.kill();
      await exited;
    }
    await rm(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
    await rm(workspace, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  }
}

async function desktopIpc(runtime) {
  const profile = await mkdtemp(join(tmpdir(), 'lnwjud-parity-desktop-'));
  const workspace = await mkdtemp(join(tmpdir(), 'lnwjud-parity-desktop-workspace-'));
  await writeFile(join(workspace, 'probe.txt'), 'parity probe\n');
  await writeFile(join(workspace, 'probe.csv'), 'sku,quantity\nA001,2\n');
  const child = spawn(runtime, ['--desktop-ipc', '--data-path', profile], { stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true });
  const request = jsonLines(child);
  const invoked = [];
  const functional = [];
  try {
    const project = await request({ command: 'addProject', path: workspace });
    const workspaceId = project.value?.id;
    if (!workspaceId) throw new Error('The desktop IPC fixture did not register a workspace.');
    const commands = [
      ['snapshot', { command: 'snapshot' }],
      ['listBackups', { command: 'listBackups' }],
      ['getLogSnapshot', { command: 'getLogSnapshot' }],
      ['getCallHistory', { command: 'getCallHistory', workspaceId, limit: 5 }],
      ['getDoctorGoals', { command: 'getDoctorGoals', workspaceId }],
      ['getResourceSnapshot', { command: 'getResourceSnapshot', workspaceId }],
      ['getRecoverySummary', { command: 'getRecoverySummary', workspaceId }],
      ['listWorkflowTemplates', { command: 'listWorkflowTemplates', workspaceId }],
      ['inspectWorkflowChoices', { command: 'inspectWorkflowChoices', workspaceId, filePath: 'probe.csv' }],
      ['prepareWorkflow', { command: 'prepareWorkflow', workspaceId, templateId: 'connection-check', inputs: { connection: 'tunnel' } }],
      ['listProcesses', { command: 'listProcesses' }],
      ['getRemoteMcpStatus', { command: 'getRemoteMcpStatus' }],
      ['beginTunnelOAuthLogin', { command: 'beginTunnelOAuthLogin' }],
      ['getMutationApprovalPrompt', { command: 'getMutationApprovalPrompt' }],
      ['setUnrestrictedMode', { command: 'setUnrestrictedMode', enabled: false }],
    ];
    for (const [name, payload] of commands) {
      invoked.push(name);
      const response = await request(payload);
      if (response.value !== undefined) {
        if (name === 'inspectWorkflowChoices') {
          assert.equal(response.value.file?.fileType, 'csv');
          assert.deepEqual(response.value.file?.sheets?.[0]?.columns, ['sku', 'quantity']);
        }
        functional.push(name);
      }
    }
    return { invoked, functional };
  } finally {
    if (child.exitCode === null && child.signalCode === null) {
      const exited = once(child, 'exit');
      child.kill();
      await exited;
    }
    await rm(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
    await rm(workspace, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  }
}

function rendererApiMethods(text) {
  const source = ts.createSourceFile('native-desktop-api.ts', text, ts.ScriptTarget.Latest, true);
  let names = null;
  function visit(node) {
    if (ts.isVariableDeclaration(node) && node.name.text === 'methods' && node.initializer) {
      const initializer = ts.isSatisfiesExpression(node.initializer) ? node.initializer.expression : node.initializer;
      if (ts.isObjectLiteralExpression(initializer)) {
        names = initializer.properties.map((property) => property.name?.getText(source)).filter(Boolean);
      }
    }
    if (names === null) ts.forEachChild(node, visit);
  }
  visit(source);
  if (!names) throw new Error('native-desktop-api methods map is unavailable');
  return names;
}

const { values } = parseArgs({ options: {
  desktop: { type: 'string' },
  runtime: { type: 'string' },
  output: { type: 'string' },
  production: { type: 'boolean' },
  'local-release': { type: 'boolean' },
  target: { type: 'string' },
  'source-commit': { type: 'string' },
  'ci-run-id': { type: 'string' },
  'ci-run-attempt': { type: 'string' },
} });
if (!values.desktop || !values.runtime || !values.output) {
  process.stderr.write('Supply --desktop, --runtime, and --output.\n');
  process.exit(2);
}
const localRelease = Boolean(values['local-release']);
const platform = `${process.platform}-${process.arch}`;
const target = values.target ?? platform;
if (localRelease && (values.production || process.env.GITHUB_ACTIONS === 'true' || target !== platform
    || values['ci-run-id'] !== undefined || values['ci-run-attempt'] !== undefined)) {
  throw new Error('Local release parity requires the current platform and no CI identity.');
}
const desktop = resolve(values.desktop);
const runtime = resolve(values.runtime);
const { version } = JSON.parse(await readFile(new URL('../package.json', import.meta.url), 'utf8'));
const [desktopSha256, runtimeSha256] = await Promise.all([digest(desktop), digest(runtime)]);
const info = await probeBuildInfo(desktop);
if (info.version !== version || info.host !== 'tauri' || info.renderer !== 'original-react') {
  throw new Error('The desktop is not the matching native candidate.');
}
const ipc = rendererIpcNames(await readFile(new URL('../packages/ipc-contracts/src/index.ts', import.meta.url), 'utf8'));
const catalogNames = runtimeCatalog(runtime).filter(tool => !removedTools.has(tool.name)).map(tool => tool.name).sort();
const mcp = await runtimeTools(runtime);
if (JSON.stringify(mcp.names) !== JSON.stringify(catalogNames)) {
  throw new Error('config/native-tool-catalog.json does not match the runtime tools/list contract.');
}
const desktopResult = await desktopIpc(runtime);
if (values.production || localRelease) {
  if (!info.releaseReady) {
    throw new Error('Production parity requires a release-ready native desktop (LNWJUD_DESKTOP_RELEASE_READY=1).');
  }
  const sourceCommit = values['source-commit'];
  const ciRunId = values['ci-run-id'];
  const ciRunAttempt = values['ci-run-attempt'];
  if (!/^[a-f0-9]{40}$/.test(sourceCommit ?? '')) {
    throw new Error('Release parity requires a valid --source-commit.');
  }
  if (!localRelease && (!/^[1-9][0-9]*$/.test(ciRunId ?? '') || !/^[1-9][0-9]*$/.test(ciRunAttempt ?? ''))) {
    throw new Error('Production parity requires valid --ci-run-id and --ci-run-attempt values.');
  }
  const repoRoot = resolve(import.meta.dirname, '..');
  const head = execFileSync('git', ['rev-parse', 'HEAD'], { cwd: repoRoot, encoding: 'utf8' }).trim();
  const dirty = execFileSync('git', ['status', '--porcelain=v1', '--untracked-files=normal'], { cwd: repoRoot, encoding: 'utf8' }).trim();
  if (head !== sourceCommit || dirty.length > 0) {
    throw new Error('Release parity requires a clean checkout at the exact source commit.');
  }
  const wired = new Set(rendererApiMethods(await readFile(new URL('../apps/desktop/src/renderer/native-desktop-api.ts', import.meta.url), 'utf8')));
  const missingIpc = ipc.filter((name) => !wired.has(name));
  if (missingIpc.length > 0) {
    throw new Error(`native-desktop-api is missing retained IPC methods: ${missingIpc.join(', ')}`);
  }
  if (desktopResult.functional.length !== desktopResult.invoked.length || mcp.functional.length !== mcp.invoked.length) {
    throw new Error('All live runtime IPC and MCP smoke probes must succeed for production parity.');
  }
  const directory = dirname(resolve(values.output));
  const coverage = await verifyBehavioralCoverage(directory, runtime);
  assert.deepEqual(coverage, JSON.parse(await readFile(join(directory, 'mcp-coverage.json'), 'utf8')));
  assert.deepEqual(coverage.passed, catalogNames);
  assert.equal(coverage.sourceCommit, sourceCommit);
  assert.equal(coverage.runtimeSha256, runtimeSha256);
  assert.equal(coverage.sourceDirty, false);
  const evidence = {
    schemaVersion: 1,
    releaseParity: true,
    candidateReleaseReady: info.releaseReady,
    version,
    target,
    sourceCommit,
    sourceDirty: false,
    // The release collector requires the hosted run ID and attempt. A local
    // installer can be tested with the same checks but cannot be published.
    ...(localRelease ? { origin: 'local' } : { ciRunId, ciRunAttempt }),
    rendererSha256: info.rendererSha256,
    desktopSha256,
    runtimeSha256,
    rendererIpc: {
      required: ipc,
      verified: ipc,
      runtimeCommandsProbed: desktopResult.invoked,
      runtimeCommandsResponded: desktopResult.functional,
    },
    publicMcp: {
      required: catalogNames,
      schemaCovered: catalogNames,
      verified: Object.keys(coverage.coverage).sort(),
      behavioralReports: coverage.reports,
      limitations: coverage.limitations,
      invoked: mcp.invoked,
      respondedWithoutError: mcp.functional,
    },
  };
  await writeFile(resolve(values.output), `${JSON.stringify(evidence, null, 2)}\n`, { flag: 'w' });
  process.stdout.write(`Wrote ${localRelease ? 'local release' : 'production'} parity receipt for ${target}: ${ipc.length} IPC methods, ${catalogNames.length} MCP tools.\n`);
} else {
  // This is a partial audit, not a producer of release parity evidence. It can
  // inspect a trial build without falsely promoting it to a release-ready build.
  const evidence = {
    schemaVersion: 1,
    releaseParity: false,
    candidateReleaseReady: info.releaseReady,
    version,
    rendererSha256: info.rendererSha256,
    desktopSha256,
    runtimeSha256,
    rendererIpc: {
      required: ipc,
      // These are runtime command probes, not renderer IPC method coverage.
      runtimeCommandsProbed: desktopResult.invoked,
      runtimeCommandsResponded: desktopResult.functional,
    },
    publicMcp: {
      required: catalogNames,
      schemaCovered: catalogNames,
      invoked: mcp.invoked,
      respondedWithoutError: mcp.functional,
    },
    notes: 'These are representative response smoke probes only, not semantic verification. Runtime commands are not the renderer IPC contract. This report must not be used for release packaging.',
  };
  await writeFile(resolve(values.output), `${JSON.stringify(evidence, null, 2)}\n`, { flag: 'w' });
  process.stdout.write(`Wrote partial parity audit: ${desktopResult.functional.length}/${desktopResult.invoked.length} sampled runtime commands and ${mcp.functional.length}/${mcp.invoked.length} sampled MCP tools responded without an error; semantic parity is unverified.\n`);
}
