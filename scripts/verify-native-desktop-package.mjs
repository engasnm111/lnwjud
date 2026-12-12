import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { lstat, mkdtemp, readFile, rmdir, unlink } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import process from 'node:process';
import { URL, pathToFileURL } from 'node:url';
import { parseArgs } from 'node:util';
import ts from 'typescript';

const rendererEntry = 'apps/desktop/src/renderer/main.tsx';
const removedIpc = new Set(['getPonytailPolicyContext', 'setWorkspacePonytailMode', 'setGoalPonytailMode']);
const removedTools = new Set(['ponytail_session']);
const sha256Pattern = /^[0-9a-f]{64}$/;

function requireCondition(condition, message) {
  if (!condition) throw new Error(message);
}

export function verifyBuildInfo(info, version, fixture = false) {
  requireCondition(info?.schemaVersion === 1 && info.product === 'lnwjud-desktop' && info.host === 'tauri'
    && info.version === version && info.renderer === 'original-react' && info.rendererEntry === rendererEntry
    && typeof info.rendererSha256 === 'string' && sha256Pattern.test(info.rendererSha256)
    && typeof info.releaseReady === 'boolean', 'Packaging requires the matching Rust desktop with the original React renderer embedded.');
  requireCondition(fixture || info.releaseReady, 'The native desktop has not passed release parity.');
}

function requiredRendererIpc(contractText) {
  const source = ts.createSourceFile('ipc-contract.ts', contractText, ts.ScriptTarget.Latest, true);
  const ipc = source.statements.find((node) => ts.isInterfaceDeclaration(node) && node.name.text === 'IpcRequestMap');
  requireCondition(ipc, 'The renderer IPC contract is unavailable.');
  const names = ipc.members.map(({ name }) => {
    requireCondition(name && ts.isComputedPropertyName(name) && ts.isPropertyAccessExpression(name.expression)
      && name.expression.expression.getText(source) === 'ipcChannels', 'The renderer IPC contract contains an unrecognized method.');
    return name.expression.name.text;
  });
  return names.filter((name) => !removedIpc.has(name));
}

function requiredPublicMcp(contractText, nativeCatalog, target, listed) {
  if (nativeCatalog) {
    requireCondition(nativeCatalog?.schemaVersion === 1 && Array.isArray(nativeCatalog.tools),
      'The native MCP catalog is invalid.');
    // Windows embeds the provider. A Unix probe can run before its separate
    // helper is staged. A provider must always expose the complete group.
    const desktop = target?.startsWith('win32-') || nativeCatalog.tools.some(
      tool => tool.scope === 'desktop' && Array.isArray(listed) && listed.includes(tool.name),
    );
    return nativeCatalog.tools
      .filter((tool) => (tool?.scope === 'default' || (tool?.scope === 'desktop' && desktop))
        && (!tool.platforms || tool.platforms.some(platform => target?.startsWith(platform + '-'))))
      .map((tool) => tool.name)
      .filter((name) => typeof name === 'string' && !name.startsWith('ecc_') && !removedTools.has(name));
  }
  const catalog = /<!-- BEGIN GENERATED TOOL REGISTRY -->([\s\S]+?)<!-- END GENERATED TOOL REGISTRY -->/.exec(contractText)?.[1];
  requireCondition(catalog, 'The generated public MCP contract is unavailable.');
  return Array.from(catalog.matchAll(/^\| \d+ \| `([a-z0-9_]+)` \| [A-Z]+ \| (?:default|Codex opt-in) \|/gm), ([, name]) => name)
    .filter((name) => !name.startsWith('ecc_') && !removedTools.has(name));
}

function verifyCoverage(evidence, required, label) {
  requireCondition(required.length > 0 && new Set(required).size === required.length, `The ${label} contract is empty or has duplicate names.`);
  for (const names of [evidence?.required, evidence?.verified]) {
    const listed = new Set(Array.isArray(names) ? names : []);
    requireCondition(Array.isArray(names) && names.length === required.length && listed.size === required.length
      && required.every((name) => listed.has(name)),
      `Release parity evidence must cover the full retained ${label} contract.`);
  }
}

