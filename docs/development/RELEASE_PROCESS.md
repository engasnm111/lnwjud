# lnwjud Release Process

This document is the canonical release sequence for lnwjud maintainers and
coding agents. If another planning note, old handoff, or historical checklist
conflicts with this file, follow this file for release sequencing.

The canonical sequence starts with local verification on `dev`. Push `dev` and verify its exact CI run. Then open or update the `dev` to `main` pull request. Merge after branch protection passes. Verify exact-commit `main` CI and artifact provenance before tagging. Verify the GitHub Release before synchronizing published documentation and repository About metadata.

## Rust cutover status

Published native v6 releases use the original React renderer in Tauri and a Rust runtime shared by Desktop and direct STDIO. The protected exact-main push CI has five `Native Production Release` jobs for Windows x64, macOS arm64/x64, and Linux x64/arm64. Each job performs target-native build, parity, and installed-acceptance checks, then uploads a `native-production-<target>-<main merge SHA>` bundle. The tag workflow consumes those bundles from the successful exact-main run. The native collector validates package inventory, digest-bound provenance, renderer and MCP parity, and installed acceptance. Missing or invalid native production artifacts block publication.

On a native runner in the protected main push CI job, stage a bundle after both receipts pass. Provide the actual binaries, the directory containing the exact tested packages, and the two receipts:

```sh
node scripts/collect-native-release-assets.mjs --stage-target \
  --desktop "$DESKTOP" --runtime "$RUNTIME" --packages "$PACKAGES" \
  --parity "$PARITY_RECEIPT" --acceptance "$INSTALLED_RECEIPT" --output "$BUNDLE"
```

The staging command reads the release build identity from the executable and binds the canonical packages and both receipts to the clean checkout, target, workflow run and attempt. The production upload must use that staging directory. The tag workflow verifies the published release and the native update feed after upload, including the downloaded-asset URLs, sizes and SHA-256 values reported by GitHub. A partial CI re-run regenerates artifacts only for the jobs it re-runs, so the collector accepts a target receipt from any earlier attempt of the exact same successful run and records each target's attempt in `RELEASE_MANIFEST.json`; a receipt from a different run, a different commit, or an attempt newer than the run's current attempt still fails.

The manually dispatched Native Rust Candidate workflow checks Windows x64, macOS x64 and arm64, and Linux x64 and arm64. It builds the Rust binaries, runs the native contract and 5.x migration tests, and records the original React first launch for the checked-out commit. The evidence artifact records candidate startup and hashes. The publication workflow uses its own exact-commit package and provenance gates. [Native candidate workflow](../../.github/workflows/native-rust-candidate.yml)

The candidate workflow also runs the three isolated native MCP suites and requires their digest-bound union to cover every default catalog tool. `mcp-coverage.json` records exactly which behavioral fixture covered each name, matching the source commit, target, version and runtime SHA-256. This baseline does not certify all input combinations, legacy feature equivalence, live scheduled tasks, or full renderer parity. Unix candidates exercise extracted DEB packages and macOS ZIP/DMG bundle layout, launch, launcher and ad-hoc signature; all fixture package filenames have a `-candidate` suffix and the reports explicitly retain `releaseParity: false`. AppImage candidate layout and launch checks are also present; system installation/upgrade, production signing and production publication require separate acceptance evidence.

For this cutover, give the user the completed local installer and SHA-256 after local acceptance. Wait for the user's installed test result before pushing `dev`, opening the release pull request, tagging, publishing, or updating GitHub About. [Windows packaging](PACKAGING_WINDOWS.md)

The release is built once on the host that owns each target. Windows, macOS,
and Linux are separate trust boundaries: a green result on one operating
system is never evidence for another.

## Release invariants

1. All development happens directly on `dev`; do not create another branch for
   routine changes or prepare a release by editing `main` directly. Merge the
   checked `dev -> main` pull request through branch protection.
2. Root/package versions, Desktop metadata, README current-version text,
   updater filenames, tool counts, and release-facing docs agree before merge.
3. A release tag points to the exact commit already present on `main`.
4. Never create or push the release tag before every required target-native CI
   job for that exact `main` SHA has succeeded. As a race-condition safeguard,
   the tag-triggered Release workflow also waits up to 60 minutes for the exact
   `main` SHA CI run to finish; it still refuses publication if that CI run fails.
