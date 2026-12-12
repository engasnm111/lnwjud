import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

import { verifyBuildInfo, verifyParityEvidence } from '../../scripts/verify-native-desktop-package.mjs';

const buildInfo = {
  schemaVersion: 1,
  product: 'lnwjud-desktop',
  host: 'tauri',
  version: '6.0.0',
  renderer: 'original-react',
  rendererEntry: 'apps/desktop/src/renderer/main.tsx',
  rendererSha256: 'a'.repeat(64),
  releaseReady: true,
};
const binaries = {
  desktopSha256: 'b'.repeat(64),
  runtimeSha256: 'c'.repeat(64),
};
const contracts = {
  ipc: `export interface IpcRequestMap {
    readonly [ipcChannels.getDashboard]: undefined;
    readonly [ipcChannels.getToolCatalog]: undefined;
    readonly [ipcChannels.getPonytailPolicyContext]: undefined;
  }`,
  mcp: `<!-- BEGIN GENERATED TOOL REGISTRY -->
| 1 | \`workspace_info\` | READ | default | operational |
| 2 | \`read_many_files\` | READ | default | operational |
| 3 | \`codex_fixture\` | READ | Codex opt-in | operational |
<!-- END GENERATED TOOL REGISTRY -->`,
};
const proof = {
  schemaVersion: 1,
  releaseParity: true,
  version: buildInfo.version,
  rendererSha256: buildInfo.rendererSha256,
  ...binaries,
  rendererIpc: {
    required: ['getDashboard', 'getToolCatalog'],
    verified: ['getToolCatalog', 'getDashboard'],
  },
  publicMcp: {
    required: ['workspace_info', 'read_many_files', 'codex_fixture'],
    verified: ['workspace_info', 'read_many_files', 'codex_fixture'],
  },
};

describe('native desktop packaging gate', () => {
  it.each([
    ['--production'], ['--ci-run-id', '1'], ['--ci-run-attempt', '1'], ['--target', 'wrong-platform'],
  ])('rejects mixed or foreign local release evidence before running a binary (%s)', (...extra) => {
    const verifier = fileURLToPath(new URL('../../scripts/verify-native-desktop-parity.mjs', import.meta.url));
    const result = spawnSync(process.execPath, [verifier, '--desktop', 'missing', '--runtime', 'missing',
      '--output', 'missing', '--local-release', ...extra], {
      encoding: 'utf8', env: { ...process.env, GITHUB_ACTIONS: 'false' },
    });
    expect(result.status).toBe(1);
    expect(result.stderr).toContain('Local release parity requires the current platform and no CI identity');
  });

  it('requires the embedded Windows tools even on a non-Windows collector and rejects partial provider groups', () => {
    const native = { ...contracts, nativeCatalog: { schemaVersion: 1, tools: [
      { name: 'workspace_info', scope: 'default' },
      { name: 'vision', scope: 'desktop' },
      { name: 'window', scope: 'desktop' },
    ] } };
    const check = (target: string, ...names: string[]): (() => void) => () => verifyParityEvidence({
      ...proof, target, publicMcp: { required: names, verified: names },
    }, buildInfo, binaries, native);
    expect(check('win32-x64', 'workspace_info')).toThrow('full retained public MCP');
    expect(check('linux-x64', 'workspace_info', 'window')).toThrow('full retained public MCP');
    expect(check('linux-x64', 'workspace_info')).not.toThrow();
    expect(check('win32-x64', 'workspace_info', 'vision', 'window')).not.toThrow();
  });

  it('reserves packages with incomplete parity for isolated fixtures', () => {
    const partial = { ...buildInfo, releaseReady: false };
    expect(() => verifyBuildInfo(partial, partial.version)).toThrow('has not passed release parity');
    expect(() => verifyBuildInfo(partial, partial.version, true)).not.toThrow();
    expect(() => verifyBuildInfo({ ...buildInfo, host: 'electron' }, buildInfo.version, true)).toThrow('original React renderer');
  });

  it('rejects matched but truncated sets and checks opt-in MCP coverage', () => {
    expect(() => verifyParityEvidence(proof, buildInfo, binaries, contracts)).not.toThrow();
    expect(() => verifyParityEvidence({ ...proof, releaseParity: false }, buildInfo, binaries, contracts)).toThrow('Partial or unverified parity evidence');
    const truncated = { required: ['workspace_info'], verified: ['workspace_info'] };
    expect(() => verifyParityEvidence({ ...proof, publicMcp: truncated }, buildInfo, binaries, contracts)).toThrow('full retained public MCP');
    const duplicate = { required: proof.rendererIpc.required, verified: ['getDashboard', 'getDashboard'] };
    expect(() => verifyParityEvidence({ ...proof, rendererIpc: duplicate }, buildInfo, binaries, contracts)).toThrow('full retained renderer IPC');
  });

  it('binds the evidence to desktop, embedded renderer, and runtime digests', () => {
    const changedRenderer = { ...buildInfo, rendererSha256: 'd'.repeat(64) };
    const changedRuntime = { ...binaries, runtimeSha256: 'd'.repeat(64) };
    expect(() => verifyParityEvidence(proof, changedRenderer, binaries, contracts)).toThrow('does not match');
    expect(() => verifyParityEvidence(proof, buildInfo, changedRuntime, contracts)).toThrow('does not match');
  });
});
