import { existsSync } from 'node:fs';
import { createHmac } from 'node:crypto';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  AgentSwarmService,
  AutomationService,
  AutomationVerifier,
  CheckpointService,
  CodexService,
  FileService,
  EngineeringPreparationService,
  GitService,
  RepositoryImportService,
  GoalContinuationService,
  WorkflowTemplateService,
  WorkflowStartService,
  CallHistoryService,
  TaskResultService,
  ResourceSnapshotService,
  GoalRequestCancellationService,
  GoalTaskCancellationService,
  GoalMutationFenceService,
  ScheduledContinuationService,
  ProcessService,
  ProjectService,
  ProjectSnapshotService,
  SearchService,
  WorkspaceInfoService,
  JsonWorkspaceIndexStore,
  WorkspaceIndexService,
  WorkspaceQueryService,
  ToolAvailabilityService,
  type FileActor,
} from '@lnwjud/application';
import { AuditService, decodeActivityTargetReference } from '@lnwjud/audit';
import {
  createPlatformCapabilitySet,
  createHostWindowsNativeAuthority,
  createHostPosixProcessRuntime,
  SharedManagedWriterAdmission,
  SqliteWorkspaceWriterLease,
  SecureRepositoryImportRuntime,
  type LocalCapabilityService,
  type PlatformWindowsCapabilityOptions,
  type ShellCapabilityBackend,
  WINDOWS_CAPABILITY_BRIDGE_SHA256,
  WINDOWS_CAPABILITY_BRIDGE_SIZE_BYTES,
} from '@lnwjud/capabilities';
import { ALLOW_AI_DELETE_SETTING_KEY, DESTRUCTIVE_AUTO_APPROVAL_SETTING_KEY, DEFAULT_CODEX_TOOLS_ENABLED, DEFAULT_MCP_CALL_TIMEOUT_MS, DEFAULT_MCP_IDLE_TIMEOUT_MS, DEFAULT_PROCESS_TIMEOUT_MS, DEFAULT_MCP_POLL_WAIT_SECONDS, DEFAULT_PONYTAIL_MODE, DEFAULT_SHELL_SYNCHRONOUS_WAIT_SECONDS, MAX_CONFIGURABLE_WAIT_SECONDS, MIN_CONFIGURABLE_WAIT_SECONDS, STDIO_ALLOWED_ROOTS_SETTING_KEY, STDIO_PERMISSION_PROFILE_SETTING_KEY, STDIO_STRICT_ROOTS_SETTING_KEY, UNRESTRICTED_SETTING_KEY, USER_SETTING_KEYS, isUnrestricted, parseAllowedRoots, parseBooleanSetting, parseCustomPermissionSettings, parseDestructiveAutoApprovalPolicy, parseIntegerSetting, parsePathList, parsePonytailMode, parseEngineeringHarnessSettings, parseEngineeringHarnessWorkspaceOverrides, parseStdioPermissionProfile, parseStringRecordSetting, type DestructiveAutoApprovalPolicy, type EngineeringHarnessSettings, type EngineeringHarnessWorkspaceOverride, type ParsedEngineeringHarnessSettings, type PonytailMode } from '@lnwjud/shared';
import {
  EXTENSIONS_SETTINGS_KEY,
  createLocalExtensionsService,
  type ExtensionsService,
} from '@lnwjud/extensions';
import { DapSessionService, OfficeDataWorkflowService, ActivityTracker, RuntimeEngineeringEvidenceVerifier, createEngineeringArtifactVerifier, createEngineeringSourceStateProvider, createEngineeringGithubJobsProvider, RuntimeGoalManagedTaskStateReader, SharedActivitySnapshotLease, composeActivitySinks, createFileActivitySink, currentSharedActivityOwner, mcpActivityLogPath, type ActivitySink, type ActivitySinkEvent, type McpApplicationServices, type WorkspaceScope } from '@lnwjud/mcp-server';
import { EngineeringBuildCaptureService, LocalEngineeringObservationProvider, CloudflareEngineeringObservationProvider, createEngineeringReceiptArtifactVerifier } from '@lnwjud/mcp-server';
import { permissionProfiles, type PermissionProfile, type PermissionProfileName } from '@lnwjud/permissions';
import {
  AesGcmCheckpointCipher,
  SqliteAgentSwarmRepository,
  SqliteAutomationRepository,
  SqliteAuditRepository,
  SqliteCheckpointRepository,
  SqliteDatabase,
  SqliteGoalRepository,
  SqliteSettingsRepository,
  SqliteWorkspaceRepository,
} from '@lnwjud/storage';
import { isMachineRootPath, SecretPolicy, WorkspacePathGuard, WorkspaceService, type Workspace } from '@lnwjud/workspace';
import { createWindowsMcpStdioOwner } from '@lnwjud/process';
import { StrictWorkspaceRepository } from './strict-workspace-repository.js';