5. For Rust v6 and later, the authoritative CI artifacts must be named
   `native-production-<target>-<main merge SHA>` for each of the five supported targets.
   A candidate or legacy package is never a substitute. The historical 5.x CI artifacts are named
   `windows-release-<main merge SHA>`,
   `native-darwin-arm64-<main merge SHA>`,
   `native-darwin-x64-<main merge SHA>`,
   `native-linux-x64-<main merge SHA>`, and
   `native-linux-arm64-<main merge SHA>`.
6. Every target artifact contains source provenance, packaged-runtime
   evidence, and SHA-256 coverage. The tag-triggered Release workflow verifies
   those files in artifact-only mode and does not rebuild or publish a
   replacement artifact.
7. Signing is truthful. Windows Authenticode is required when both production
   signing secrets are configured; unsigned community releases remain supported
   when they are absent, with the same SHA-256 and source-provenance checks and
   explicit `NotSigned` evidence. Community macOS artifacts are ad-hoc signed
   with hardened runtime and a scoped Electron library-validation exception;
   Developer ID builds require one Team ID, keep Library Validation enabled,
   and require notarization/stapling when configured. Wholly unsigned macOS
   distributables are rejected.
8. A failed gate is a stop condition. Fix the problem on `dev`, rerun the
   relevant checks, and repeat the merge/release sequence. Do not weaken tests,
   security settings, provenance checks, or branch protection.
9. Every public GitHub Release body begins with human-written, version-specific
   `## Highlights` from the matching `RELEASE_NOTES.md` `What's new in vX.Y.Z` section.
   The generator adds factual Feature, Bug Fix, and Other Change entries from
   linked PRs and commits, then one `**Full Changelog**` link. It omits empty
   categories instead of publishing `- None.`. A release with no curated release-history bullets
   or no substantive change evidence fails before publication.
10. Every application release also has a non-empty, exact-version entry in
    the in-app What's New registry, with Thai and English text. README and
    GitHub Release notes do not populate the in-app modal. The Desktop release
    notes test must fail when the current package version has no in-app entry.
11. For releases that advertise **automatic update installation**, do not tag or publish until the exact successful `main` CI run and attempt
    produce and validate signed updater acceptance receipts for Windows x64,
    macOS arm64, and macOS x64. Each receipt must bind the exact `main` SHA,
    workflow run ID and attempt, package and feed digests, and signing identity.
    It must prove exactly one accepted confirmation of the exact target version,
    followed by silent installation with zero interactive installer prompts or
    Next pages, while retaining OS security authorization. It must also prove
    installation over an older signed build, automatic restart,
    exact resulting version and health, Tunnel restoration, and rollback to
    the previous healthy build after an injected update failure, followed by
    another health check and Tunnel restoration. Missing, duplicate, stale-run,
    unsigned, manually authored, or verifier-only receipts fail this gate. A
    build, unit test, update-feed check, or ordinary installer run is not
    updater acceptance. The current release verifier rejects every structurally
    valid updater receipt because an authenticated producer and independent
    observation verifier are not implemented yet. Do not enable or advertise automatic updates until
    those components and real target-native acceptance are verified.

**v5.9.2 in-app install scope:** This release advertises an operator-confirmed install from inside the app for Windows x64 and Linux x64/arm64; macOS is withheld pending Issue #216. The version-locked `config/release-scope.json` records `installationMode: in-app` with `automaticUpdaterEnabled: false`, and `scripts/verify-manual-release-scope.mjs` requires every Desktop install path to be gated on a packaged operator confirmation with zero-click installation off. The app binds the downloaded package to the SHA-256 recorded at download time, waits for active work, stops the Tunnel, and hands off to the platform installer. Exact-main security/packaging tests, artifact provenance/hashes, and protected PRs remain mandatory. Signed zero-click installation, automatic rollback and authenticated update receipts remain mandatory before any **future release enables** unattended updates.
**v6.0.0 native one-click install:** The version-badge click authorizes the selected version. The updater checks the official GitHub release, exact package length and SHA-256, then waits for profile-owned work and shuts down Desktop and its services before the worker installs. Windows Setup uses NSIS `/S /oneclick-update /D=...` and retains OS elevation when required. Windows Portable and user-owned Linux AppImage use a worker with the original user permissions. The worker keeps a verified predecessor and starts the candidate against a copy of the profile. The Linux DEB and community macOS distributions open the corresponding release downloads for installation by the user. Installed acceptance must observe a genuinely newer version, a quiet installation, renderer health, retained profile, original Tunnel connectivity, and verified recovery after an injected failure. Background checks only look for a newer release.


