import type { ToolRuntimeEvidence } from './tool-delivery-contract.js';

export type ToolRuntimePreparation =
  | 'workspace_context'
  | 'workspace_full_scan'
  | 'read_file_page'
  | 'vision_annotated_capture'
  | 'cache_seed'
  | 'hook_register'
  | 'session_checkpoint'
  | 'git_worktree_spawn'
  | 'ecc_memory_save';

export interface ToolRuntimeFixture {
  readonly input: Readonly<Record<string, unknown>>;
  readonly evidence: ToolRuntimeEvidence;
  readonly prepare?: ToolRuntimePreparation;
  readonly oracle?: ToolRuntimeOracle;
}

export interface ToolRuntimeOracle {
  readonly expected: Readonly<Record<string, unknown>>;
  readonly requiredKeys?: readonly string[];
  readonly alternate?: {
    readonly input: Readonly<Record<string, unknown>>;
    readonly expected: Readonly<Record<string, unknown>>;
  };
  readonly state?: 'cache_generation' | 'hook_registered' | 'hook_removed' | 'session_checkpoint';
}

const workspaceId = 'workspace-1';
const eccWorkspaceId = 'ecc-workspace';
const zeroUuid = '00000000-0000-0000-0000-000000000000';

const service = (
  input: Readonly<Record<string, unknown>>,
  serviceCall: string,
  prepare?: ToolRuntimePreparation,
): ToolRuntimeFixture => ({ input, evidence: { kind: 'service_dispatch', serviceCall }, ...(prepare === undefined ? {} : { prepare }) });

const deterministic = (
  input: Readonly<Record<string, unknown>>,
  oracle: ToolRuntimeOracle,
  prepare?: ToolRuntimePreparation,
): ToolRuntimeFixture => ({ input, evidence: { kind: 'deterministic_operation' }, oracle, ...(prepare === undefined ? {} : { prepare }) });

const unavailable = (
  input: Readonly<Record<string, unknown>>,
  unavailableStatus: 'needs_setup' | 'disabled' | 'unsupported' = 'needs_setup',
): ToolRuntimeFixture => ({ input, evidence: { kind: 'truthful_unavailable', unavailableStatus } });

/**
 * Safe parse-valid inputs and expected delivery evidence for the core tools.
 * These are non-production fixtures: they use controlled workspace IDs, dry-run
 * inputs where available, and never point at a real user path.
 */
