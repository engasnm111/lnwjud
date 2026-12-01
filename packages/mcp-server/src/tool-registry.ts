import path from 'node:path';
import {
  appError,
  err,
  ok,
  type CommandSpec,
  type GoalLeaseProof,
  type InvocationAuthorization,
  type InvocationAuthorizationMode,
  type InvocationAuthorizationSource,
  type Result,
} from '@lnwjud/domain';
import { z } from 'zod';
import {
  sanitizeException,
  type AutomationDispatchContext,
  type AutomationDispatchRequest,
  type DiagnosticLogger,
  type FileActor,
} from '@lnwjud/application';
import { CAPABILITY_ACTIVE_WORKSPACE_ROOT_METADATA_KEY } from '@lnwjud/capabilities';
import { DefaultPermissionEngine, permissionProfiles, type PermissionProfile } from '@lnwjud/permissions';
import {
  DEFAULT_DESTRUCTIVE_AUTO_APPROVAL_POLICY,
  DEFAULT_PONYTAIL_MODE,
  DEFAULT_TOOL_AVAILABILITY_SNAPSHOT,
  isProvablyReadOnlyGitInvocation,
  parsePonytailMode,
  parsePonytailModeOverride,
  prohibitedAgentCommandReason,
  prohibitedAgentGitInvocationReason,
  resolveEffectiveToolAvailability,
  resolvePonytailPolicy,
  workspacePonytailMode,
  type DestructiveAutoApprovalPolicy,
  type PonytailMode,
  type ResolvedPonytailPolicy,
  type ToolAvailabilitySnapshot,
} from '@lnwjud/shared';
import { ActivityTracker, describeStructuredResultDetail, summarizeStructuredResultTarget, summarizeToolTarget, type ActivitySink, type TraceContext } from './activity-tracker.js';
import { ContextEngine, type ContextContinuation, type ScanContinuation } from './context-engine.js';
import { ContextEconomyRuntime } from './context-economy.js';
import { hasExplicitUserConfirmation } from './destructive-policy.js';
import { isScopedAutoApprovalAllowed, type WorkspaceScope } from './destructive-scope.js';
import { FilePageEngine, type FilePageContinuation } from './file-page-engine.js';
import { ContinuationStore } from './continuation-store.js';
import { IncrementalVerifier } from './incremental-verifier.js';
import {
  BUNDLED_PONYTAIL_REVIEW_SKILL_ID,
  BUNDLED_PONYTAIL_SKILL_ID,
  PonytailActivationLedger,
  isCodingMutation,
  type PonytailActivationContext,
} from './ponytail-runtime.js';
import { inspectMutationOperation, permissionLevelForMutationDecision, requiresMutationConfirmation, type MutationPolicyDecision } from './mutation-policy.js';
import { mapError, mapResult, type McpToolResponse } from './result-mapper.js';
import { AutomationRuntimeAdapter } from './automation-runtime-adapter.js';
import { agentSwarmTools } from './tools/agent-swarm-tools.js';
import { automationTools, AUTOMATION_TOOL_NAMES } from './tools/automation-tools.js';
import { batchTools } from './tools/batch-tools.js';
import { contextTools } from './tools/context-tools.js';
import { filePageTools } from './tools/file-page-tools.js';
import { workspaceIndexTools } from './tools/workspace-index-tools.js';
import { upgradeTools } from './tools/upgrade-tools.js';
import { ToolSchemaRegistry } from './tool-schema-registry.js';
import { isAdvertisedDeliveryState } from './tool-delivery-contract.js';
import { upgradeCatalogEntry } from './upgrade-catalog.js';
import { OFFICE_SEMANTIC_TOOL_NAMES } from './office-tool-contracts.js';
import type { SetOfMarksObservationStore } from './set-of-marks-service.js';
import { codexTools, CODEX_TOOL_NAMES } from './tools/codex-tools.js';
import { capabilityTools } from './tools/capability-tools.js';
import { fileTools } from './tools/file-tools.js';
import { engineeringTools } from './tools/engineering-tools.js';
import { gitTools } from './tools/git-tools.js';
import { goalTools, GOAL_TOOL_NAMES } from './tools/goal-tools.js';
import { observedMutationReceipt } from './task-mutation-receipt.js';
import { workflowTools } from './tools/workflow-tools.js';
import { mcpBridgeTools } from './tools/mcp-bridge-tools.js';
import { processTools } from './tools/process-tools.js';
import { sessionTools } from './tools/session-tools.js';
import { searchTools } from './tools/search-tools.js';
import { scheduledContinuationTools, SCHEDULED_CONTINUATION_TOOL_NAMES } from './tools/scheduled-continuation-tools.js';
import { skillTools } from './tools/skill-tools.js';
import { workspaceTools } from './tools/workspace-tools.js';
import type { McpApplicationServices, McpInternalInvocationContext, McpToolContext, McpToolDefinition } from './tools/tool-types.js';
import { workspaceWriterLeaseProofSchema } from './tools/schemas.js';
import type { WorkspaceWriterLeaseProof } from '@lnwjud/capabilities';
import {
  engineeringTaskBindingSchema,
  goalLeaseProofSchema,
  type CheckedInvocationEnvelope,
  type EngineeringTaskBinding,
  type RegistryPermissionPreview,
  type RegistryPermissionProfile,
} from './registry-runtime-port.js';

export type { McpApplicationServices } from './tools/tool-types.js';
export type { ActiveProjectScope, WorkspaceScope } from './destructive-scope.js';
export type AuthorizationMode = InvocationAuthorizationMode;

export interface McpContinuationState {
  readonly filePage: ContinuationStore<FilePageContinuation>;
  readonly workspaceContext: ContinuationStore<ContextContinuation>;
  readonly workspaceFullScan: ContinuationStore<ScanContinuation>;
}

export function createMcpContinuationState(): McpContinuationState {
  return {
    filePage: new ContinuationStore<FilePageContinuation>(),
    workspaceContext: new ContinuationStore<ContextContinuation>(),
    workspaceFullScan: new ContinuationStore<ScanContinuation>(),
  };
}

const CODEX_DELEGATION_EXTRA_TOOL_NAMES = [
  'agent_swarm_run',
  'delegate',
  'delegate_status',
  'delegate_cancel',
  'delegate_result',
  'parallel_delegate',
] as const;

export const CODEX_DELEGATION_TOOL_NAMES = Object.freeze([
  ...CODEX_TOOL_NAMES,
  ...CODEX_DELEGATION_EXTRA_TOOL_NAMES,
] as const);

const CODEX_DELEGATION_TOOL_NAME_SET: ReadonlySet<string> = new Set(CODEX_DELEGATION_TOOL_NAMES);

export function isCodexDelegationTool(name: string): boolean {
  return name.startsWith('codex_') || CODEX_DELEGATION_TOOL_NAME_SET.has(name);
}

export interface ToolRegistryOptions {
  readonly diagnostic?: DiagnosticLogger;
  readonly activity?: ActivitySink;
  readonly activityTracker?: ActivityTracker;
  readonly sessionId?: string;
  readonly profileProvider?: () => PermissionProfile;
  /** Explicit transport-scoped authorization override. Effective only while the active profile is Full. */
  readonly authorizationModeProvider?: () => AuthorizationMode;
  /** Optional transport/runtime guard checked before every tool dispatch. Return a message to fail closed. */
  readonly invocationGuardProvider?: () => string | null | undefined;
  /** Legacy compatibility. New callers should supply destructivePolicyProvider. */
  readonly allowAiDeleteProvider?: () => boolean;
  /** Fine-grained local destructive auto-approval policy. */
  readonly destructivePolicyProvider?: () => DestructiveAutoApprovalPolicy;
  /** @deprecated Request-selected workspace lookup is not an authorization boundary. */
  readonly workspaceScopeResolver?: (workspaceId: string) => WorkspaceScope | null | Promise<WorkspaceScope | null>;
  /** Host-owned active workspace used as the mutation authorization boundary. */
  readonly activeWorkspaceScopeProvider?: () => WorkspaceScope | null | Promise<WorkspaceScope | null>;
  /** Host-owned active project set; first entry is the primary/default project. */
  readonly activeWorkspaceScopesProvider?: () => readonly WorkspaceScope[] | Promise<readonly WorkspaceScope[]>;
  /** @deprecated Compatibility alias for activeWorkspaceScopeProvider. */
  readonly activeProjectProvider?: () => WorkspaceScope | null;
  /** Host-owned exact-action approval boundary, such as a native desktop confirmation dialog. */
  readonly hostMutationApprovalProvider?: (request: HostMutationApprovalRequest) => boolean | Promise<boolean>;
  /** Exposes quota-consuming Codex delegation tools. Disabled unless explicitly enabled. */
  readonly codexToolsEnabled?: boolean;
  /** Reads the host's current Codex opt-in so existing MCP sessions can follow settings changes. */
  readonly codexToolsEnabledProvider?: () => boolean;
  /** Current persisted global Ponytail coding policy. Missing or invalid values fail safely to OFF. */
  readonly ponytailModeProvider?: () => PonytailMode;
  /** Shared by transport-scoped server factories so exact skill activation survives per-request registry recreation. */
  readonly ponytailActivationLedger?: PonytailActivationLedger;
  /** Current persisted per-tool user availability snapshot. Read dynamically so one registry instance observes live changes. */
  readonly toolAvailabilitySnapshotProvider?: () => ToolAvailabilitySnapshot;
  readonly incrementalVerifier?: IncrementalVerifier;
  readonly setOfMarksStore?: SetOfMarksObservationStore;
  /** Shared by transport-scoped server factories so continuation tokens survive per-request server recreation. */
  readonly continuationState?: McpContinuationState;
  /** Shared by transport-scoped server factories so context-economy ledger state survives per-request server recreation. */
  readonly contextEconomy?: ContextEconomyRuntime;
  readonly maxToolDurationMs?: number;
}

export interface HostMutationApprovalRequest {
  readonly toolName: string;
  readonly mutationKind: MutationPolicyDecision['kind'];
  readonly reason: string;
  readonly summary: string;
  readonly workspaceId?: string;
  readonly workspaceRoot?: string;
}

const DEFAULT_MCP_TOOL_RESPONSE_BUDGET_MS: number | null = null;
const MAX_APPROVAL_SUMMARY_LENGTH = 8_192;
const MAX_REMEMBERED_SHELL_TASKS = 512;
const MAX_REMEMBERED_ACTIVITY_HANDLES = 512;
const AUTOMATION_MUTATION_TOOL_NAMES: ReadonlySet<string> = new Set([
  'automation_create', 'automation_run', 'automation_control', 'automation_finalize',
]);
const TOOL_AVAILABILITY_NAME_ALIASES: Readonly<Record<string, string>> = Object.freeze({
  checkpoint_goal_engineering: 'checkpoint_goal',
});

interface BudgetedToolExecution {
  readonly response: McpToolResponse;
  readonly deferredSettlement?: Promise<void>;
}

type ProjectCommandKind = 'dev' | 'test' | 'lint' | 'typecheck' | 'build';

type ApprovalPreparation =
  | { readonly ok: true; readonly value: unknown }
  | { readonly ok: false; readonly response: McpToolResponse; readonly code: string; readonly message: string };

interface ResolvedPonytailInvocation {
  readonly context: PonytailActivationContext;
  readonly policy: ResolvedPonytailPolicy;
}

interface InvocationPolicyAssessment {
  readonly activeRoutedInput: unknown;
  readonly mutationDecision: MutationPolicyDecision;
  readonly mutationWorkspaceId: string | undefined;
  readonly activeWorkspaceScope: WorkspaceScope | null;
  readonly policyAllowsScopedDestructive: boolean;
  readonly hostApprovalRequired: boolean;
  readonly permissionDecision: 'ALLOW' | 'ASK' | 'DENY';
}

export class ToolRegistry {
  private readonly allTools: readonly McpToolDefinition[];
  private readonly systemEligibleToolNames: ReadonlySet<string>;
  private readonly defaultExposedToolNames: ReadonlySet<string>;
  private readonly toolAvailabilitySnapshotProvider: () => ToolAvailabilitySnapshot;
  private readonly codexToolsEnabledProvider: () => boolean;
  private readonly services: McpApplicationServices;
  private readonly actor: FileActor;
  private readonly diagnostic: DiagnosticLogger | undefined;
  private readonly activity: ActivityTracker;
  private readonly schemaRegistry: ToolSchemaRegistry;
  private readonly sessionId: string | undefined;
  private readonly permissionEngine = new DefaultPermissionEngine();
  private readonly profileProvider: () => PermissionProfile;
  private readonly authorizationModeProvider: () => AuthorizationMode;
  private readonly invocationGuardProvider: (() => string | null | undefined) | undefined;
  private readonly destructivePolicyProvider: () => DestructiveAutoApprovalPolicy;
  private readonly ponytailModeProvider: (() => PonytailMode) | undefined;
  private readonly ponytailActivation: PonytailActivationLedger;
  private readonly activeWorkspaceScopeProvider: () => Promise<WorkspaceScope | null>;
  private readonly activeWorkspaceScopesProvider: (() => Promise<readonly WorkspaceScope[]>) | undefined;
  private readonly enforceActiveWorkspaceScope: boolean;
  private readonly hostMutationApprovalProvider: ToolRegistryOptions['hostMutationApprovalProvider'];
  private readonly activityWorkspaceResolver: (cwd: string) => Promise<string | undefined>;
  private readonly shellTaskWorkspaces = new Map<string, string>();
  private readonly shellTaskTargets = new Map<string, string>();
  private readonly processTargets = new Map<string, string>();
  private readonly codexTaskTargets = new Map<string, string>();
  private readonly maxToolDurationMs: number | null;

