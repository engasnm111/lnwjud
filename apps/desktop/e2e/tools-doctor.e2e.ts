import { access, copyFile, mkdir, mkdtemp, rm, writeFile, readFile } from 'node:fs/promises';
import { spawn, execFile, type ChildProcess } from 'node:child_process';
import { promisify } from 'node:util';
import { existsSync } from 'node:fs';
import { createServer } from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { electronExecutablePath, terminateProcessTree } from './electron-runtime.js';
import { buildWindowsSecretMigratorFixture, windowsSecretMigratorE2eTimeoutMs } from './windows-secret-migrator-fixture.mjs';
import { ToolRegistry } from '@lnwjud/mcp-server';
import { chromium, expect, test, type Browser, type Locator, type Page } from '@playwright/test';

const desktopRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const mainEntry = path.join(desktopRoot, 'dist', 'main', 'main.js');
const electronExecutable = electronExecutablePath(desktopRoot);
const packagedExecutable = process.env.LNWJUD_PACKAGED_EXECUTABLE?.trim() || undefined;
const FIRST_PARTY_TOOL_COUNT = new ToolRegistry({}, { clientId: 'desktop-e2e', clientName: 'desktop-e2e' }).listAll().length;

type LaunchedDesktop = {
  readonly process: ChildProcess;
  readonly browser: Browser;
  readonly page: Page;
  readonly dataRoot: string;
  readonly fixtureRoot: string;
  readonly devToolsPort: number;
};