**Testing an update into v6.0.0 before publication:** The updater in the
installed predecessor discovers and launches the target. On a disposable
Windows runner, use a QA build of the tagged v5.9.7 Setup client configured
for a private staging feed and serve the exact v6.0.0 candidate. Keep the
release signature and integrity checks in the test. The v5.9.7 Windows Setup
client expects `latest.yml`. Prepare it for staging with
`node scripts/collect-native-release-assets.mjs --prepare-windows-feed --setup <Setup.exe> --sha256 <verified-sha256> --size <bytes> --output <staging/latest.yml>`.
The release collector requires an installed acceptance receipt binding the
same feed and Setup bytes before publishing the feed for v6.0.0. Keep the
public feed and production client trust settings unchanged during the test.
For Linux AppImage, exercise the tagged predecessor with the exact
architecture's private feed. Prepare `latest-linux.yml` for x64 or
`latest-linux-arm64.yml` for arm64 using `--prepare-appimage-feed --arch <arch>
--appimage <AppImage> --sha256 <verified-sha256> --size <bytes> --output <feed>`
with the same collector. Production staging checks each feed against its own
installed acceptance receipt and checks the native successor updater separately.
The installed v6.0.0 trial has already exercised Setup and first launch. To
exercise the updater that ships inside v6.0.0 itself, use a separate native
update pair with strictly increasing versions in the isolated test environment.

Use the disposable runner to observe the actual update click, silent install,
automatic app restart, retained profile, and reconnection using the original QA
Tunnel identity. Repeat from a clean snapshot with a controlled post-install
health failure and verify that the previous app and its Tunnel recover. Run
macOS Intel/Apple Silicon and Linux ARM64 acceptance on the corresponding
hosted runners. Validate the public updater feed after publication.

For native Windows successors, the installed app stages the new Setup and
the exact published predecessor Setup before shutdown. The predecessor's
GitHub asset digest and the published Windows provenance must bind it to the
installed runtime and Desktop bytes. The worker starts the candidate with an
isolated profile copy and selects that copy after renderer readiness. If the
candidate fails before selection, the previous profile stays active and the
worker can reinstall the verified predecessor. An isolated renderer launch
proves profile selection behavior. It does not prove the protected all-users
service rollback or restored Tunnel across a real updater transaction.

## Post-publication documentation synchronization

After GitHub Release `vX.Y.Z` is public and verified, but **before starting the next development version**, run `node scripts/sync-published-docs.mjs vX.Y.Z --apply` on `dev` and then `node scripts/sync-published-docs.mjs vX.Y.Z` (without `--apply`) as a no-change verification. Commit and PR the documentation follow-up to `main` through normal branch protection; synchronize `dev` again afterwards. This updates the current-published headings, release download filenames, and Thai installation guide without rewriting historical v5.7.x comparisons or mutating the immutable release tag. Recheck the actual assets at `https://github.com/engasnm111/lnwjud/releases/tag/vX.Y.Z` before merging. **Publishing alone does not update README URLs**: do not claim documentation synchronization is finished until this follow-up PR is merged and the public README shows the published version.

## Release-note format

Release notes are not free-form. Before tagging, write at least one clear,
user-facing bullet under the exact-version `### What's new in vX.Y.Z` heading
in `RELEASE_NOTES.md`. Describe what users can do or what problem is fixed; a version
bump, CI commit hash, or artifact list alone is insufficient. The tag workflow
generates notes with `scripts/release-notes.mjs`, checks this release-history section,
and validates it immediately after the tag/version check, before waiting for
or downloading release artifacts. It publishes the generated file as the
GitHub Release body.

The in-app What's New modal uses a separate, statically bundled registry in
`apps/desktop/src/renderer/features/release-notes/release-notes.ts`; it does
not read `README.md` or the GitHub Release body. For every application version,
add the exact version and at least one real category/item to that registry, and
add meaningful Thai and English title/description translations. The Desktop
`release-notes.test.ts` reads the current `apps/desktop/package.json` version
and rejects a missing or empty entry. This test is a required release gate; a
release must not be tagged or published while the modal would show its empty
state for the packaged version.