  public constructor(services: McpApplicationServices, actor: FileActor, options: ToolRegistryOptions = {}) {
    this.services = services;
    this.actor = actor;
    this.diagnostic = options.diagnostic;
    this.activity = options.activityTracker ?? new ActivityTracker(options.activity);
    this.sessionId = options.sessionId;
    this.profileProvider = options.profileProvider ?? ((): PermissionProfile => permissionProfiles.full);
    this.authorizationModeProvider = options.authorizationModeProvider ?? ((): AuthorizationMode => 'standard');
    this.invocationGuardProvider = options.invocationGuardProvider;
    this.destructivePolicyProvider = options.destructivePolicyProvider ?? ((): DestructiveAutoApprovalPolicy => legacyDeletePolicy(options.allowAiDeleteProvider?.() === true));
    this.ponytailModeProvider = options.ponytailModeProvider;
    this.ponytailActivation = options.ponytailActivationLedger ?? new PonytailActivationLedger();
    this.activeWorkspaceScopeProvider = normalizeActiveWorkspaceScopeProvider(options);
    this.activeWorkspaceScopesProvider = normalizeActiveWorkspaceScopesProvider(options);
    this.enforceActiveWorkspaceScope = options.activeWorkspaceScopesProvider !== undefined || options.activeWorkspaceScopeProvider !== undefined || options.activeProjectProvider !== undefined;
    this.hostMutationApprovalProvider = options.hostMutationApprovalProvider;
    this.activityWorkspaceResolver = normalizeActivityWorkspaceResolver(services, actor);
    this.maxToolDurationMs = normalizeToolResponseBudget(options.maxToolDurationMs);
    this.codexToolsEnabledProvider = options.codexToolsEnabledProvider ?? ((): boolean => options.codexToolsEnabled === true);
    const contextEconomy = options.contextEconomy ?? new ContextEconomyRuntime();
    const automation = services.automation ?? services.automationFactory?.create(
      new AutomationRuntimeAdapter(this, actor),
      actor,
    );
    const contextServices = automation === undefined ? services : { ...services, automation };
    const context: McpToolContext = {
      services: contextServices,
      actor: { ...actor, sessionId: this.sessionId ?? actor.sessionId ?? actor.clientId },
      contextEconomy,
      registryRuntime: {
        profile: () => this.permissionProfile(),
        preview: (name, input, envelope) => this.previewPermission(name, this.withCheckedEnvelope(name, input, envelope)),
        validate: (name, input) => {
          const tool = this.allTools.find((candidate) => candidate.name === name);
          return tool === undefined ? err(appError('INVALID_INPUT', 'Unknown MCP tool')) : tool.parse(input);
        },
        invoke: (name, input, signal, envelope) => this.invoke(name, this.withCheckedEnvelope(name, input, envelope), undefined, signal),
        describeInputJsonSchema: (name) => this.describeInputJsonSchema(name),
      },
      isToolExposed: (name) => this.isEffectivelyExposed(name),
      setPonytailSessionSuppressed: (workspaceId, goalId, suppressed) => this.setPonytailSessionSuppressed(workspaceId, goalId, suppressed),
    };
    const contextEngine = new ContextEngine(
      services,
      actor,
      contextEconomy,
      options.continuationState?.workspaceContext,
      options.continuationState?.workspaceFullScan,
    );
    const filePageEngine = new FilePageEngine(services, actor, options.continuationState?.filePage);
    const incrementalVerifier = options.incrementalVerifier ?? new IncrementalVerifier();
    const workspace = workspaceTools(context);
    const files = fileTools(context);
    const allBaseTools: readonly McpToolDefinition[] = [
      ...workspace,
      ...engineeringTools(context),
      ...files.slice(0, 2),
      ...searchTools(context),
      ...gitTools(context),
      ...files.slice(2),
      ...processTools(context),
      ...codexTools(context),
      ...agentSwarmTools(context),
      ...capabilityTools(context, options.setOfMarksStore),
      ...skillTools(context),
      ...mcpBridgeTools(context),
      ...contextTools(context, contextEngine),
      ...filePageTools(filePageEngine),
      ...workspaceIndexTools(context),
      ...sessionTools(context, incrementalVerifier),
      ...goalTools(context),
      ...workflowTools(context),
      ...scheduledContinuationTools(context),
      ...upgradeTools(context, incrementalVerifier, this.activity),
    ];
    const exposedAllBaseTools = allBaseTools
      .filter((tool) => tool.name !== 'ponytail_session' || this.ponytailModeProvider !== undefined)
      .filter((tool) => !tool.name.startsWith('ecc_') || services.eccEnabledProvider !== undefined)
      .map((tool) => withToolEnvelopes(tool));
    const systemEligibleBaseTools = exposedAllBaseTools.filter((tool) => {
      if (tool.name === 'agent_swarm_run' && services.agentSwarm === undefined) return false;
      const catalogEntry = upgradeCatalogEntry(tool.name);
      return catalogEntry === undefined || isAdvertisedDeliveryState(catalogEntry.deliveryState);
    });
    const defaultExposedBaseTools = systemEligibleBaseTools;
    const exposedBatchTools = batchTools({
      invoke: (name, input, signal) => this.invoke(name, input, undefined, signal),
      describe: (name) => exposedAllBaseTools.find((tool) => tool.name === name),
      isAllowed: (name) => !AUTOMATION_TOOL_NAMES.includes(name as typeof AUTOMATION_TOOL_NAMES[number]),
    }).map((tool) => withToolEnvelopes(tool));
    const exposedAutomationTools = automationTools(context).map((tool) => withToolEnvelopes(tool));
    this.allTools = [...exposedAllBaseTools, ...exposedBatchTools, ...exposedAutomationTools];
    this.systemEligibleToolNames = new Set([...systemEligibleBaseTools, ...exposedBatchTools, ...exposedAutomationTools].map((tool) => tool.name));
    this.defaultExposedToolNames = new Set([...defaultExposedBaseTools, ...exposedBatchTools, ...exposedAutomationTools].map((tool) => tool.name));
    this.toolAvailabilitySnapshotProvider = options.toolAvailabilitySnapshotProvider ?? ((): ToolAvailabilitySnapshot => DEFAULT_TOOL_AVAILABILITY_SNAPSHOT);
    this.schemaRegistry = new ToolSchemaRegistry();
    for (const tool of this.allTools) this.schemaRegistry.register(tool);
  }

  public list(): readonly McpToolDefinition[] {
    return this.allTools.filter((tool) => this.isEffectivelyExposed(tool.name));
  }
  public listAll(): readonly McpToolDefinition[] { return this.allTools; }
  public listInFlight(): ReturnType<ActivityTracker['listInFlight']> { return this.activity.listInFlight(); }
  public listSchemas(): ReturnType<ToolSchemaRegistry['list']> { return this.schemaRegistry.list(); }
  public describeSchema(name: string): ReturnType<ToolSchemaRegistry['describe']> { return this.schemaRegistry.describe(name); }
  public describeInputJsonSchema(name: string): Record<string, unknown> | undefined {
    const inputSchema = this.schemaRegistry.describe(name)?.inputSchema;
    if (!(inputSchema instanceof z.ZodType)) return undefined;
    try {
      const jsonSchema = z.toJSONSchema(inputSchema, { io: 'input', target: 'draft-2020-12' });
      return typeof jsonSchema === 'object' && jsonSchema !== null && !Array.isArray(jsonSchema)
        ? jsonSchema as Record<string, unknown>
        : undefined;
    } catch {
      return undefined;
    }
  }

  private currentToolAvailabilitySnapshot(): ToolAvailabilitySnapshot {
    try {
      return this.toolAvailabilitySnapshotProvider();
    } catch {
      return DEFAULT_TOOL_AVAILABILITY_SNAPSHOT;
    }
  }

  private currentInvocationGuardMessage(): string | null {
    if (this.invocationGuardProvider === undefined) return null;
    try {
      const message = this.invocationGuardProvider();
      return typeof message === 'string' && message.trim().length > 0 ? message.trim() : null;
    } catch {
      return 'Runtime security policy could not be verified. Reconnect this MCP connection before using tools.';
    }
  }

  private isEffectivelyExposed(name: string): boolean {
    if (isCodexDelegationTool(name)) {
      try {
        if (this.codexToolsEnabledProvider() !== true) return false;
      } catch {
        return false;
      }
    }
    if (name.startsWith('ecc_') && name !== 'ecc_status' && this.services.eccEnabledProvider !== undefined) {
      try {
        if (this.services.eccEnabledProvider() !== true) return false;
      } catch {
        return false;
      }
    }
    const availabilityName = TOOL_AVAILABILITY_NAME_ALIASES[name] ?? name;
    return resolveEffectiveToolAvailability({
      name: availabilityName,
      snapshot: this.currentToolAvailabilitySnapshot(),
      systemEligible: this.systemEligibleToolNames.has(name) && this.systemEligibleToolNames.has(availabilityName),
      defaultEnabled: this.defaultExposedToolNames.has(name) && this.defaultExposedToolNames.has(availabilityName),
    }).effectiveExposed;
  }

  public invoke(name: string, input: unknown, traceContext?: TraceContext, parentSignal?: AbortSignal): Promise<McpToolResponse> {
    return this.invokeInternal(name, input, traceContext, parentSignal);
  }

  /** Internal-only deterministic shell entrypoint; the reserved context never enters the public schema. */
  public invokeAutomationShell(
    request: AutomationDispatchRequest,
    traceContext?: TraceContext,
    parentSignal?: AbortSignal,
  ): Promise<McpToolResponse> {
    return this.invokeInternal('shell', {
      workspaceId: request.context.workspaceId,
      operation: 'run',
      executable: request.dispatch.executable,
      arguments: [...request.dispatch.arguments],
      cwd: request.dispatch.cwd,
      execution: 'background',
      timeout_seconds: request.dispatch.timeoutSeconds,
      max_output_bytes: request.dispatch.maxOutputBytes,
      include_stdout: request.dispatch.includeStdout,
      include_stderr: request.dispatch.includeStderr,
      goalLease: request.goalLease,
      ...(request.userConfirmed === undefined ? {} : { userConfirmed: request.userConfirmed }),
    }, traceContext, parentSignal, { automationDispatch: request.context });
  }

  /** Internal-only exact observation scoped by owner, workspace and request digest. */
  public observeAutomationShell(context: AutomationDispatchContext): Promise<Result<unknown>> {
    if (this.services.capabilities?.observeAutomationShell === undefined) {
      return Promise.resolve(err(appError('INTERNAL_ERROR', 'Automation shell observation is unavailable', true)));
    }
    return this.services.capabilities.observeAutomationShell(
      this.actor.clientId,
      context.workspaceId,
      context.taskId,
      context.requestDigest,
    );
  }

