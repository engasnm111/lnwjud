import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';

// Only called against the disposable Git repository created in verify-native-mcp.
export async function verifyRepositories({call, desktopRequest, workspace, project, observeTools}) {
  const base = { workspaceId: project.id };
  const identity = { ...base, taskId: randomUUID() };
  for (const name of ['git_clone_status', 'git_clone_cancel']) {
    assert.equal((await call(name, identity)).error.code, 'NOT_FOUND');
  }
  const request = { ...base, requestId: identity.taskId, url: 'https://github.com/example/project.git',
    destination: 'fixture-import', commit: 'a'.repeat(40) };
  for (const invalid of [{ url: 'file:///not-allowed' }, { destination: '../outside' }, { commit: 'HEAD' }]) {
    assert.equal((await call('git_clone_safe', { ...request, ...invalid })).error.code, 'INVALID_INPUT');
  }
  const pending = await call('git_clone_safe', request);
  assert.equal(pending.error.code, 'APPROVAL_REQUIRED');
  await desktopRequest('decideApproval', { approvalId: pending.error.approvalId, allow: false });
  assert.equal((await call('git_clone_safe', request)).error.code, 'PERMISSION_DENIED');
  observeTools('git_clone_safe','git_clone_status','git_clone_cancel');

  const tree = { ...base, worktreePath: '.worktrees/owned-test' };
  const approved = async (name) => {
    const args = { ...tree, dryRun: false, userConfirmed: true };
    const result = await call(name, args);
    assert.equal(result.error?.code, 'APPROVAL_REQUIRED', JSON.stringify(result));
    const { approvalId } = result.error;
    await desktopRequest('decideApproval', { approvalId, allow: true });
    const finished = await call(name, { ...args, approvalId });
    assert.equal(finished.applied, true, JSON.stringify(finished));
  };
  assert.equal((await call('git_worktree_spawn', tree)).dryRun, true);
  assert.equal((await call('git_worktree_spawn', { ...tree, worktreePath: '../outside' })).error.code, 'INVALID_INPUT');
  assert.ok((await call('git_worktree_remove', tree)).error);
  await approved('git_worktree_spawn');
  const path = join(workspace, tree.worktreePath, 'tracked.md');
  const original = await readFile(path, 'utf8');
  assert.equal(original.trim(), 'original');
  await writeFile(path, 'changed');
  assert.equal((await call('git_worktree_remove', tree)).error.code, 'CONFLICT');
  assert.equal(await readFile(path, 'utf8'), 'changed');
  await writeFile(path, original);
  await approved('git_worktree_remove');
  await assert.rejects(readFile(path), { code: 'ENOENT' });
  assert.equal((await readFile(join(workspace,'tracked.md'),'utf8')).trim(), 'updated content');
  observeTools('git_worktree_spawn','git_worktree_remove');
}