Nonempty headings appear in this order:

```markdown
## Highlights

- Human-written change from README

## Features

- ...

## Bug Fixes

- ...

## Other Changes

- ...

**Full Changelog**: https://github.com/engasnm111/lnwjud/compare/vPREVIOUS...vCURRENT
```

`Features`, `Bug Fixes`, and `Other Changes` appear only when they contain real
entries. The generator also examines the commits between tags because a generic
release PR title can hide the actual feature or fix from GitHub's generated
notes. Empty `None.` bullets are never published.

Classification is deterministic: conventional `feat` / `feature` entries go
to **Features**; `fix`, `bugfix`, `hotfix`, and clearly fix-labelled entries go
to **Bug Fixes**; documentation, tests, chores, release engineering,
performance-only maintenance, dependency work, and anything not matching the
first two groups go to **Other Changes**. The generator keeps GitHub PR/commit
links intact, deduplicates entries, collapses duplicate historical Full
Changelog lines, and preserves release/provenance metadata under **Other
Changes**. Do not hand-replace the generated body with `## What's Changed` or a
different heading scheme after publication.

Keep version-specific highlights in `RELEASE_NOTES.md` and the in-app What's New registry.
Do not add per-version changelog sections to `README.md` or `FULL_README.md`.
When preparing a new version, add its exact-version highlights to the release history
and the in-app release notes, and validate the version-specific release notes
before CI. The generator uses the current
`RELEASE_NOTES.md` section for new releases and historical
backfill.

Historical cleanup uses `node scripts/release-notes.mjs --backfill --repository
engasnm111/lnwjud --output review.json` as a dry run first. Inspect the
before/after JSON for every affected version; versions documented in
`RELEASE_NOTES.md` or their tagged `README.md` gain their original user-facing
highlights; remaining gaps use reviewed notes in
`docs/development/HISTORICAL_RELEASE_HIGHLIGHTS.md` and linked release/commit
evidence. Only add `--apply` after
review. This operation edits Release descriptions only; it does not move tags,
rebuild artifacts, or alter published binaries.

## Why CI runs on both the PR and `main`

The pull-request run answers whether the proposed merge is safe to accept. The
`main` run answers whether the exact commit that will be tagged is verified and
produces the release artifacts. GitHub may create a merge commit whose SHA
differs from the `dev` head, so both checks are necessary. On PRs and `main`, the
complete Windows workspace suite runs alongside the remaining Windows release
gate. The required `Authoritative Release Verification (Windows)` check succeeds
only when both jobs succeed. A local `verify-release.ps1` run still executes the
whole gate without splitting it.

PR CI and explicitly dispatched verification runs the full portable/test
contract while allowing the expensive Windows installer packaging to be
skipped with `-SkipWindowsPackaging`. Direct pushes to `dev` and other
non-main branches run the native platform contract without repeating that
portable gate, so feedback arrives sooner. The separate `Dev Windows Installer`
workflow is manual-only (`workflow_dispatch`) and must never be triggered by an
ordinary `dev` push; local installer requests should use `package:windows` on
the developer machine instead. The native platform contract runs on Windows,
macOS, and Linux. Its non-desktop workspace tests run in the
normal bounded pnpm pool, while each desktop shard first builds the workspace
packages used by acceptance fixtures and then runs an isolated half of the
desktop suite per operating system so the slowest files run concurrently. A
protected push to `main` additionally runs Windows packaging and the
target-native macOS/Linux package matrix alongside the test jobs, including
macOS arm64/x64 and Linux x64/arm64. The macOS packages are built on
`macos-15` / `macos-15-intel`,
then those exact SHA-scoped DMG/ZIP artifacts are downloaded and verified on
`macos-26` / `macos-26-intel`; the macOS 26 compatibility job is a publication
gate and must not rebuild the app. macOS provenance embeds the post-seal
signature-policy snapshot (mode, architecture, Team ID, CDHashes, nested-code
inventory, root executable hash, and main/helper entitlements), and each DMG/ZIP
must match a fresh target-native inspection. A merge credential must permit the protected `main` push event to start CI. Publication waits for that exact push run.