export const CORE_TOOL_RUNTIME_FIXTURES = {
  resource_snapshot: service({ workspaceId }, 'resourceSnapshot.get'),
  call_history: service({ workspaceId }, 'callHistory.history'),
  goal_result: service({ workspaceId, goalId: 'goal-1' }, 'taskResults.get'),
  workflow_templates: service({ workspaceId }, 'workflowTemplates.list'),
  workflow_prepare: service({ workspaceId, templateId: 'project-check', inputs: {} }, 'workflowTemplates.prepare'),
  workflow_start: service({ draft: {workspaceId, templateId:'project-check',inputs:{},schemaVersion:1,templateRevision:1,digest:'a'.repeat(64),objective:'Audit project',steps:[{id:'scan',title:'Scan'}],acceptance:[{id:'check',title:'Check'}],readiness:'ready',blockers:[],preparedAt:'2026-10-08T00:00:00.000Z'}, idempotencyKey: 'runtime-fixture' }, 'workflowStart.start'),
  workspace_list: service({}, 'workspaceInfo.list'),
  workspace_path_preflight: service({ path: 'E:\\project', userConfirmed: true }, 'workspaceInfo.preflight'),
  workspace_writer_lease_acquire: service({ workspaceId, ttlSeconds: 60 }, 'workspaceWriterLease.acquire'),
  workspace_writer_lease_status: service({ workspaceId }, 'workspaceWriterLease.inspect'),
  workspace_writer_lease_renew: service({ workspaceId, writerLease: { leaseId: '00000000-0000-4000-8000-000000000001', leaseToken: 'smoke-test-only', generation: 1 }, ttlSeconds: 60 }, 'workspaceWriterLease.renew'),
  workspace_writer_lease_release: service({ workspaceId, writerLease: { leaseId: '00000000-0000-4000-8000-000000000001', leaseToken: 'smoke-test-only', generation: 1 } }, 'workspaceWriterLease.release'),
  workspace_register: service({ path: 'E:\\project' }, 'workspaceInfo.register'),
  workspace_info: service({ workspaceId }, 'workspaceInfo.info'),
  workspace_tree: service({}, 'workspaceQuery.tree'),
  project_snapshot: service({ workspaceId }, 'projectSnapshot.snapshot'),
  engineering_prepare_task: service({ workspaceId, objective: 'Fix the auth persistence bug' }, 'engineeringPreparation.prepare'),
  engineering_start_task: service({ workspaceId, goalKey: 'engineering.smoke', objective: 'Fix the auth persistence bug' }, 'goals.runGoal'),
  engineering_get_status: service({ goalId: 'goal-1' }, 'goals.getGoal'),
  engineering_build_artifact: service({ workspaceId, observationId: 'build-smoke', goalLease: { goalId: 'goal-1', leaseToken: 'lease-token', leaseGeneration: 1 }, expectedRevision: 0, expectedUserIntentRevision: 0, artifactPath: 'dist/artifact.zip', executable: 'node', args: ['build.js'] }, 'engineeringCapture.start'),
  engineering_complete_build: service({ workspaceId, observationId: 'build-smoke', goalLease: { goalId: 'goal-1', leaseToken: 'lease-token', leaseGeneration: 1 }, expectedRevision: 0, expectedUserIntentRevision: 0 }, 'engineeringCapture.complete'),
  engineering_upload_worker: service({ workspaceId, observationId: 'upload-smoke', buildObservationId: 'build-smoke', goalLease: { goalId: 'goal-1', leaseToken: 'lease-token', leaseGeneration: 1 }, expectedRevision: 0, expectedUserIntentRevision: 0 }, 'engineeringCapture.uploadWorker'),
  read_file: service({ workspaceId, path: 'README.md' }, 'file.readFile'),
  read_files: service({ workspaceId, files: [{ path: 'README.md' }] }, 'file.readFiles'),
  search_files: service({ workspaceId }, 'search.searchFiles'),
  search_text: service({ workspaceId, query: 'needle' }, 'search.searchText'),
  git_status: service({ workspaceId }, 'git.status'),
  git_diff: service({ workspaceId }, 'git.diff'),
  git_log: service({ workspaceId }, 'git.log'),
  git_clone_safe: service({ workspaceId, requestId: '00000000-0000-4000-8000-000000000001', url: 'https://github.com/octocat/Hello-World', destination: 'import-smoke', commit: 'a'.repeat(40) }, 'repositoryImport.start'),
  git_clone_status: service({ workspaceId, taskId: 'import-smoke' }, 'repositoryImport.status'),
  git_clone_cancel: service({ workspaceId, taskId: 'import-smoke' }, 'repositoryImport.cancel'),
  git: service({ workspaceId, args: ['status', '--short'] }, 'git.run'),
  write_file: service({ workspaceId, path: 'tmp-smoke.txt', content: 'smoke' }, 'file.writeFile'),
  write_file_status: service({ workspaceId, operationId: '123e4567-e89b-42d3-a456-426614174000' }, 'file.writeFileStatus'),
  apply_patch: service({ workspaceId, files: [{ path: 'tmp-smoke.txt', content: 'smoke' }] }, 'file.applyPatch'),
  edit_file: service({ workspaceId, path: 'tmp-smoke.txt', oldText: 'before', newText: 'after' }, 'file.editFile'),
  move_file: service({ workspaceId, sourcePath: 'from.txt', destinationPath: 'to.txt' }, 'file.moveFile'),
  copy_file: service({ workspaceId, sourcePath: 'from.txt', destinationPath: 'to.txt' }, 'file.copyFile'),
  delete_file: service({ workspaceId, path: 'tmp-smoke.txt', userConfirmed: true }, 'file.deleteFile'),
  list_recovery_items: service({ workspaceId }, 'file.listRecoveryItems'),
  restore_deleted_file: service({ workspaceId, recoveryId: zeroUuid, userConfirmed: true }, 'file.restoreDeletedFile'),
  list_checkpoints: service({ workspaceId }, 'checkpoint.list'),
  restore_checkpoint: service({ workspaceId, checkpointId: zeroUuid, userConfirmed: true }, 'checkpoint.restore'),
  process_start: service({ workspaceId, executable: 'node', args: ['--version'] }, 'process.start'),
  process_list: service({ workspaceId }, 'process.list'),
  process_status: service({ workspaceId, processId: 'process-1' }, 'process.status'),
  process_logs: service({ workspaceId, processId: 'process-1' }, 'process.logs'),
  process_stop: service({ workspaceId, processId: 'process-1', userConfirmed: true }, 'process.stop'),
  project_dev: service({ workspaceId, userConfirmed: true }, 'process.startProjectCommand'),
  project_test: service({ workspaceId, userConfirmed: true }, 'process.startProjectCommand'),
  project_lint: service({ workspaceId, userConfirmed: true }, 'process.startProjectCommand'),
  project_typecheck: service({ workspaceId, userConfirmed: true }, 'process.startProjectCommand'),
  project_build: service({ workspaceId, userConfirmed: true }, 'process.startProjectCommand'),
  codex_status: service({}, 'codex.status'),
  codex_run: service({ workspaceId, instruction: 'read-only smoke', userConfirmed: true }, 'codex.run'),
  codex_task_list: service({ workspaceId }, 'codex.list'),
  codex_task_status: service({ workspaceId, codexTaskId: 'codex-1' }, 'codex.taskStatus'),
  codex_task_logs: service({ workspaceId, codexTaskId: 'codex-1' }, 'codex.taskLogs'),
  codex_stop: service({ workspaceId, codexTaskId: 'codex-1', userConfirmed: true }, 'codex.stop'),
  shell: service({ workspaceId, operation: 'list' }, 'capabilities.shell'),
  dom_cdp: service({ action: 'status' }, 'capabilities.dom_cdp'),
  computer_use: service({ workspaceId, action: 'inspect' }, 'capabilities.accessibility'),
  accessibility: service({ action: 'status' }, 'capabilities.accessibility'),
  input_event: service({ operation: 'release_all', userConfirmed: true }, 'capabilities.input_event'),
  vision: service({ action: 'capture_display', dry_run: true }, 'capabilities.vision'),
  vision_annotated_capture: service({ workspaceId, capture: 'display' }, 'capabilities.vision'),
  ui_target_action: service({ workspaceId, observationId: 'observation-1', markId: 'm1', dry_run: true }, 'capabilities.accessibility', 'vision_annotated_capture'),
  window: service({ operation: 'list' }, 'capabilities.window'),
  health: service({}, 'capabilities.health'),
  system_info: service({}, 'capabilities.system_info'),
  notification: service({ title: 'Smoke', message: 'Readiness check', dry_run: true }, 'capabilities.notification'),
  file_dialog: service({ action: 'open', dry_run: true }, 'capabilities.file_dialog'),
  clipboard: service({ action: 'get_text' }, 'capabilities.clipboard'),
  web_fetch: service({ url: 'https://example.com', method: 'GET', dry_run: true }, 'capabilities.web_fetch'),
  audio: service({ action: 'stop', dry_run: true }, 'capabilities.audio'),
  screen_record: service({ action: 'status' }, 'capabilities.screen_record'),
  office: service({ app: 'outlook', action: 'list_folders' }, 'capabilities.office'),
  scheduler: service({ action: 'list' }, 'capabilities.scheduler'),
  wsl_exec: service({ workspaceId, operation: 'run', executable: 'printf', arguments: ['smoke'], dry_run: true }, 'capabilities.wsl_exec'),
  wsl_fs: service({ operation: 'status' }, 'capabilities.wsl_fs'),
  skills_list: service({}, 'extensions.listSkills'),
  skills_read: service({ skillId: 'skill-1' }, 'extensions.readSkill'),

  mcp_list: service({}, 'extensions.listMcpServers'),
  mcp_describe: service({ server: 'server-1' }, 'extensions.describeMcpServer'),
  mcp_call: service({ server: 'server-1', tool: 'noop', arguments: {}, userConfirmed: true }, 'extensions.callMcpTool'),
  workspace_context: service({ workspaceId, query: 'smoke' }, 'search.searchText'),
  workspace_context_continue: service({ continuationToken: 'context-token' }, 'file.readFile', 'workspace_context'),
  workspace_full_scan: service({ workspaceId }, 'search.searchFiles'),
  workspace_full_scan_continue: deterministic(
    { continuationToken: 'scan-token' },
    { expected: { scannedWorkspaces: 1, scannedFiles: 2, hasMore: false }, requiredKeys: ['files'] },
    'workspace_full_scan',
  ),
  workspace_snapshot: service({ workspaceId }, 'projectSnapshot.snapshot'),
  search_all: service({ workspaceId, query: 'smoke' }, 'search.searchText'),
  read_many_files: service({ workspaceId, files: [{ path: 'README.md' }] }, 'file.readFile'),
  read_file_page: service({ workspaceId, path: 'README.md' }, 'file.readFile'),
  read_file_page_continue: service({ continuationToken: 'page-token' }, 'file.readFile', 'read_file_page'),
  workspace_index: service({ workspaceId }, 'workspaceIndex.indexWorkspace'),
  workspace_index_status: service({ workspaceId }, 'workspaceIndex.status'),
  workspace_index_watch: service({ workspaceId }, 'workspaceIndex.startWatch'),
  workspace_index_stop: service({ workspaceId }, 'workspaceIndex.stopWatch'),
  session_handoff: service({ workspaceId }, 'file.readFile'),
  verify_incremental: service({ workspaceId, userConfirmed: true }, 'git.status'),
  recover_blocked_goal: service({ goalId: 'goal-1', expectedRevision: 1, reason: 'Explicit user recovery', userConfirmed: true }, 'goals.recoverBlockedGoal'),
  run_goal: service({ workspaceId, goalKey: 'smoke-goal', objective: 'Smoke durable goal contract' }, 'goals.runGoal'),
  get_goal: service({ goalId: 'goal-1' }, 'goals.getGoal'),
  get_goal_plan: service({ goalId: 'goal-1' }, 'goals.getGoal'),
  update_goal_plan: service({
    goalId: 'goal-1', leaseToken: 'lease-token', expectedRevision: 0, expectedUserIntentRevision: 0,
    steps: [{ id: 'smoke', title: 'Smoke plan', status: 'in_progress' }], summary: 'smoke plan update',
  }, 'goals.updateGoalPlan'),
  update_goal_acceptance: service({
    goalId: 'goal-1', leaseToken: 'lease-token', expectedRevision: 0, expectedUserIntentRevision: 0,
    updates: [{ criterionId: 'verified', status: 'completed', evidence: [{ kind: 'note', value: 'smoke' }] }],
  }, 'goals.updateGoalAcceptance'),
  revise_goal_intent: service({
    goalId: 'goal-1', leaseToken: 'lease-token', expectedRevision: 0, expectedUserIntentRevision: 0,
    steering: 'Use the latest smoke intent.', nextAction: 'continue smoke',
  }, 'goals.reviseGoalIntent'),
  create_context_capsule: service({
    goalId: 'goal-1', leaseToken: 'lease-token', expectedRevision: 0, expectedUserIntentRevision: 0,
    decisions: ['Native host continuation only.'], validation: [{ kind: 'note', value: 'smoke' }],
  }, 'goals.createContextCapsule'),
  get_context_capsule: service({ capsuleId: 'capsule-1' }, 'goals.getContextCapsule'),
  list_context_capsules: service({ goalId: 'goal-1', limit: 1 }, 'goals.listContextCapsules'),
  context_pressure: service({ goalId: 'goal-1' }, 'goals.getGoal'),
  record_delivery_receipt: service({
    receiptId: 'receipt-1', goalId: 'goal-1', channel: 'native-host', state: 'reserved', basedOnUserIntentRevision: 0,
  }, 'goals.recordDeliveryReceipt'),
  list_delivery_receipts: service({ goalId: 'goal-1', limit: 1 }, 'goals.listDeliveryReceipts'),
  advance_goal_iteration: service({
    goalId: 'goal-1', leaseToken: 'lease-token', expectedRevision: 0, expectedUserIntentRevision: 0,
    evidenceAdded: true, nextAction: 'continue bounded smoke iteration',
  }, 'goals.advanceGoalIteration'),
  checkpoint_goal: service({
    goalId: 'goal-1', leaseToken: 'lease-token', expectedRevision: 0, currentPhase: 'smoke', summary: 'smoke',
    stepUpdates: [], nextAction: '', blockers: [], evidence: [], activeTaskIds: [],
  }, 'goals.checkpointGoal'),
  checkpoint_goal_engineering: service({
    goalId: 'goal-1', leaseToken: 'lease-token', expectedRevision: 0, currentPhase: 'smoke', summary: 'smoke',
    stepUpdates: [], nextAction: '', blockers: [], evidence: [], activeTaskIds: [],
  }, 'goals.checkpointGoal'),
  finish_goal: service({ goalId: 'goal-1', leaseToken: 'lease-token', expectedRevision: 0, status: 'completed', summary: 'smoke', evidence: [] }, 'goals.finishGoal'),
  cancel_goal: service({ goalId: 'goal-1', expectedRevision: 0, summary: 'cancel smoke', evidence: [] }, 'goals.cancelGoal'),
  reconcile_goals: service({ workspaceId, goalIds: ['goal-1'], reason: 'abandoned', summary: 'reconcile smoke', apply: false }, 'goals.reconcileGoals'),
  list_goals: service({}, 'goals.listGoals'),
  prepare_scheduled_continuation: service({
    goalId: 'goal-1', leaseToken: 'lease-token', expectedRevision: 0, currentPhase: 'smoke', summary: 'smoke',
    stepUpdates: [], nextAction: 'continue smoke', blockers: [], evidence: [], activeTaskIds: [], successorDelayMinutes: 25, executionPreference: 'cloud',
  }, 'scheduledContinuations.prepareScheduledContinuation'),
  record_scheduled_continuation_receipt: service({ continuationId: 'continuation-1', expectedVersion: 0, outcome: 'create_failed' }, 'scheduledContinuations.recordScheduledContinuationReceipt'),
  claim_scheduled_continuation: service({ continuationId: 'continuation-1' }, 'scheduledContinuations.claimScheduledContinuation'),
  get_scheduled_continuation: service({ continuationId: 'continuation-1' }, 'scheduledContinuations.getScheduledContinuation'),
  expedite_scheduled_continuation: service({
    goalId: 'goal-1', continuationId: 'continuation-1', leaseToken: 'lease-token',
    expectedLeaseGeneration: 1, expectedGoalRevision: 1, expectedContinuationVersion: 1,
    reason: 'host_budget_warning',
  }, 'scheduledContinuations.expediteScheduledContinuation'),
  cancel_scheduled_continuation: service({ continuationId: 'continuation-1', expectedVersion: 0 }, 'scheduledContinuations.cancelScheduledContinuation'),
  tool_batch: service({ calls: [{ id: 'readiness-child', tool: 'workspace_list', arguments: {} }] }, 'workspaceInfo.list'),
} as const satisfies Readonly<Record<string, ToolRuntimeFixture>>;