export interface PersistedStdioSecurityPolicy {
  readonly profile: PermissionProfileName;
  readonly fullBypassAll: boolean;
  readonly strictRoots: boolean;
  readonly allowedRoots: readonly string[];
  readonly unrestricted: boolean;
  readonly customPermissionRaw: string;
}

export interface StdioMcpRuntime {
  readonly services: McpApplicationServices;
  readonly actor: FileActor;
  readonly extensions: ExtensionsService;
  readonly activityTracker: ActivityTracker;
  readonly activityReady: Promise<void>;
  readonly profileProvider: () => PermissionProfile;
  readonly persistedSecurityPolicyProvider: () => PersistedStdioSecurityPolicy;
  readonly allowAiDeleteProvider: () => boolean;
  readonly destructivePolicyProvider: () => DestructiveAutoApprovalPolicy;
  readonly activeWorkspaceScopeProvider: () => Promise<WorkspaceScope>;
  readonly codexToolsEnabled: boolean;
  readonly ponytailMode: PonytailMode;
  readonly engineeringHarnessSettingsProvider: () => ParsedEngineeringHarnessSettings;
  readonly toolAvailabilityService: ToolAvailabilityService;
  close(): Promise<void>;
}

/** Builds stdio/CLI MCP services. Defaults stay full/unrestricted unless an explicit stdio policy constrains them. */
export interface StdioMcpRuntimeOptions {
  readonly permissionProfile?: PermissionProfileName;
  readonly strictAllowedRoots?: readonly string[];
  readonly fullBypassAll?: boolean;
  /** Pure Node development only; packaged STDIO is hosted by Electron. */
  readonly checkpointEncryptionKey?: Uint8Array;
}