test.describe('Tools catalog and Doctor real Electron acceptance', () => {
  test.setTimeout(120_000);

  test('Windows upgrade opens with a real legacy checkpoint and retains its backup', async () => {
    test.setTimeout(windowsSecretMigratorE2eTimeoutMs(globalThis.process.env.CI === 'true')); // Includes first-run native helper fixture compilation in source mode.
    test.skip(process.platform !== 'win32', 'Windows DPAPI upgrade acceptance');
    const app = await launchDesktop({ legacyCheckpoint: true });
    try {
      await openTools(app.page);
      await expect(app.page.locator('.tool-card')).toHaveCount(FIRST_PARTY_TOOL_COUNT);
      expect(await readFile(path.join(app.dataRoot, 'checkpoint-master.key'), 'utf8')).toMatch(/^safe:v1:/);
      expect(await readFile(path.join(app.dataRoot, 'checkpoint-master.key.legacy-backup'), 'utf8')).toMatch(/^dpapi:v2:/);
      expect(JSON.parse(await readFile(path.join(app.dataRoot, 'checkpoint-master.key.migration.json'), 'utf8'))).toMatchObject({ operation: 'dpapi_v2' });
    } finally { await closeDesktop(app); }
  });

  test('normal runtime renders the full first-party catalog and readiness counts', async () => {
    const app = await launchDesktop();
    try {
      await openTools(app.page);
      await expect(app.page.getByRole('tab', { name: new RegExp(`lnwjud \\(${FIRST_PARTY_TOOL_COUNT}\\)`) })).toBeVisible();
      await expect(app.page.locator('.tool-card')).toHaveCount(FIRST_PARTY_TOOL_COUNT);
      await expect(app.page.locator('.tool-status-strip')).toContainText(/พร้อม|ต้องดำเนินการ|ready|needs_setup/i);
    } finally { await closeDesktop(app); }
  });

  test('Doctor clears the clipboard warning after a successful retry and resets feedback on refresh', async () => {
    const app = await launchDesktop();
    try {
      const { page } = app;
      await openTools(page);
      await page.getByRole('button', { name: 'Doctor', exact: true }).click();
      await page.getByRole('tab', { name: /ประวัติ MCP|Calls/ }).click();
      const calls = page.locator('.diagnostics-calls');
      const load = calls.locator('.diagnostics-filters > button');
      await load.click();
      const copy = calls.locator('.diagnostics-section-header .diagnostics-copy-action');
      await expect(copy).toBeVisible();
      const label = await copy.innerText();
      await page.evaluate(() => {
        let first = true;
        Object.defineProperty(navigator, 'clipboard', { value: {
          writeText: async (text: string): Promise<void> => {
            if (first) { first = false; throw new Error('denied'); }
            const evidence = JSON.parse(text);
            if (!evidence.filters.workspaceId || !Array.isArray(evidence.items)) throw new Error('Missing call history');
          },
        } });
        document.execCommand = (): boolean => false;
      });
      await copy.click();
      await expect(calls.getByRole('alert')).toBeVisible();
      await copy.click();
      await expect(copy).not.toHaveText(label);
      await expect(calls.getByRole('alert')).toHaveCount(0);
      await load.click();
      await expect(copy).toHaveText(label);
    } finally { await closeDesktop(app); }
  });

  test('Settings, Tools and Doctor filters respond to keyboard and selection', async () => {
    const app = await launchDesktop();
    try {
      await openTools(app.page);
      await app.page.locator('.tool-card-open').first().click();
      await expect(app.page.getByRole('dialog')).toBeVisible();
      await app.page.locator('.tool-modal-close').click();
      await expect(app.page.getByRole('dialog')).toHaveCount(0);

      // Settings selectors are portal-backed, styled like filters, and intentionally lack a search input.
      await app.page.getByRole('button', { name: /^(ตั้งค่า|Settings)$/ }).click();
      const firstSettingsSelect = app.page.locator('#locale-select');
      await expect(firstSettingsSelect).toBeVisible();
      await firstSettingsSelect.click();
      const settingsPopup = app.page.locator('body > .ui-combobox-popover');
      await expect(settingsPopup).toBeVisible();
      await expect(settingsPopup.locator('input')).toHaveCount(0);
      // Short lists stay close to the trigger width rather than opening a giant popup.
      const shortMenu = await settingsPopup.boundingBox();
      const shortTrigger = await firstSettingsSelect.boundingBox();
      expect(shortMenu).not.toBeNull();
      expect(shortMenu!.width).toBeLessThanOrEqual(Math.max(260, (shortTrigger?.width ?? 0) + 24));
      await settingsPopup.locator('[role="option"]').first().press('Escape');
      await expect(settingsPopup).toHaveCount(0);
      const nav = app.page.locator('.settings-subnav .settings-nav-item');
      for (let index = 0; index < await nav.count(); index++) {
        await nav.nth(index).click();
        const enabled = app.page.locator('.settings-select-control .ui-combobox-trigger:not(:disabled)');
        if (await enabled.count() === 0) continue;
        await enabled.first().click();
        const popup = app.page.locator('body > .ui-combobox-popover');
        await expect(popup).toBeVisible();
        await expect(popup.locator('input')).toHaveCount(0);
        await popup.locator('[role="option"]').first().press('Escape');
        await expect(popup).toHaveCount(0);
      }
      await app.page.getByRole('button', { name: /^(เครื่องมือ|Tools)$/ }).click();

      const toolbar = app.page.locator('.tool-filters');
      await toolbar.locator('.ui-combobox-trigger').last().click();
      const popup = app.page.locator('body > .ui-combobox-popover');
      await expect(popup.getByRole('option').first()).toBeVisible();
      await popup.locator('input').fill('ALLOW');
      await popup.locator('input').press('Escape');
      await expect(popup).toHaveCount(0);

      await app.page.getByRole('button', { name: 'Doctor', exact: true }).click();
      const tabs = app.page.getByRole('tablist', { name: /หมวดการวินิจฉัย|Diagnostic views/ });
      await tabs.getByRole('tab', { name: /ประวัติ MCP|Calls/ }).click();
      const goal = app.page.getByRole('button', { name: 'Goal', exact: true });
      await expect(goal).toBeVisible();
      await goal.click();
      await expect(app.page.locator('body > .ui-combobox-popover')).toBeVisible();
      await app.page.locator('body > .ui-combobox-popover input').press('Escape');
      const tool = app.page.locator('.diagnostics-filters .ui-combobox-trigger').nth(1);
      await tool.click();
      const toolChoices = app.page.locator('body > .ui-combobox-popover [role="option"]');
      await expect(toolChoices.first()).toBeVisible();
      await expect.poll(() => toolChoices.count(), { timeout: 15_000 }).toBeGreaterThan(5);
      await app.page.setViewportSize({ width: 420, height: 420 });
      const triggerBox = await tool.boundingBox();
      const popupBox = await popup.boundingBox();
      expect(triggerBox).not.toBeNull();
      expect(popupBox).not.toBeNull();
      expect(popupBox!.y).toBeGreaterThanOrEqual(triggerBox!.y + triggerBox!.height - 2);
      expect(popupBox!.height).toBeLessThanOrEqual(310);
      await expect.poll(() => popup.locator('.ui-combobox-options').evaluate((list) => list.scrollHeight > list.clientHeight)).toBe(true);
      await app.page.setViewportSize({ width: 420, height: 720 });
      // Rows may wrap but must never collapse or overlap in the scrollable options list.
      const optionLayout = await toolChoices.evaluateAll((nodes) => nodes.map((node) => {
        const rect = node.getBoundingClientRect();
        const text = node.querySelector<HTMLElement>('.ui-combobox-option-label');
        return { top: rect.top, bottom: rect.bottom, height: rect.height,
          truncated: Boolean(text && text.scrollHeight > text.clientHeight + 1) };
      }));
      expect(optionLayout.length).toBeGreaterThan(5);
      expect(optionLayout.every((item) => item.height >= 36)).toBe(true);
      expect(optionLayout.slice(1).every((item, index) => item.top >= optionLayout[index]!.bottom)).toBe(true);
      const clipped = optionLayout.findIndex((item) => item.truncated);
      if (clipped !== -1) {
        const choice = toolChoices.nth(clipped);
        const fullName = await choice.getAttribute('aria-label');
        await choice.scrollIntoViewIfNeeded();
        await choice.hover();
        await expect(app.page.getByRole('tooltip')).toHaveText(fullName!);
      }
      await app.page.locator('body > .ui-combobox-popover input').press('Escape');
      await app.page.setViewportSize({ width: 1280, height: 800 });
      await tabs.getByRole('tab', { name: /ประวัติ MCP|Calls/ }).press('ArrowRight');
      await expect(tabs.getByRole('tab', { name: /ผลงาน|Results/ })).toHaveAttribute('aria-selected', 'true');
      // Results are selected by a named Goal from the system, not manually memorized UUIDs.
      await expect(app.page.locator('.diagnostics-result-filters .ui-combobox-trigger')).toBeVisible();
      await expect(app.page.locator('.diagnostics-result-filters input[maxlength="128"]')).toHaveCount(0);
      await expect(app.page.locator('.diagnostics-result-filters .ui-action').last()).toBeDisabled();

      await app.page.getByRole('button', { name: /^(ตั้งค่า|Settings)$/ }).click();
      const locale = app.page.locator('#locale-select');
      await locale.click();
      const languagePopup = app.page.locator('body > .ui-combobox-popover');
      await expect(languagePopup.locator('input')).toHaveCount(0);
      await languagePopup.getByRole('option', { name: /English/ }).click();
      await expect(locale).toHaveAttribute('data-value', 'en');
      // Check the localized content actually changed, not just an internal value.
      await expect(app.page.getByRole('button', { name: 'Settings', exact: true })).toBeVisible();
    } finally { await closeDesktop(app); }
  });

  test('Workflow reads real CSV headers into guided choices', async () => {
    const app = await launchDesktop();
    try {
      const csv = path.join(app.fixtureRoot, 'customers.csv');
      await writeFile(csv, '\uFEFFรหัส,ชื่อ,ยอด\n001,ไทย,10\n002,English,20\n');
      await dismissFirstRunTip(app.page);
      await app.page.getByRole('button', { name: /^(เวิร์กโฟลว์|Workflows)$/ }).click();
      await app.page.locator('.workflow-card').filter({ hasText: /ตรวจข้อมูล Excel|Data Audit/ }).click();
      await app.page.locator('#workflow-inputPath').fill(csv);
      try {
        await expect(app.page.locator('#workflow-sheet')).toContainText('CSV', { timeout: 10_000 });
      } catch (cause) {
        const diagnostics = await app.page.evaluate(async (filePath) => {
          const dashboard = await window.lnwjud.getDashboard();
          const workspace = dashboard.selectedWorkspace;
          const uiError = document.querySelector('.workflow-field-error')?.textContent ?? null;
          const inspection = workspace
            ? await window.lnwjud.inspectWorkflowChoices({ workspaceId: workspace.id, filePath })
              .then(result => ({ sheets: result.file?.sheets ?? [] }))
              .catch(error => ({ error: String(error) }))
            : null;
          return { workspaceRoot: workspace?.rootPath ?? null, uiError, inspection };
        }, csv);
        throw new Error(`Guided CSV choices did not load: ${JSON.stringify(diagnostics)}; ${String(cause)}`);
      }
      await expect(app.page.locator('#workflow-keyColumns')).toContainText('รหัส');
      await expect(app.page.locator('.workflow-field-error')).toHaveCount(0);
    } finally { await closeDesktop(app); }
  });

  test('Workflow required input is shown inline and focused before backend preparation', async () => {
    const app = await launchDesktop();
    try {
      await dismissFirstRunTip(app.page);
      await app.page.getByRole('button', { name: /^(เวิร์กโฟลว์|Workflows)$/ }).click();
      await expect(app.page.locator('.workflow-card')).toHaveCount(6);
      await app.page.locator('.workflow-card').filter({ hasText: /รีวิวโค้ด|Code Review/ }).click();
      await app.page.getByRole('button', { name: /กรอกเอง|Enter manually/ }).click();
      const required = app.page.locator('#workflow-baseRef');
      await expect(required).toHaveValue('HEAD');
      await required.fill('');
      await app.page.locator('.workflow-primary-action').first().click();
      await expect(required).toHaveAttribute('aria-invalid', 'true');
      await expect(required).toBeFocused();
      await expect(app.page.locator('#workflow-baseRef-error')).toBeVisible();
      await expect(app.page.locator('.workflow-operation-error')).toHaveCount(0);
      await required.fill('HEAD');
      await expect(required).not.toHaveAttribute('aria-invalid', 'true');
      await expect(app.page.locator('#workflow-baseRef-error')).toHaveCount(0);
    } finally { await closeDesktop(app); }
  });

  test('missing LSP dependency is needs_setup and explains the real requirement', async () => {
    test.setTimeout(process.env.CI ? 150_000 : 30_000);
    const app = await launchDesktop();
    try {
      await openTools(app.page);
      const card = toolCard(app.page, 'lsp_diagnostics');
      await expect(card).toHaveClass(/tool-needs_setup/);
      await card.locator('button.tool-card-open').click();
      await expect(app.page.getByRole('dialog')).toContainText('configured_lsp');
      await expect(app.page.getByRole('dialog')).toContainText(/No local language-server command|Language Server/);
    } finally { await closeDesktop(app); }
  });

  test('selected dependency recheck recovers the tool and preserves the full Doctor report', async () => {
    const app = await launchDesktop();
    try {
      await openTools(app.page);
      await expect(toolCard(app.page, 'lsp_diagnostics')).toHaveClass(/tool-needs_setup/);
      const nodePath = process.execPath;
      await app.page.evaluate(async (configuredNodePath) => {
        const dashboard = await window.lnwjud.getDashboard();
        await window.lnwjud.setUserSettings({
          settings: { ...dashboard.settings, lspCommands: { typescript: JSON.stringify([configuredNodePath, '--version']) } },
        });
      }, nodePath);
      await app.page.getByRole('button', { name: 'Doctor', exact: true }).click();
      const lspCheck = app.page.getByTestId('doctor-check-configured_lsp');
      await expect(lspCheck).toHaveClass(/doctor-warn/);
      await lspCheck.getByRole('button', { name: /ตรวจรายการนี้ใหม่|Recheck this issue/ }).click();
      await expect(lspCheck).toHaveClass(/doctor-pass/);
      await expect(app.page.getByTestId('doctor-check-persistent_tunnel_identity')).toHaveCount(1);
      await openTools(app.page);
      await expect(toolCard(app.page, 'lsp_diagnostics')).toHaveClass(/tool-ready/);
    } finally { await closeDesktop(app); }
  });

  test('permission deny blocks dangerous tools without invoking their runtime', async () => {
    const app = await launchDesktop();
    try {
      await app.page.evaluate(async () => { await window.lnwjud.setPermissionProfile({ profile: 'safe' }); });
      const before = await app.page.evaluate(async () => (await window.lnwjud.getDashboard()).auditEventCount);
      await openTools(app.page);
      const card = toolCard(app.page, 'delete_file');
      await expect(card).toHaveClass(/tool-blocked/);
      await card.locator('button.tool-card-open').click();
      await expect(app.page.getByRole('dialog')).toContainText('DENY', { timeout: process.env.CI ? 20_000 : 5_000 });
      await app.page.getByRole('button', { name: /ปิดรายละเอียดเครื่องมือ|Close tool details/ }).click();
      const after = await app.page.evaluate(async () => (await window.lnwjud.getDashboard()).auditEventCount);
      expect(after).toBe(before);
    } finally { await closeDesktop(app); }
  });

  test('offline external MCP is rendered separately as needs_setup with UNKNOWN permission', async () => {
    const first = await launchDesktop();
    const { dataRoot, fixtureRoot } = first;
    try {
      await first.page.evaluate(async (missingCommand) => {
        const dashboard = await window.lnwjud.getDashboard();
        await window.lnwjud.setUserSettings({
          settings: {
            ...dashboard.settings,
            extensions: {
              mode: 'enable_all', disabledServers: [], enabledServers: [], disabledSkillRoots: [], extraSkillRoots: [],
              extraMcpServers: [{ name: 'offline-fixture', command: missingCommand, args: [], cwd: '', type: 'stdio', env: {} }],
            },
          },
        });
      }, path.join(fixtureRoot, 'missing', 'offline-mcp'));
    } finally {
      await waitForSafeStoragePersistence(dataRoot);
      await closeDesktop(first, true);
    }

    const second = await launchDesktop({ dataRoot, fixtureRoot });
    try {
      await openTools(second.page, true);
      await second.page.getByRole('tab', { name: /External MCP \(\d+\)/ }).click();
      const external = await second.page.evaluate(async () => {
        const snapshot = await window.lnwjud.getToolCatalog({ locale: 'th' });
        const item = snapshot.items.find((candidate) => candidate.origin === 'external_mcp' && candidate.name === '@offline-fixture');
        return item === undefined ? null : {
          readiness: item.readiness,
          declaredPermission: item.declaredPermission,
          profileDecision: item.profileDecision,
        };
      });
      expect(external).toEqual({
        readiness: 'needs_setup',
        declaredPermission: 'UNKNOWN',
        profileDecision: 'UNKNOWN',
      });
      const card = toolCard(second.page, '@offline-fixture');
      await expect(card).toHaveClass(/tool-needs_setup/);
      await expect(card).toContainText('สถานะ External ยังไม่ยืนยัน');
      await expect(card).toContainText('Server ไม่ได้ระบุสิทธิ์');
      await expect(card).toContainText('lnwjud ไม่ได้จัดประเภท');
    } finally { await closeDesktop(second); }
  });

  test('locale switch refreshes bilingual copy while reusing cached readiness probes', async () => {
    const app = await launchDesktop();
    try {
      await openTools(app.page);
      const before = await app.page.evaluate(async () => {
        const snapshot = await window.lnwjud.getToolCatalog({ locale: 'th' });
        const tool = snapshot.items.find((item) => item.name === 'lsp_diagnostics');
        return { checkedAt: tool?.checkedAt, shortDescription: tool?.shortDescription };
      });
      await app.page.getByRole('button', { name: 'English' }).click();
      await expect(app.page.getByRole('heading', { name: 'Tools' })).toBeVisible();
      const after = await app.page.evaluate(async () => {
        const snapshot = await window.lnwjud.getToolCatalog({ locale: 'en' });
        const tool = snapshot.items.find((item) => item.name === 'lsp_diagnostics');
        return { checkedAt: tool?.checkedAt, shortDescription: tool?.shortDescription };
      });
      expect(after.checkedAt).toBe(before.checkedAt);
      expect(after.shortDescription).not.toBe(before.shortDescription);
    } finally { await closeDesktop(app); }
  });

  test('startup blocks on required failure but optional dependency failure does not block', async () => {
    test.skip(packagedExecutable !== undefined, 'Packaged builds carry bundled required executables; PATH-only startup dependency failure is a source-build scenario.');
    const requiredFailBin = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-path-required-fail-'));
    const optionalFailBin = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-path-optional-fail-'));
    await copyFile(process.execPath, path.join(optionalFailBin, process.platform === 'win32' ? 'rg.exe' : 'rg'));

    const requiredFail = await launchDesktop({ pathOverride: requiredFailBin });
    try {
      await expect(requiredFail.page.getByRole('heading', { name: 'Doctor', exact: true })).toBeVisible({ timeout: 30_000 });
      await expect(requiredFail.page.getByTestId('doctor-check-executable_ripgrep')).toHaveClass(/doctor-fail/);
    } finally { await closeDesktop(requiredFail); }

    const optionalFail = await launchDesktop({ pathOverride: optionalFailBin });
    try {
      await dismissFirstRunTip(optionalFail.page);
      await expect(optionalFail.page.getByRole('heading', { name: /ศูนย์ควบคุม Agent|Agent Control Center/ })).toBeVisible({ timeout: 30_000 });
      await optionalFail.page.getByRole('button', { name: 'Doctor', exact: true }).click();
      await expect(optionalFail.page.getByTestId('doctor-check-executable_git')).toHaveClass(/doctor-warn/);
    } finally {
      await closeDesktop(optionalFail);
      await Promise.all([removeTemporaryRoot(requiredFailBin), removeTemporaryRoot(optionalFailBin)]);
    }
  });
});