/** Runtime fixtures for the exact 53 upgrade definitions delivered in phases 5-18. */
export const PHASE_5_TO_18_TOOL_RUNTIME_FIXTURES = {
  symbol_search: service({ workspaceId, query: 'smoke' }, 'workspaceIndex.status'),
  find_definition: service({ workspaceId, query: 'smoke' }, 'workspaceIndex.status'),
  find_references: service({ workspaceId, query: 'smoke' }, 'workspaceIndex.status'),
  find_implementations: service({ workspaceId, query: 'smoke' }, 'workspaceIndex.status'),
  call_hierarchy: service({ workspaceId, query: 'smoke' }, 'workspaceIndex.status'),
  import_graph: service({ workspaceId, path: 'src/smoke.ts' }, 'workspaceIndex.status'),
  dependency_graph: service({ workspaceId, path: 'src/smoke.ts' }, 'workspaceIndex.status'),
  module_graph: service({ workspaceId, path: 'src/smoke.ts' }, 'workspaceIndex.status'),
  type_search: service({ workspaceId, query: 'Smoke' }, 'workspaceIndex.status'),
  trace_symbol: service({ workspaceId, symbol: 'smoke' }, 'workspaceIndex.status'),
  context_ranking: deterministic({ query: 'smoke' }, { expected: {
    signals: { exactSymbol: 100, exactFilename: 80, recentChange: 60, sameModule: 50, dependency: 40, test: 30, text: 20, proximity: 10 },
    lowerRankedResultsRemainAvailable: true,
  } }),
  debug_context: service({ workspaceId, query: 'smoke failure' }, 'git.status'),
  review_context: service({ workspaceId, query: 'review smoke' }, 'git.status'),
  change_context: service({ workspaceId, query: 'changed smoke' }, 'git.status'),
  symbol_context: service({ workspaceId, query: 'smoke' }, 'git.status'),
  test_context: service({ workspaceId, query: 'smoke test' }, 'git.status'),
  dependency_context: service({ workspaceId, path: 'src/smoke.ts' }, 'workspaceIndex.status'),
  git_context: service({ workspaceId, query: 'smoke' }, 'git.status'),
  frontend_context: service({ workspaceId, query: 'component smoke' }, 'git.status'),
  backend_context: service({ workspaceId, query: 'service smoke' }, 'git.status'),
  route_intent: deterministic({ prompt: 'debug the smoke failure' }, {
    expected: { route: 'debug', domain: 'desktop/mcp/logging', confidence: 'high', selectedModel: 'deterministic', reasonCodes: ['keyword:debug'], authorizationUnchanged: true },
    alternate: { input: { prompt: 'test the smoke project' }, expected: { route: 'test', domain: 'project/tests', selectedModel: 'deterministic', reasonCodes: ['keyword:test'] } },
  }),
  recipe_list: deterministic({}, { expected: { recipes: [
    { name: 'bugfix', steps: ['workspace_context', 'git_context', 'test_context', 'live_logs_query'], optional: false },
    { name: 'code-review', steps: ['review_context', 'changed_symbols', 'discover_tests'], optional: false },
    { name: 'frontend-debug', steps: ['debug_ui', 'console_context', 'network_context', 'capture_ui_state'], optional: true },
    { name: 'release-check', steps: ['git_context', 'regression_report', 'benchmark_run'], optional: false },
  ] } }),
  recipe_describe: deterministic({ name: 'bugfix' }, { expected: {
    name: 'bugfix', steps: ['workspace_context', 'git_context', 'test_context', 'live_logs_query'], optional: false,
  } }),
  recipe_run: deterministic({ name: 'bugfix', workspaceId, prompt: 'debug a smoke failure', dryRun: true }, {
    expected: { tool: 'recipe_run', name: 'bugfix', status: 'planned', dryRun: true, executed: false, sideEffectsStarted: false },
    requiredKeys: ['steps'],
    alternate: { input: { name: 'code-review', workspaceId, prompt: 'review the smoke project', dryRun: true }, expected: { name: 'code-review', status: 'planned', dryRun: true, executed: false } },
  }),
  dry_run: deterministic({ prompt: 'build the smoke project' }, {
    expected: { route: 'workspace', operations: ['workspace_context', 'repo_map'], permissions: ['filesystem.read', 'git.read'], sideEffects: { writes: [], shell: [], gitMutations: [], network: [] }, sideEffectsStarted: false },
    alternate: { input: { prompt: 'test the smoke project' }, expected: { route: 'test', operations: ['workspace_context', 'discover_tests', 'test_context'] } },
  }),
  review_changes: service({ workspaceId }, 'git.status'),
  changed_symbols: service({ workspaceId, query: 'smoke' }, 'workspaceIndex.status'),
  affected_modules: service({ workspaceId }, 'git.status'),
  git_history_context: service({ workspaceId }, 'git.log'),
  git_blame_context: service({ workspaceId, path: 'src/smoke.ts' }, 'git.run'),
  discover_tests: service({ workspaceId }, 'workspaceIndex.status'),
  run_affected_tests: service({ workspaceId, dryRun: true }, 'process.previewProjectCommand'),
  test_failures: service({ workspaceId }, 'process.list'),
  coverage_context: service({ workspaceId }, 'search.searchFiles'),
  test_history: service({ workspaceId }, 'process.list'),
  cache_stats: deterministic({}, { expected: { hits: 0, misses: 0, bytesSaved: 0, generation: 0, hitRate: 0, entries: 0, invalidation: 'mtime/content-hash/filesystem-event' }, requiredKeys: ['contextEconomy'] }),
  cache_clear: deterministic({}, { expected: { cleared: true, scope: 'all', previousGeneration: 0, generation: 1 }, state: 'cache_generation' }, 'cache_seed'),
  cache_invalidate: deterministic({ path: 'src/smoke.ts' }, { expected: { cleared: true, scope: 'src/smoke.ts', previousGeneration: 0, generation: 1 }, state: 'cache_generation' }, 'cache_seed'),
  hook_list: deterministic({}, { expected: { hooks: [{ name: 'runtime-contract', event: 'beforeTool' }] }, requiredKeys: ['lifecycleEvents'], state: 'hook_registered' }, 'hook_register'),
  hook_register: deterministic({ name: 'runtime-contract', event: 'beforeTool' }, { expected: { registered: true, hook: { name: 'runtime-contract', event: 'beforeTool' } }, state: 'hook_registered' }),
  hook_remove: deterministic({ name: 'runtime-contract', userConfirmed: true }, { expected: { removed: true, name: 'runtime-contract' }, state: 'hook_removed' }, 'hook_register'),
  skill_match: service({ query: 'smoke', source: 'workspace' }, 'extensions.listSkills'),
  skill_load: service({ skillId: 'skill-1' }, 'extensions.readSkill'),
  plugin_install: unavailable({ name: 'safe-plugin' }, 'needs_setup'),
  plugin_list: deterministic({}, { expected: {
    tool: 'plugin_list', status: 'ready', available: true, ready: true, executed: true,
    plugins: [], persistence: 'memory_only',
  } }),
  plugin_enable: unavailable({ name: 'safe-plugin' }, 'needs_setup'),
  plugin_disable: unavailable({ name: 'safe-plugin' }, 'needs_setup'),
  plugin_remove: unavailable({ name: 'safe-plugin', userConfirmed: true }, 'needs_setup'),
  session_context: deterministic({}, { expected: { checkpoints: [{ summary: 'prepared checkpoint' }] }, requiredKeys: ['session'], state: 'session_checkpoint' }, 'session_checkpoint'),
  session_checkpoint: deterministic({ summary: 'runtime contract checkpoint' }, { expected: { summary: 'runtime contract checkpoint' }, requiredKeys: ['id', 'createdAt', 'inputDigest'], state: 'session_checkpoint' }),
  session_resume: deterministic({}, { expected: { checkpoints: [{ summary: 'prepared checkpoint' }] }, requiredKeys: ['session'], state: 'session_checkpoint' }, 'session_checkpoint'),
  session_history: deterministic({}, { expected: { checkpoints: [{ summary: 'prepared checkpoint' }] }, state: 'session_checkpoint' }, 'session_checkpoint'),
  response_mode: deterministic({ mode: 'compact' }, {
    expected: { mode: 'compact', omittedDetailsRemainFetchable: true, continuationSupported: true },
    alternate: { input: { mode: 'verbose' }, expected: { mode: 'verbose', omittedDetailsRemainFetchable: true, continuationSupported: true } },
  }),
} as const satisfies Readonly<Record<string, ToolRuntimeFixture>>;

