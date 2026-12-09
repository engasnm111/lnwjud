import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { restoreScheduleOutcome } from '../src/renderer/features/settings/restore-schedule.js';
import { en, th } from '../src/renderer/i18n/messages.js';

const SETTINGS_SOURCE = path.resolve(
  import.meta.dirname, '..', 'src', 'renderer', 'features', 'settings', 'SettingsPage.tsx',
);
const APP_SOURCE = path.resolve(import.meta.dirname, '..', 'src', 'renderer', 'App.tsx');

describe('restore scheduling outcome', () => {
  it('reports a declined host confirmation as not scheduled', () => {
    // Declining the native dialog is a normal resolution, not a rejection:
    // shell.rs answers `{ scheduled: false, restartRequired: false }`.
    expect(restoreScheduleOutcome({ scheduled: false, restartRequired: false })).toBe('not-scheduled');
  });

  it('separates a queued restore from a queued restore that needs a restart', () => {
    expect(restoreScheduleOutcome({ scheduled: true, restartRequired: false })).toBe('scheduled');
    expect(restoreScheduleOutcome({ scheduled: true, restartRequired: true })).toBe('scheduled-restart');
  });

  it('never reaches the green message without a scheduled restore', async () => {
    const source = await readFile(SETTINGS_SOURCE, 'utf8');
    expect(source).toContain('const outcome = restoreScheduleOutcome(await props.onScheduleRestoreBackup(backupId));');
    expect(source).toContain("if (outcome === 'not-scheduled')");
    expect(source).toContain("setBackupError(t('settingsPage.restoreNotScheduled'))");
    // The previous code mapped a boolean `restartRequired` straight to success.
    expect(source).not.toContain('setBackupMessage(restartRequired ?');
  });

  it('leaves confirmation to the host that actually queues the restore', async () => {
    const source = await readFile(SETTINGS_SOURCE, 'utf8');
    // The native shell asks its own Yes/No question before writing the marker,
    // so a renderer dialog made the operator answer the same question twice.
    expect(source).not.toContain("confirmAction(t('settingsPage.restoreDatabaseConfirm')");
  });

  it('passes the whole host answer through instead of only the restart flag', async () => {
    const source = await readFile(APP_SOURCE, 'utf8');
    expect(source).toContain('return { scheduled: result.scheduled, restartRequired: result.restartRequired };');
  });

  it('has a distinct cancelled-restore message in both languages', () => {
    expect(th['settingsPage.restoreNotScheduled'].length).toBeGreaterThan(0);
    expect(en['settingsPage.restoreNotScheduled'].length).toBeGreaterThan(0);
    expect(th['settingsPage.restoreNotScheduled']).not.toBe(en['settingsPage.restoreNotScheduled']);
    expect(th['settingsPage.restoreNotScheduled']).not.toBe(th['settingsPage.restoreScheduled']);
    expect(en['settingsPage.restoreNotScheduled']).not.toBe(en['settingsPage.restoreScheduled']);
  });
});