async function launchDesktop(options: { readonly dataRoot?: string; readonly fixtureRoot?: string; readonly pathOverride?: string; readonly legacyCheckpoint?: boolean } = {}): Promise<LaunchedDesktop> {
  const dataRoot = options.dataRoot ?? await mkdtemp(path.join(os.tmpdir(), 'lnwjud-tools-doctor-data-'));
  if (options.legacyCheckpoint) {
    const powershell = path.join(globalThis.process.env.SystemRoot ?? 'C:\\Windows', 'System32/WindowsPowerShell/v1.0/powershell.exe');
    const env = Object.fromEntries(Object.entries(globalThis.process.env).filter(([key]) => key.toLowerCase() !== 'psmodulepath'));
    const sourceHelper = path.join(desktopRoot, '../../native/windows-secret-migrator/bin/win-x64/lnwjud-windows-secret-migrator.exe');
    if (packagedExecutable === undefined && !existsSync(sourceHelper)) {
      await buildWindowsSecretMigratorFixture({
        execFile: promisify(execFile),
        powershell,
        scriptPath: path.join(desktopRoot, '../../scripts/build-windows-secret-migrator.ps1'),
        env,
        ci: globalThis.process.env.CI === 'true',
      });
    }
    const encrypted = await promisify(execFile)(powershell, ['-NoProfile', '-NonInteractive', '-Command',
      "Add-Type -AssemblyName System.Security; $bytes = [Text.Encoding]::UTF8.GetBytes('KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio='); [Convert]::ToBase64String([Security.Cryptography.ProtectedData]::Protect($bytes, $null, [Security.Cryptography.DataProtectionScope]::CurrentUser))",
    ], { windowsHide: true, env });
    await writeFile(path.join(dataRoot, 'checkpoint-master.key'), `dpapi:v2:${encrypted.stdout.trim()}`);
  }
  const fixtureRoot = options.fixtureRoot ?? await createFixture();
  const devToolsPort = await findEphemeralPort();
  const mcpPort = await findEphemeralPort();
  const launchExecutable = packagedExecutable ?? electronExecutable;
  const launchArgs = packagedExecutable === undefined
    ? [`--remote-debugging-port=${devToolsPort}`, `--user-data-dir=${dataRoot}`, mainEntry]
    : [`--remote-debugging-port=${devToolsPort}`, `--user-data-dir=${dataRoot}`];
  const inheritedPath = globalThis.process.env.Path ?? globalThis.process.env.PATH ?? '';
  const sourceRuntimePath = path.join(desktopRoot, 'build', 'runtime-tools', 'ripgrep');
  const defaultPath = packagedExecutable === undefined
    ? [sourceRuntimePath, inheritedPath].filter((entry) => entry.length > 0).join(path.delimiter)
    : inheritedPath;
  const effectivePath = options.pathOverride ?? defaultPath;
  const process = spawn(launchExecutable, launchArgs, {
    cwd: desktopRoot,
    detached: globalThis.process.platform !== 'win32',
    shell: false,
    windowsHide: true,
    env: {
      ...Object.fromEntries(Object.entries(globalThis.process.env).filter(([key]) => packagedExecutable === undefined || key.toLowerCase() !== 'lnwjud_windows_secret_migrator')),
      PATH: effectivePath,
      Path: effectivePath,
      APPDATA: dataRoot,
      LNWJUD_DATA_PATH: dataRoot,
      LNWJUD_WORKSPACE: fixtureRoot,
      LNWJUD_MCP_PORT: String(mcpPort),
      LNWJUD_UNRESTRICTED: '1',
      LNWJUD_E2E_FIXTURE: '1',
      LNWJUD_E2E_NODE_PATH: globalThis.process.execPath,
      ...(options.legacyCheckpoint && packagedExecutable === undefined ? {
        LNWJUD_WINDOWS_SECRET_MIGRATOR: path.join(desktopRoot, '../../native/windows-secret-migrator/bin/win-x64/lnwjud-windows-secret-migrator.exe'),
      } : {}),
    },
  });
  const stderr: string[] = [];
  process.stderr?.on('data', (chunk: Buffer) => stderr.push(chunk.toString()));
  let stdout = '';
  process.stdout?.on('data', (chunk: Buffer) => { stdout = (stdout + chunk.toString()).slice(-16_384); });
  let browser: Browser | undefined;
  try {
    await waitForDevTools(devToolsPort, process, stderr);
    browser = await chromium.connectOverCDP(`http://127.0.0.1:${devToolsPort}`, { timeout: globalThis.process.env.CI ? 90_000 : 30_000 });
    const context = browser.contexts()[0];
    if (context === undefined) throw new Error('Electron did not create a browser context');
    // CDP is available before native storage/runtime initialization creates
    // the window. Use the same startup budget as the visible Doctor checks.
    await expect.poll(() => context.pages().length, { timeout: 30_000 }).toBeGreaterThan(0);
    const page = context.pages()[0];
    if (page === undefined) throw new Error('Electron did not create a renderer page');
    await expect.poll(async () => {
      try {
        return await page.evaluate(() => typeof window.lnwjud?.getDashboard === 'function');
      } catch {
        return false;
      }
    }, { timeout: 30_000, intervals: [50, 100, 250, 500] }).toBe(true);
    return { process, browser, page, dataRoot, fixtureRoot, devToolsPort };
  } catch (cause: unknown) {
    const startup = await readFile(path.join(dataRoot, 'crashes', 'crash-events.ndjson'), 'utf8').catch(() => '');
    const state = JSON.stringify({ exitCode: process.exitCode, signalCode: process.signalCode, contextPageCounts: browser?.contexts().map((context) => context.pages().length) ?? [] });
    await browser?.close().catch(() => undefined);
    await terminateProcessTree(process);
    await Promise.all([removeTemporaryRoot(dataRoot), removeTemporaryRoot(fixtureRoot)]);
    throw new Error(`Electron launch failed: ${state}\n${stderr.join('').slice(-16_384)}\n${stdout}\n${startup.slice(-16_384)}`, { cause });
  }
}