const windowsRuntime = (
  name: string,
  input: Readonly<Record<string, unknown>>,
  serviceCall?: string,
): ToolRuntimeFixture => process.platform === 'win32'
  ? serviceCall === undefined
    ? deterministic(input, { expected: { tool: name, status: 'ready', available: true, ready: true, executed: true } })
    : service(input, serviceCall)
  : unavailable(input, 'unsupported');

const nativeRuntime = (
  name: string,
  input: Readonly<Record<string, unknown>>,
  portableEvidence: Readonly<Record<string, unknown>>,
  windowsServiceCall?: string,
): ToolRuntimeFixture => process.platform === 'win32'
  ? windowsRuntime(name, input, windowsServiceCall)
  : deterministic(input, { expected: { tool: name, status: 'ready', available: true, ready: true, executed: true, ...portableEvidence } });

/** Runtime fixtures for the exact 46 upgrade definitions delivered in phases 19-33. */
export const PHASE_19_TO_33_TOOL_RUNTIME_FIXTURES = {
  inspect_web_app: service({ tab_id: 'tab-1' }, 'capabilities.dom_cdp'),
  debug_ui: service({ tab_id: 'tab-1' }, 'capabilities.dom_cdp'),
  capture_ui_state: service({ tab_id: 'tab-1' }, 'capabilities.dom_cdp'),
  form_context: service({ tab_id: 'tab-1' }, 'capabilities.dom_cdp'),
  network_context: unavailable({}, 'needs_setup'),
  console_context: unavailable({}, 'needs_setup'),
  browser_debug_context: service({ tab_id: 'tab-1' }, 'capabilities.dom_cdp'),
  windows_environment: windowsRuntime('windows_environment', {}, 'capabilities.system_info'),
  service_context: nativeRuntime('service_context', { service: 'EventLog' }, { services: 'fixture service\n' }),
  process_context: nativeRuntime('process_context', {}, { processes: '42 1 fixture 0.0 0.0\n' }, 'capabilities.system_info'),
  port_context: nativeRuntime('port_context', {}, { listening: ['fixture listener'] }),
  registry_context: windowsRuntime('registry_context', { key: 'HKLM\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment' }),
  event_log_context: nativeRuntime('event_log_context', { log_name: 'Application', max_events: 1 }, { eventLog: { count: 1, events: [{ message: 'fixture event' }] } }),
  installed_runtime_context: deterministic({}, {
    expected: { tool: 'installed_runtime_context', available: true, executed: true },
    requiredKeys: ['status', 'ready', 'runtimes'],
  }),
  path_context: nativeRuntime('path_context', {}, {}),
  startup_context: nativeRuntime('startup_context', {}, { startup: 'fixture startup\n' }),
  mcp_discover: service({}, 'extensions.listMcpServers'),
  mcp_health: service({}, 'extensions.listMcpServers'),
  mcp_resources: service({ server: 'server-1' }, 'extensions.listMcpResources'),
  task_create: service({ workspaceId, executable: 'node.exe', arguments: ['--version'] }, 'capabilities.shell'),
  task_status: service({ workspaceId, taskId: 'task-1' }, 'capabilities.shell'),
  task_cancel: service({ workspaceId, taskId: 'task-1', userConfirmed: true }, 'capabilities.shell'),
  task_result: service({ workspaceId, taskId: 'task-1' }, 'capabilities.shell'),
  task_list: service({ workspaceId }, 'capabilities.shell'),
  delegate: service({ workspaceId, instruction: 'smoke delegate' }, 'agentSwarm.start'),
  delegate_status: service({ workspaceId, delegateId: 'delegate-1' }, 'agentSwarm.status'),
  delegate_cancel: service({ workspaceId, delegateId: 'delegate-1' }, 'agentSwarm.cancel'),
  delegate_result: service({ workspaceId, delegateId: 'delegate-1' }, 'agentSwarm.result'),
  parallel_delegate: service({ workspaceId, tasks: [{ id: 'inspect', instruction: 'inspect smoke' }] }, 'agentSwarm.start'),
  permission_check: deterministic({ action: 'filesystem.read' }, { expected: { decision: 'unknown', advisory: true, sideEffectsStarted: false } }),
  permission_profile: deterministic({}, { expected: { profile: 'full', authorizationMode: 'standard', defaults: { READ: 'ALLOW', WRITE: 'ALLOW', EXECUTE: 'ALLOW', DANGEROUS: 'ALLOW' }, goalLeaseFenceRemains: true, operatingSystemAndRemotePolicyRemain: true } }),
  live_logs_query: unavailable({}, 'needs_setup'),
  live_logs_status: unavailable({}, 'needs_setup'),
  telemetry_dashboard: deterministic({}, { expected: { status: 'ready', available: true, ready: true, executed: true }, requiredKeys: ['mcpCalls', 'averageLatencyMs', 'contextEconomy'] }),
  execution_plan: deterministic({ prompt: 'test smoke' }, { expected: { route: 'test', operations: ['workspace_context', 'discover_tests', 'test_context'], reason: 'deterministic rule plan; telemetry can refine cost estimates' } }),
  repo_map: service({ workspaceId }, 'workspaceIndex.status'),
  context_expand: service({ workspaceId, path: 'src/smoke.ts' }, 'workspaceIndex.status'),
  recovery_status: service({}, 'extensions.listMcpServers'),
  tool_schema_list: deterministic({}, { expected: {}, requiredKeys: ['schemas'] }),
  tool_schema_register: deterministic({ id: 'smoke-schema', version: '1.0.0', schema: { type: 'object', properties: {} } }, { expected: { status: 'ready', available: true, ready: true, executed: true, registered: true }, requiredKeys: ['schema'] }),
  capabilities: deterministic({}, { expected: { primitiveToolsRemainAvailable: true }, requiredKeys: ['categories', 'totalUpgradeTools'] }),
  tool_search: deterministic({ query: 'workspace search' }, { expected: { selectedModel: 'deterministic', primitiveToolsRemainAvailable: true, authorizationUnchanged: true }, requiredKeys: ['matches', 'rankedCandidates'] }),
  tool_dynamic_filter: deterministic({ query: 'workspace search', limit: 10 }, { expected: { selectedModel: 'deterministic', primitiveToolsRemainAvailable: true, authorizationUnchanged: true }, requiredKeys: ['rankedCandidates'] }),
  tool_describe: deterministic({ name: 'tool_search' }, { expected: { found: true, name: 'tool_search', authorizationUnchanged: true } }),
  tool_categories: deterministic({}, { expected: {}, requiredKeys: ['categories'] }),
  tool_aliases: deterministic({}, { expected: { primitiveToolsRemainAvailable: true }, requiredKeys: ['aliases'] }),
} as const satisfies Readonly<Record<string, ToolRuntimeFixture>>;