export function createStdioMcpRuntime(
  dataPath: string,
  workspace: Workspace,
  unrestricted: boolean = false,
  options: StdioMcpRuntimeOptions = {},
): StdioMcpRuntime {
  const checkpointKey = resolveStdioCheckpointKey(options.checkpointEncryptionKey);
  const databaseFilename = path.join(dataPath, 'lnwjud.sqlite');
  const database = new SqliteDatabase(databaseFilename, { backupDirectory: path.join(dataPath, 'backups') });
  const rawWorkspaceRepository = new SqliteWorkspaceRepository(database);
  const workspaceRepository = options.strictAllowedRoots === undefined
    ? rawWorkspaceRepository
    : new StrictWorkspaceRepository(rawWorkspaceRepository, options.strictAllowedRoots);
  const goalRepository = new SqliteGoalRepository(database);
  const automationRepository = new SqliteAutomationRepository(database);
  const workspaceIndex = new WorkspaceIndexService(workspaceRepository, new JsonWorkspaceIndexStore(path.join(dataPath, 'workspace-index')));
  const settingsRepository = new SqliteSettingsRepository(database);
  const toolAvailabilityService = new ToolAvailabilityService(settingsRepository);
  const stopToolAvailabilityWatch = toolAvailabilityService.watch(250);
  const auditRepository = new SqliteAuditRepository(database);
  const auditService = new AuditService(auditRepository);
  const checkpointRepository = new SqliteCheckpointRepository(database, new AesGcmCheckpointCipher(checkpointKey));
  const workspaceService = new WorkspaceService(workspaceRepository);
  const persistedSecurityPolicyProvider = (): PersistedStdioSecurityPolicy => {
    const persistedProfile = parseStdioPermissionProfile(settingsRepository.get(STDIO_PERMISSION_PROFILE_SETTING_KEY), 'full');
    const persistedFullBypassAll = parseBooleanSetting(settingsRepository.get(USER_SETTING_KEYS.stdioFullBypassAll), false);
    const persistedStrictRoots = parseBooleanSetting(settingsRepository.get(STDIO_STRICT_ROOTS_SETTING_KEY), false);
    return {
      profile: persistedProfile,
      fullBypassAll: persistedFullBypassAll,
      strictRoots: persistedStrictRoots,
      allowedRoots: parseAllowedRoots(settingsRepository.get(STDIO_ALLOWED_ROOTS_SETTING_KEY)),
      unrestricted: isUnrestricted({}, settingsRepository.get(UNRESTRICTED_SETTING_KEY)),
      customPermissionRaw: settingsRepository.get(USER_SETTING_KEYS.customPermissionProfile) ?? '',
    };
  };
  const profileName = options.permissionProfile ?? 'full';
  const activeProfile = profileName === 'custom' ? customPermissionProfile(settingsRepository) : permissionProfiles[profileName];
  const fullBypassAll = profileName === 'full' && options.fullBypassAll === true;
  const strictRoots = options.strictAllowedRoots !== undefined && !fullBypassAll;
  const effectiveUnrestricted = strictRoots ? false : unrestricted || fullBypassAll;
  const profileProvider = (): PermissionProfile => activeProfile;
  const destructivePolicyProvider = (): DestructiveAutoApprovalPolicy => parseDestructiveAutoApprovalPolicy(
    settingsRepository.get(DESTRUCTIVE_AUTO_APPROVAL_SETTING_KEY),
    parseBooleanSetting(settingsRepository.get(ALLOW_AI_DELETE_SETTING_KEY), false),
  );
  const allowAiDeleteProvider = (): boolean => fullBypassAll || destructivePolicyProvider().approvals.delete_file;

  const projectService = new ProjectService(workspaceRepository);
  const engineeringPreparationService = new EngineeringPreparationService(workspaceRepository, {
    globalSettingsProvider: (): EngineeringHarnessSettings => parseEngineeringHarnessSettings(settingsRepository.get(USER_SETTING_KEYS.engineeringHarnessSettings)).settings,
    workspaceOverrideProvider: (workspaceId): EngineeringHarnessWorkspaceOverride | undefined => parseEngineeringHarnessWorkspaceOverrides(settingsRepository.get(USER_SETTING_KEYS.engineeringHarnessWorkspaceOverrides))[workspaceId],
  });
  const nativeAuthority = createHostWindowsNativeAuthority(dataPath);
  const writerAdmission = new SharedManagedWriterAdmission(path.join(dataPath, 'background-tasks'), nativeAuthority, process.platform, undefined,
    async (workspaceId) => (await workspaceRepository.get(workspaceId))?.realRootPath);
  const stopTerminalReconciliation = writerAdmission.startTerminalReconciliation(() => {
    console.warn('Native writer terminal reconciliation failed; retained reservations will be retried');
  });
  const workspaceWriterLease = new SqliteWorkspaceWriterLease(path.join(dataPath, 'workspace-writer-leases.sqlite'), Date.now, writerAdmission);
  const processService = new ProcessService(workspaceRepository, {
    writerAdmission,
    ...(nativeAuthority === undefined ? {} : { nativeAuthority }),
    nativeContainmentRoot: path.join(dataPath, 'native-managed-processes'),
    projectService,
    profileProvider,
    defaultTimeoutMsProvider: (): number => parseIntegerSetting(settingsRepository.get(USER_SETTING_KEYS.processTimeoutMs), DEFAULT_PROCESS_TIMEOUT_MS, 1_000, 4 * 60 * 60_000),
    unrestricted: effectiveUnrestricted,
    authorizationBypassProvider: (): boolean => fullBypassAll,
  });
  const checkpointService = new CheckpointService(workspaceRepository, checkpointRepository, {
    profile: activeProfile,
    platform: process.platform,
  });
  const pathGuard = new WorkspacePathGuard(new SecretPolicy(), { unrestricted: effectiveUnrestricted, trustedWorkspaceAccess: !strictRoots });
  const fileService = new FileService(workspaceRepository, pathGuard, undefined, {
    writerAdmission,
    checkpointService,
    profileProvider,
    unrestricted: effectiveUnrestricted,
    trustedWorkspaceAccess: !strictRoots,
    allowDeleteWithoutConfirmation: allowAiDeleteProvider,
    protectCriticalFiles: (): boolean => !fullBypassAll && destructivePolicyProvider().protectCriticalFiles,
    recoverableDelete: (): boolean => destructivePolicyProvider().recoverableDelete,
    recoveryTrashRoot: path.join(dataPath, 'recovery-trash'),
  });
  const gitService = new GitService(workspaceRepository, undefined, undefined, { writerAdmission, nativeContainmentRoot: path.join(dataPath, 'native-managed-git'), ...(nativeAuthority === undefined ? {} : { nativeAuthority }) });
  const workspaceQuery = new WorkspaceQueryService(workspaceRepository, pathGuard);
  const extensions = createLocalExtensionsService({
    settingsJson: settingsRepository.get(EXTENSIONS_SETTINGS_KEY),
    ...(nativeAuthority === undefined ? {} : { windowsMcpStdioOwner: createWindowsMcpStdioOwner(nativeAuthority.configuration) }),
    workspaceRootProvider: async (): Promise<string> => workspace.realRootPath,
    callTimeoutMs: parseIntegerSetting(settingsRepository.get(USER_SETTING_KEYS.mcpCallTimeoutMs), DEFAULT_MCP_CALL_TIMEOUT_MS, 1_000, 60 * 60_000),
    idleTimeoutMs: parseIntegerSetting(settingsRepository.get(USER_SETTING_KEYS.mcpIdleTimeoutMs), DEFAULT_MCP_IDLE_TIMEOUT_MS, 30_000, 24 * 60 * 60_000),
  });
  const codexService = new CodexService(workspaceRepository, {
    writerAdmission,
    nativeContainmentRoot: path.join(dataPath, 'native-managed-codex'),
    ...(nativeAuthority === undefined ? {} : { nativeAuthority }),
    auditService,
    profileProvider,
  });
  const agentSwarmService = new AgentSwarmService(new SqliteAgentSwarmRepository(database), codexService);
  const capabilityRuntime = createStdioCapabilityService(dataPath, workspace.realRootPath, async () => {
    const listed = await workspaceRepository.list();
    const roots = listed
      .filter((entry) => !isMachineRootPath(entry.realRootPath) && !isMachineRootPath(entry.rootPath))
      .map((entry) => entry.realRootPath);
    if (roots.length === 0) return [workspace.realRootPath];
    return roots;
  }, effectiveUnrestricted, options.strictAllowedRoots, () => parsePathList(settingsRepository.get(USER_SETTING_KEYS.capabilityRoots)),
  () => parseIntegerSetting(settingsRepository.get(USER_SETTING_KEYS.shellSynchronousWaitSeconds), DEFAULT_SHELL_SYNCHRONOUS_WAIT_SECONDS, MIN_CONFIGURABLE_WAIT_SECONDS, MAX_CONFIGURABLE_WAIT_SECONDS), nativeAuthority);
  const taskCancellation = new GoalTaskCancellationService([
    { provider: 'process', cancelForGoal: processService.cancelForGoal.bind(processService) },
    { provider: 'codex', cancelForGoal: codexService.cancelForGoal.bind(codexService) },
    { provider: 'shell', cancelForGoal: capabilityRuntime.shell.cancelForGoal.bind(capabilityRuntime.shell) },
  ]);
  const requestCancellation = new GoalRequestCancellationService();
  const goalMutationFence = new GoalMutationFenceService(goalRepository, {
    taskStateReader: new RuntimeGoalManagedTaskStateReader({
      process: processService,
      codex: codexService,
      shell: capabilityRuntime.shell,
    }),
  });
  const actor: FileActor = { clientId: 'cli-mcp-stdio', clientName: 'lnwjud cli MCP' };
  const engineeringSourceState = createEngineeringSourceStateProvider(async (workspaceId, args) => gitService.run(actor, { workspaceId, args }));
  const engineeringArtifactVerifier = createEngineeringArtifactVerifier(async (workspaceId) => (await workspaceRepository.get(workspaceId))?.realRootPath);
  const engineeringWorkspaceRoot = async (workspaceId: string): Promise<string | undefined> => (await workspaceRepository.get(workspaceId))?.realRootPath;
  const engineeringGithubJobs = createEngineeringGithubJobsProvider(engineeringWorkspaceRoot);
  const engineeringReceipt = (workspaceId: string, observationId: string): ReturnType<EngineeringBuildCaptureService['resolveReceipt']> => engineeringCapture.resolveReceipt(workspaceId, observationId);
  const verifyEngineeringArtifact = createEngineeringReceiptArtifactVerifier(engineeringWorkspaceRoot);
  const cloudflareToken = (): string | undefined => process.env.CLOUDFLARE_API_TOKEN;
  const goalService = new GoalContinuationService(workspaceRepository, goalRepository, {
    engineeringPreparation: engineeringPreparationService,
    engineeringEvidenceVerifier: new RuntimeEngineeringEvidenceVerifier({
      process: processService,
      shell: capabilityRuntime.shell,
      sourceState: engineeringSourceState,
      artifactVerifier: engineeringArtifactVerifier,
      workspaceRoot: engineeringWorkspaceRoot,
      githubJobs: engineeringGithubJobs,
      deliveryObservations: [
        new LocalEngineeringObservationProvider(engineeringReceipt, verifyEngineeringArtifact),
        new CloudflareEngineeringObservationProvider({ receipt: engineeringReceipt, token: cloudflareToken, verifyArtifact: verifyEngineeringArtifact }),
      ],
    }),
    scheduledContinuations: goalRepository,
    workerLiveness: goalMutationFence,
    taskCancellation,
    requestCancellation,
  });
  const engineeringCapture = new EngineeringBuildCaptureService({
    goals: goalService,
    receipts: goalRepository,
    process: processService,
    workspaceRoot: engineeringWorkspaceRoot,
    signingKey: (): Buffer => createHmac('sha256', checkpointKey).update('lnwjud-engineering-build-receipts-v1').digest(),
    cloudflareToken,
  });
  const scheduledContinuationService = new ScheduledContinuationService(goalRepository, {
    workerLiveness: goalMutationFence,
    automationResumes: automationRepository,
    workspaceWriterFence: workspaceWriterLease,
  });
  const sharedActivityLease = createSharedActivityLease(process.env.TUNNEL_CLIENT_PROFILE_DIR);
  const activityReady = sharedActivityLease.then(async (lease) => lease?.initialize());
  const sharedActivitySink: ActivitySink = {
    async record(event: ActivitySinkEvent): Promise<void> {
      await (await sharedActivityLease)?.record(event);
    },
  };
  const durableActivitySink = createFileActivitySink(mcpActivityLogPath(dataPath));
  const activityTracker = new ActivityTracker({
    async record(event: ActivitySinkEvent): Promise<void> {
      // Publish starts before slower durable evidence so updater quiet-time
      // cannot overlap a newly accepted remote call. Publish completion last.
      await composeActivitySinks(event.phase === 'started'
        ? [sharedActivitySink, durableActivitySink]
        : [durableActivitySink, sharedActivitySink]).record(event);
    },
  }, undefined, {
    async record(event: ActivitySinkEvent, detail): Promise<void> {
      await auditService.recordMcpTool({
        actorId: actor.clientId,
        actorName: actor.clientName,
        ...(event.workspaceId === undefined ? {} : { workspaceId: event.workspaceId }),
        ...(event.sessionId === undefined ? {} : { sessionId: event.sessionId }),
        toolName: event.toolName,
        ...(event.goalId === undefined ? {} : { goalId: event.goalId }),
        ...(event.goalId === undefined || event.mutationReceipt === undefined ? {} : { mutationReceipt: event.mutationReceipt }),
        callId: event.callId,
        phase: event.phase,
        ...(event.targetSummary === undefined ? {} : { targetSummary: event.targetSummary }),
        targetDetail: event.targetDetail ?? decodeActivityTargetReference(undefined, event.targetSummary),
        ...(detail === undefined ? {} : { activityTargetDetail: detail }),
        resultCode: event.resultCode,
        ...(event.resultMessage === undefined ? {} : { resultMessage: event.resultMessage }),
        ...(event.traceId === undefined ? {} : { traceId: event.traceId }),
        ...(event.traceParent === undefined ? {} : { traceParent: event.traceParent }),
        ...(event.authorizationMode === undefined ? {} : { authorizationMode: event.authorizationMode }),
        durationMs: event.durationMs,
        timestamp: event.timestamp,
      });
    },
  });
  const debugSessions = new DapSessionService();
  const services: McpApplicationServices = {
    engineeringCapture,
    platform: process.platform,
    runtimeStatePath: path.join(dataPath, 'upgrade-runtime.json'),
    runtimeTiming: () => ({
      mcpPollWaitSeconds: parseIntegerSetting(settingsRepository.get(USER_SETTING_KEYS.mcpPollWaitSeconds), DEFAULT_MCP_POLL_WAIT_SECONDS, MIN_CONFIGURABLE_WAIT_SECONDS, MAX_CONFIGURABLE_WAIT_SECONDS),
    }),
    localProviders: () => ({
      ...(settingsRepository.get(USER_SETTING_KEYS.pdfProviderPath)?.trim() ? { pdfProvider: settingsRepository.get(USER_SETTING_KEYS.pdfProviderPath)!.trim() } : {}),
      lspCommands: parseStringRecordSetting(settingsRepository.get(USER_SETTING_KEYS.lspCommands)),
    }),
    capabilities: capabilityRuntime.service,
    goalShellTasks: capabilityRuntime.shell,
    debugSessions,
    extensions,
    workspaceInfo: new WorkspaceInfoService(workspaceRepository, workspaceService, effectiveUnrestricted),
    workspaceWriterLease,
    workspaceQuery,
    projectSnapshot: new ProjectSnapshotService(workspaceRepository, {
      projectService,
      gitService,
      workspaceQuery,
      processService,
    }),
    project: projectService,
    engineeringPreparation: engineeringPreparationService,
    file: fileService,
    checkpoint: checkpointService,
    goals: goalService,
    callHistory: new CallHistoryService(workspaceRepository, auditRepository),
    taskResults: new TaskResultService(goalService, auditRepository, workspaceRepository),
    resourceSnapshot: new ResourceSnapshotService(workspaceRepository, goalService),
    officeDataWorkflow: new OfficeDataWorkflowService(async (id) => (await workspaceRepository.get(id))?.realRootPath ?? null),
    workflowTemplates: new WorkflowTemplateService(workspaceRepository),
    workflowStart: new WorkflowStartService(new WorkflowTemplateService(workspaceRepository), goalService),
    goalRequestCancellation: requestCancellation,
    scheduledContinuations: scheduledContinuationService,
    goalMutationFence,
    search: new SearchService(workspaceRepository),
    workspaceIndex,
    git: gitService,
    repositoryImport: new RepositoryImportService(workspaceRepository, new SecureRepositoryImportRuntime(dataPath, nativeAuthority)),
    process: processService,
    codex: codexService,
    agentSwarm: agentSwarmService,
    automationFactory: {
      create(runtime) {
        return new AutomationService(
          automationRepository,
          goalService,
          runtime,
          new AutomationVerifier(workspaceRepository, runtime, pathGuard),
        );
      },
    },
  };

  return {
    services,
    actor,
    extensions,
    activityTracker,
    activityReady,
    profileProvider,
    persistedSecurityPolicyProvider,
    allowAiDeleteProvider,
    destructivePolicyProvider,
    activeWorkspaceScopeProvider: async (): Promise<WorkspaceScope> => ({ workspaceId: workspace.id, rootPath: workspace.realRootPath }),
    codexToolsEnabled: parseBooleanSetting(settingsRepository.get(USER_SETTING_KEYS.codexToolsEnabled), DEFAULT_CODEX_TOOLS_ENABLED),
    ponytailMode: parsePonytailMode(settingsRepository.get(USER_SETTING_KEYS.ponytailMode), DEFAULT_PONYTAIL_MODE),
    engineeringHarnessSettingsProvider: () => parseEngineeringHarnessSettings(settingsRepository.get(USER_SETTING_KEYS.engineeringHarnessSettings)),
    toolAvailabilityService,
    close: async (): Promise<void> => {
      await stopTerminalReconciliation();
      debugSessions.close();
      stopToolAvailabilityWatch();
      await (await sharedActivityLease)?.close();
      await extensions.close().catch(() => undefined);
      await workspaceIndex.close().catch(() => undefined);
      database.close();
    },
  };
}