The tag-triggered Release workflow selects a successful `ci.yml` push run on `main` for the exact tag SHA. The workflow downloads the named artifacts, verifies target provenance and hashes, and uploads the verified files. A manually dispatched CI run can supply diagnostic evidence. The current Release workflow selects push runs for publication. [Release workflow](../../.github/workflows/release.yml)

## 1. Prepare the release on `dev`

- Fetch current remote state and confirm the branch is based on the latest
  development line required by branch protection.
- Finish the code, native helper, packaging, and documentation changes.
- Set the release version by running `corepack pnpm@10.15.0 run set-version <version>` first. The script is the canonical version-sync path; do not begin by hand-editing packages or current-version docs. Inspect the resulting diff for drift, and use manual edits only for uncovered references. If an uncovered reference is part of the canonical current-version surface, extend `scripts/set-version.mjs` in the same change so future bumps stay automated. Do not reuse an existing public tag; this cross-platform target uses a new version when the prior Windows tag already exists.
- Finish and locally verify functional behavior before changing the version. Keep the mechanical version-sync diff separate from unrelated runtime changes where practical so a failure has one obvious cause.
- Run `corepack pnpm@10.15.0 test:version` immediately after `set-version`. This fast contract checks package/source alignment, development versus published documentation, local artifact names, and invalid version rejection.
- Keep README and FULL_README focused on product documentation; publish version Highlights in `RELEASE_NOTES.md`, the in-app modal and GitHub Releases.
- Update tool-count and target-artifact assertions when the catalog or release
  matrix changes.
- Run `git diff --check` and keep source provenance clean before the
  authoritative build.

Useful local checks on the current Windows development host are:

```powershell
corepack pnpm@10.15.0 install --frozen-lockfile
corepack pnpm@10.15.0 test:version
corepack pnpm@10.15.0 lint
corepack pnpm@10.15.0 typecheck
corepack pnpm@10.15.0 test
corepack pnpm@10.15.0 test:packaging
corepack pnpm@10.15.0 test:release-gate
corepack pnpm@10.15.0 build
```

The Rust Windows installer uses the parity evidence and command in the Windows packaging guide. The Unix builder accepts the native runtime, desktop, parity evidence, and output directory. Run each build on its target host. [Windows packaging](PACKAGING_WINDOWS.md) · [Unix package builder](../../scripts/build-native-unix-package.sh)

The commands below are the published 5.x packaging reference. Run them from a checkout of the matching release tag.

```bash
corepack pnpm@10.15.0 package:macos
corepack pnpm@10.15.0 package:linux
```

On Linux ARM64, install native Ruby development tools and FPM 1.16.0 first,
then set `USE_SYSTEM_FPM=true` for the packaging command. The pinned
electron-builder 26 bundles an x86 Ruby/FPM binary, which cannot execute on
an ARM64 host. CI installs the native packager explicitly; x64 hosts keep
using the bundled packager.

The 5.x target commands use `--publish never` and write local evidence. The full 5.x Windows gate includes package creation.

```powershell
powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File .\scripts\verify-release.ps1
```

Run the source and test gate before pushing a version-changing `dev` commit.

```powershell
powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File .\scripts\verify-release.ps1 -SkipWindowsPackaging
git diff --check
```

If the workstation has a different protected containment service installed, run
the pre-push gate on a disposable GitHub Windows runner. Push the functional
changes and version-specific notes on `dev` first, then run
`gh workflow run ci.yml --ref dev -f release_candidate_version=X.Y.Z`. The runner
applies the canonical version script, reports the candidate Git tree, and runs
the full gate with `-SkipWindowsPackaging`. Before pushing the local version
commit, confirm the preflight succeeded and its reported tree matches
`git rev-parse 'HEAD^{tree}'` from the local candidate commit.

### CI failure classification

Do not infer the cause from a commit title containing `release`, `version`, or
an `X.Y.Z` number. Inspect the exact failed run and job first:

- failures in `test:version`, frozen-lockfile installation, versioned artifact
  names, tag/version matching, or provenance are version-management failures;
- timeouts, process teardown, child MCP lifecycle, OS-specific spawning, and
  E2E state failures are runtime/test failures exposed by the broad release
  matrix, not version failures;
