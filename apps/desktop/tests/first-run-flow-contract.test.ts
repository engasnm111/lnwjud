import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

describe('first-run recovery flow contract', () => {
  it('keeps partial bootstrap failures visible after Dashboard itself has loaded', () => {
    const source = readFileSync(new URL('../src/renderer/App.tsx', import.meta.url), 'utf8');
    const appShell = source.indexOf('<AppShell');
    const partialError = source.indexOf('boot-partial-error');

    expect(source).toContain('Promise.allSettled');
    expect(appShell).toBeGreaterThan(0);
    expect(partialError).toBeGreaterThan(appShell);
  });

  it('does not rethrow a handled Add Project failure into a floating click promise', () => {
    const app = readFileSync(new URL('../src/renderer/App.tsx', import.meta.url), 'utf8');
    const projects = readFileSync(new URL('../src/renderer/features/projects/ProjectsPage.tsx', import.meta.url), 'utf8');
    const home = readFileSync(new URL('../src/renderer/features/home/ControlCenterPage.tsx', import.meta.url), 'utf8');

    const addWorkspace = app.slice(app.indexOf('async function addWorkspace'), app.indexOf('async function selectWorkspace'));
    expect(addWorkspace).not.toContain('throw cause');
    expect(projects).not.toContain('onAddWorkspace(rootPath).then');
    expect(home).not.toContain('onAddWorkspace(projectPath).then');
  });

  it('reconciles the imported profile before leaving the portable migration prompt', () => {
    const app = readFileSync(new URL('../src/renderer/App.tsx', import.meta.url), 'utf8');
    const body = app.slice(app.indexOf('async function importPortableProfile'), app.indexOf('async function dismissPortablePrompt'));
    const profileRefresh = body.indexOf('await refresh();');
    const statusRefresh = body.indexOf('await refreshPortableMigration();');
    const dismiss = body.indexOf('setPortableModalDismissed(true)');

    // Dismissing the prompt first revealed Home against the pre-import
    // snapshot and let onboarding decide on a workspace list that was about to
    // change.
    expect(profileRefresh).toBeGreaterThan(0);
    expect(statusRefresh).toBeGreaterThan(profileRefresh);
    expect(dismiss).toBeGreaterThan(statusRefresh);
  });

  it('does not rethrow a handled portable import failure into a floating click promise', () => {
    const app = readFileSync(new URL('../src/renderer/App.tsx', import.meta.url), 'utf8');
    const handler = app.slice(app.indexOf('onImport={async (sourcePath)'), app.indexOf('onKeepSeparate={dismissPortablePrompt}'));

    expect(handler).toContain('try {');
    expect(handler).toContain('catch');
  });

  it('shares one portable-prompt predicate between the modal and the onboarding gate', () => {
    const app = readFileSync(new URL('../src/renderer/App.tsx', import.meta.url), 'utf8');

    // A second inline copy of the condition is what let the tunnel onboarding
    // and the migration modal disagree about whether the prompt was pending.
    expect(app).not.toContain('portableMigration.currentWorkspaceCount === 0');
    expect(app).toContain('portableMigrationPromptPending(portableMigration, portableModalDismissed)');
    expect(app).toContain('firstRunTunnelTipVisible(firstRunTunnelTipOpen');
  });
});