export function resolveStdioCheckpointKey(configured: Uint8Array | undefined = undefined): Buffer {
  if (configured !== undefined) {
    if (configured.byteLength !== 32) throw new Error('Stdio checkpoint encryption key must be 32 bytes');
    return Buffer.from(configured);
  }
  const encoded = process.env.LNWJUD_CHECKPOINT_KEY_BASE64?.trim();
  if (encoded === undefined || encoded.length === 0) {
    throw new Error('Pure Node STDIO requires an explicit 32-byte LNWJUD_CHECKPOINT_KEY_BASE64; packaged STDIO must use Electron --mcp-stdio');
  }
  const key = Buffer.from(encoded, 'base64');
  if (key.byteLength !== 32 || key.toString('base64') !== encoded) throw new Error('LNWJUD_CHECKPOINT_KEY_BASE64 must decode to 32 bytes');
  return key;
}

function customPermissionProfile(settingsRepository: SqliteSettingsRepository): PermissionProfile {
  const custom = parseCustomPermissionSettings(settingsRepository.get(USER_SETTING_KEYS.customPermissionProfile));
  return {
    name: 'custom',
    defaults: { READ: custom.read, WRITE: custom.write, EXECUTE: custom.execute, DANGEROUS: custom.dangerous },
    allowedProjectExecutables: [...new Set([...permissionProfiles.custom.allowedProjectExecutables, ...custom.allowedExecutables])],
  };
}