- a rerun that passes for the same SHA proves nondeterminism. It does not fix
  the race. Replace wall-clock polling with deterministic synchronization or
  fake time where appropriate, and leave a regression test at the real seam;
- never weaken a gate or only increase a timeout to make a release green.

After a corrective push, monitor the CI run for that exact commit SHA through
completion. Do not reuse a successful run from another SHA and do not claim
the Action is fixed while the replacement run is queued or in progress.

## 2. Push `dev` and validate the PR

Push `dev` and verify the CI run for its exact SHA. Routine `dev` pushes run
the native platform contracts and desktop test shards, but do not rebuild all
five production installers. The full target-native preview build and installed
acceptance run on the pull request (or an explicit non-candidate workflow
dispatch for diagnostics). The separate QA-only Native Rust Candidate workflow
is manual-only to avoid duplicating this five-target matrix; a protected `main` push repeats the full suite and
produces exact-SHA publication bundles. Dependency-only Rust caches may be
restored for these full builds; only successful protected `main` push jobs
save them. Application crates, release evidence, and final packages are not
reused as cached publication artifacts.

After the development CI succeeds, open or update the `dev` to `main` pull
request and require every full native preview and release check to pass. The required
Windows check keeps the stable name `Authoritative Release Verification
(Windows)` for branch-protection compatibility. On a pull request, one Windows
job runs `test:release` while another invokes:

```powershell
powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File scripts\verify-release.ps1 -SkipWindowsPackaging -SkipWorkspaceTests
```

The required check depends on both jobs; `-SkipWorkspaceTests` is used only
when the separate workspace test job runs on the same commit. Do not merge
until the required PR check succeeds and GitHub reports the
branch as mergeable/up to date under the configured protection rules.

## 3. Merge to `main` and wait for authoritative CI

Merge through the protected-branch path and record the resulting exact `main` SHA. The Release workflow requires a completed push-event `ci.yml` run on that SHA and uses its package attestations. If the merge credential suppresses the downstream Actions event, publication stays blocked until an exact `main` push run exists. The run must pass each configured target check.

- The Windows workspace release tests and Windows release build/checks both succeed, and their aggregate `Authoritative Release Verification (Windows)` check passes.
- `Native Platform Contract` passes on Windows, macOS, and Linux.
- All five `Native Production Release (<platform>-<arch>)` jobs succeed and upload `native-production-<target>-<main merge SHA>` bundles for the exact main SHA.

Each native production bundle contains the exact tested packages and applicable compatibility feeds, `NATIVE-PROVENANCE.json`, `native-parity.json`, and `native-acceptance.json`. `scripts/collect-native-release-assets.mjs` verifies their complete inventory and binds the package bytes and receipts to the clean source commit, target, successful main CI run, and permitted run attempt.

The following table records the historical 5.x Electron package layout. Its `native-<platform>-<arch>-<SHA>` artifacts, blockmaps, and merged macOS feed do not substitute for v6 native production evidence. The retained legacy `Native Package Verification` and macOS 26 package jobs are disabled in the current workflow.

| Target | Release packages | Update metadata |
| --- | --- | --- |
| Windows x64 | Setup `.exe`, Portable `.exe`, blockmap | `latest.yml`, `portable.yml` |
| macOS arm64/x64 | matching `.dmg`, `.zip` | `latest-mac.yml` in each source artifact; merged at release |
| Linux x64 | matching `.AppImage`, `.deb` | `latest-linux.yml` |
| Linux arm64 | matching `.AppImage`, `.deb` | `latest-linux-arm64.yml` |

Do not tag while any required run is queued, in progress, cancelled, or
failed. A native package that cannot be built on its target host is a blocker,
not evidence for a foreign host.

## 4. Create and push the version tag

After all exact-SHA `main` jobs succeed, verify that the intended `vX.Y.Z` tag
does not already exist. Create the tag at that exact `main` SHA and push it.
Never force-replace an existing public release tag.

The Release workflow checks the package-version/tag match and locates a successful exact-SHA `ci.yml` push run on `main`. A `workflow_dispatch` run does not substitute for that main push run.