  private async invokeInternal(
    name: string,
    input: unknown,
    traceContext?: TraceContext,
    parentSignal?: AbortSignal,
    internal?: McpInternalInvocationContext,
  ): Promise<McpToolResponse> {
    const { invocationGuardMessage, profile, fullBypass } = this.currentPolicy();
    const authorizationMode: AuthorizationMode = fullBypass ? 'full_bypass' : 'standard';
    const activityWorkspaceId = await this.resolveActivityWorkspaceId(name, input);
    const workspaceActivityInput = withActivityWorkspaceId(
      stripEngineeringTaskEnvelope(stripGoalLeaseEnvelope(stripWorkspaceWriterLeaseEnvelope(input))),
      activityWorkspaceId,
    );
    const activityInput = this.withRememberedActivityTarget(name, workspaceActivityInput);
    const callId = await this.activity.begin(
      name,
      activityInput,
      { ...(traceContext ?? {}), ...(this.sessionId === undefined ? {} : { sessionId: this.sessionId }) },
      authorizationMode,
    );
    const started = Date.now();
    let fencedMutationEnd: (() => Promise<void>) | undefined;
    let workspaceWriterLeaseEnd: (() => Promise<void>) | undefined;
    try {
      if (invocationGuardMessage !== null) {
        const response = mapError(appError('CONFLICT', invocationGuardMessage, true));
        await this.activity.end(callId, 'CONFLICT', Date.now() - started, invocationGuardMessage);
        return response;
      }
      const tool = this.allTools.find((candidate) => candidate.name === name);
      if (tool === undefined || !this.isEffectivelyExposed(name)) {
        const response = mapError(appError('INVALID_INPUT', 'Unknown MCP tool'));
        await this.activity.end(callId, 'INVALID_INPUT', Date.now() - started, 'Unknown MCP tool');
        return response;
      }
      const parsed = tool.parse(input);
      if (!parsed.ok) {
        const response = mapError(parsed.error);
        await this.activity.end(callId, parsed.error.code, Date.now() - started, parsed.error.message);
        return response;
      }
      const goalLease = readGoalLeaseProof(parsed.value);
      const writerLease = readWorkspaceWriterLeaseProof(parsed.value);
      const engineeringTask = readEngineeringTaskBinding(parsed.value);
      const parsedInput = stripEngineeringTaskEnvelope(stripGoalLeaseEnvelope(stripWorkspaceWriterLeaseEnvelope(parsed.value)));
      const goalBound = bindInvocationToGoal(tool.name, parsedInput, goalLease);
      if (!goalBound.ok) {
        await this.activity.end(callId, goalBound.error.code, Date.now() - started, goalBound.error.message);
        return mapError(goalBound.error);
      }
      const assessed = await this.assessInvocationPolicy(tool, goalBound.value, profile, fullBypass);
      if (!assessed.ok) {
        await this.activity.end(callId, assessed.error.code, Date.now() - started, assessed.error.message);
        return mapError(assessed.error);
      }
      const { activeRoutedInput, mutationDecision, mutationWorkspaceId, activeWorkspaceScope,
        policyAllowsScopedDestructive, hostApprovalRequired, permissionDecision } = assessed.value;
      const mutationFenceWorkspaceId = mutationWorkspaceId ?? activeWorkspaceScope?.workspaceId ?? activityWorkspaceId;
      const codingMutation = mutationDecision.kind !== 'read' && isCodingMutation(tool.name, activeRoutedInput);
      const isInformational = isInformationalCommandInvocation(tool.name, activeRoutedInput);
      const engineeringGuardedMutation = mutationDecision.kind !== 'read'
        && ENGINEERING_GUARDED_MUTATION_TOOLS.has(tool.name)
        && !isInformational;
      if (engineeringGuardedMutation && mutationFenceWorkspaceId !== undefined) {
        const admission = await resolveEngineeringAdmission(
          this.services,
          this.actor,
          mutationFenceWorkspaceId,
          tool.name,
          activeRoutedInput,
          engineeringTask,
          goalLease,
          fullBypass,
        );
        if (!admission.ok) {
          const response = mapError(admission.error);
          await this.activity.end(callId, admission.error.code, Date.now() - started, admission.error.message);
          return response;
        }
      }
      let mutationFenceProof: GoalLeaseProof | undefined;
      if (
        mutationDecision.kind !== 'read'
        && mutationFenceWorkspaceId !== undefined
        && SCHEDULED_CONTINUATION_FENCED_TOOLS.has(tool.name)
        && this.services.goalMutationFence !== undefined
      ) {
        const fence = await this.services.goalMutationFence.inspectWorkspaceFence(this.actor, mutationFenceWorkspaceId);
        if (!fence.ok) {
          const response = mapError(fence.error);
          await this.activity.end(callId, fence.error.code, Date.now() - started, fence.error.message);
          return response;
        }
        if (fence.value !== null) {
          if (goalLease === undefined || goalLease.goalId !== fence.value.goalId || goalLease.leaseGeneration !== fence.value.leaseGeneration) {
            const message = 'This rolling scheduled goal requires the current goalLease proof before workspace mutation';
            const response = mapError(appError('CONFLICT', message, true));
            await this.activity.end(callId, 'CONFLICT', Date.now() - started, message);
            return response;
          }
          mutationFenceProof = goalLease;
        }
      }
      const chatConfirmationRequired = permissionDecision !== 'DENY'
        && !policyAllowsScopedDestructive
        && (permissionDecision === 'ASK' || hostApprovalRequired);
      if (chatConfirmationRequired && !hasExplicitUserConfirmation(activeRoutedInput)) {
        const message = `Mutation requires explicit user confirmation: ${mutationDecision.reason}. Ask the user in chat first, then retry with userConfirmed: true`;
        const response = mapError(appError('PERMISSION_REQUIRED', message, true));
        await this.activity.end(callId, 'PERMISSION_REQUIRED', Date.now() - started, message);
        return response;
      }
      const permissionApproved = permissionDecision === 'ALLOW'
        || (permissionDecision === 'ASK' && (hasExplicitUserConfirmation(activeRoutedInput) || policyAllowsScopedDestructive));
      if (!permissionApproved) {
        const code = permissionDecision === 'DENY' ? 'PERMISSION_DENIED' : 'PERMISSION_REQUIRED';
        const message = permissionDecision === 'DENY'
          ? 'MCP tool ' + tool.name + ' is denied by the active permission profile'
          : tool.name === 'mcp_call'
            ? 'Direct mcp_call requires explicit userConfirmed: true and trusted host exact-action approval; mcp_describe is read-only and tool_batch cannot bypass this child gate'
            : 'MCP tool ' + tool.name + ' requires permission approval';
        const response = mapError(appError(code, message, permissionDecision === 'ASK'));
        await this.activity.end(callId, code, Date.now() - started, message);
        return response;
      }
      if (tool.name === 'finish_goal' && isRecord(activeRoutedInput) && activeRoutedInput.status === 'completed') {
        const finishGoalId = readTrimmedString(activeRoutedInput.goalId);
        const finishInvocation = finishGoalId === undefined ? undefined : await this.resolvePonytailInvocation(undefined, finishGoalId);
        if (finishInvocation !== undefined && (finishInvocation.policy.mode === 'full' || finishInvocation.policy.mode === 'ultra')) {
          const reviewState = this.ponytailActivation.state(finishInvocation.context, finishInvocation.policy);
          if (!reviewState.sessionSuppressed
            && reviewState.codeMutationGeneration > 0
            && reviewState.reviewGeneration !== reviewState.codeMutationGeneration) {
            const message = `Ponytail ${finishInvocation.policy.mode.toUpperCase()} review is stale for the latest code mutation. Load ${BUNDLED_PONYTAIL_REVIEW_SKILL_ID}, run review_changes for this workspace/goal, then retry finish_goal.`;
            const response = mapError(appError('CONFLICT', message, true));
            await this.activity.end(callId, 'CONFLICT', Date.now() - started, message);
            return response;
          }
        }
      }
      const ponytailInvocation = codingMutation
        ? await this.resolvePonytailInvocation(mutationFenceWorkspaceId ?? activeWorkspaceScope?.workspaceId, goalLease?.goalId)
        : undefined;
      if (ponytailInvocation !== undefined && ponytailInvocation.policy.mode !== 'off') {
        const activation = this.ponytailActivation.state(ponytailInvocation.context, ponytailInvocation.policy);
        if (!activation.primarySkillLoaded && !activation.sessionSuppressed) {
          const goalScopedLoadWithoutLease = goalLease === undefined
            && this.ponytailActivation.hasGoalScopedPrimaryLoad(this.actor.clientId, ponytailInvocation.context.workspaceId);
          const message = goalScopedLoadWithoutLease
            ? `Ponytail ${ponytailInvocation.policy.mode.toUpperCase()} was loaded for a goal, but this code mutation has no goalLease. Supply the active goalLease (goalId, leaseToken, leaseGeneration) with this mutation to use that goal-scoped skill_load, or call skill_load with skillId=${BUNDLED_PONYTAIL_SKILL_ID} and workspaceId only for an unbound edit. Goal-scoped activation cannot authorize an unbound mutation.`
            : `Ponytail ${ponytailInvocation.policy.mode.toUpperCase()} is active. Call skill_load with skillId=${BUNDLED_PONYTAIL_SKILL_ID} and workspaceId for an unbound mutation, or load the same goalId and supply goalLease on each goal-bound mutation.`;
          const response = mapError(appError('CONFLICT', message, true));
          await this.activity.end(callId, 'CONFLICT', Date.now() - started, message);
          return response;
        }
      }
      const scopedExecutionInput = fullBypass
        ? { ok: true as const, value: activeRoutedInput }
        : bindCommandExecutionToActiveWorkspace(tool.name, activeRoutedInput, activeWorkspaceScope);
      if (!scopedExecutionInput.ok) {
        const response = mapError(appError('PERMISSION_DENIED', scopedExecutionInput.message));
        await this.activity.end(callId, 'PERMISSION_DENIED', Date.now() - started, scopedExecutionInput.message);
        return response;
      }
      const approvalPreparation = await this.prepareApprovalInput(tool.name, scopedExecutionInput.value);
      if (!approvalPreparation.ok) {
        await this.activity.end(callId, approvalPreparation.code, Date.now() - started, approvalPreparation.message);
        return approvalPreparation.response;
      }
      const approvalExecutionInput = approvalPreparation.value;
      if (hostApprovalRequired && !policyAllowsScopedDestructive) {
        if (this.hostMutationApprovalProvider === undefined) {
          const message = 'Host exact-action approval is unavailable for this mutation; use Desktop or a trusted host approval adapter';
          const response = mapError({ ...appError('PERMISSION_DENIED', message), details: { denialSource: 'host_approval_adapter', approvalState: 'unavailable' } });
          await this.activity.end(callId, 'HOST_APPROVAL_UNAVAILABLE', Date.now() - started, message);
          return response;
        }
        let hostApproved = false;
        try {
          hostApproved = await this.hostMutationApprovalProvider({
            toolName: tool.name,
            mutationKind: mutationDecision.kind,
            reason: mutationDecision.reason,
            summary: summarizeMutationForApproval(tool.name, approvalExecutionInput, activeWorkspaceScope),
            ...(mutationWorkspaceId === undefined ? {} : { workspaceId: mutationWorkspaceId }),
            ...(activeWorkspaceScope === null ? {} : { workspaceRoot: activeWorkspaceScope.rootPath }),
          });
        } catch {
          hostApproved = false;
        }
        if (!hostApproved) {
          const message = 'The host denied or could not verify exact-action approval for this mutation';
          const response = mapError({ ...appError('PERMISSION_DENIED', message), details: { denialSource: 'host_approval_adapter', approvalState: 'denied_or_unverified' } });
          await this.activity.end(callId, 'HOST_APPROVAL_DENIED_OR_UNVERIFIED', Date.now() - started, message);
          return response;
        }
      }
      if (
        mutationFenceProof !== undefined
        && mutationFenceWorkspaceId !== undefined
        && this.services.goalMutationFence !== undefined
      ) {
        const admitted = await this.services.goalMutationFence.begin(
          this.actor,
          mutationFenceWorkspaceId,
          callId,
          mutationFenceProof,
        );
        if (!admitted.ok) {
          const response = mapError(admitted.error);
          await this.activity.end(callId, admitted.error.code, Date.now() - started, admitted.error.message);
          return response;
        }
        fencedMutationEnd = startGoalMutationFenceHeartbeat(
          this.services.goalMutationFence,
          callId,
          admitted.value.leaseGeneration,
        );
      }
      if (goalLease !== undefined) {
        // An admitted Goal mutation fence has already verified this exact proof and
        // workspace; do not require a second validator from hosts that expose only
        // the fenced mutation contract. Without a fence, validate independently.
        if (fencedMutationEnd === undefined) {
          const validated = this.services.goals?.validateGoalLease
            ? await this.services.goals.validateGoalLease(this.actor, { goalId: goalLease.goalId, leaseToken: goalLease.leaseToken })
            : err(appError('CONFLICT', 'Goal lease validation service is unavailable'));
          if (!validated.ok || (mutationFenceWorkspaceId !== undefined && validated.value.workspaceId !== mutationFenceWorkspaceId)
            || validated.value.leaseGeneration !== goalLease.leaseGeneration) {
            const message = validated.ok ? 'Goal lease workspace or generation mismatch' : validated.error.message;
            const response = mapError(appError('CONFLICT', message, true));
            await this.activity.end(callId, 'CONFLICT', Date.now() - started, message);
            return response;
          }
        }
        this.services.goalRequestCancellation?.admitRecoveredGeneration?.(goalLease.goalId, goalLease.leaseGeneration);
        this.activity.bindVerifiedGoal(callId, goalLease.goalId);
      }
      if (mutationDecision.kind !== 'read'
        && mutationFenceWorkspaceId !== undefined
        && !WORKSPACE_WRITER_LEASE_CONTROL_TOOLS.has(tool.name)
        && !GOAL_AND_CONTINUATION_CONTROL_TOOLS.has(tool.name)
        && this.services.workspaceWriterLease !== undefined) {
        const admitted = await this.services.workspaceWriterLease.begin(
          mutationFenceWorkspaceId,
          this.actor.clientId,
          this.sessionId ?? this.actor.sessionId ?? this.actor.clientId,
          callId,
          writerLease,
        );
        if (!admitted.ok) {
          await this.activity.end(callId, admitted.error.code, Date.now() - started, admitted.error.message);
          return mapError(admitted.error);
        }
        workspaceWriterLeaseEnd = admitted.value.required
          ? startWorkspaceWriterLeaseHeartbeat(
            this.services.workspaceWriterLease, mutationFenceWorkspaceId, callId, admitted.value.generation,
          )
          : (): Promise<void> => this.services.workspaceWriterLease!.end(mutationFenceWorkspaceId, callId, admitted.value.generation);
      }
      const resolvedActivityInput = this.withRememberedActivityTarget(
        name,
        withActivityWorkspaceId(approvalExecutionInput, activityWorkspaceId),
      );
      const rawTargetSummary = summarizeToolTarget(name, resolvedActivityInput);
      const resolvedTargetSummary = fullBypass ? `FULL BYPASS ON — ${rawTargetSummary}` : rawTargetSummary;
      this.activity.updateTarget(callId, resolvedTargetSummary);
      const invocationAuthorization = createInvocationAuthorization({
        fullBypass,
        hostApprovalRequired,
        policyAllowsScopedDestructive,
        explicitUserConfirmation: hasExplicitUserConfirmation(activeRoutedInput),
      });
      const execution = await this.executeWithinResponseBudget(
        tool,
        WORKSPACE_WRITER_LEASE_CONTROL_TOOLS.has(tool.name) && writerLease !== undefined && isRecord(approvalExecutionInput)
          ? { ...approvalExecutionInput, writerLease }
          : approvalExecutionInput,
        invocationAuthorization,
        parentSignal,
        goalLease === undefined ? undefined : goalLease.goalId,
        callId,
        goalLease?.leaseGeneration,
        { ...internal, checkedInvocation: {
          ...(goalLease === undefined ? {} : { goalLease }),
          ...(engineeringTask === undefined ? {} : { engineeringTask }),
        } },
      );
      const response = execution.response;
      const rawResultTargetSummary = summarizeStructuredResultTarget(response.structuredContent);
      const resultTargetSummary = rawResultTargetSummary === undefined
        ? undefined
        : fullBypass ? `FULL BYPASS ON — ${rawResultTargetSummary}` : rawResultTargetSummary;
      if (resultTargetSummary !== undefined) this.activity.updateTarget(callId, resultTargetSummary);
      this.rememberActivityContext(name, response, activityWorkspaceId, resultTargetSummary ?? resolvedTargetSummary);
      await this.recordPonytailOutcome(name, activeRoutedInput, response, activityWorkspaceId, ponytailInvocation);

      const resultCode = response.isError === true ? readErrorCode(response) ?? 'ERROR' : 'SUCCESS';
      const resultMessage = readErrorMessage(response);
      const resultDetail = describeStructuredResultDetail(response.structuredContent ?? response.content);
      if (execution.deferredSettlement !== undefined) {
        const endFence = fencedMutationEnd;
        const endWriterLease = workspaceWriterLeaseEnd;
        fencedMutationEnd = undefined;
        workspaceWriterLeaseEnd = undefined;
        void execution.deferredSettlement.then(async () => {
          await endWriterLease?.();
          await endFence?.();
          await this.activity.end(callId, resultCode, Date.now() - started, resultMessage, resultDetail, observedMutationReceipt(name, response));
        });
      } else {
        await workspaceWriterLeaseEnd?.();
        workspaceWriterLeaseEnd = undefined;
        await fencedMutationEnd?.();
        fencedMutationEnd = undefined;
        await this.activity.end(callId, resultCode, Date.now() - started, resultMessage, resultDetail, observedMutationReceipt(name, response));
      }
      return response;
    } catch (error: unknown) {
      await workspaceWriterLeaseEnd?.().catch(() => undefined);
      workspaceWriterLeaseEnd = undefined;
      await fencedMutationEnd?.().catch(() => undefined);
      fencedMutationEnd = undefined;
      let sanitizedDiagnostic: unknown;
      const response = mapError(sanitizeException(error, (event) => {
        sanitizedDiagnostic = event;
        this.diagnostic?.(event);
      }));
      await this.activity.end(
        callId,
        'INTERNAL_ERROR',
        Date.now() - started,
        'Operation failed',
        describeStructuredResultDetail(sanitizedDiagnostic),
      );
      return response;
    } finally {
      await workspaceWriterLeaseEnd?.().catch(() => undefined);
      await fencedMutationEnd?.().catch(() => undefined);
    }
  }

  public async setPonytailSessionSuppressed(workspaceId: string, goalId: string | undefined, suppressed: boolean): Promise<boolean> {
    const resolved = await this.resolvePonytailInvocation(workspaceId, goalId);
    if (resolved === undefined) return false;
    this.ponytailActivation.setSessionSuppressed(resolved.context, resolved.policy, suppressed);
    return true;
  }

  private async resolvePonytailInvocation(workspaceId: string | undefined, goalId: string | undefined): Promise<ResolvedPonytailInvocation | undefined> {
    const modeProvider = this.ponytailModeProvider;
    if (modeProvider === undefined) return undefined;
    let resolvedWorkspaceId = workspaceId;
    let goalMode = parsePonytailModeOverride(undefined);
    if (goalId !== undefined && this.services.goals !== undefined) {
      try {
        const goal = await this.services.goals.getGoal(this.actor, { goalId });
        if (goal.ok) {
          goalMode = parsePonytailModeOverride(goal.value.ponytailMode);
          if (resolvedWorkspaceId === undefined && typeof goal.value.workspaceId === 'string' && goal.value.workspaceId.length > 0) {
            resolvedWorkspaceId = goal.value.workspaceId;
          }
        }
      } catch {
        goalMode = parsePonytailModeOverride(undefined);
      }
    }
    if (resolvedWorkspaceId === undefined) {
      try {
        const scopes = await this.activeWorkspaceScopesProvider?.();
        resolvedWorkspaceId = scopes?.[0]?.workspaceId;
      } catch {
        resolvedWorkspaceId = undefined;
      }
    }
    if (resolvedWorkspaceId === undefined) {
      try {
        resolvedWorkspaceId = (await this.activeWorkspaceScopeProvider())?.workspaceId;
      } catch {
        resolvedWorkspaceId = undefined;
      }
    }
    if (resolvedWorkspaceId === undefined) return undefined;

    let workspaceMode = parsePonytailModeOverride(undefined);
    if (this.services.file?.readFile !== undefined) {
      try {
        const loaded = await this.services.file.readFile(this.actor, resolvedWorkspaceId, { path: '.lnwjud/project-profile.json' });
        if (loaded.ok && typeof loaded.value.content === 'string') {
          try {
            workspaceMode = workspacePonytailMode(JSON.parse(loaded.value.content));
          } catch {
            workspaceMode = parsePonytailModeOverride(undefined);
          }
        }
      } catch {
        workspaceMode = parsePonytailModeOverride(undefined);
      }
    }

    let globalMode = DEFAULT_PONYTAIL_MODE;
    try {
      globalMode = parsePonytailMode(modeProvider(), DEFAULT_PONYTAIL_MODE);
    } catch {
      globalMode = DEFAULT_PONYTAIL_MODE;
    }
    return {
      context: {
        // A durable goal already scopes activation independently of one transport request/session.
        // Keep the stable MCP client identity so HTTP session rotation cannot discard a valid load.
        sessionId: goalId === undefined ? (this.sessionId ?? this.actor.sessionId ?? this.actor.clientId) : this.actor.clientId,
        workspaceId: resolvedWorkspaceId,
        ...(goalId === undefined ? {} : { goalId }),
      },
      policy: resolvePonytailPolicy(globalMode, workspaceMode, goalMode),
    };
  }