async function createSharedActivityLease(profileDirectory: string | undefined): Promise<SharedActivitySnapshotLease | null> {
  if (profileDirectory === undefined || profileDirectory.trim().length === 0) return null;
  return new SharedActivitySnapshotLease({ profileDirectory: path.resolve(profileDirectory), owner: await currentSharedActivityOwner() });
}

interface StdioCapabilityRuntime {
  readonly service: LocalCapabilityService;
  readonly shell: ShellCapabilityBackend;
}

function createStdioCapabilityService(
  dataPath: string,
  restrictedRoot: string,
  workspaceRootsProvider: () => Promise<readonly string[]>,
  unrestricted: boolean,
  strictAllowedRoots?: readonly string[],
  configuredRootsProvider: () => readonly string[] = () => [],
  synchronousWaitSecondsProvider: () => number = () => DEFAULT_SHELL_SYNCHRONOUS_WAIT_SECONDS,
  windowsNativeAuthority?: import('@lnwjud/process').WindowsNativeAuthority,
): StdioCapabilityRuntime {
  const bridgeSizeBytes = capabilityBridgeExpectedSizeBytes();
  const ocrPath = windowsOcrHelperPath();
  const windows: PlatformWindowsCapabilityOptions | undefined = process.platform === 'win32'
    ? {
      bridgeScriptPath: capabilityBridgeScriptPath(),
      expectedBridgeSha256: capabilityBridgeExpectedSha256(),
      ...(bridgeSizeBytes === undefined ? {} : { expectedBridgeSizeBytes: bridgeSizeBytes }),
      ...(ocrPath === undefined ? {} : { ocrHelperPath: ocrPath }),
    }
    : undefined;
  const runtime = createPlatformCapabilitySet({
    platform: process.platform,
    dataPath,
    ...(windowsNativeAuthority === undefined ? {} : { windowsNativeAuthority }),
    posixProcessRuntime: createHostPosixProcessRuntime(),
    workspaceRootsProvider,
    unrestricted,
    configuredRootsProvider: () => strictAllowedRoots ?? [...readCapabilityRoots(process.env.LNWJUD_CAPABILITY_ROOTS), ...configuredRootsProvider(), restrictedRoot],
    synchronousWaitSecondsProvider,
    ...(windows === undefined ? {} : { windows }),
  });
  return { service: runtime.service, shell: runtime.shell };
}