For native v6 releases, it downloads the five `native-production-<target>-<main merge SHA>` bundles and runs `scripts/collect-native-release-assets.mjs`. The collector produces the target packages, applicable compatibility feeds, `NATIVE-PROVENANCE-<target>.json`, `NATIVE-PARITY-<target>.json`, `NATIVE-ACCEPTANCE-<target>.json`, `RELEASE_MANIFEST.json`, and aggregate `SHA256SUMS.txt`.

For v6.0.x, compatibility feeds are `latest.yml` for Windows Setup, `portable.yml` for Windows Portable, and separate `latest-linux.yml` / `latest-linux-arm64.yml` feeds for Linux AppImage. Native macOS packages are distributed through the GitHub Release downloads; this native collector does not produce `latest-mac.yml`.

The historical 5.x path uses `apps/desktop/scripts/verify-release-evidence.mjs` and `scripts/collect-release-assets.mjs`, including the merged macOS update feed and per-target legacy checksum/provenance files.

## 5. Verify the GitHub Release

Wait for the tag-triggered `Release` workflow to finish successfully. Confirm:

- the release tag resolves to the intended `main` SHA;
- the tag-triggered workflow completed successfully using that SHA's successful main push CI;
- packages for all five native targets are present and match their evidence;
- for v6.0.x, Windows `latest.yml` and `portable.yml` reference the matching Setup and Portable packages, and the two Linux feeds reference their matching AppImages;
- for historical 5.x releases, the merged `latest-mac.yml` contains both macOS zip entries;
- native provenance, parity, installed-acceptance receipts, `RELEASE_MANIFEST.json`, and aggregate SHA-256 verification succeed;
- both the version-tag release endpoint and the latest-release endpoint identify the same public release, with the exact expected assets, sizes, and SHA-256 digests;
- signing status matches the configured Windows/macOS credentials;
- target-native installed acceptance is recorded separately for Windows, macOS, and Linux.

Do not claim macOS/Linux runtime acceptance from a Windows package test. The
macOS and Linux install guides define the required permission, session, secure
storage, launcher, tunnel, and updater checks.

If the Release workflow fails, do not retag a different commit with the same
version. Diagnose the exact-SHA artifact, tag/version match, provenance,
hashes, permissions, or signing configuration first. Source or packaging fixes
require a new commit/version as appropriate rather than rewriting a published
release tag.

## 6. Synchronize public documentation and repository metadata

Once the tagged release and its verified downloads are public, apply the published-docs synchronization script on `dev` and verify it in check mode. Merge the documentation follow-up through branch protection. Update GitHub About to describe the runtime users can download. Verify the public description, website, and topics after the edit.

Synchronize branches after a successful public release: synchronize `dev` with
the released `main`
so the next development cycle starts from the public source state. Then close
issues fixed by the release with a concise comment naming the version and the
behavior that changed. Do not close an issue merely because a fix exists on an
unpublished branch when the reporter needs a public binary.

## Failure handling

- PR CI fails: fix on `dev`, push, and let the PR gate rerun.
- `main` CI fails after merge: repair on `dev`, validate it, merge a new PR,
  and wait for a new successful exact-SHA artifact. Do not tag the failed SHA.
- A target-native package fails: preserve the complete host error and repair
  that platform's helper/dependency/packaging contract. Do not replace it with
  a foreign-host build or an unverified system runtime.
- Release fails before publication: preserve the existing tag if it is public;
  prefer a corrected patch version after the fix. Never force-replace a public
  release tag.
- Windows signing secrets `WINDOWS_CSC_LINK` and
  `WINDOWS_CSC_KEY_PASSWORD` must either both exist or both be absent. When both
  are configured, release evidence must record `Valid` Authenticode for Setup
  and Portable. When both are absent, community publication may remain unsigned
  only after the same SHA-256/provenance verification and explicit signing-state
  evidence. macOS signing/notarization secrets follow their existing paired/protected-CI rule.

## Related release documents

- `.github/RELEASE_CHECKLIST.md` — current-version automated/manual evidence.
- `docs/development/PACKAGING_WINDOWS.md` — Windows packaging details.
- `docs/INSTALL_MACOS.md` and `docs/INSTALL_LINUX.md` — target install and
  clean-machine evidence.
- `docs/architecture/PLATFORM_SUPPORT.md` — platform disposition source of
  truth.
- `CONTRIBUTING.md` — contributor verification and pull-request expectations.