export function verifyParityEvidence(evidence, buildInfo, { desktopSha256, runtimeSha256 }, contracts) {
  requireCondition(evidence?.schemaVersion === 1 && evidence.version === buildInfo.version
    && evidence.rendererSha256 === buildInfo.rendererSha256
    && evidence.desktopSha256 === desktopSha256 && evidence.runtimeSha256 === runtimeSha256,
  'Release parity evidence does not match these desktop and runtime binaries.');
  requireCondition(evidence.releaseParity === true, 'Partial or unverified parity evidence cannot authorize a release package.');
  verifyCoverage(evidence.rendererIpc, requiredRendererIpc(contracts.ipc), 'renderer IPC');
  verifyCoverage(evidence.publicMcp, requiredPublicMcp(contracts.mcp, contracts.nativeCatalog, evidence.target,
    evidence.publicMcp?.required), 'public MCP');
}

async function digest(file) {
  const metadata = await lstat(file);
  requireCondition(metadata.isFile() && metadata.size > 0, `Expected a nonempty regular file at ${file}.`);
  const hash = createHash('sha256');
  for await (const chunk of createReadStream(file)) hash.update(chunk);
  return hash.digest('hex');
}

async function probeBuildInfo(desktop, runner) {
  const work = await mkdtemp(join(tmpdir(), 'lnwjud-desktop-build-'));
  const infoPath = join(work, 'build.json');
  try {
    const args = ['--desktop-build-info', infoPath];
    const result = spawnSync(runner ?? desktop, runner ? [desktop, ...args] : args, {
      cwd: work,
      stdio: ['ignore', 'pipe', 'pipe'],
      windowsHide: true,
      timeout: 20_000,
    });
    const metadata = await lstat(infoPath).catch(() => null);
    requireCondition(result.status === 0 && metadata?.isFile() && metadata.size <= 16_384, 'The native desktop did not report its embedded renderer identity.');
    return JSON.parse(await readFile(infoPath, 'utf8'));
  } finally {
    await unlink(infoPath).catch((error) => { if (error.code !== 'ENOENT') throw error; });
    await rmdir(work);
  }
}

export async function inspectDesktopBuild({ desktop, runtime, runner, version, fixture = false }) {
  const [desktopSha256, runtimeSha256] = await Promise.all([digest(desktop), digest(runtime)]);
  const info = await probeBuildInfo(desktop, runner);
  verifyBuildInfo(info, version, fixture);
  requireCondition(await digest(desktop) === desktopSha256 && await digest(runtime) === runtimeSha256,
    'The desktop or runtime build changed during package verification.');
  return { ...info, desktopSha256, runtimeSha256 };
}

async function main() {
  const { values } = parseArgs({ options: {
    desktop: { type: 'string' },
    runtime: { type: 'string' },
    evidence: { type: 'string' },
    runner: { type: 'string' },
    fixture: { type: 'boolean' },
  } });
  requireCondition(values.desktop && values.runtime, 'Supply --desktop and --runtime with the native executable paths.');
  requireCondition(values.fixture || values.evidence, 'A user package requires parity evidence for the exact native binaries.');
  const desktop = resolve(values.desktop);
  const runtime = resolve(values.runtime);
  const { version } = JSON.parse(await readFile(new URL('../package.json', import.meta.url), 'utf8'));
  const info = await inspectDesktopBuild({
    desktop, runtime, runner: values.runner ? resolve(values.runner) : undefined, version, fixture: values.fixture,
  });

  if (!values.fixture) {
    const [evidence, ipc, mcp, nativeCatalog] = await Promise.all([
      readFile(values.evidence, 'utf8'),
      readFile(new URL('../packages/ipc-contracts/src/index.ts', import.meta.url), 'utf8'),
      readFile(new URL('../docs/architecture/TOOL_CONTRACT.md', import.meta.url), 'utf8'),
      readFile(new URL('../config/native-tool-catalog.json', import.meta.url), 'utf8').catch(() => null),
    ]);
    verifyParityEvidence(JSON.parse(evidence), info, info, {
      ipc,
      mcp,
      ...(nativeCatalog === null ? {} : { nativeCatalog: JSON.parse(nativeCatalog) }),
    });
  }
  requireCondition(await digest(desktop) === info.desktopSha256 && await digest(runtime) === info.runtimeSha256,
    'The desktop or runtime build changed during package verification.');
  process.stdout.write(`${JSON.stringify(info)}\n`);
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  try {
    await main();
  } catch (error) {
    process.stderr.write(`${error.message}\n`);
    process.exitCode = 1;
  }
}