/** Runtime fixtures for the exact 39 upgrade definitions delivered in phases 34-46. */
export const PHASE_34_TO_46_TOOL_RUNTIME_FIXTURES = {
  context_economy_stats: deterministic({}, { expected: { policy: { automaticDiscovery: 'filtered-and-progressive', explicitAccess: 'full-and-unrestricted-by-economy', ledger: 'bounded-in-memory' } } }),
  tool_function_find: deterministic({ prompt: 'replace exact text in a TypeScript source file without a shell script', limit: 10 }, { expected: { selectedModel: 'deterministic', primitiveToolsRemainAvailable: true, authorizationUnchanged: true }, requiredKeys: ['rankedCandidates'] }),
  mcp_hub: service({}, 'extensions.listMcpServers'),
  dev_context: service({ workspaceId, query: 'smoke development context' }, 'git.status'),
  recipe_catalog: deterministic({}, { expected: {}, requiredKeys: ['recipes'] }),
  capture_screenshot: service({ tab_id: 'tab-1' }, 'capabilities.dom_cdp'),
  compare_screenshot: deterministic({ baseline_base64: 'c2FtZQ==', actual_base64: 'c2FtZQ==' }, { expected: { executed: true, equal: true }, requiredKeys: ['baseline', 'actual'] }),
  dom_snapshot: service({ tab_id: 'tab-1' }, 'capabilities.dom_cdp'),
  layout_metadata: service({ tab_id: 'tab-1' }, 'capabilities.dom_cdp'),
  visual_context: service({ tab_id: 'tab-1' }, 'capabilities.dom_cdp'),
  inspect_workbook: service({ workspaceId, file_path: 'package.json' }, 'capabilities.office'),
  compare_workbook_layout: service({ workspaceId, baseline_path: 'package.json', actual_path: 'package.json' }, 'capabilities.office'),
  render_excel_preview: service({ workspaceId, file_path: 'package.json' }, 'capabilities.office'),
  inspect_pdf: unavailable({ workspaceId, file_path: 'package.json' }, 'needs_setup'),
  compare_pdf_pages: unavailable({ workspaceId, baseline_path: 'package.json', actual_path: 'package.json' }, 'needs_setup'),
  project_profile_get: service({ workspaceId }, 'file.readFile'),
  project_profile_set: deterministic({ workspaceId, profile: { language: 'typescript' } }, { expected: { status: 'ready', available: true, ready: true, executed: false, dryRun: true }, requiredKeys: ['profile'] }),
  handoff_context: service({ workspaceId, query: 'handoff smoke' }, 'git.status'),
  benchmark_run: service({ workspaceId }, 'file.readFile'),
  regression_report: deterministic({ workspaceId }, { expected: { status: 'ready', available: true, ready: true, executed: true }, requiredKeys: ['runs', 'regressions'] }),
  sandbox_exec: unavailable({}, process.platform === 'win32' ? 'needs_setup' : 'unsupported'),
  event_watch: deterministic({ log_name: 'Application', max_events: 1 }, { expected: { status: 'ready', available: true, ...(process.platform === 'win32' ? {} : { count: 1, events: [{ message: 'fixture event' }] }) }, requiredKeys: ['available'] }),
  crash_trace: deterministic({ hours: 1, max_events: 1 }, { expected: { status: 'ready', available: true, ...(process.platform === 'win32' ? {} : { count: 1, events: [{ message: 'fixture event' }] }) }, requiredKeys: ['available'] }),
  lsp_diagnostics: unavailable({ workspaceId, files: ['src/upgrade-runtime.ts'] }, 'needs_setup'),
  lsp_rename: unavailable({ workspaceId, file: 'src/upgrade-runtime.ts', newName: 'smokeRenamed' }, 'needs_setup'),
  debug_attach: unavailable({ workspaceId, endpoint: 'tcp://127.0.0.1:1234', dryRun: true }, 'needs_setup'),
  debug_step: unavailable({ workspaceId, session_id: '00000000-0000-4000-8000-000000000001', action: 'status' }, 'needs_setup'),
  git_worktree_spawn: deterministic({ workspaceId, worktreePath: '.worktrees/runtime-contract', ref: 'HEAD' }, { expected: { dryRun: true, sideEffectsStarted: false, mutationPolicy: 'explicit-confirmation-and-dry-run' } }),
  git_worktree_remove: deterministic({ workspaceId, worktreePath: '.worktrees/runtime-contract' }, { expected: { dryRun: true, mutationPolicy: 'explicit-confirmation-and-dry-run' } }, 'git_worktree_spawn'),
  db_inspect: unavailable({}, 'needs_setup'),
  db_query: unavailable({}, 'needs_setup'),
  office_status: service({}, 'capabilities.office'),
  office_word: process.platform === 'win32' ? service({ action: 'read_text', file_path: 'package.json' }, 'capabilities.office') : unavailable({ action: 'read_text', file_path: 'package.json' }, 'unsupported'),
  office_excel: process.platform === 'win32' ? service({ action: 'list_sheets', file_path: 'package.json' }, 'capabilities.office') : unavailable({ action: 'list_sheets', file_path: 'package.json' }, 'unsupported'),
  office_powerpoint: process.platform === 'win32' ? service({ action: 'list_slides', file_path: 'package.json' }, 'capabilities.office') : unavailable({ action: 'list_slides', file_path: 'package.json' }, 'unsupported'),
  office_calendar: process.platform === 'win32' ? service({ action: 'list_calendars' }, 'capabilities.office') : unavailable({ action: 'list_calendars' }, 'unsupported'),
  office_contacts: process.platform === 'win32' ? service({ action: 'list_contacts' }, 'capabilities.office') : unavailable({ action: 'list_contacts' }, 'unsupported'),
  office_tasks: process.platform === 'win32' ? service({ action: 'list_tasks' }, 'capabilities.office') : unavailable({ action: 'list_tasks' }, 'unsupported'),
  office_onenote: unavailable({ action: 'list_notebooks' }, 'needs_setup'),
  office_onedrive: unavailable({ action: 'list' }, 'needs_setup'),
  office_sharepoint: unavailable({ action: 'list_sites' }, 'needs_setup'),
  office_teams: unavailable({ action: 'list_teams' }, 'needs_setup'),
  office_access: process.platform === 'win32' ? service({ action: 'status' }, 'capabilities.office') : unavailable({ action: 'status' }, 'unsupported'),
  office_visio: process.platform === 'win32' ? service({ action: 'status' }, 'capabilities.office') : unavailable({ action: 'status' }, 'unsupported'),
  office_project: process.platform === 'win32' ? service({ action: 'status' }, 'capabilities.office') : unavailable({ action: 'status' }, 'unsupported'),
  office_publisher: process.platform === 'win32' ? service({ action: 'status' }, 'capabilities.office') : unavailable({ action: 'status' }, 'unsupported'),
  office_convert: deterministic({ source_path: 'smoke.unsupported', target_path: 'smoke.unknown' }, { expected: { tool: 'office_convert', status: 'unsupported', available: false, ready: false, executed: false } }),
  office_batch: deterministic({ operations: [{ tool: 'office_onenote', input: { action: 'list_notebooks' } }] }, { expected: { tool: 'office_batch', status: 'ready', available: true, ready: true, executed: false, dryRun: true, operationCount: 1 }, requiredKeys: ['results'] }),
  office_ppt: service({ action: 'read', file_path: 'package.json' }, 'capabilities.office'),
  office_outlook: process.platform === 'win32' ? service({ action: 'list_folders' }, 'capabilities.office') : unavailable({ action: 'list_folders' }, 'unsupported'),
  pdf_extract_tables: unavailable({ workspaceId, file_path: 'package.json' }, 'needs_setup'),
  docx_merge: service({ workspaceId, file_path: 'package.json', merge_paths: ['tsconfig.json'], target_path: 'runtime-contract-output.docx' }, 'workspaceInfo.info'),
  self_heal_plan: service({}, 'capabilities.shell'),
  self_heal_apply: service({}, 'capabilities.shell'),
  skills_import: service({ workspaceId, source_path: '.agents/skills/lnwjud-scheduled-continuation/SKILL.md' }, 'file.readFile'),
  agent_swarm_run: service({ operation: 'list', workspaceId }, 'agentSwarm.list'),
} as const satisfies Readonly<Record<string, ToolRuntimeFixture>>;

