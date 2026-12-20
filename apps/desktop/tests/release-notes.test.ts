import { readFile } from 'node:fs/promises';
import { describe, expect, it } from 'vitest';
import { releaseNotesForSeries, releaseNotesForVersion, type ReleaseNote } from '../src/renderer/features/release-notes/release-notes.js';
import { en, th } from '../src/renderer/i18n/messages.js';

describe('release notes registry', () => {
  it('contains non-empty in-app notes for the current Desktop version', async () => {
    const packageJson = JSON.parse(await readFile(new URL('../package.json', import.meta.url), 'utf8')) as { version: string };
    const note = releaseNotesForVersion(packageJson.version);

    expect(note, `Missing in-app What's New entry for v${packageJson.version}`).toBeDefined();
    expect(note?.categories.some((category) => category.items.length > 0)).toBe(true);
  });

  it('shows each 6.0.10 change once in both languages', () => {
    const items = releaseNotesForVersion('6.0.10')?.categories.flatMap((category) => category.items) ?? [];
    const changes = ['mcp-schemas', 'browser-inspect', 'live-catalog'];
    expect(items.map((item) => item.id).sort()).toEqual(changes.map((change) => `native-${change}-6010`).sort());
    for (const item of items) {
      for (const key of [item.titleKey, item.descriptionKey]) {
        expect(th[key]).toMatch(/[ก-๙]/u);
        expect(en[key]).toMatch(/[a-z]/i);
        expect(th[key]).not.toEqual(en[key]);
      }
    }
  });

  it('shows each 6.0.9 change once in both languages', () => {
    const items = releaseNotesForVersion('6.0.9')?.categories.flatMap((category) => category.items) ?? [];
    const changes = ['workflows', 'git', 'doctor', 'logs', 'status', 'projects', 'recovery', 'runtime', 'office'];
    expect(items.map((item) => item.id).sort()).toEqual(changes.map((change) => `native-${change}-609`).sort());
    for (const item of items) {
      for (const key of [item.titleKey, item.descriptionKey]) {
        expect(th[key]).toMatch(/[ก-๙]/u);
        expect(en[key]).toMatch(/[a-z]/i);
        expect(th[key]).not.toEqual(en[key]);
      }
    }
  });

  it('includes the pinned Ponytail skills in v5.9.0 only', () => {
    const items = releaseNotesForVersion('5.9.0')?.categories.flatMap((category) => category.items) ?? [];
    expect(items.find((item) => item.id === 'ponytail-stable-skills')).toMatchObject({
      titleKey: 'whatsNew.590.ponytail.title',
      descriptionKey: 'whatsNew.590.ponytail.description',
    });
  });

  it('documents stale alias Start safety in Thai and English for v5.9.0', () => {
    const item = releaseNotesForVersion('5.9.0')?.categories.flatMap((category) => category.items)
      .find((entry) => entry.id === 'tunnel-stale-alias-recovery');
    if (item === undefined) throw new Error('Missing stale Tunnel alias note for v5.9.0');

    expect(th[item.descriptionKey]).toContain('ปุ่ม Start จะปิดไว้จนกว่าจะยืนยันได้ว่า persistent alias หยุดแล้ว');
    expect(en[item.descriptionKey]).toContain('Start stays disabled until the persistent alias is confirmed stopped');
  });

  it('documents bounded writer-reservation recovery and keeps the updater release gate explicit', () => {
    const items = releaseNotesForVersion('5.9.0')?.categories.flatMap((category) => category.items) ?? [];
    const capacity = items.find((entry) => entry.id === 'managed-writer-capacity');
    const updater = items.find((entry) => entry.id === 'update-recovery-and-availability');
    if (capacity === undefined || updater === undefined) throw new Error('Missing v5.9.0 safety notes');

    expect(th[capacity.descriptionKey]).toContain('เฉพาะเมื่อยืนยันได้ว่า owner process จบแล้ว');
    expect(th[capacity.descriptionKey]).toContain('ไม่เปิดเผย task/client/workspace ID');
    expect(en[capacity.descriptionKey]).toContain('only after confirming its recorded owner process is gone');
    expect(en[capacity.descriptionKey]).toContain('Unknown and opaque process reservations remain held');
    expect(th[updater.descriptionKey]).toContain('ยังห้ามปล่อย v5.9.0');
    expect(en[updater.descriptionKey]).toContain('v5.9.0 must not ship');
  });

  it('shows only installed notes from each v5 release train', () => {
    expect(releaseNotesForSeries('5.8.3').map((note) => note.version)).toEqual(['5.8.3', '5.8.2', '5.8.1', '5.8.0']);
    expect(releaseNotesForSeries('5.8.2').map((note) => note.version)).toEqual(['5.8.2', '5.8.1', '5.8.0']);
    expect(releaseNotesForSeries('5.8.1').map((note) => note.version)).toEqual(['5.8.1', '5.8.0']);
    expect(releaseNotesForSeries('5.8.0').map((note) => note.version)).toEqual(['5.8.0']);
    expect(releaseNotesForSeries('5.7.4').map((note) => note.version)).toEqual(['5.7.4', '5.7.3', '5.7.2', '5.7.1', '5.7.0']);
    expect(releaseNotesForSeries('5.8.7').map((note) => note.version)).toEqual(['5.8.7', '5.8.6', '5.8.5', '5.8.4', '5.8.3', '5.8.2', '5.8.1', '5.8.0']);
    expect(releaseNotesForSeries('5.9.0').map((note) => note.version)).toEqual(['5.9.0']);
  });

  it('sorts version numbers numerically and resets at the next minor or major train', () => {
    const versions = ['5.8.2', '5.8.10', '5.8.9', '5.7.4', '5.9.0', '6.0.0', '6.0.1', '6.1.0', '7.0.0'];
    const notes: readonly ReleaseNote[] = versions.map((version) => ({ version, categories: [] }));
    const names = (installed: string): string[] => releaseNotesForSeries(installed, notes).map((entry) => entry.version);
    expect(names('5.8.10')).toEqual(['5.8.10', '5.8.9', '5.8.2']);
    expect(names('5.8.9')).toEqual(['5.8.9', '5.8.2']);
    expect(names('5.9.0')).toEqual(['5.9.0']);
    expect(names('6.0.1')).toEqual(['6.0.1', '6.0.0']);
    expect(names('6.1.0')).toEqual(['6.1.0', '6.0.1', '6.0.0']);
    expect(names('7.0.0')).toEqual(['7.0.0']);
    expect(names('5.8.10-beta.1')).toEqual([]);
    expect(names('garbage')).toEqual([]);
  });

  it('resolves the exact installed version only', () => {
    expect(releaseNotesForVersion('5.7.0')).toMatchObject({ version: '5.7.0' });
    expect(releaseNotesForVersion('5.6.5')).toMatchObject({ version: '5.6.5' });
    expect(releaseNotesForVersion('5.6.4')).toMatchObject({ version: '5.6.4' });
    expect(releaseNotesForVersion('5.6.3')).toMatchObject({ version: '5.6.3' });
    expect(releaseNotesForVersion('5.6.2')).toMatchObject({ version: '5.6.2' });
    expect(releaseNotesForVersion('5.6.1')).toMatchObject({ version: '5.6.1' });
    expect(releaseNotesForVersion(' 5.6.1 ')).toMatchObject({ version: '5.6.1' });
    expect(releaseNotesForVersion('5.6.0')).toMatchObject({ version: '5.6.0' });
    expect(releaseNotesForVersion('5.5.3')).toMatchObject({ version: '5.5.3' });
    expect(releaseNotesForVersion('5.5.2')).toMatchObject({ version: '5.5.2' });
    expect(releaseNotesForVersion('5.5.1')).toMatchObject({ version: '5.5.1' });
    expect(releaseNotesForVersion('5.5.0')).toMatchObject({ version: '5.5.0' });
    expect(releaseNotesForVersion('5.5.1-beta.1')).toBeUndefined();
    expect(releaseNotesForVersion('5.4.3')).toBeUndefined();
  });

  it('keeps release-note categories non-empty so the modal can hide empty groups deterministically', () => {
    const note = releaseNotesForVersion('5.6.5');
    expect(note).toBeDefined();
    expect(note?.categories.length).toBeGreaterThan(0);
    for (const category of note?.categories ?? []) {
      expect(category.items.length).toBeGreaterThan(0);
    }
  });
});