  private async recordPonytailOutcome(
    toolName: string,
    input: unknown,
    response: McpToolResponse,
    activityWorkspaceId: string | undefined,
    codingInvocation: ResolvedPonytailInvocation | undefined,
  ): Promise<void> {
    if (response.isError === true) return;
    if (codingInvocation !== undefined && codingInvocation.policy.mode !== 'off') {
      const state = this.ponytailActivation.state(codingInvocation.context, codingInvocation.policy);
      if (!state.sessionSuppressed) this.ponytailActivation.recordCodeMutation(codingInvocation.context, codingInvocation.policy);
    }
    if (!isRecord(input)) return;
    if (toolName === 'skill_load' || toolName === 'skills_read') {
      if (readTrimmedString(input.relativePath) !== undefined || readTrimmedString(input.path) !== undefined) return;
      const requestedSkillId = readTrimmedString(input.skillId) ?? readTrimmedString(input.id) ?? readTrimmedString(input.name);
      if (requestedSkillId !== BUNDLED_PONYTAIL_SKILL_ID && requestedSkillId !== BUNDLED_PONYTAIL_REVIEW_SKILL_ID) return;
      const skill = toolName === 'skill_load'
        ? isRecord(response.structuredContent?.skill) ? response.structuredContent.skill : undefined
        : isRecord(response.structuredContent) ? response.structuredContent : undefined;
      if (skill === undefined || readTrimmedString(skill.id) !== requestedSkillId || readTrimmedString(skill.trustTier) !== 'bundled') return;
      const resolved = await this.resolvePonytailInvocation(
        readExplicitWorkspaceId(input) ?? activityWorkspaceId,
        readTrimmedString(input.goalId),
      );
      if (resolved === undefined) return;
      if (requestedSkillId === BUNDLED_PONYTAIL_SKILL_ID) {
        this.ponytailActivation.markPrimaryLoaded(resolved.context, resolved.policy, requestedSkillId);
      } else {
        this.ponytailActivation.markReviewSkillLoaded(resolved.context, resolved.policy, requestedSkillId);
      }
      return;
    }
    if (toolName === 'review_changes') {
      const resolved = await this.resolvePonytailInvocation(
        readExplicitWorkspaceId(input) ?? activityWorkspaceId,
        readTrimmedString(input.goalId),
      );
      if (resolved !== undefined) this.ponytailActivation.markReviewComplete(resolved.context, resolved.policy);
    }
  }

  private async prepareApprovalInput(toolName: string, input: unknown): Promise<ApprovalPreparation> {
    const kind = projectCommandKind(toolName);
    if (kind === undefined) return { ok: true, value: input };
    if (!isRecord(input)) {
      const message = 'Project command input is invalid';
      return { ok: false, response: mapError(appError('PERMISSION_DENIED', message)), code: 'PERMISSION_DENIED', message };
    }
    const workspaceId = readExplicitWorkspaceId(input);
    if (workspaceId === undefined || this.services.process?.previewProjectCommand === undefined) {
      const message = 'Project command preview is unavailable; exact-action approval cannot be verified';
      return { ok: false, response: mapError(appError('PERMISSION_DENIED', message)), code: 'PERMISSION_DENIED', message };
    }
    const preview = await this.services.process.previewProjectCommand(workspaceId, kind);
    if (!preview.ok) {
      return { ok: false, response: mapError(preview.error), code: preview.error.code, message: preview.error.message };
    }
    return { ok: true, value: { ...input, __lnwjudApprovedProjectCommand: preview.value } };
  }

  private async resolveActivityWorkspaceId(name: string, input: unknown): Promise<string | undefined> {
    if (!isRecord(input)) return readExplicitWorkspaceId(input);
    if (name === 'shell') {
      const taskId = readTrimmedString(input.task_id);
      if (taskId !== undefined) {
        const remembered = this.shellTaskWorkspaces.get(taskId);
        if (remembered !== undefined) return remembered;
      }
    }
    const candidatePath = firstAbsoluteActivityPath(input);
    if (candidatePath !== undefined && this.activeWorkspaceScopesProvider !== undefined) {
      try {
        const matched = commonActiveWorkspaceScope(await this.activeWorkspaceScopesProvider(), [candidatePath]);
        if (matched !== null) return matched.workspaceId;
      } catch {
        // Fall through to the existing activity resolver / explicit workspace fallback.
      }
    }
    const explicitWorkspaceId = readExplicitWorkspaceId(input);
    if (explicitWorkspaceId !== undefined) return explicitWorkspaceId;
    return candidatePath === undefined ? undefined : this.activityWorkspaceResolver(candidatePath);
  }

  private withRememberedActivityTarget(name: string, input: unknown): unknown {
    if (!isRecord(input)) return input;
    if (name === 'shell') {
      const taskId = readTrimmedString(input.task_id);
      const target = taskId === undefined ? undefined : this.shellTaskTargets.get(taskId);
      if (target !== undefined) return { ...input, command: target };
    }
    const processId = readTrimmedString(input.processId);
    const processTarget = processId === undefined ? undefined : this.processTargets.get(processId);
    if (processTarget !== undefined) return { ...input, command: processTarget };
    const codexTaskId = readTrimmedString(input.codexTaskId);
    const codexTarget = codexTaskId === undefined ? undefined : this.codexTaskTargets.get(codexTaskId);
    if (codexTarget !== undefined) return { ...input, command: codexTarget };
    return input;
  }

  private rememberActivityContext(name: string, response: McpToolResponse, workspaceId: string | undefined, targetSummary: string | undefined): void {
    if (response.isError === true) return;
    const structured = response.structuredContent;
    const processId = readTrimmedString(structured?.processId);
    if (processId !== undefined && targetSummary !== undefined) rememberBounded(this.processTargets, processId, targetSummary, MAX_REMEMBERED_ACTIVITY_HANDLES);
    const codexTaskId = readTrimmedString(structured?.codexTaskId);
    if (codexTaskId !== undefined && targetSummary !== undefined) rememberBounded(this.codexTaskTargets, codexTaskId, targetSummary, MAX_REMEMBERED_ACTIVITY_HANDLES);
    if (name !== 'shell') return;
    const taskId = readTrimmedString(structured?.task_id);
    if (taskId === undefined) return;
    if (workspaceId !== undefined) this.shellTaskWorkspaces.set(taskId, workspaceId);
    if (targetSummary !== undefined) this.shellTaskTargets.set(taskId, targetSummary);
    while (this.shellTaskTargets.size > MAX_REMEMBERED_SHELL_TASKS || this.shellTaskWorkspaces.size > MAX_REMEMBERED_SHELL_TASKS) {
      const oldestTaskId = this.shellTaskTargets.keys().next().value ?? this.shellTaskWorkspaces.keys().next().value;
      if (typeof oldestTaskId !== 'string') break;
      this.shellTaskTargets.delete(oldestTaskId);
      this.shellTaskWorkspaces.delete(oldestTaskId);
    }
  }

  private currentPolicy(): { readonly invocationGuardMessage: string | null; readonly profile: PermissionProfile; readonly fullBypass: boolean } {
    const invocationGuardMessage = this.currentInvocationGuardMessage();
    if (invocationGuardMessage !== null) return { invocationGuardMessage, profile: permissionProfiles.safe, fullBypass: false };
    try {
      const profile = this.profileProvider();
      return { invocationGuardMessage: null, profile, fullBypass: profile.name === 'full' && this.authorizationModeProvider() === 'full_bypass' };
    } catch {
      return { invocationGuardMessage: 'Runtime permission settings could not be verified', profile: permissionProfiles.safe, fullBypass: false };
    }
  }

  private permissionProfile(): RegistryPermissionProfile {
    const policy = this.currentPolicy();
    return {
      profile: policy.profile.name,
      defaults: { ...policy.profile.defaults },
      authorizationMode: policy.fullBypass ? 'full_bypass' : 'standard',
      bypassApplicationAuthorization: policy.fullBypass,
      invocationGuard: policy.invocationGuardMessage === null ? 'ready' : 'blocked',
      operatingSystemAndRemotePolicyRemain: true,
      goalLeaseFenceRemains: true,
    };
  }

  private withCheckedEnvelope(name: string, input: unknown, envelope?: CheckedInvocationEnvelope): unknown {
    if (envelope === undefined || !isRecord(input)) return input;
    return {
      ...input,
      ...(envelope.goalLease !== undefined && SCHEDULED_CONTINUATION_FENCED_TOOLS.has(name) ? { goalLease: envelope.goalLease } : {}),
      ...(envelope.engineeringTask !== undefined && ENGINEERING_GUARDED_MUTATION_TOOLS.has(name) ? { engineeringTask: envelope.engineeringTask } : {}),
    };
  }

  private async assessInvocationPolicy(
    tool: McpToolDefinition,
    input: unknown,
    profile: PermissionProfile,
    fullBypass: boolean,
  ): Promise<Result<InvocationPolicyAssessment>> {
    const requestedWorkspaceId = readExplicitWorkspaceId(input);
    let activeRoutedInput = await this.routeInputToActiveWorkspace(input);
    const commandWorkspace = isRecord(input) && WORKSPACE_COMMAND_TOOLS.has(tool.name)
      && (readTrimmedString(input.operation) ?? 'run') === 'run' && requestedWorkspaceId !== undefined;
    const activeCommandScope = commandWorkspace ? await this.resolveActiveWorkspaceScope(requestedWorkspaceId) : null;
    if (commandWorkspace && isRecord(input)) {
      const registered = activeCommandScope === null
        ? await this.services.workspaceInfo?.info(this.actor, requestedWorkspaceId)
        : undefined;
      if (registered?.ok === false) return registered;
      const registeredRoot = registered?.ok === true && isRecord(registered.value)
        ? readTrimmedString(registered.value.realRootPath)
        : undefined;
      if (registered?.ok === true && (registeredRoot === undefined || !isAbsoluteActivityPath(registeredRoot))) {
        return err(appError('INVALID_INPUT', 'The registered command workspace has no valid absolute root.'));
      }
      const root = activeCommandScope?.rootPath ?? registeredRoot;
      const cwd = readTrimmedString(input.cwd);
      if (registered?.ok === true && cwd !== undefined && isAbsoluteActivityPath(cwd) && root !== undefined
        && normalizedActivityPath(cwd) === normalizedActivityPath(root)) {
        // An active parent can include the exact root of an inactive linked checkout.
        activeRoutedInput = input;
      }
      if (root !== undefined && (input.cwd === undefined || (cwd !== undefined && !isAbsoluteActivityPath(cwd)))
        && readExplicitWorkspaceId(activeRoutedInput) === requestedWorkspaceId && isRecord(activeRoutedInput)) {
        activeRoutedInput = { ...activeRoutedInput, cwd: workspacePathApi(root).resolve(root, cwd ?? '.') };
      }
    }
    if (requestedWorkspaceId !== undefined
      && requestedWorkspaceId !== readExplicitWorkspaceId(activeRoutedInput)
      && WORKSPACE_COMMAND_TOOLS.has(tool.name)) {
      return err(appError('INVALID_INPUT', 'The explicit command workspace conflicts with its working directory. Use the matching workspace or omit workspaceId to infer it.'));
    }
    if (commandWorkspace && isRecord(input) && activeCommandScope === null && this.services.workspaceInfo !== undefined
      && this.enforceActiveWorkspaceScope && !fullBypass && input.dry_run !== true) {
      return err(appError('PERMISSION_DENIED', 'The requested command workspace is registered but inactive. Activate this workspace in Desktop Active Projects and retry.'));
    }
    const prohibitedReason = fullBypass ? undefined : prohibitedInvocationReason(tool.name, activeRoutedInput);
    if (prohibitedReason !== undefined) return err(appError('PERMISSION_DENIED', prohibitedReason));
    let mutationDecision = inspectMutationOperation(tool.name, activeRoutedInput, tool.permission);
    const policy = this.destructivePolicyProvider();
    const mutationWorkspaceId = readExplicitWorkspaceId(activeRoutedInput);
    const nativePathScopeRequired = requiresNativePathScope(tool.name, activeRoutedInput);
    const activeWorkspaceScope = !this.enforceActiveWorkspaceScope || (mutationDecision.kind === 'read' && !nativePathScopeRequired)
      ? null : commandWorkspace ? activeCommandScope : await this.resolveActiveWorkspaceScope(mutationWorkspaceId);
    if (!fullBypass && mutationDecision.kind === 'execute' && commandExecutionLeavesActiveWorkspace(tool.name, activeRoutedInput, activeWorkspaceScope)) {
      mutationDecision = { kind: 'opaque_mutation', reason: 'Command execution explicitly targets a working directory outside the host Active Project' };
    }
    const mutationScopeMismatch = mutationDecision.kind !== 'read' && !COMMAND_EXECUTION_TOOLS.has(tool.name)
      && (mutationWorkspaceId !== undefined || requiresActiveWorkspaceScope(tool.name, mutationDecision))
      && (activeWorkspaceScope === null || mutationWorkspaceId === undefined || mutationWorkspaceId !== activeWorkspaceScope.workspaceId);
    const nativePathScopeMismatch = nativePathScopeRequired
      && (activeWorkspaceScope === null || (mutationWorkspaceId !== undefined && mutationWorkspaceId !== activeWorkspaceScope.workspaceId));
    if (!fullBypass && this.enforceActiveWorkspaceScope && (mutationScopeMismatch || nativePathScopeMismatch)) {
      return err(appError('PERMISSION_DENIED', nativePathScopeMismatch
        ? 'Path-bearing native target does not match the host active workspace' : 'Mutation target does not match the host active workspace'));
    }
    const policyAllowsScopedDestructive = !fullBypass && mutationWorkspaceId !== undefined
      && isScopedAutoApprovalAllowed(tool.name, activeRoutedInput, mutationDecision, policy, activeWorkspaceScope);
    const hostApprovalRequired = !fullBypass && requiresProfileMutationConfirmation(tool.name, mutationDecision, profile);
    const permissionDecision = fullBypass ? 'ALLOW' : this.permissionEngine.decide(profile, {
      action: 'mcp:' + tool.name,
      level: policyAllowsScopedDestructive ? 'WRITE' : permissionLevelForMutationDecision(mutationDecision),
      workspaceId: readWorkspaceId(activeRoutedInput),
      target: tool.name,
      destructive: isDestructiveMutation(mutationDecision),
    });
    return ok({ activeRoutedInput, mutationDecision, mutationWorkspaceId, activeWorkspaceScope,
      policyAllowsScopedDestructive, hostApprovalRequired, permissionDecision });
  }