export const ECC_TOOL_RUNTIME_FIXTURES = {
  ecc_status: deterministic({}, { expected: { tool: 'ecc_status', status: 'needs_setup', available: false, ready: false, executed: true }, requiredKeys: ['provider', 'configuration', 'authority'] }),
  ecc_catalog: deterministic({}, { expected: { tool: 'ecc_catalog', status: 'ready', available: true, ready: true, executed: true, provider: 'ecc', total: 0, returned: 0, truncated: false }, requiredKeys: ['artifacts'] }),
  ecc_load: unavailable({ id: 'ecc:missing' }, 'needs_setup'),
  ecc_configure: unavailable({ enabled: true, mode: 'selective' }, 'needs_setup'),
  ecc_security_scan: unavailable({ workspaceId }, 'needs_setup'),
  ecc_memory_save: service({ workspaceId: eccWorkspaceId, title: 'Runtime contract memory', body: 'runtime contract memory body', kind: 'note', sourceHarness: 'lnwjud-test' }, 'workspaceInfo.info'),
  ecc_memory_search: service({ workspaceId: eccWorkspaceId, query: 'runtime contract' }, 'workspaceInfo.info'),
  ecc_memory_read: service({ workspaceId: eccWorkspaceId, id: 'prepared-memory-id' }, 'workspaceInfo.info', 'ecc_memory_save'),
  ecc_memory_doctor: service({ workspaceId: eccWorkspaceId }, 'workspaceInfo.info'),
} as const satisfies Readonly<Record<string, ToolRuntimeFixture>>;