async function openTools(page: Page, bypassStartupDoctor = false): Promise<void> {
  await dismissFirstRunTip(page, bypassStartupDoctor);
  await page.getByRole('button', { name: /^(เครื่องมือ|Tools)$/ }).click();
  await expect(page.getByRole('heading', { name: /เครื่องมือ|Tools/, exact: true })).toBeVisible({ timeout: 30_000 });
  await expect(page.locator('.tool-card').first()).toBeVisible({ timeout: 30_000 });
}

async function dismissFirstRunTip(page: Page, bypassStartupDoctor = false): Promise<void> {
  const mcpRunning = await page.evaluate(async () => (await window.lnwjud.getDashboard()).mcp.running);
  if (!mcpRunning) await page.evaluate(async () => { await window.lnwjud.restartMcp(); });

  if (bypassStartupDoctor) {
    await page.evaluate(async () => {
      const dashboard = await window.lnwjud.getDashboard();
      window.localStorage.setItem('lnwjud.startup-doctor.passed-version.v1', dashboard.appVersion);
    });
    await page.reload();
  } else {
    try {
      await expect.poll(async () => page.evaluate(async () => {
        const dashboard = await window.lnwjud.getDashboard();
        return window.localStorage.getItem('lnwjud.startup-doctor.passed-version.v1') === dashboard.appVersion;
      }), { timeout: 30_000, intervals: [100, 250, 500] }).toBe(true);
    } catch (cause: unknown) {
      const diagnostics = await page.evaluate(async () => {
        const report = await window.lnwjud.runDoctor();
        const coreIds = new Set(['os', 'database', 'executable_ripgrep', 'mcp-port']);
        const coreChecks = report.checks
          .filter((check) => coreIds.has(check.id))
          .map((check) => ({ id: check.id, required: check.required, status: check.status, message: check.message }));
        let catalog: { ok: true; itemCount: number } | { ok: false; error: string };
        try {
          const snapshot = await window.lnwjud.getToolCatalog({ locale: (await window.lnwjud.getDashboard()).locale });
          catalog = { ok: true, itemCount: snapshot.items.length };
        } catch (error: unknown) {
          catalog = { ok: false, error: error instanceof Error ? error.message : String(error) };
        }
        return { coreChecks, catalog, bodyText: document.body.innerText.slice(0, 4_000) };
      });
      throw new Error(`Startup Doctor did not become ready: ${JSON.stringify(diagnostics)}`, { cause });
    }
  }

  const later = page.getByRole('button', { name: /ไว้ทีหลัง|Set up later/ });
  await later.click({ timeout: 30_000 }).catch(() => undefined);
}