  private async previewPermission(name: string, input: unknown): Promise<RegistryPermissionPreview> {
    const { invocationGuardMessage, profile, fullBypass } = this.currentPolicy();
    const base = {
      tool: name, profile: profile.name, authorizationMode: fullBypass ? 'full_bypass' : 'standard',
      hostApprovalRequired: false, goalLeaseRequired: false, sideEffectsStarted: false, advisory: true,
    } satisfies Omit<RegistryPermissionPreview, 'decision' | 'reason'>;
    const denied = (reason: string): RegistryPermissionPreview => ({ ...base, decision: 'deny', reason });
    if (invocationGuardMessage !== null) return denied(invocationGuardMessage);
    const tool = this.allTools.find((candidate) => candidate.name === name);
    if (tool === undefined || !this.isEffectivelyExposed(name)) return denied('Unknown or disabled MCP tool');
    const parsed = tool.parse(input);
    if (!parsed.ok) return denied(parsed.error.message);
    const goalLease = readGoalLeaseProof(parsed.value);
    const engineeringTask = readEngineeringTaskBinding(parsed.value);
    const parsedInput = stripEngineeringTaskEnvelope(stripGoalLeaseEnvelope(parsed.value));
    const goalBound = bindInvocationToGoal(name, parsedInput, goalLease);
    if (!goalBound.ok) return denied(goalBound.error.message);
    try {
      const assessed = await this.assessInvocationPolicy(tool, goalBound.value, profile, fullBypass);
      if (!assessed.ok) return denied(assessed.error.message);
      const assessment = assessed.value;
      const resultBase = { ...base, mutationKind: assessment.mutationDecision.kind, hostApprovalRequired: assessment.hostApprovalRequired };
      const mutationWorkspaceId = assessment.mutationWorkspaceId ?? assessment.activeWorkspaceScope?.workspaceId
        ?? await this.resolveActivityWorkspaceId(name, parsedInput);
      let goalLeaseRequired = false;
      if (assessment.mutationDecision.kind !== 'read' && mutationWorkspaceId !== undefined
        && SCHEDULED_CONTINUATION_FENCED_TOOLS.has(name) && this.services.goalMutationFence !== undefined) {
        const fence = await this.services.goalMutationFence.inspectWorkspaceFence(this.actor, mutationWorkspaceId);
        if (!fence.ok) return { ...resultBase, decision: 'deny', reason: fence.error.message };
        goalLeaseRequired = fence.value !== null;
        if (fence.value !== null && (goalLease === undefined || fence.value.goalId !== goalLease.goalId || fence.value.leaseGeneration !== goalLease.leaseGeneration)) {
          return { ...resultBase, goalLeaseRequired, decision: 'deny', reason: 'This rolling scheduled goal requires the current goalLease proof before workspace mutation' };
        }
      }
      if (assessment.permissionDecision === 'DENY') return { ...resultBase, goalLeaseRequired, decision: 'deny', reason: 'Denied by the active permission profile' };
      if (goalLease !== undefined && assessment.mutationDecision.kind !== 'read') {
        if (this.services.goals?.validateGoalLease === undefined) {
          return { ...resultBase, goalLeaseRequired, decision: 'unknown', reason: 'Lease token validation is available only at mutation dispatch' };
        }
        const lease = await this.services.goals.validateGoalLease(this.actor, { goalId: goalLease.goalId, leaseToken: goalLease.leaseToken });
        if (!lease.ok || (mutationWorkspaceId !== undefined && lease.value.workspaceId !== mutationWorkspaceId)
          || lease.value.leaseGeneration !== goalLease.leaseGeneration) {
          return { ...resultBase, goalLeaseRequired, decision: 'deny', reason: lease.ok ? 'Goal lease workspace or generation mismatch' : lease.error.message };
        }
      }
      if (assessment.mutationDecision.kind !== 'read' && mutationWorkspaceId !== undefined
        && ENGINEERING_GUARDED_MUTATION_TOOLS.has(name) && !isInformationalCommandInvocation(name, assessment.activeRoutedInput)) {
        const admission = await resolveEngineeringAdmission(this.services, this.actor, mutationWorkspaceId, name,
          assessment.activeRoutedInput, engineeringTask, goalLease, fullBypass);
        if (!admission.ok) return { ...resultBase, goalLeaseRequired, decision: 'deny', reason: admission.error.message };
      }
      const scoped = fullBypass ? { ok: true } : bindCommandExecutionToActiveWorkspace(name, assessment.activeRoutedInput, assessment.activeWorkspaceScope);
      if (!scoped.ok) return { ...resultBase, goalLeaseRequired, decision: 'deny', reason: 'message' in scoped ? scoped.message : 'Invalid command scope' };
      if (!assessment.policyAllowsScopedDestructive && assessment.hostApprovalRequired && this.hostMutationApprovalProvider === undefined) {
        return { ...resultBase, goalLeaseRequired, decision: 'deny', reason: 'Host exact-action approval is unavailable for this mutation' };
      }
      const needsApproval = !assessment.policyAllowsScopedDestructive
        && (assessment.permissionDecision === 'ASK' || assessment.hostApprovalRequired);
      return { ...resultBase, goalLeaseRequired, decision: needsApproval ? 'ask' : 'allow', reason: assessment.mutationDecision.reason };
    } catch {
      return { ...base, decision: 'unknown', reason: 'The host could not observe all required admission policy' };
    }
  }

  private async routeInputToActiveWorkspace(input: unknown): Promise<unknown> {
    if (!isRecord(input) || this.activeWorkspaceScopesProvider === undefined) return input;
    const absolutePaths = absoluteWorkspaceScopePaths(input);
    if (absolutePaths.length === 0) return input;
    try {
      const scopes = await this.activeWorkspaceScopesProvider();
      const matched = commonActiveWorkspaceScope(scopes, absolutePaths);
      if (matched === null || readExplicitWorkspaceId(input) === matched.workspaceId) return input;
      return { ...input, workspaceId: matched.workspaceId };
    } catch {
      return input;
    }
  }

  private async resolveActiveWorkspaceScope(workspaceId?: string): Promise<WorkspaceScope | null> {
    try {
      if (this.activeWorkspaceScopesProvider !== undefined) {
        const scopes = await this.activeWorkspaceScopesProvider();
        if (workspaceId === undefined) return scopes[0] ?? null;
        return scopes.find((scope) => scope.workspaceId === workspaceId) ?? null;
      }
      const scope = await this.activeWorkspaceScopeProvider();
      return workspaceId === undefined || scope?.workspaceId === workspaceId ? scope : null;
    } catch { return null; }
  }

  private async executeWithinResponseBudget(
    tool: McpToolDefinition,
    input: unknown,
    authorization: InvocationAuthorization,
    parentSignal?: AbortSignal,
    goalId?: string,
    callId?: string,
    leaseGeneration?: number,
    internal?: McpInternalInvocationContext,
  ): Promise<BudgetedToolExecution> {
    const controller = new AbortController();
    const registration = goalId === undefined || callId === undefined || this.services.goalRequestCancellation === undefined
      ? undefined
      : this.services.goalRequestCancellation.register(goalId, callId, controller, leaseGeneration);
    let timer: ReturnType<typeof setTimeout> | undefined;
    let settled = false;
    let deadlineExceeded = false;
    let onParentAbort: (() => void) | undefined;
    let operation: Promise<McpToolResponse> | undefined;
    let registrationReleased = false;
    let recipeCancellationSnapshot: (() => unknown) | undefined;
    const cancellationResponse = (message: string): McpToolResponse => recipeCancellationSnapshot === undefined
      ? mapError(appError('PROCESS_TIMEOUT', message, true))
      : mapResult(ok(recipeCancellationSnapshot()));
    const releaseRegistration = (): void => {
      if (registrationReleased) return;
      registrationReleased = true;
      registration?.release();
    };
    try {
      const response = await new Promise<McpToolResponse>((resolve, reject) => {
        const finish = (response: McpToolResponse): void => {
          if (settled) return;
          settled = true;
          resolve(response);
        };
        onParentAbort = (): void => {
          deadlineExceeded = true;
          controller.abort();
          finish(cancellationResponse(`MCP tool ${tool.name} was cancelled because its parent request ended; cancellation was requested, but an underlying operation may still be finishing. Check task/process status before retrying.`));
        };
        if (parentSignal?.aborted) {
          onParentAbort();
          return;
        }
        if (registration?.accepted === false) {
          finish(mapError(appError('CONFLICT', `MCP tool ${tool.name} was cancelled because its durable goal is already cancelled`, true)));
          releaseRegistration();
          return;
        }
        parentSignal?.addEventListener('abort', onParentAbort, { once: true });
        const responseBudgetMs = this.maxToolDurationMs;
        if (responseBudgetMs !== null) {
          timer = setTimeout(() => {
            deadlineExceeded = true;
            controller.abort();
            finish(cancellationResponse(`MCP tool ${tool.name} exceeded the ${Math.ceil(responseBudgetMs / 1000)}s response budget; cancellation was requested, but an underlying operation may still be finishing. Check task/process status before retrying.`));
          }, responseBudgetMs);
        }
        try {
          operation = tool.execute(input, controller.signal, authorization, tool.name === 'recipe_run'
            ? { ...internal, recipeCancellation: { register(snapshot): void { recipeCancellationSnapshot = snapshot; } } }
            : internal).then(mapResult);
        } catch (error: unknown) {
          releaseRegistration();
          reject(error);
          return;
        }
        void operation.then(releaseRegistration, releaseRegistration);
        void operation.then(finish, reject);
      });
      return {
        response,
        ...(deadlineExceeded && operation !== undefined ? { deferredSettlement: operation.then(() => undefined, () => undefined) } : {}),
      };
    } finally {
      if (timer !== undefined) clearTimeout(timer);
      if (onParentAbort !== undefined) parentSignal?.removeEventListener('abort', onParentAbort);
      if (operation === undefined) releaseRegistration();
    }
  }
}

function legacyDeletePolicy(enabled: boolean): DestructiveAutoApprovalPolicy {
  if (!enabled) return DEFAULT_DESTRUCTIVE_AUTO_APPROVAL_POLICY;
  return { ...DEFAULT_DESTRUCTIVE_AUTO_APPROVAL_POLICY, approvals: { ...DEFAULT_DESTRUCTIVE_AUTO_APPROVAL_POLICY.approvals, delete_file: true } };
}

function normalizeToolResponseBudget(value: number | undefined): number | null {
  return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : DEFAULT_MCP_TOOL_RESPONSE_BUDGET_MS;
}

function normalizeActivityWorkspaceResolver(services: McpApplicationServices, actor: FileActor): (cwd: string) => Promise<string | undefined> {
  return async (cwd: string): Promise<string | undefined> => {
    const infoPort = services.workspaceInfo;
    if (infoPort?.list === undefined || !isAbsoluteActivityPath(cwd)) return undefined;
    try {
      const listed = await infoPort.list(actor);
      if (!listed.ok || !Array.isArray(listed.value)) return undefined;
      let best: { readonly workspaceId: string; readonly score: number } | undefined;
      for (const entry of listed.value) {
        if (!isRecord(entry)) continue;
        const workspaceId = readTrimmedString(entry.id);
        if (workspaceId === undefined) continue;
        const roots = [readTrimmedString(entry.realRootPath), readTrimmedString(entry.rootPath)].filter((value): value is string => value !== undefined);
        for (const root of roots) {
          if (!activityPathContains(root, cwd)) continue;
          const score = normalizedActivityPath(root).length;
          if (best === undefined || score > best.score) best = { workspaceId, score };
        }
      }
      return best?.workspaceId;
    } catch { return undefined; }
  };
}

function withActivityWorkspaceId(input: unknown, workspaceId: string | undefined): unknown {
  if (workspaceId === undefined || !isRecord(input) || readExplicitWorkspaceId(input) !== undefined) return input;
  return { ...input, workspaceId };
}

function isAbsoluteActivityPath(value: string): boolean { return path.win32.isAbsolute(value) || path.posix.isAbsolute(value); }

// win32.isAbsolute also accepts /tmp, so it cannot select a path dialect.
function workspacePathApi(value: string): typeof path.win32 {
  return /^[A-Za-z]:[\\/]/.test(value) || value.startsWith('\\\\') || value.startsWith('//') ? path.win32 : path.posix;
}

function activityPathContains(root: string, candidate: string): boolean {
  const api = workspacePathApi(root);
  if (workspacePathApi(candidate) !== api) return false;
  const relative = api.relative(api.resolve(root), api.resolve(candidate));
  return relativePathStaysWithin(api, relative);
}

function normalizedActivityPath(value: string): string {
  const api = workspacePathApi(value);
  const resolved = api.resolve(value);
  const normalized = resolved.replace(/[\\/]+$/, '') || api.parse(resolved).root;
  return api === path.win32 ? normalized.toLowerCase() : normalized;
}

function readTrimmedString(value: unknown): string | undefined { return typeof value === 'string' && value.trim().length > 0 ? value.trim() : undefined; }
function isRecord(value: unknown): value is Record<string, unknown> { return typeof value === 'object' && value !== null && !Array.isArray(value); }
function rememberBounded(map: Map<string, string>, key: string, value: string, max: number): void {
  if (map.has(key)) map.delete(key);
  map.set(key, value);
  while (map.size > max) {
    const oldest = map.keys().next().value;
    if (typeof oldest !== 'string') break;
    map.delete(oldest);
  }
}


function firstAbsoluteActivityPath(input: Readonly<Record<string, unknown>>): string | undefined {
  return absoluteWorkspaceScopePaths(input)[0];
}

function absoluteWorkspaceScopePaths(input: Readonly<Record<string, unknown>>): string[] {
  const paths: string[] = [];
  for (const key of [
    'cwd', 'path', 'target', 'database', 'filePath', 'targetPath', 'sourcePath', 'destinationPath',
    'file_path', 'target_path', 'output_path', 'source_path', 'destination_path', 'initial_directory',
  ]) {
    const value = readTrimmedString(input[key]);
    if (value !== undefined && isAbsoluteActivityPath(value)) paths.push(value);
  }
  if (Array.isArray(input.files)) {
    for (const entry of input.files) {
      if (!isRecord(entry)) continue;
      const value = readTrimmedString(entry.path);
      if (value !== undefined && isAbsoluteActivityPath(value)) paths.push(value);
    }
  }
  if (Array.isArray(input.merge_paths)) {
    for (const entry of input.merge_paths) {
      const value = readTrimmedString(entry);
      if (value !== undefined && isAbsoluteActivityPath(value)) paths.push(value);
    }
  }
  return paths;
}