const automationPlan = {
  milestones: [{
    id: 'smoke', title: 'Smoke automation', goalStepId: 'smoke', dependsOn: [], provider: 'shell', role: 'blocking_job', cancelWithGoal: true,
    dispatch: { executable: 'node', arguments: ['--version'], cwd: 'E:\\project', timeoutSeconds: 60, maxOutputBytes: 65_536, includeStdout: false, includeStderr: true },
    verification: [{ id: 'exit', kind: 'command_exit', expectedExitCode: 0 }],
  }],
} as const;

export const NATIVE_AUTOMATION_TOOL_RUNTIME_FIXTURES = {
  automation_create: service({ workspaceId, goalId: 'goal-1', leaseToken: 'lease-token', plan: automationPlan }, 'automation.createRun'),
  automation_status: service({ workspaceId, runId: 'automation-run-1' }, 'automation.status'),
  automation_events: service({ workspaceId, runId: 'automation-run-1' }, 'automation.events'),
  automation_run: service({ workspaceId, goalId: 'goal-1', runId: 'automation-run-1', leaseToken: 'lease-token', expectedRevision: 0 }, 'automation.advance'),
  automation_control: service({ workspaceId, goalId: 'goal-1', runId: 'automation-run-1', leaseToken: 'lease-token', expectedRevision: 0, action: 'pause' }, 'automation.pause'),
  automation_finalize: service({ workspaceId, goalId: 'goal-1', runId: 'automation-run-1', leaseToken: 'lease-token', expectedRevision: 0 }, 'automation.finalize'),
} as const satisfies Readonly<Record<string, ToolRuntimeFixture>>;

export const TOOL_RUNTIME_FIXTURES: Readonly<Record<string, ToolRuntimeFixture>> = Object.freeze({
  ...CORE_TOOL_RUNTIME_FIXTURES,
  // Only the explicitly enabled legacy reference registry exposes this tool.
  ponytail_session: service({ workspaceId, suppressed: true }, 'file.readFile'),
  ...PHASE_5_TO_18_TOOL_RUNTIME_FIXTURES,
  ...PHASE_19_TO_33_TOOL_RUNTIME_FIXTURES,
  ...PHASE_34_TO_46_TOOL_RUNTIME_FIXTURES,
  ...ECC_TOOL_RUNTIME_FIXTURES,
  ...NATIVE_AUTOMATION_TOOL_RUNTIME_FIXTURES,
});

export const CORE_TOOL_SMOKE_INPUTS: Readonly<Record<string, Readonly<Record<string, unknown>>>> = Object.freeze(
  Object.fromEntries(Object.entries(CORE_TOOL_RUNTIME_FIXTURES).map(([name, fixture]) => [name, fixture.input])),
);