function toolCard(page: Page, name: string): Locator {
  const exactName = new RegExp(`^${escapeRegExp(name)}$`);
  return page.locator('.tool-card').filter({ has: page.locator('code').filter({ hasText: exactName }) }).first();
}

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

async function createFixture(): Promise<string> {
  const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-tools-doctor-workspace-'));
  await mkdir(path.join(root, 'src'));
  await writeFile(path.join(root, 'src', 'app.ts'), 'export const ready = true;\n', 'utf8');
  await writeFile(path.join(root, 'package.json'), JSON.stringify({ name: 'tools-doctor-e2e-fixture', scripts: { test: 'node --version' } }), 'utf8');
  return root;
}

async function findEphemeralPort(): Promise<number> {
  const server = createServer();
  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen({ host: '127.0.0.1', port: 0 }, () => resolve());
  });
  const address = server.address();
  await new Promise<void>((resolve, reject) => server.close((error) => error === undefined ? resolve() : reject(error)));
  if (address === null || typeof address === 'string') throw new Error('Could not allocate an ephemeral port');
  return address.port;
}

async function waitForDevTools(port: number, electronProcess: ChildProcess, stderr: readonly string[]): Promise<void> {
  await expect.poll(async () => {
    if (electronProcess.exitCode !== null) throw new Error(`Electron exited with ${electronProcess.exitCode}: ${stderr.join('')}`);
    try { return (await fetch(`http://127.0.0.1:${port}/json/version`)).ok; } catch { return false; }
  }, { timeout: packagedExecutable === undefined ? 20_000 : 60_000, intervals: [50, 100, 250, 500] }).toBe(true);
}