function readCapabilityRoots(value: string | undefined): readonly string[] {
  if (value === undefined || value.trim().length === 0) return [];
  return value.split(path.delimiter).map((root) => root.trim()).filter((root) => root.length > 0).map((root) => path.resolve(root));
}

function capabilityBridgeScriptPath(): string {
  const configured = process.env.LNWJUD_CAPABILITY_BRIDGE_SCRIPT;
  if (configured !== undefined && configured.trim().length > 0) return path.resolve(configured);

  const scriptDir = resolveScriptDirectory();
  const resourcesPath = (process as NodeJS.Process & { resourcesPath?: string }).resourcesPath;
  const candidates = [
    scriptDir === undefined ? undefined : path.join(scriptDir, 'windows-capability-bridge.ps1'),
    scriptDir === undefined ? undefined : path.join(scriptDir, 'resources', 'windows-capability-bridge.ps1'),
    path.resolve(process.cwd(), 'packages', 'capabilities', 'src', 'windows-capability-bridge.ps1'),
    path.resolve(process.cwd(), '..', '..', 'packages', 'capabilities', 'src', 'windows-capability-bridge.ps1'),
    resourcesPath === undefined ? undefined : path.join(resourcesPath, 'windows-capability-bridge.ps1'),
    path.join(path.dirname(process.execPath), 'windows-capability-bridge.ps1'),
    path.join(path.dirname(process.execPath), 'resources', 'windows-capability-bridge.ps1'),
  ].filter((candidate): candidate is string => candidate !== undefined);
  return candidates.find((candidate) => existsSync(candidate)) ?? candidates[0]!;
}