function commonActiveWorkspaceScope(scopes: readonly WorkspaceScope[], candidates: readonly string[]): WorkspaceScope | null {
  if (candidates.length === 0) return null;
  let common: WorkspaceScope | null = null;
  for (const candidate of candidates) {
    const matched = mostSpecificActiveWorkspaceScope(scopes, candidate);
    if (matched === null) return null;
    if (common !== null && common.workspaceId !== matched.workspaceId) return null;
    common = matched;
  }
  return common;
}

function mostSpecificActiveWorkspaceScope(scopes: readonly WorkspaceScope[], candidate: string): WorkspaceScope | null {
  const matches = scopes
    .filter((scope) => isAbsoluteActivityPath(scope.rootPath) && activityPathContains(scope.rootPath, candidate))
    .sort((left, right) => normalizedActivityPath(right.rootPath).length - normalizedActivityPath(left.rootPath).length);
  return matches[0] ?? null;
}

type ActiveWorkspaceScopeOptions = Pick<ToolRegistryOptions, 'activeWorkspaceScopeProvider' | 'activeWorkspaceScopesProvider' | 'activeProjectProvider'>;
function normalizeActiveWorkspaceScopeProvider(options: ActiveWorkspaceScopeOptions): () => Promise<WorkspaceScope | null> {
  if (options.activeWorkspaceScopeProvider !== undefined) return async (): Promise<WorkspaceScope | null> => options.activeWorkspaceScopeProvider!();
  if (options.activeProjectProvider !== undefined) return async (): Promise<WorkspaceScope | null> => options.activeProjectProvider!();
  return async (): Promise<WorkspaceScope | null> => null;
}

function normalizeActiveWorkspaceScopesProvider(options: ActiveWorkspaceScopeOptions): (() => Promise<readonly WorkspaceScope[]>) | undefined {
  if (options.activeWorkspaceScopesProvider === undefined) return undefined;
  return async (): Promise<readonly WorkspaceScope[]> => {
    const scopes = await options.activeWorkspaceScopesProvider!();
    const seen = new Set<string>();
    return scopes.filter((scope) => {
      if (scope === null || typeof scope.workspaceId !== 'string' || typeof scope.rootPath !== 'string') return false;
      if (seen.has(scope.workspaceId)) return false;
      seen.add(scope.workspaceId);
      return true;
    });
  };
}

const NATIVE_ACTIVE_SCOPE_TOOLS = new Set(['dom_cdp', 'office', 'audio', 'screen_record', ...OFFICE_SEMANTIC_TOOL_NAMES]);
const COMMAND_EXECUTION_TOOLS = new Set(['shell', 'wsl_exec', 'process_start']);
const WORKSPACE_COMMAND_TOOLS = new Set([...COMMAND_EXECUTION_TOOLS, 'task_create']);
export const SCHEDULED_CONTINUATION_FENCED_TOOLS = new Set([
  'engineering_build_artifact', 'engineering_complete_build', 'engineering_upload_worker',
  'workspace_register', 'write_file', 'apply_patch', 'edit_file', 'move_file', 'copy_file', 'delete_file',
  'restore_deleted_file', 'restore_checkpoint', 'lsp_rename', 'git', 'git_clone_safe', 'git_clone_cancel', 'shell', 'wsl_exec',
  'process_start', 'process_stop', 'project_dev', 'project_test', 'project_lint', 'project_typecheck', 'project_build',
  'verify_incremental', 'codex_run', 'codex_stop', 'agent_swarm_run', 'git_worktree_spawn', 'git_worktree_remove', 'self_heal_apply',
  'computer_use', 'dom_cdp', 'accessibility', 'input_event', 'ui_target_action', 'window',
  'clipboard', 'file_dialog', 'notification', 'web_fetch', 'scheduler',
  'office', 'audio', 'screen_record', 'docx_merge', 'office_ppt', ...OFFICE_SEMANTIC_TOOL_NAMES,
  'task_create', 'benchmark_run', 'recipe_run', 'debug_attach', 'debug_step',
  ...AUTOMATION_TOOL_NAMES.filter((name) => AUTOMATION_MUTATION_TOOL_NAMES.has(name)),
]);
const WORKSPACE_WRITER_LEASE_CONTROL_TOOLS = new Set([
  'workspace_writer_lease_acquire', 'workspace_writer_lease_status',
  'workspace_writer_lease_renew', 'workspace_writer_lease_release',
]);
const GOAL_AND_CONTINUATION_CONTROL_TOOLS = new Set<string>([
  ...GOAL_TOOL_NAMES,
  ...SCHEDULED_CONTINUATION_TOOL_NAMES,
]);
const ENGINEERING_GUARDED_MUTATION_TOOLS = new Set([
  'write_file', 'apply_patch', 'edit_file', 'move_file', 'copy_file', 'delete_file', 'restore_deleted_file', 'restore_checkpoint',
  'lsp_rename', 'git', 'git_clone_safe', 'git_clone_cancel', 'shell', 'wsl_exec', 'process_start', 'process_stop',
  'project_dev', 'project_test', 'project_lint', 'project_typecheck', 'project_build', 'verify_incremental',
  'codex_run', 'codex_stop', 'agent_swarm_run', 'git_worktree_spawn', 'git_worktree_remove', 'self_heal_apply', 'task_create', 'benchmark_run', 'recipe_run', 'debug_attach', 'debug_step',
]);
const ENGINEERING_LIGHTWEIGHT_MUTATION_TOOLS = new Set([
  'write_file', 'apply_patch', 'edit_file', 'move_file', 'copy_file',
]);
const approvalEnvelopeSchema = z.boolean();
const GOAL_MUTATION_HEARTBEAT_MS = 10_000;

function withToolEnvelopes(tool: McpToolDefinition): McpToolDefinition {
  return withApprovalEnvelope(withEngineeringTaskEnvelope(withGoalLeaseEnvelope(withWorkspaceWriterLeaseEnvelope(tool))));
}

function withApprovalEnvelope(tool: McpToolDefinition): McpToolDefinition {
  const extendObjectSchema = (schema: z.ZodObject): z.ZodObject =>
    schema.safeExtend({ userConfirmed: approvalEnvelopeSchema.optional() });
  const inputSchema = tool.inputSchema instanceof z.ZodObject
    ? extendObjectSchema(tool.inputSchema)
    : tool.inputSchema instanceof z.ZodUnion
      ? z.union(tool.inputSchema.options.map((option) => {
        if (!(option instanceof z.ZodObject)) {
          throw new Error(`Tool ${tool.name} union input branches must use object schemas`);
        }
        return extendObjectSchema(option);
      }) as [z.ZodObject, z.ZodObject, ...z.ZodObject[]])
      : tool.inputSchema;
  if (inputSchema === tool.inputSchema) return tool;
  return {
    ...tool,
    inputSchema,
    parse(input: unknown): ReturnType<McpToolDefinition['parse']> {
      const rawConfirmation = isRecord(input) ? input.userConfirmed : undefined;
      const parsedConfirmation = rawConfirmation === undefined ? undefined : approvalEnvelopeSchema.safeParse(rawConfirmation);
      if (parsedConfirmation !== undefined && !parsedConfirmation.success) {
        return err(appError('INVALID_INPUT', 'userConfirmed is invalid'));
      }
      const parsed = tool.parse(stripUserConfirmationEnvelope(input));
      if (!parsed.ok || parsedConfirmation === undefined) return parsed;
      if (!isRecord(parsed.value)) return err(appError('INVALID_INPUT', 'Tool input must be an object'));
      return ok({ ...parsed.value, userConfirmed: parsedConfirmation.data });
    },
  };
}

function withEngineeringTaskEnvelope(tool: McpToolDefinition): McpToolDefinition {
  if (!ENGINEERING_GUARDED_MUTATION_TOOLS.has(tool.name)) return tool;
  const extendObjectSchema = (schema: z.ZodObject): z.ZodObject =>
    schema.safeExtend({ engineeringTask: engineeringTaskBindingSchema.optional() });
  const inputSchema = tool.inputSchema instanceof z.ZodObject
    ? extendObjectSchema(tool.inputSchema)
    : tool.inputSchema instanceof z.ZodUnion
      ? z.union(tool.inputSchema.options.map((option) => {
        if (!(option instanceof z.ZodObject)) {
          throw new Error(`Engineering-guarded tool ${tool.name} union input branches must use object schemas`);
        }
        return extendObjectSchema(option);
      }) as [z.ZodObject, z.ZodObject, ...z.ZodObject[]])
      : undefined;
  if (inputSchema === undefined) throw new Error(`Engineering-guarded tool ${tool.name} must use an object or object-union input schema`);
  return {
    ...tool,
    inputSchema,
    parse(input: unknown): ReturnType<McpToolDefinition['parse']> {
      const rawBinding = isRecord(input) ? input.engineeringTask : undefined;
      const parsedBinding = rawBinding === undefined ? undefined : engineeringTaskBindingSchema.safeParse(rawBinding);
      if (parsedBinding !== undefined && !parsedBinding.success) {
        return err(appError('INVALID_INPUT', 'engineeringTask is invalid'));
      }
      const parsed = tool.parse(stripEngineeringTaskEnvelope(input));
      if (!parsed.ok || parsedBinding === undefined) return parsed;
      if (!isRecord(parsed.value)) return err(appError('INVALID_INPUT', 'Engineering-guarded tool input must be an object'));
      return ok({ ...parsed.value, engineeringTask: parsedBinding.data });
    },
  };
}

function withWorkspaceWriterLeaseEnvelope(tool: McpToolDefinition): McpToolDefinition {
  if (WORKSPACE_WRITER_LEASE_CONTROL_TOOLS.has(tool.name)
    || GOAL_AND_CONTINUATION_CONTROL_TOOLS.has(tool.name)
    || (tool.permission === 'READ' && !SCHEDULED_CONTINUATION_FENCED_TOOLS.has(tool.name))) return tool;
  const extend = (schema: z.ZodObject): z.ZodObject =>
    schema.safeExtend({ writerLease: workspaceWriterLeaseProofSchema.optional() });
  const inputSchema = tool.inputSchema instanceof z.ZodObject
    ? extend(tool.inputSchema)
    : tool.inputSchema instanceof z.ZodUnion
      ? z.union(tool.inputSchema.options.map((entry) => {
        if (!(entry instanceof z.ZodObject)) throw new Error('Writer-fenced tool must have object input');
        return extend(entry);
      }) as [z.ZodObject, z.ZodObject, ...z.ZodObject[]])
      : undefined;
  if (inputSchema === undefined) throw new Error('Writer-fenced tool must have object input');
  return {
    ...tool, inputSchema,
    parse(input: unknown): ReturnType<McpToolDefinition['parse']> {
      const raw = isRecord(input) ? input.writerLease : undefined;
      const proof = raw === undefined ? undefined : workspaceWriterLeaseProofSchema.safeParse(raw);
      if (proof !== undefined && !proof.success) return err(appError('INVALID_INPUT', 'writerLease is invalid'));
      const parsed = tool.parse(stripWorkspaceWriterLeaseEnvelope(input));
      if (!parsed.ok || proof === undefined) return parsed;
      if (!isRecord(parsed.value)) return err(appError('INVALID_INPUT', 'Writer-fenced input must be an object'));
      return ok({ ...parsed.value, writerLease: proof.data });
    },
  };
}

function readWorkspaceWriterLeaseProof(input: unknown): WorkspaceWriterLeaseProof | undefined {
  if (!isRecord(input) || input.writerLease === undefined) return undefined;
  const proof = workspaceWriterLeaseProofSchema.safeParse(input.writerLease);
  return proof.success ? proof.data : undefined;
}

function withGoalLeaseEnvelope(tool: McpToolDefinition): McpToolDefinition {
  if (['engineering_build_artifact', 'engineering_complete_build', 'engineering_upload_worker'].includes(tool.name)) return tool;
  if (!SCHEDULED_CONTINUATION_FENCED_TOOLS.has(tool.name)) return tool;
  const extendObjectSchema = (schema: z.ZodObject): z.ZodObject =>
    schema.safeExtend({ goalLease: goalLeaseProofSchema.optional() });
  const inputSchema = tool.inputSchema instanceof z.ZodObject
    ? extendObjectSchema(tool.inputSchema)
    : tool.inputSchema instanceof z.ZodUnion
      ? z.union(tool.inputSchema.options.map((option) => {
        if (!(option instanceof z.ZodObject)) {
          throw new Error(`Fenced tool ${tool.name} union input branches must use object schemas`);
        }
        return extendObjectSchema(option);
      }) as [z.ZodObject, z.ZodObject, ...z.ZodObject[]])
      : undefined;
  if (inputSchema === undefined) throw new Error(`Fenced tool ${tool.name} must use an object or object-union input schema`);
  return {
    ...tool,
    inputSchema,
    parse(input: unknown): ReturnType<McpToolDefinition['parse']> {
      const rawGoalLease = isRecord(input) ? input.goalLease : undefined;
      const parsedGoalLease = rawGoalLease === undefined ? undefined : goalLeaseProofSchema.safeParse(rawGoalLease);
      if (parsedGoalLease !== undefined && !parsedGoalLease.success) {
        return err(appError('INVALID_INPUT', 'goalLease is invalid'));
      }
      const parsed = tool.parse(stripGoalLeaseEnvelope(input));
      if (!parsed.ok || parsedGoalLease === undefined) return parsed;
      if (!isRecord(parsed.value)) return err(appError('INVALID_INPUT', 'Fenced tool input must be an object'));
      return ok({ ...parsed.value, goalLease: parsedGoalLease.data });
    },
  };
}

function readGoalLeaseProof(input: unknown): GoalLeaseProof | undefined {
  if (!isRecord(input) || input.goalLease === undefined) return undefined;
  const parsed = goalLeaseProofSchema.safeParse(input.goalLease);
  return parsed.success ? parsed.data : undefined;
}

function bindInvocationToGoal(name: string, input: unknown, goalLease: GoalLeaseProof | undefined): Result<unknown> {
  if (goalLease === undefined) return ok(input);
  if (AUTOMATION_MUTATION_TOOL_NAMES.has(name)
    && (!isRecord(input) || input.goalId !== goalLease.goalId || input.leaseToken !== goalLease.leaseToken)) {
    return err(appError('CONFLICT', `${name} goalId and leaseToken must match goalLease`, true));
  }
  if (name === 'task_create' && isRecord(input)) {
    if (input.goalId !== undefined && input.goalId !== goalLease.goalId) {
      return err(appError('CONFLICT', 'task_create goalId must match goalLease.goalId', true));
    }
    return ok(input.goalId === undefined ? { ...input, goalId: goalLease.goalId } : input);
  }
  return ok(input);
}

function readEngineeringTaskBinding(input: unknown): EngineeringTaskBinding | undefined {
  if (!isRecord(input) || input.engineeringTask === undefined) return undefined;
  const parsed = engineeringTaskBindingSchema.safeParse(input.engineeringTask);
  return parsed.success ? parsed.data : undefined;
}

