import { copyFile, mkdir, mkdtemp, readFile, rm } from 'node:fs/promises';
import { execFile } from 'node:child_process';
import os from 'node:os';
import { promisify } from 'node:util';
import path from 'node:path';
import { describe, expect, it } from 'vitest';

const repositoryRoot = path.resolve(import.meta.dirname, '..', '..');

describe('MVP release verification gate', () => {
  it('prepares verifiable Windows bridge metadata on a fresh release checkout without building packages', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-release-checkout-'));
    try {
      for (const file of [
        'apps/desktop/scripts/write-capability-integrity.mjs',
        'packages/capabilities/src/windows-capability-bridge.ps1',
      ]) {
        await mkdir(path.dirname(path.join(root, file)), { recursive: true });
        await copyFile(path.join(repositoryRoot, file), path.join(root, file));
      }
      const workflow = await readFile(path.join(repositoryRoot, '.github/workflows/release.yml'), 'utf8');
      const preparation = workflow.split('- name: Verify each downloaded release evidence bundle')[0] ?? '';
      // This isolated checkout exercises only the bridge generator; policy checks
      // run against a complete, exact-version release checkout in their own gate.
      expect(preparation).toContain('run: node apps/desktop/scripts/write-capability-integrity.mjs');
      await promisify(execFile)(process.execPath, [path.join(root, 'apps/desktop/scripts/write-capability-integrity.mjs')], { cwd: root, windowsHide: true });
      const { verifyCapabilityBridgeArtifacts } = await import('../../apps/desktop/scripts/verify-capability-bridge-artifacts.mjs');
      const identity = await verifyCapabilityBridgeArtifacts({
        sourcePath: path.join(root, 'packages/capabilities/src/windows-capability-bridge.ps1'),
        stageDirectory: path.join(root, 'apps/desktop/build/capability-bridge'),
        generatedOutput: path.join(root, 'packages/capabilities/src/windows-capability-integrity.generated.ts'),
      });
      expect(identity.fileName).toBe('windows-capability-bridge.ps1');
      expect(identity.sizeBytes).toBeGreaterThan(0);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });

  it('runs the required Windows verification stages in order and fails fast', async () => {
    const script = await readFile(path.join(repositoryRoot, 'scripts', 'verify-release.ps1'), 'utf8');
    const stages = [
      'install --frozen-lockfile',
      'lint',
      'typecheck',
      'test:release',
      'test:acceptance',
      'test:integration',
      'test:e2e',
      'build',
      'test:packaging',
      'test:release-gate',
      'package:windows',
    ];
    let previousIndex = -1;
    for (const stage of stages) {
      const index = script.indexOf(`Invoke-ReleaseStage '${stage}'`);
      expect(index, `missing release stage: ${stage}`).toBeGreaterThan(previousIndex);
      previousIndex = index;
    }
    expect(script).toContain('if ($LASTEXITCODE -ne 0)');
    expect(script).toContain("'latest.yml'");
    expect(script).toContain("'portable.yml'");
    expect(script).toContain('git diff --check');
    expect(script).toContain('lnwjud-Setup-$($rootPackage.version).exe');
    expect(script).toContain('lnwjud-Portable-$($rootPackage.version).exe');
  });

  it('documents the acceptance evidence and clean-machine limitations', async () => {
    const checklist = await readFile(path.join(repositoryRoot, '.github', 'RELEASE_CHECKLIST.md'), 'utf8');
    for (const evidence of [
      'traversal',
      'junction',
      'secret',
      'MCP local HTTP',
      'multi-workspace',
      'multi-session',
      'process ownership',
      'output limit',
      'fake Codex',
      'packaged-app smoke',
      'real Codex',
      'git diff --check',
    ]) {
      expect(checklist.toLowerCase()).toContain(evidence.toLowerCase());
    }
  });

  it('keeps public safety copy aligned with the exact mutation policy', async () => {
    const readme = await readFile(path.join(repositoryRoot, 'README.md'), 'utf8');
    const checklist = await readFile(path.join(repositoryRoot, '.github', 'RELEASE_CHECKLIST.md'), 'utf8');
    const publicCopy = `${readme}\n${checklist}`;

    expect(publicCopy).toContain('exact `delete_file`');
    expect(publicCopy).toMatch(/only.*auto-approv|auto-approv.*only/i);
    expect(publicCopy).toContain('Recovery Trash');
    expect(publicCopy).toContain('Active Project');
    expect(publicCopy).toMatch(/host.*approval|native.*approval/i);
    expect(publicCopy).toMatch(/standalone|headless/i);
    expect(publicCopy).not.toMatch(/Git delete\/discard commands.*can be enabled independently/i);
    expect(publicCopy).not.toMatch(/opt in independently to scoped `delete_file`, `git rm`, `git clean`/i);
  });

  it('installs the Electron runtime before clean-machine desktop execution', async () => {
    const rootPackage = JSON.parse(await readFile(path.join(repositoryRoot, 'package.json'), 'utf8')) as { scripts?: Record<string, string> };
    const desktopPackage = JSON.parse(
      await readFile(path.join(repositoryRoot, 'apps', 'desktop', 'package.json'), 'utf8'),
    ) as { scripts?: Record<string, string> };
    expect(desktopPackage.scripts?.['electron:install']).toBe('node node_modules/electron/install.js');
    expect(desktopPackage.scripts?.['test:e2e']).toMatch(/^node node_modules\/electron\/install\.js && /);
    expect(rootPackage.scripts?.desktop).toContain('--filter @lnwjud/desktop electron:install');
  });

  it('provisions ripgrep on fresh Windows CI before both verification modes', async () => {
    const workflow = await readFile(path.join(repositoryRoot, '.github', 'workflows', 'ci.yml'), 'utf8');
    expect(workflow).toContain('Install ripgrep for E2E search');
    expect(workflow).toContain('run: ./scripts/ci-install-ripgrep.ps1 -DestinationName ripgrep-e2e');
    expect(workflow.indexOf('Install ripgrep for E2E search')).toBeLessThan(workflow.indexOf('Run pull-request verification gate'));
    expect(workflow.indexOf('Install ripgrep for E2E search')).toBeLessThan(workflow.indexOf('Run authoritative release verification gate'));
  });

  it('keeps PR verification fast while reserving Windows packaging for exact-main CI', async () => {
    const script = await readFile(path.join(repositoryRoot, 'scripts', 'verify-release.ps1'), 'utf8');
    const workflow = await readFile(path.join(repositoryRoot, '.github', 'workflows', 'ci.yml'), 'utf8');

    expect(workflow).toContain('uses: pnpm/action-setup@73e46992e05b19abd31f2f3c20e0e7370d762115 # v6.1.1');
    expect(workflow).toContain('version: 10.15.0');
    expect(workflow).not.toContain('corepack prepare pnpm@10.15.0 --activate');
    expect(script).toContain('[switch]$SkipWindowsPackaging');
    expect(script).toContain("if ($SkipWindowsPackaging)");
    expect(script).toContain('package:windows (omitted by -SkipWindowsPackaging)');
    expect(script).toContain('Source and test verification completed. Windows packaging was omitted.');
    expect(script).toContain('[switch]$SkipWorkspaceTests');
    expect(script).toContain("if ($SkipWorkspaceTests)");
    expect(script).toContain("Invoke-ReleaseStage 'test:release' @('test:release')");
    expect(workflow).toContain('name: Authoritative Release Verification (Windows)');
    expect(workflow).toContain('Run pull-request verification gate');
    expect(workflow).toContain('scripts/verify-release.ps1 -SkipWindowsPackaging -SkipWorkspaceTests');
    expect(workflow).toContain("github.ref != 'refs/heads/main'");
    expect(workflow).toContain('Run authoritative release verification gate');
    expect(workflow).toContain("github.ref == 'refs/heads/main'");
    expect(workflow).toContain("(github.event_name == 'push' || github.event_name == 'workflow_dispatch') && github.ref == 'refs/heads/main'");
  });

  it('requires all three OS matrices and both Windows jobs at the protected PR check', async () => {
    const workflow = (await readFile(path.join(repositoryRoot, '.github', 'workflows', 'ci.yml'), 'utf8')).replaceAll('\r\n', '\n');
    const testJob = workflow.slice(workflow.indexOf('  windows-release-tests:\n'), workflow.indexOf('  windows-release-build:\n'));
    const buildJob = workflow.slice(workflow.indexOf('  windows-release-build:\n'), workflow.indexOf('  verify:\n'));
    const requiredJob = workflow.slice(workflow.indexOf('  verify:\n'));

    expect(testJob).toContain('run: pnpm test:release');
    expect(testJob.indexOf('Build workspace type declarations')).toBeGreaterThan(testJob.indexOf('Install dependencies'));
    expect(testJob).toContain('run: pnpm typecheck');
    expect(testJob.indexOf('Build workspace type declarations')).toBeLessThan(testJob.indexOf('Run complete Windows workspace release suite'));
    const standardWindowsGate = "if: needs.plan.outputs.checks == 'true'";
    expect(testJob).toContain(standardWindowsGate);
    expect(buildJob).toContain('scripts/verify-release.ps1 -SkipWindowsPackaging -SkipWorkspaceTests');
    expect(buildJob).toContain(standardWindowsGate);
    expect(requiredJob).toContain('name: Authoritative Release Verification (Windows)');
    expect(requiredJob).toContain('needs: [plan, native-platform-contract, desktop-test-shards, rust-regressions, windows-release-tests, windows-release-build, native-production-release]');
    expect(requiredJob).toContain('RESULTS: ${{ toJSON(needs) }}');
    expect(requiredJob).toContain('Verified PR ${{ github.event.pull_request.number }} tree ${{ needs.plan.outputs.tree }}');
    // v6 retires the Electron update-package attestation; the Rust updater
    // verifies NATIVE-PROVENANCE and asset digests instead.
    expect(workflow).not.toContain('  update-package-attestation:');
  });

  it('does not repeat the full Windows verification gate on direct non-main pushes', async () => {
    const workflow = (await readFile(path.join(repositoryRoot, '.github', 'workflows', 'ci.yml'), 'utf8')).replaceAll('\r\n', '\n');
    const verifyStart = workflow.indexOf('  verify:\n');
    expect(verifyStart).toBeGreaterThan(-1);
    const verifyJob = workflow.slice(verifyStart, workflow.indexOf('\n\n', verifyStart));
    expect(verifyJob).toContain('if: always() && !inputs.release_candidate_version');
    const triggers = workflow.slice(0, workflow.indexOf('permissions:'));
    expect(triggers).toContain('push:\n    branches: [main]');
    const dev = await readFile(path.join(repositoryRoot, '.github/workflows/dev-checks.yml'), 'utf8');
    expect(dev).toContain('branches: [dev');
    expect(dev).not.toContain('verify-release.ps1');
  });

  it('verifies a pending version on Windows before the version commit is pushed', async () => {
    const workflow = await readFile(path.join(repositoryRoot, '.github', 'workflows', 'ci.yml'), 'utf8');
    const candidate = workflow.slice(workflow.indexOf('  windows-release-candidate:'));
    expect(candidate).toContain("if: github.event_name == 'workflow_dispatch' && inputs.release_candidate_version != ''");
    expect(candidate).toContain("$env:GITHUB_REF -ne 'refs/heads/dev'");
    expect(candidate).toContain('persist-credentials: false');
    expect(candidate).not.toContain('git push');
    const order = [
      'run set-version $env:CANDIDATE_VERSION',
      'test:version',
      "git rev-parse 'HEAD^{tree}'",
      'scripts/verify-release.ps1 -SkipWindowsPackaging',
    ].map((step) => candidate.indexOf(step));
    expect(order.every((position) => position >= 0)).toBe(true);
    expect(order).toEqual([...order].sort((left, right) => left - right));
    expect(candidate).not.toContain('-SkipWorkspaceTests');
  });

  it('splits desktop tests into isolated native shards for the contract matrix', async () => {
    const workflow = (await readFile(path.join(repositoryRoot, '.github', 'workflows', 'ci.yml'), 'utf8')).replaceAll('\r\n', '\n');
    expect(workflow).toContain('desktop-test-shards:');
    expect(workflow).toContain('max-parallel: 6');
    expect(workflow).toContain('--shard=${{ matrix.shard_index }}/${{ matrix.shard_total }}');
    expect(workflow).toContain("--filter '!@lnwjud/desktop' --if-present test");
    expect(workflow).toContain("--filter '@lnwjud/cli...' build");
  });

  it('installs the pinned Sigstore verifier before authoritative Windows packaging', async () => {
    const workflow = (await readFile(path.join(repositoryRoot, '.github', 'workflows', 'ci.yml'), 'utf8')).replaceAll('\r\n', '\n');
    const authoritativeStart = workflow.indexOf('  windows-release-build:');
    expect(authoritativeStart).toBeGreaterThan(-1);
    const authoritativeJob = workflow.slice(authoritativeStart, workflow.indexOf('  verify:', authoritativeStart));
    const cosign = authoritativeJob.indexOf('Install cosign for tunnel provenance verification');
    const authoritative = authoritativeJob.indexOf('Run authoritative release verification gate');
    expect(cosign).toBeGreaterThan(-1);
    expect(authoritativeJob).toContain("cosign-release: 'v3.1.3'");
    expect(authoritativeJob).toContain('continue-on-error: true');
    expect(authoritativeJob).toContain('Install checksum-pinned cosign fallback');
    expect(authoritativeJob).toContain('9fe59be0eca1271873ce019061335eb1ac419b7059202e797828467ddabe33be');
    expect(authoritativeJob).toContain('Verify cosign release verifier');
    expect(cosign).toBeLessThan(authoritative);
  });

  it('documents one canonical exact-SHA release sequence', async () => {
    const releaseProcess = await readFile(path.join(repositoryRoot, 'docs', 'development', 'RELEASE_PROCESS.md'), 'utf8');
    const contributing = await readFile(path.join(repositoryRoot, 'CONTRIBUTING.md'), 'utf8');

    for (const required of [
      'Push `dev` and verify its exact CI run',
      "Wait for the user's installed test result before tagging",
      'successful `ci.yml` push run on `main` for the exact tag SHA',
      'Never create or push the release tag before',
      'windows-release-<main merge SHA>',
      '-SkipWindowsPackaging',
      'exact `main` SHA',
      'Synchronize branches',
    ]) {
      expect(releaseProcess).toContain(required);
    }
    expect(contributing).toContain('docs/development/RELEASE_PROCESS.md');
    for (const heading of ['## Features', '## Bug Fixes', '## Other Changes', '**Full Changelog**']) {
      expect(releaseProcess).toContain(heading);
    }
    expect(releaseProcess).toContain('scripts/release-notes.mjs');
  });

  it('keeps native QA packages and v6 release inputs bound to the exact source SHA', async () => {
    const ci = (await readFile(path.join(repositoryRoot, '.github', 'workflows', 'ci.yml'), 'utf8')).replaceAll('\r\n', '\n');
    const nativeCandidate = (await readFile(path.join(repositoryRoot, '.github', 'workflows', 'native-rust-candidate.yml'), 'utf8')).replaceAll('\r\n', '\n');
    const release = (await readFile(path.join(repositoryRoot, '.github', 'workflows', 'release.yml'), 'utf8')).replaceAll('\r\n', '\n');
    const releaseNotes = await readFile(path.join(repositoryRoot, 'scripts', 'release-notes.mjs'), 'utf8');

    expect(ci).toContain('actions/upload-artifact@v7');
    expect(ci).toContain('native-production-release:');
    const productionJob = ci.slice(ci.indexOf('  native-production-release:'), ci.indexOf('  windows-release-tests:'));
    expect(productionJob).toContain("if: contains(fromJSON('[\"release\", \"recheck\", \"preview\"]'), needs.plan.outputs.mode)");
    expect(productionJob).toContain('matrix: ${{ fromJSON(needs.plan.outputs.matrix) }}');
    expect(productionJob).toContain("if: github.event_name == 'workflow_dispatch' && needs.plan.outputs.mode == 'preview'");
    expect(productionJob).toContain("if: github.event_name == 'push' && github.ref == 'refs/heads/main'");
    expect(productionJob).toContain("scripts/verify-native-windows-setup-service.ps1");
    expect(productionJob).not.toContain("github.event_name == 'pull_request'");
    expect(productionJob).toContain("cache-workspace-crates: 'false'");
    expect(productionJob).toContain("save-if: ${{ github.event_name == 'push' && github.ref == 'refs/heads/main' }}");
    expect(ci).toContain('native-production-${{ matrix.platform }}-${{ matrix.arch }}-${{ github.sha }}');
    expect(ci).toContain('native-production-preview-${{ matrix.platform }}-${{ matrix.arch }}-${{ github.sha }}');
    const planner = await readFile(path.join(repositoryRoot, 'scripts/ci-plan.mjs'), 'utf8');
    for (const host of ['windows-2025', 'macos-15', 'macos-15-intel', 'ubuntu-24.04', 'ubuntu-24.04-arm']) {
      expect(planner).toContain("'" + host + "'");
    }
    const candidateTriggers = nativeCandidate.slice(nativeCandidate.indexOf('\non:'), nativeCandidate.indexOf('\npermissions:'));
    expect(candidateTriggers.trim()).toBe('on:\n  workflow_dispatch:');
    expect(nativeCandidate).toContain('name: native-rust-candidate-packages-${{ matrix.platform }}-${{ matrix.arch }}-${{ github.sha }}');
    expect(nativeCandidate).toContain('scripts/verify-native-desktop-candidate.mjs');
    for (const target of ['platform: darwin', 'arch: arm64', 'arch: x64', 'platform: linux']) expect(nativeCandidate).toContain(target);
    expect(release).toContain('native-production-win32-x64-$sha');
    expect(release).toContain('native-production-darwin-arm64-$sha');
    expect(release).toContain('native-production-darwin-x64-$sha');
    expect(release).toContain('native-production-linux-x64-$sha');
    expect(release).toContain('native-production-linux-arm64-$sha');

    expect(release).toContain('scripts/ci-candidate.mjs resolve');
    expect(release).toContain('scripts/ci-candidate.mjs verify');
    expect(release).toContain('scripts/ci-candidate.mjs recheck');
    expect(release).toContain('actions: read');
    expect(release).toContain('timeout-minutes: 120');
    expect(release).toContain('gh run list');
    expect(release).toContain('--workflow ci.yml');
    expect(release).toContain('--commit "$sha"');
    expect((release.match(/--branch main/g) ?? []).length).toBe(1);
    expect(release).toContain('candidate="$(find_ci_run push)"');
    expect(release).not.toContain('automatic_updater_enabled');
    // A dispatch run cannot carry the protected main-push package attestation,
    // so the release only accepts a completed push CI run for the exact SHA.
    expect(release).not.toContain('find_ci_run workflow_dispatch');
    expect(release).toContain('gh run download');
    expect(release).toContain('windows-release-$sha');
    expect(release).toContain('darwin-arm64|native-darwin-arm64-$sha');
    expect(release).toContain('darwin-x64|native-darwin-x64-$sha');
    expect(release).toContain('native-linux-x64-$sha');
    expect(release).toContain('native-linux-arm64-$sha');
    expect(release).toContain('ci_wait_deadline=$((SECONDS + 3600))');
    expect(release).toContain('while [[ -z "$run_id" ]]');
    expect(release).toContain('Waiting for main CI to appear for exact commit');
    expect(release).toContain('Exact-commit CI run $candidate_id completed with conclusion');
    expect(release).toContain('sleep 20');
    expect(release).toContain('LNWJUD_RELEASE_INSTALLER_DIRECTORY');
    expect(release).toContain('node scripts/collect-release-assets.mjs');
    expect(release).toContain('release-assets/*');
    expect(releaseNotes).toContain('`RELEASE_MANIFEST.json`');
    expect(release).toContain('Generate and validate user-facing release notes');
    expect(release).toContain('node scripts/release-notes.mjs');
    expect(release).toContain('generate_release_notes: false');
    expect(release).toContain('body_path: release-notes.md');
    expect(release).not.toContain('generate_release_notes: true');
    expect(release).toContain("LNWJUD_RELEASE_ARTIFACT_ONLY: '1'");
    expect(release.indexOf('Download verified target-native CI artifacts')).toBeLessThan(release.indexOf('Verify each downloaded release evidence bundle'));
    expect(release.indexOf('Generate and validate user-facing release notes')).toBeLessThan(release.indexOf('Download verified target-native CI artifacts'));
    expect(release.indexOf('Verify each downloaded release evidence bundle')).toBeLessThan(release.indexOf('Aggregate target-native artifacts and update feeds'));
    expect(release).not.toContain('verify-release.ps1');
    expect(release).not.toContain('package:windows');
    expect(release).not.toContain('Install ripgrep for E2E search');
  });

  it('keeps release asset aggregation target-aware and architecture-aware', async () => {
    const collector = await readFile(path.join(repositoryRoot, 'scripts', 'collect-release-assets.mjs'), 'utf8');
    const verifier = await readFile(path.join(repositoryRoot, 'apps', 'desktop', 'scripts', 'verify-release-evidence.mjs'), 'utf8');
    expect(collector).toContain('LNWJUD_RELEASE_STAGING_DIRECTORY');
    expect(collector).toContain('LNWJUD_RELEASE_ASSETS_DIRECTORY');
    expect(collector).toContain('win32-x64');
    expect(collector).toContain('darwin-arm64');
    expect(collector).toContain('darwin-x64');
    expect(collector).toContain('linux-x64');
    expect(collector).toContain('linux-arm64');
    expect(collector).toContain('latest-linux-${arch}.yml');
    expect(collector).toContain('latest-mac.yml');
    expect(collector).toContain('RELEASE_MANIFEST.json');
    expect(collector).toContain('sourceProvenanceSha256');
    expect(verifier).toContain('LNWJUD_RELEASE_INSTALLER_DIRECTORY');
    expect(verifier).toContain('latest-linux-${normalizeArtifactArch(arch)}.yml');
  });

  it('binds observed macOS signing policy to normal and artifact-only provenance verification', async () => {
    const writer = await readFile(path.join(repositoryRoot, 'apps', 'desktop', 'scripts', 'write-release-evidence.mjs'), 'utf8');
    const verifier = await readFile(path.join(repositoryRoot, 'apps', 'desktop', 'scripts', 'verify-release-evidence.mjs'), 'utf8');
    const capture = await readFile(path.join(repositoryRoot, 'apps', 'desktop', 'scripts', 'capture-packaged-runtime-evidence.mjs'), 'utf8');
    const signer = await readFile(path.join(repositoryRoot, 'apps', 'desktop', 'scripts', 'sign-macos-runtime.mjs'), 'utf8');

    for (const source of [writer, verifier, capture]) expect(source).toContain('validateMacosSigningPolicyEvidence');
    expect(writer).toContain('rootExecutableSha256');
    expect(verifier).toContain('rootExecutableSha256');
    expect(capture).toContain('readMacosSigningPolicyEvidence');
    expect(signer).toContain('invalidateMacosSigningPolicyEvidence');
    expect(signer.indexOf('inspectSigningPolicy(app')).toBeGreaterThan(signer.indexOf("run(['--verify', '--deep', '--strict', app])"));
  });

  it.each([['true', '0'], ['false', '0'], ['true', '1'], ['unknown', '0']] as const)(
      'routes release downloads without fallback (native %s, missing %s)', async (mode, missing) => {
      const workflow = (await readFile(path.join(repositoryRoot, '.github', 'workflows', 'release.yml'), 'utf8')).replaceAll('\r\n', '\n');
      const downloadStep = workflow.split('- name: Download verified target-native CI artifacts for the exact commit')[1]
        ?.split('\n      - name:')[0];
      const run = downloadStep?.split('        run: |\n')[1]?.split('\n').map(line => line.slice(10)).join('\n');
      expect(run).toBeTruthy();
      const exec = promisify(execFile);
      const bash = process.platform === 'win32'
        ? path.resolve((await exec('git', ['--exec-path'])).stdout.trim(), '../../../bin/bash.exe')
        : 'bash';
      const sha = 'a'.repeat(40);
      const targets = ['win32-x64', 'darwin-arm64', 'darwin-x64', 'linux-x64', 'linux-arm64'];
      const stub = [
        'gh() {',
        '  if [[ "$1 $2" == "run list" ]]; then printf "111\\t2\\tcompleted\\tsuccess\\n"; return; fi',
        '  if [[ "$1 $2" != "run download" ]]; then return 9; fi',
        '  while [[ $# -gt 0 ]]; do if [[ "$1" == --name ]]; then shift; echo "downloaded:$1"; if [[ "$FAIL_NATIVE" == 1 ]]; then return 9; fi; return; fi; shift; done',
        '  return 9',
        '}',
      ].join('\n') + '\n';
      const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-release-routing-'));
      try {
        const result = await exec(bash, ['-c', stub + run], {
          cwd: root,
          windowsHide: true,
          env: { ...process.env, GITHUB_REPOSITORY: 'engasnm111/lnwjud', GITHUB_SHA: sha,
            GITHUB_ENV: 'ci.env', LNWJUD_NATIVE_RELEASE: mode, FAIL_NATIVE: missing,
            LNWJUD_RELEASE_CI_RUN_ID: '111', LNWJUD_RELEASE_CI_RUN_ATTEMPT: '2' },
        }).then(value => ({ ok: true, stdout: value.stdout }), (error: { stdout: string }) => ({ ok: false, stdout: error.stdout ?? '' }));
        const names = result.stdout.split(/\r?\n/).filter(line => line.startsWith('downloaded:')).map(line => line.slice(11));
        if (mode === 'unknown') {
          expect(result.ok).toBe(false);
          expect(names).toEqual([]);
        } else if (missing === '1') {
          expect(result.ok).toBe(false);
          expect(names).toEqual(['native-production-win32-x64-' + sha]);
        } else {
          expect(result.ok).toBe(true);
          expect(names).toEqual(mode === 'true'
            ? targets.map(target => 'native-production-' + target + '-' + sha)
            : ['windows-release-' + sha, ...targets.slice(1).map(target => 'native-' + target + '-' + sha)]);
          expect(await readFile(path.join(root, 'ci.env'), 'utf8')).toContain('LNWJUD_RELEASE_CI_RUN_ID=111');
        }
      } finally {
        await rm(root, { recursive: true, force: true });
      }
    },
  );

  it('pins the macOS signer binary detector to the protobuf-safe release', async () => {
    const workspace = await readFile(path.join(repositoryRoot, 'pnpm-workspace.yaml'), 'utf8');
    expect(workspace).toContain('"@electron/osx-sign>isbinaryfile": 5.0.7');
  });

  it('rejects release tags that do not match the packaged application version', async () => {
    const workflow = await readFile(path.join(repositoryRoot, '.github', 'workflows', 'release.yml'), 'utf8');
    expect(workflow).toMatch(/GITHUB_REF_NAME|github\.ref_name/);
    expect(workflow).toContain('package.json');
    expect(workflow).toMatch(/tag.*match|match.*tag/i);
  });

  it('keeps the parallel multi-workspace acceptance in the authoritative acceptance script', async () => {
    const rootPackage = JSON.parse(await readFile(path.join(repositoryRoot, 'package.json'), 'utf8')) as { scripts?: Record<string, string> };
    const acceptance = rootPackage.scripts?.['test:acceptance'] ?? '';
    expect(acceptance).toContain('tests/multi-workspace-concurrency-acceptance.test.ts');
    for (const scriptName of ['test:integration', 'test:packaging', 'test:release-gate']) {
      const script = rootPackage.scripts?.[scriptName] ?? '';
      expect(script).toContain('--exclude=.local-artifacts/**');
      expect(script).toContain('--exclude=.worktrees/**');
      expect(script).toContain('--exclude=.superpowers/**');
    }

    const platformVerifier = await readFile(path.join(repositoryRoot, 'scripts', 'verify-platform-release.mjs'), 'utf8');
    expect(platformVerifier).toContain("'--exclude=.worktrees/**'");
    expect(platformVerifier).toContain("'--exclude=.superpowers/**'");
  });

  it('keeps Secure Tunnel on the Desktop HTTP runtime instead of headless stdio', async () => {
    const controller = await readFile(path.join(repositoryRoot, 'apps', 'desktop', 'src', 'main', 'tunnel-controller.ts'), 'utf8');
    const services = await readFile(path.join(repositoryRoot, 'apps', 'desktop', 'src', 'main', 'desktop-services.ts'), 'utf8');
    const readme = await readFile(path.join(repositoryRoot, 'FULL_README.md'), 'utf8');

    expect(controller).toContain("'--sample', 'sample_mcp_remote_no_auth'");
    expect(controller).toContain("'--mcp-server-url'");
    expect(controller).toContain('buildTunnelInitArgs(normalizedTunnelId, mcpServerUrl');
    expect(controller).toContain('repairDesktopTunnelProfile()');
    expect(controller).not.toContain("'--sample', 'sample_mcp_stdio_local'");
    expect(services).toContain('getMcpServerUrl: async ()');
    expect(services).toContain('await mcpLifecycle.start()');
    expect(readme).toContain('Desktop loopback HTTP MCP');
    expect(readme).toContain('sample_mcp_remote_no_auth');
  });
});
