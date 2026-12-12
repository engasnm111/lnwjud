import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { describe, expect, it } from 'vitest';

const repositoryRoot = path.resolve(import.meta.dirname, '..', '..');

describe('platform verification orchestrator', () => {
  it('keeps verification target-native and never publishes', async (): Promise<void> => {
    const source = await readFile(path.join(repositoryRoot, 'scripts', 'verify-platform-release.mjs'), 'utf8');
    expect(source).toContain('Platform verification must run on');
    expect(source).toContain('LNWJUD_VERIFY_ARCH');
    expect(source).toContain('shell: false');
    expect(source).toContain('resolveInvocation');
    expect(source).toContain('Invoke the bundled Corepack JavaScript through this exact');
    expect(source).toContain("'--locked'");
    expect(source).toContain('no publication or release action was performed');
    expect(source).not.toMatch(/git\s+(push|tag)\b/);
    expect(source).not.toMatch(/electron-builder[^\n]*(?:--publish\s+always|publish)/i);
  });

  it('snapshots source cleanliness before build and forwards it to release evidence', async (): Promise<void> => {
    const source = await readFile(path.join(repositoryRoot, 'scripts', 'verify-platform-release.mjs'), 'utf8');
    expect(source).toContain('const sourceDirtyAtStart = await sourceTreeDirty();');
    expect(source).toContain("LNWJUD_SOURCE_DIRTY_AT_START: sourceDirtyAtStart ? '1' : '0'");
    expect(source).toContain('async function sourceTreeDirty()');
    expect(source).toContain("['status', '--porcelain=v1', '--untracked-files=normal']");
  });

  it('keeps macOS and Linux package checks in target-native CI jobs', async (): Promise<void> => {
    const workflow = await readFile(path.join(repositoryRoot, '.github', 'workflows', 'ci.yml'), 'utf8');
    const planner = await readFile(path.join(repositoryRoot, 'scripts', 'ci-plan.mjs'), 'utf8');
    expect(workflow).not.toContain('native-package-verification:');
    expect(workflow).not.toContain('macos-26-package-compatibility:');
    expect(workflow).toContain('desktop-test-shards:');
    for (const host of ['macos-15', 'macos-15-intel', 'ubuntu-24.04', 'ubuntu-24.04-arm']) {
      expect(planner).toContain("'" + host + "'");
    }
    const production = workflow.slice(workflow.indexOf('  native-production-release:'), workflow.indexOf('  windows-release-tests:'));
    expect(production).toContain('matrix: ${{ fromJSON(needs.plan.outputs.matrix) }}');
    expect(production).toContain('host: $env:LNWJUD_RUST_TARGET');
    expect(production).toContain('scripts/verify-native-unix-package.sh --production');
    const verifier = await readFile(path.join(repositoryRoot, 'scripts', 'verify-native-unix-package.sh'), 'utf8');
    expect(verifier).toContain('scripts/build-native-unix-package.sh');
    expect(production).toContain('scripts/write-native-production-acceptance.mjs');
    expect(production).toContain('scripts/collect-native-release-assets.mjs');
    expect(production).toContain('native-production-${{ matrix.platform }}-${{ matrix.arch }}-${{ github.sha }}');
    expect(production).not.toContain('action-gh-release');
    expect(workflow).toContain('sigstore/cosign-installer@6f9f17788090df1f26f669e9d70d6ae9567deba6 # v4.1.2');
    expect(workflow).toContain("cosign-release: 'v3.1.3'");
  });

  it('rejects mixed signing identities that newer macOS dyld refuses to map', async (): Promise<void> => {
    const script = await readFile(path.join(repositoryRoot, 'scripts', 'verify-macos-release.sh'), 'utf8');
    const inspector = await readFile(path.join(repositoryRoot, 'apps', 'desktop', 'scripts', 'inspect-macos-signing-policy.mjs'), 'utf8');
    expect(script).toContain('inspect-macos-signing-policy.mjs');
    expect(script).toContain('--provenance "$provenance_path"');
    expect(inspector).toContain("['--verify', '--strict', '--all-architectures']");
    expect(inspector).toContain('macOS nested signature mode mismatch');
    expect(inspector).toContain('macOS TeamIdentifier mismatch');
    expect(inspector).toContain('candidate.teamId !== root.teamId');
  });
});