function stripEngineeringTaskEnvelope(input: unknown): unknown {
  if (!isRecord(input) || !Object.prototype.hasOwnProperty.call(input, 'engineeringTask')) return input;
  return Object.fromEntries(Object.entries(input).filter(([key]) => key !== 'engineeringTask'));
}

function stripWorkspaceWriterLeaseEnvelope(input: unknown): unknown {
  if (!isRecord(input) || !Object.prototype.hasOwnProperty.call(input, 'writerLease')) return input;
  return Object.fromEntries(Object.entries(input).filter(([key]) => key !== 'writerLease'));
}

function stripGoalLeaseEnvelope(input: unknown): unknown {
  if (!isRecord(input) || !Object.prototype.hasOwnProperty.call(input, 'goalLease')) return input;
  return Object.fromEntries(Object.entries(input).filter(([key]) => key !== 'goalLease'));
}

function stripUserConfirmationEnvelope(input: unknown): unknown {
  if (!isRecord(input) || !Object.prototype.hasOwnProperty.call(input, 'userConfirmed')) return input;
  return Object.fromEntries(Object.entries(input).filter(([key]) => key !== 'userConfirmed'));
}

async function resolveEngineeringAdmission(
  services: McpApplicationServices,
  actor: FileActor,
  workspaceId: string,
  toolName: string,
  toolInput: unknown,
  engineeringTask: EngineeringTaskBinding | undefined,
  goalLease: GoalLeaseProof | undefined,
  fullBypass = false,
): Promise<Result<void>> {
  if (services.engineeringPreparation === undefined || services.goals === undefined) return ok(undefined);
  if (fullBypass && engineeringTask === undefined) return ok(undefined);
  if (engineeringTask !== undefined && 'objective' in engineeringTask) {
    const preparedTask = await services.engineeringPreparation.prepare(workspaceId, engineeringTask.objective, engineeringTask.scopedPath);
    if (!preparedTask.ok) return err(preparedTask.error);
    if (actor.sessionId !== undefined && engineeringTask.sessionId !== actor.sessionId) {
      return err(appError('ENGINEERING_PREFLIGHT_REQUIRED', 'The prepared Engineering task belongs to a different MCP session. Prepare the task again in this session before mutation.', true));
    }
    if (engineeringTask.policyDigest !== preparedTask.value.policy.policyDigest) {
      return err(appError('ENGINEERING_POLICY_CHANGED', 'The prepared Engineering task policy is stale. Re-run engineering_prepare_task before mutation.', true));
    }
    if (engineeringTask.primaryTaskKind !== preparedTask.value.workflow.primaryTaskKind
      || engineeringTask.riskTier !== preparedTask.value.workflow.riskTier
      || engineeringTask.deliveryScope !== preparedTask.value.workflow.deliveryScope) {
      return err(appError('ENGINEERING_PREFLIGHT_REQUIRED', 'The prepared Engineering task classification is stale. Re-run engineering_prepare_task before mutation.', true));
    }
    if (!preparedTask.value.policy.enabled) {
      // A caller-selected non-coding objective must not disable admission for
      // a mutation in a workspace where coding work is still protected.
      if (ENGINEERING_LIGHTWEIGHT_MUTATION_TOOLS.has(toolName) && !isCodingMutation(toolName, toolInput)) return ok(undefined);
      const codingPolicy = await services.engineeringPreparation.prepare(workspaceId, `Modify software code through ${toolName}`);
      if (!codingPolicy.ok) return err(codingPolicy.error);
      if (codingPolicy.value.policy.enabled) {
        return err(appError('ENGINEERING_PREFLIGHT_REQUIRED', 'This mutation needs a coding Engineering task. Prepare the actual software task before mutation.', true));
      }
      return ok(undefined);
    }
    if (!engineeringMutationWithinScope(engineeringTask.scopedPath, toolName, toolInput)) {
      return err(appError('ENGINEERING_PREFLIGHT_REQUIRED', 'Mutation target is outside the prepared Engineering task scope. Re-prepare the task for the affected path.', true));
    }
    const lightweight = preparedTask.value.workflow.riskTier === 'low'
      && preparedTask.value.workflow.deliveryScope === 'local'
      && (preparedTask.value.workflow.primaryTaskKind === 'docs' || preparedTask.value.workflow.primaryTaskKind === 'maintenance');
    const lightweightRoute = ENGINEERING_LIGHTWEIGHT_MUTATION_TOOLS.has(toolName) && !isCodingMutation(toolName, toolInput);
    if (!lightweight || !lightweightRoute) {
      return err(appError('ENGINEERING_PREFLIGHT_REQUIRED', 'This Engineering task or mutation target requires a durable Engineering task. Call engineering_start_task and retry with its durable engineeringTask binding.', true));
    }
    return ok(undefined);
  }
  if (engineeringTask === undefined && goalLease !== undefined) {
    const validated = await services.goals.validateGoalLease(actor, { goalId: goalLease.goalId, leaseToken: goalLease.leaseToken });
    if (validated.ok && validated.value.engineering !== undefined) {
      engineeringTask = {
        goalId: validated.value.goalId,
        policyDigest: validated.value.engineering.policyDigest,
        goalRevision: validated.value.revision,
        userIntentRevision: validated.value.userIntentRevision,
        ...(validated.value.engineering.scopedPath === undefined ? {} : { scopedPath: validated.value.engineering.scopedPath }),
        ...(actor.sessionId === undefined ? {} : { sessionId: actor.sessionId }),
      };
    }
  }
  if (engineeringTask === undefined) {
    const prepared = await services.engineeringPreparation.prepare(workspaceId, `Modify software code through ${toolName}`);
    if (!prepared.ok) return err(prepared.error);
    if (!prepared.value.policy.enabled) return ok(undefined);
    return err(appError(
      'ENGINEERING_PREFLIGHT_REQUIRED',
      'Engineering Harness is active for this coding workspace. Call engineering_prepare_task first; lightweight work may use its prepared binding, while substantive work must call engineering_start_task.',
      true,
    ));
  }
  if (!('goalId' in engineeringTask)) {
    return err(appError('ENGINEERING_PREFLIGHT_REQUIRED', 'This prepared task cannot be used as a durable Engineering task binding. Call engineering_start_task.', true));
  }
  if (goalLease === undefined || goalLease.goalId !== engineeringTask.goalId) {
    return err(appError('ENGINEERING_PREFLIGHT_REQUIRED', 'A durable Engineering mutation requires the current goalLease returned by engineering_start_task.', true));
  }
  const validated = await services.goals.validateGoalLease(actor, { goalId: engineeringTask.goalId, leaseToken: goalLease.leaseToken });
  if (!validated.ok) return err(validated.error);
  const selected = validated.value;
  if (selected.workspaceId !== workspaceId || selected.status !== 'active') {
    return err(appError('ENGINEERING_PREFLIGHT_REQUIRED', 'The supplied Engineering task does not match an active goal in this workspace.', true));
  }
  if (selected.leaseGeneration !== goalLease.leaseGeneration) {
    return err(appError('ENGINEERING_PREFLIGHT_REQUIRED', 'The supplied Engineering goalLease generation is stale. Reacquire the goal before mutation.', true));
  }
  if (selected.engineering === undefined) {
    return err(appError('ENGINEERING_PREFLIGHT_REQUIRED', 'The selected goal is not an Engineering Harness task.', true));
  }
  if (engineeringTask.policyDigest !== selected.engineering.policyDigest) {
    return err(appError('ENGINEERING_POLICY_CHANGED', 'The supplied Engineering task policy digest is stale. Re-prepare and reconcile the task before mutation.', true));
  }
  if (engineeringTask.goalRevision !== selected.revision || engineeringTask.userIntentRevision !== selected.userIntentRevision) {
    return err(appError('ENGINEERING_PREFLIGHT_REQUIRED', 'The Engineering task binding is stale for the current goal revision. Use the binding returned by the latest checkpoint, or call run_goal with the existing goal key to refresh it.', true));
  }
  if (actor.sessionId !== undefined && engineeringTask.sessionId !== actor.sessionId) {
    return err(appError('ENGINEERING_PREFLIGHT_REQUIRED', 'The Engineering task binding belongs to a different MCP session. Re-run engineering_start_task in this session before mutation.', true));
  }
  if (engineeringTask.scopedPath !== selected.engineering.scopedPath) {
    return err(appError('ENGINEERING_PREFLIGHT_REQUIRED', 'The Engineering task binding scope is stale. Re-run engineering_start_task before mutation.', true));
  }
  if (!engineeringMutationWithinScope(selected.engineering.scopedPath, toolName, toolInput)) {
    return err(appError('ENGINEERING_PREFLIGHT_REQUIRED', 'Mutation target is outside the durable Engineering task scope. Re-prepare and reconcile the task for the affected path.', true));
  }
  const prepared = await services.engineeringPreparation.prepare(workspaceId, selected.objective, selected.engineering.scopedPath);
  if (!prepared.ok) return err(prepared.error);
  if (!prepared.value.policy.enabled) {
    // A repository engineering.mode=off applies to new preparation only. An
    // already-active durable Engineering task keeps its stored policy/gates
    // until it reaches a terminal state. User-controlled opt-out disables the
    // Harness admission layer immediately; rolling goalLease fencing remains
    // independently authoritative later in the registry pipeline.
    return ok(undefined);
  }
  if (selected.engineering.policyDigest !== prepared.value.policy.policyDigest) {
    return err(appError('ENGINEERING_POLICY_CHANGED', 'Engineering policy changed since this task was prepared. Re-run engineering_start_task to reconcile affected gates before mutation.', true));
  }
  return ok(undefined);
}

function engineeringMutationWithinScope(scopedPath: string | undefined, toolName: string, input: unknown): boolean {
  if (scopedPath === undefined || !isRecord(input)) return true;
  const targets: string[] = [];
  const add = (value: unknown): void => { if (typeof value === 'string') targets.push(value); };
  if (['write_file', 'edit_file', 'delete_file', 'restore_deleted_file', 'lsp_rename'].includes(toolName)) add(input.path);
  else if (toolName === 'move_file' || toolName === 'copy_file') {
    add(input.sourcePath);
    add(input.destinationPath);
  } else if (toolName === 'apply_patch' && Array.isArray(input.files)) {
    for (const file of input.files) if (isRecord(file)) add(file.path);
  }
  // Opaque commands have no trustworthy file target at this layer. The scope
  // check covers path-bearing first-party mutations; other routes stay advisory.
  if (targets.length === 0) return true;
  const normalize = (value: string): string | undefined => {
    const slashed = value.replaceAll('\\', '/');
    if (path.posix.isAbsolute(slashed) || path.win32.isAbsolute(value)) return undefined;
    const normalized = path.posix.normalize(slashed);
    return normalized === '..' || normalized.startsWith('../') ? undefined : normalized;
  };
  const scope = normalize(scopedPath);
  return scope !== undefined && targets.every((target) => {
    const normalized = normalize(target);
    return normalized !== undefined && (scope === '.' || normalized === scope || normalized.startsWith(`${scope}/`));
  });
}

function startWorkspaceWriterLeaseHeartbeat(
  service: NonNullable<McpApplicationServices['workspaceWriterLease']>,
  workspaceId: string,
  callId: string,
  generation: number,
): () => Promise<void> {
  let closed = false;
  let pending = false;
  const timer = setInterval(() => {
    if (closed || pending) return;
    pending = true;
    void service.heartbeat(workspaceId, callId, generation)
      .catch(() => undefined)
      .finally(() => { pending = false; });
  }, 10_000);
  timer.unref?.();
  return async (): Promise<void> => {
    if (closed) return;
    closed = true;
    clearInterval(timer);
    await service.end(workspaceId, callId, generation);
  };
}

function startGoalMutationFenceHeartbeat(
  service: NonNullable<McpApplicationServices['goalMutationFence']>,
  callId: string,
  leaseGeneration: number,
): () => Promise<void> {
  let closed = false;
  let heartbeatInFlight = false;
  const timer = setInterval(() => {
    if (closed || heartbeatInFlight) return;
    heartbeatInFlight = true;
    void service.heartbeat(callId, leaseGeneration)
      .catch(() => undefined)
      .finally(() => { heartbeatInFlight = false; });
  }, GOAL_MUTATION_HEARTBEAT_MS);
  timer.unref?.();
  return async (): Promise<void> => {
    if (closed) return;
    closed = true;
    clearInterval(timer);
    await service.end(callId);
  };
}

type CommandScopeBinding = { readonly ok: true; readonly value: unknown } | { readonly ok: false; readonly message: string };
function bindCommandExecutionToActiveWorkspace(toolName: string, input: unknown, activeWorkspaceScope: WorkspaceScope | null): CommandScopeBinding {
  const commandTool = toolName === 'shell' || toolName === 'wsl_exec' || toolName === 'process_start';
  const nativePathTool = NATIVE_ACTIVE_SCOPE_TOOLS.has(toolName);
  if ((!commandTool && !nativePathTool) || activeWorkspaceScope === null || !isRecord(input)) return { ok: true, value: input };
  if (commandTool && toolName !== 'process_start') {
    const operation = readTrimmedString(input.operation) ?? 'run';
    if (operation !== 'run') return { ok: true, value: input };
  }
  const rootPath = readTrimmedString(activeWorkspaceScope.rootPath);
  if (rootPath === undefined) return { ok: false, message: 'Host active workspace root is invalid' };
  const pathApi = workspacePathApi(rootPath);
  if (!pathApi.isAbsolute(rootPath)) return { ok: false, message: 'Host active workspace root is invalid' };
  const normalizedRoot = pathApi.resolve(rootPath);
  if (nativePathTool) {
    const metadata = isRecord(input.metadata) ? input.metadata : {};
    return { ok: true, value: { ...input, metadata: { ...metadata, [CAPABILITY_ACTIVE_WORKSPACE_ROOT_METADATA_KEY]: normalizedRoot } } };
  }
  const requestedCwd = input.cwd === undefined ? undefined : readTrimmedString(input.cwd);
  if (input.cwd !== undefined && requestedCwd === undefined) return { ok: false, message: 'Command working directory is invalid' };
  const normalizedCwd = requestedCwd === undefined ? normalizedRoot : pathApi.resolve(normalizedRoot, requestedCwd);
  const insideActiveWorkspace = scopePathContains(pathApi, normalizedRoot, normalizedCwd);
  if (toolName === 'process_start') return { ok: true, value: { ...input, cwd: normalizedCwd } };
  const metadata = isRecord(input.metadata) ? input.metadata : {};
  if (!insideActiveWorkspace) {
    const unscopedMetadata = { ...metadata };
    delete unscopedMetadata[CAPABILITY_ACTIVE_WORKSPACE_ROOT_METADATA_KEY];
    return { ok: true, value: { ...input, cwd: normalizedCwd, metadata: unscopedMetadata } };
  }
  return { ok: true, value: { ...input, cwd: normalizedCwd, metadata: { ...metadata, [CAPABILITY_ACTIVE_WORKSPACE_ROOT_METADATA_KEY]: normalizedRoot } } };
}