function resolveScriptDirectory(): string | undefined {
  const arg1 = process.argv[1];
  if (typeof arg1 === 'string' && arg1.trim().length > 0) {
    try {
      return path.dirname(path.resolve(arg1));
    } catch {
      // ignore
    }
  }
  try {
    const metaUrl = import.meta.url;
    if (typeof metaUrl === 'string' && metaUrl.length > 0) {
      return path.dirname(fileURLToPath(metaUrl));
    }
  } catch {
    // Bundled CJS may leave import.meta.url empty.
  }
  return undefined;
}

function capabilityBridgeExpectedSha256(): string {
  const configuredScript = process.env.LNWJUD_CAPABILITY_BRIDGE_SCRIPT;
  if (configuredScript === undefined || configuredScript.trim().length === 0) return WINDOWS_CAPABILITY_BRIDGE_SHA256;
  const configuredHash = process.env.LNWJUD_CAPABILITY_BRIDGE_SHA256?.trim().toLowerCase();
  return configuredHash !== undefined && /^[0-9a-f]{64}$/.test(configuredHash) ? configuredHash : 'missing';
}

function capabilityBridgeExpectedSizeBytes(): number | undefined {
  const configuredScript = process.env.LNWJUD_CAPABILITY_BRIDGE_SCRIPT;
  if (configuredScript === undefined || configuredScript.trim().length === 0) return WINDOWS_CAPABILITY_BRIDGE_SIZE_BYTES;
  const configuredSize = Number.parseInt(process.env.LNWJUD_CAPABILITY_BRIDGE_SIZE_BYTES ?? '', 10);
  return Number.isSafeInteger(configuredSize) && configuredSize > 0 ? configuredSize : undefined;
}

function windowsOcrHelperPath(): string | undefined {
  const configured = process.env.LNWJUD_WINDOWS_OCR_HELPER;
  if (configured !== undefined && configured.trim().length > 0) return path.resolve(configured);
  const resourcesPath = (process as NodeJS.Process & { resourcesPath?: string }).resourcesPath;
  const scriptDir = resolveScriptDirectory();
  const candidates = [
    scriptDir === undefined ? undefined : path.join(scriptDir, 'native', 'windows-ocr', 'lnwjud-windows-ocr.exe'),
    resourcesPath === undefined ? undefined : path.join(resourcesPath, 'windows-ocr', 'lnwjud-windows-ocr.exe'),
    path.join(path.dirname(process.execPath), 'windows-ocr', 'lnwjud-windows-ocr.exe'),
  ].filter((candidate): candidate is string => candidate !== undefined);
  return candidates.find((candidate) => existsSync(candidate));
}