async function closeDesktop(app: LaunchedDesktop, keepRoots = false): Promise<void> {
  await app.browser.close().catch(() => undefined);
  await terminateProcessTree(app.process);
  await terminateDevToolsProcess(app.devToolsPort);
  if (!keepRoots) await Promise.all([removeTemporaryRoot(app.dataRoot), removeTemporaryRoot(app.fixtureRoot)]);
}

async function terminateDevToolsProcess(port: number): Promise<void> {
  if (process.platform !== 'win32') return;
  const output = await new Promise<string>((resolve) => {
    const netstat = spawn('netstat.exe', ['-ano', '-p', 'tcp'], { shell: false, windowsHide: true });
    let stdout = '';
    netstat.stdout?.on('data', (chunk: Buffer) => { stdout += chunk.toString(); });
    netstat.once('error', () => resolve(''));
    netstat.once('close', () => resolve(stdout));
  });
  const suffix = `:${port}`;
  const pids = new Set<number>();
  for (const line of output.split(/\r?\n/u)) {
    const columns = line.trim().split(/\s+/u);
    if (columns.length < 5 || !columns[1]?.endsWith(suffix) || columns[3] !== 'LISTENING') continue;
    const pid = Number.parseInt(columns[4] ?? '', 10);
    if (Number.isInteger(pid) && pid > 0) pids.add(pid);
  }
  await Promise.all([...pids].map((pid) => terminatePidTree(pid)));
  await expect.poll(async () => {
    try { return !(await fetch(`http://127.0.0.1:${port}/json/version`)).ok; } catch { return true; }
  }, { timeout: 10_000, intervals: [50, 100, 250] }).toBe(true);
}

async function terminatePidTree(pid: number): Promise<void> {
  await new Promise<void>((resolve) => {
    const killer = spawn('taskkill.exe', ['/PID', String(pid), '/T', '/F'], { shell: false, windowsHide: true });
    killer.once('error', () => resolve());
    killer.once('close', () => resolve());
  });
}

async function removeTemporaryRoot(root: string): Promise<void> {
  await expect.poll(async () => {
    try { await rm(root, { recursive: true, force: true }); return true; } catch { return false; }
  }, { timeout: 10_000, intervals: [50, 100, 250] }).toBe(true);
}

async function waitForSafeStoragePersistence(dataRoot: string): Promise<void> {
  if (process.platform !== 'win32') return;
  await expect.poll(async () => {
    try {
      await access(path.join(dataRoot, 'Local State'));
      return true;
    } catch {
      return false;
    }
  }, { timeout: 30_000, intervals: [100, 250, 500] }).toBe(true);
}