function scopePathContains(pathApi: typeof path.win32, root: string, candidate: string): boolean {
  const caseInsensitive = pathApi === path.win32;
  const normalizedRoot = caseInsensitive ? root.toLowerCase() : root;
  const normalizedCandidate = caseInsensitive ? candidate.toLowerCase() : candidate;
  return relativePathStaysWithin(pathApi, pathApi.relative(normalizedRoot, normalizedCandidate));
}

function relativePathStaysWithin(pathApi: typeof path.win32, relative: string): boolean {
  if (relative === '') return true;
  if (pathApi.isAbsolute(relative)) return false;
  const [firstSegment] = relative.split(pathApi.sep);
  return firstSegment !== '..';
}

function summarizeMutationForApproval(toolName: string, input: unknown, activeWorkspaceScope: WorkspaceScope | null): string {
  if (!isRecord(input)) return `tool = ${toolName}`;
  const lines = [`tool = ${toolName}`];
  if (toolName === 'mcp_call') {
    appendApprovalValue(lines, 'server', readTrimmedString(input.server));
    appendApprovalValue(lines, 'childTool', readTrimmedString(input.tool));
    lines.push(`arguments = ${stableRedactedJson(input.arguments ?? {})}`);
    lines.push('WARNING: child server controls its own filesystem/network scope.');
    return boundedApprovalSummary(lines);
  }
  if (toolName === 'codex_run') {
    appendApprovalValue(lines, 'workspaceRoot', activeWorkspaceScope?.rootPath);
    appendApprovalValue(lines, 'instruction', typeof input.instruction === 'string' ? input.instruction : undefined);
    lines.push('WARNING: workspace-write child agent execution is opaque and is not covered by Recovery Trash.');
    return boundedApprovalSummary(lines);
  }
  if (toolName === 'agent_swarm_run') {
    appendApprovalValue(lines, 'operation', readTrimmedString(input.operation));
    appendApprovalValue(lines, 'workspaceRoot', activeWorkspaceScope?.rootPath);
    if (Array.isArray(input.tasks)) {
      const taskIds = input.tasks.flatMap((entry) => isRecord(entry) && readTrimmedString(entry.id) !== undefined ? [readTrimmedString(entry.id)!] : []);
      lines.push(`launchCount = ${taskIds.length}`);
      if (taskIds.length > 0) lines.push(`taskIds = ${JSON.stringify(taskIds)}`);
    }
    lines.push('WARNING: this consumes explicitly enabled Codex quota; v6.0.0 enforces read-only child sandboxes.');
    return boundedApprovalSummary(lines);
  }
  const projectKind = projectCommandKind(toolName);
  if (projectKind !== undefined) {
    lines.push(`projectCommand = ${projectKind}`);
    const approvedCommand = readApprovedProjectCommand(input);
    appendApprovalValue(lines, 'executable', approvedCommand?.executable);
    if (approvedCommand !== undefined) lines.push(`arguments = ${JSON.stringify(approvedCommand.args)}`);
    lines.push('WARNING: project-owned script body is opaque and is not covered by Recovery Trash.');
    return boundedApprovalSummary(lines);
  }
  appendApprovalValue(lines, 'operation', readTrimmedString(input.operation) ?? readTrimmedString(input.action));
  appendApprovalValue(lines, 'cwd', readTrimmedString(input.cwd));
  appendApprovalValue(lines, 'executable', readTrimmedString(input.executable));
  const argumentsValue = readStringArray(input.arguments) ?? readStringArray(input.args);
  if (argumentsValue !== undefined) lines.push(`arguments = ${JSON.stringify(argumentsValue)}`);
  for (const key of ['path', 'sourcePath', 'destinationPath', 'targetPath', 'file_path', 'output_path'] as const) appendApprovalValue(lines, key, readTrimmedString(input[key]));
  if (Array.isArray(input.files)) {
    const paths = input.files.flatMap((entry) => isRecord(entry) && readTrimmedString(entry.path) !== undefined ? [readTrimmedString(entry.path)!] : []);
    if (paths.length > 0) lines.push(`paths = ${JSON.stringify(paths)}`);
  }
  return boundedApprovalSummary(lines);
}

function boundedApprovalSummary(lines: readonly string[]): string {
  return redactApprovalSummary(lines.join('\n')).slice(0, MAX_APPROVAL_SUMMARY_LENGTH);
}

function appendApprovalValue(lines: string[], label: string, value: string | undefined): void { if (value !== undefined) lines.push(`${label} = ${value}`); }
function readStringArray(value: unknown): readonly string[] | undefined { return Array.isArray(value) && value.every((entry) => typeof entry === 'string') ? value : undefined; }
function redactApprovalSummary(value: string): string {
  return value
    .replace(/(\bauthorization\s*[:=]\s*bearer\s+)[^\s"']+/gi, '$1[redacted]')
    .replace(/\b(token|secret|password|api[_-]?key|private[_-]?key)\s*[:=]\s*[^\s"']+/gi, '$1=[redacted]');
}

function stableRedactedJson(value: unknown): string {
  return JSON.stringify(stableRedactedValue(value));
}

function stableRedactedValue(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(stableRedactedValue);
  if (!isRecord(value)) return value;
  const result: Record<string, unknown> = {};
  for (const key of Object.keys(value).sort()) {
    result[key] = isSensitiveApprovalKey(key) ? '[redacted]' : stableRedactedValue(value[key]);
  }
  return result;
}

function isSensitiveApprovalKey(key: string): boolean {
  const normalized = key.toLowerCase().replace(/[^a-z0-9]/g, '');
  return normalized === 'authorization'
    || normalized === 'token'
    || normalized === 'secret'
    || normalized === 'password'
    || normalized === 'apikey'
    || normalized === 'privatekey';
}

function readApprovedProjectCommand(input: Record<string, unknown>): CommandSpec | undefined {
  const value = input.__lnwjudApprovedProjectCommand;
  if (!isRecord(value)) return undefined;
  const executable = readTrimmedString(value.executable);
  const args = readStringArray(value.args);
  return executable === undefined || args === undefined ? undefined : { executable, args };
}

function projectCommandKind(toolName: string): ProjectCommandKind | undefined {
  if (toolName === 'project_dev') return 'dev';
  if (toolName === 'project_test') return 'test';
  if (toolName === 'project_lint') return 'lint';
  if (toolName === 'project_typecheck') return 'typecheck';
  if (toolName === 'project_build') return 'build';
  return undefined;
}

function prohibitedInvocationReason(toolName: string, input: unknown): string | undefined {
  if (!isRecord(input)) return undefined;
  if (toolName === 'git') {
    const args = readStringArray(input.args);
    return args === undefined ? 'Git arguments are invalid' : prohibitedAgentGitInvocationReason(args);
  }
  if (toolName === 'process_start') {
    const executable = readTrimmedString(input.executable);
    const args = readStringArray(input.args);
    if (executable !== undefined && args !== undefined) return prohibitedAgentCommandReason(executable, args);
    return 'Process executable or arguments are invalid';
  }
  if ((toolName === 'shell' || toolName === 'wsl_exec') && (readTrimmedString(input.operation) ?? 'run') === 'run' && input.dry_run !== true) {
    const executable = readTrimmedString(input.executable);
    const args = readStringArray(input.arguments);
    if (executable !== undefined && args !== undefined) return prohibitedAgentCommandReason(executable, args);
  }
  return undefined;
}

function isInformationalCommandInvocation(toolName: string, input: unknown): boolean {
  if (!isRecord(input)) return false;
  if (toolName === 'git') {
    const args = readStringArray(input.args) ?? [];
    return isProvablyReadOnlyGitInvocation(args);
  }
  if (toolName === 'shell' || toolName === 'wsl_exec' || toolName === 'process_start') {
    const executable = typeof input.executable === 'string' ? input.executable.trim() : '';
    const args = readStringArray(input.arguments) ?? readStringArray(input.args) ?? [];
    const basename = executable.replaceAll('\\', '/').split('/').at(-1)?.toLowerCase().replace(/\.(?:exe|cmd|bat|com)$/i, '') ?? '';
    if (basename === 'echo' || basename === 'where' || basename === 'which' || basename === 'pwd') return true;
    if (basename === 'cmd' && args.length >= 2 && args[0]?.toLowerCase() === '/c' && args[1]?.toLowerCase() === 'echo') return true;
    if (args.length === 1 && ['--version', '-v', '-V', '--help', '-h', 'version', 'help'].includes(args[0]!.toLowerCase())) return true;
    if (basename === 'git') return isProvablyReadOnlyGitInvocation(args);
    if (basename === 'corepack' && args.length >= 2 && ['--version', '-v', '-V', '--help', '-h', 'version'].includes(args[args.length - 1]!.toLowerCase())) return true;
    if (basename === 'gh') {
      const lower = args.map((arg) => arg.toLowerCase());
      if (lower.length >= 2 && ['run', 'issue', 'pr', 'release', 'workflow'].includes(lower[0]!) && ['list', 'view', 'status', 'watch'].includes(lower[1]!)) return true;
    }
    if (basename === 'codegraph') {
      const lower = args.map((arg) => arg.toLowerCase());
      if (lower.length >= 1 && ['explore', 'search', 'symbols', 'status', 'help', '--help', '-h'].includes(lower[0]!)) return true;
    }
  }
  return false;
}

const LOCAL_MUTATION_TOOLS = new Set(['write_file', 'apply_patch', 'edit_file', 'move_file', 'copy_file', 'delete_file', 'restore_deleted_file', 'restore_recovery_item', 'restore_checkpoint', 'git', 'shell', 'wsl_exec', 'process_start', 'process_stop', 'codex_run', 'codex_stop', 'agent_swarm_run', 'office', 'office_ppt', 'docx_merge', 'git_worktree_spawn', 'git_worktree_remove', 'self_heal_apply', 'debug_attach', 'debug_step', ...OFFICE_SEMANTIC_TOOL_NAMES]);
const LOCAL_OUTPUT_REPLACEMENT_TOOLS = new Set(['audio', 'screen_record']);
function requiresActiveWorkspaceScope(toolName: string, decision: MutationPolicyDecision): boolean {
  return decision.kind !== 'read' && (LOCAL_MUTATION_TOOLS.has(toolName) || (decision.kind === 'replace' && LOCAL_OUTPUT_REPLACEMENT_TOOLS.has(toolName)));
}
function requiresNativePathScope(toolName: string, input: unknown): boolean {
  if (!NATIVE_ACTIVE_SCOPE_TOOLS.has(toolName) || !isRecord(input)) return false;
  for (const key of ['file_path', 'target_path', 'output_path', 'source_path', 'image_path'] as const) {
    if (readTrimmedString(input[key]) !== undefined) return true;
  }
  return Array.isArray(input.merge_paths) && input.merge_paths.some((entry) => readTrimmedString(entry) !== undefined);
}
function commandExecutionLeavesActiveWorkspace(toolName: string, input: unknown, activeWorkspaceScope: WorkspaceScope | null): boolean {
  if (!COMMAND_EXECUTION_TOOLS.has(toolName) || activeWorkspaceScope === null || !isRecord(input)) return false;
  if (toolName !== 'process_start' && (readTrimmedString(input.operation) ?? 'run') !== 'run') return false;
  const cwd = readTrimmedString(input.cwd);
  const root = readTrimmedString(activeWorkspaceScope.rootPath);
  if (cwd === undefined || root === undefined) return false;
  const pathApi = workspacePathApi(root);
  if (!pathApi.isAbsolute(cwd)) return false;
  return !scopePathContains(pathApi, pathApi.resolve(root), pathApi.resolve(cwd));
}
function isDestructiveMutation(decision: MutationPolicyDecision): boolean { return decision.kind === 'replace' || decision.kind === 'delete' || decision.kind === 'opaque_mutation'; }
const ALWAYS_CONFIRM_MUTATION_TOOLS = new Set([
  'codex_run', 'codex_stop', 'agent_swarm_run', 'cancel_goal', 'cancel_scheduled_continuation', 'mcp_call', 'web_fetch', 'scheduler',
  'office', 'office_ppt', 'docx_merge', ...OFFICE_SEMANTIC_TOOL_NAMES, 'dom_cdp', 'computer_use',
  'accessibility', 'input_event', 'ui_target_action', 'window', 'clipboard',
  'audio', 'screen_record',
]);

function requiresAlwaysConfirmation(toolName: string, decision: MutationPolicyDecision): boolean {
  if (decision.kind === 'read') return false;
  if (decision.kind === 'delete') return true;
  if (ALWAYS_CONFIRM_MUTATION_TOOLS.has(toolName)) return true;
  if (decision.kind !== 'opaque_mutation') return false;
  const reason = decision.reason.toLowerCase();
  if (reason.includes('outside the host active project')) return true;
  if (!reason.startsWith('command-risk:')) return false;
  return /delete|remove|discard|destructive|encoded|dynamically constructed|force|purge|clean|reset|restore|\brm\b|in-place|truncate|shred|overwrite/.test(reason);
}

function requiresProfileMutationConfirmation(toolName: string, decision: MutationPolicyDecision, profile: PermissionProfile): boolean {
  if (profile.name === 'full' || profile.name === 'custom') return requiresAlwaysConfirmation(toolName, decision);
  return requiresMutationConfirmation(decision);
}

function createInvocationAuthorization(input: {
  readonly fullBypass: boolean;
  readonly hostApprovalRequired: boolean;
  readonly policyAllowsScopedDestructive: boolean;
  readonly explicitUserConfirmation: boolean;
}): InvocationAuthorization {
  let source: InvocationAuthorizationSource = 'profile';
  if (input.fullBypass) source = 'full_bypass';
  else if (input.policyAllowsScopedDestructive) source = 'scoped_policy';
  else if (input.hostApprovalRequired) source = 'host_approval';
  else if (input.explicitUserConfirmation) source = 'explicit_user';
  return {
    mode: input.fullBypass ? 'full_bypass' : 'standard',
    applicationApproved: true,
    bypassApplicationAuthorization: input.fullBypass,
    source,
  };
}
function readExplicitWorkspaceId(input: unknown): string | undefined {
  if (typeof input !== 'object' || input === null || !('workspaceId' in input)) return undefined;
  const value = (input as { workspaceId?: unknown }).workspaceId;
  return typeof value === 'string' && value.trim().length > 0 ? value : undefined;
}
function readWorkspaceId(input: unknown): string {
  if (typeof input === 'object' && input !== null && 'workspaceId' in input) {
    const value = (input as { workspaceId?: unknown }).workspaceId;
    if (typeof value === 'string' && value.trim().length > 0) return value;
  }
  return 'system';
}
function readErrorCode(response: McpToolResponse): string | undefined { return readErrorField(response, 'code'); }
function readErrorMessage(response: McpToolResponse): string | undefined { return readErrorField(response, 'message'); }
function readErrorField(response: McpToolResponse, field: 'code' | 'message'): string | undefined {
  const content = response.structuredContent;
  if (typeof content !== 'object' || content === null || !('error' in content)) return undefined;
  const error = (content as { error?: unknown }).error;
  if (typeof error !== 'object' || error === null || !(field in error)) return undefined;
  const value = (error as Record<string, unknown>)[field];
  return typeof value === 'string' ? value : undefined;
}
