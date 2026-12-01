import { spawn, type ChildProcess } from 'node:child_process';
import { createHash } from 'node:crypto';
import { lstat, readFile, stat } from 'node:fs/promises';
import path from 'node:path';
import { createRequire } from 'node:module';
import { PathExecutableResolver } from './executable-resolver.js';
import { toWindowsSpawnInvocation } from './windows-spawn.js';
import { serviceEndpointFailure, serviceResponseFailure } from './windows-native-rpc-failure.js';
import type { WindowsContainedLaunch, WindowsContainedLaunchInput } from './windows-contained-launch.js';

export interface NativeAttemptBinding {
  readonly taskId: string; readonly reservationId: string; readonly attemptId: string; readonly generation: number;
  readonly requestDigest: string; readonly ownerClientId: string; readonly ownerSessionId: string; readonly workspaceId: string;
}
export interface WindowsNativeAuthorityConfiguration {
  readonly helper: { readonly executable: string; readonly sha256: string; readonly buildId: string };
  readonly pin: { readonly modulePath: string; readonly sha256: string };
  /** Legacy composition metadata; never used as process authority. */
  readonly profileDirectory?: string;
  readonly workerModulePath?: string;
  readonly workerModuleSha256?: string;
}
export type WindowsNativeAuthorityConfig = WindowsNativeAuthorityConfiguration;
interface StaleTunnelAliasCleanupLocation {
  readonly stateRoot: string;
  readonly alias: 'lnwjud';
  readonly profileDirectory: string;
}
export type StaleTunnelAliasCleanupRequest = StaleTunnelAliasCleanupLocation & ({
  readonly recoveryOnly: true;
} | {
  readonly recoveryOnly?: false;
  readonly expectedTunnelId: string;
  readonly expectedPid: number;
  readonly expectedAliasesSha256: string;
  readonly expectedProcessesSha256: string;
});
export interface StopOwnedTunnelRequest {
  readonly stateRoot: string;
  readonly alias: 'lnwjud';
  readonly profileDirectory: string;
  readonly clientPath: string;
  readonly expectedTunnelId: string;
  readonly expectedPid: number;
  readonly expectedAliasesSha256: string;
  readonly expectedProcessesSha256: string;
}
export type NativeProcessObservation =
  | { readonly state: 'launch_not_started'; readonly binding: NativeAttemptBinding }
  | { readonly state: 'running'; readonly binding: NativeAttemptBinding; readonly targetPid: number }
  | { readonly state: 'terminal_verified'; readonly binding: NativeAttemptBinding; readonly outcome: 'completed' | 'cancelled' | 'timed_out' | 'interrupted'; readonly exitCode: number; readonly activeProcesses: 0 }
  | { readonly state: 'termination_unknown'; readonly binding: NativeAttemptBinding; readonly reason: string };
export type NativeControlCommand = 'prepare_import' | 'publish_import' | 'inspect_publication';
export type NativeControlObservation =
  | { readonly state: 'control_verified'; readonly binding: NativeAttemptBinding; readonly command: NativeControlCommand; readonly result: unknown }
  | { readonly state: 'termination_unknown'; readonly binding: NativeAttemptBinding; readonly reason: string };

export interface NativeServiceProcessOperation {
  readonly kind: 'run_process'; readonly executable: string; readonly args: readonly string[]; readonly cwd: string;
  readonly timeoutMs: number; readonly windowsVerbatimArguments: boolean; readonly environment: Readonly<Record<string, string>>;
  readonly maximumOutputBytes: number;
}
export interface NativeOutputCursor { readonly stdoutOffset: number; readonly stderrOffset: number }
export type NativeOutputRead =
  | { readonly state: 'unavailable'; readonly binding: NativeAttemptBinding; readonly reason: string }
  | {
    readonly state: 'available'; readonly binding: NativeAttemptBinding;
    readonly stdout: Buffer; readonly stderr: Buffer; readonly stdoutTruncated: boolean; readonly stderrTruncated: boolean;
    readonly complete: boolean; readonly nextCursor: NativeOutputCursor; readonly finalCursor: NativeOutputCursor | null;
    readonly persistence: { readonly state: 'persisted' } | { readonly state: 'unavailable'; readonly reason: string };
  };
export interface NativeAttemptHandle {
  readonly binding: NativeAttemptBinding;
  observe(): Promise<NativeProcessObservation>;
  cancel(): Promise<NativeProcessObservation>;
  abortBeforeDispatch(): Promise<NativeProcessObservation>;
  readOutput(cursor: NativeOutputCursor): Promise<NativeOutputRead>;
}
export interface NativeProcessSubmission { readonly handle: NativeAttemptHandle; readonly observation: NativeProcessObservation }
export interface NativeProcessRequest {
  readonly binding: NativeAttemptBinding; readonly executable: string; readonly args: readonly string[]; readonly cwd: string;
  readonly timeoutMs: number; readonly windowsVerbatimArguments?: boolean; readonly environment?: NodeJS.ProcessEnv;
  readonly maximumOutputBytes?: number; readonly signal?: AbortSignal;
}
export type WindowsContainmentRpcRequest = ({ readonly protocol: 3; readonly identity: NativeAttemptBinding } & (
  | { readonly command: 'prepare' | 'run'; readonly operation: NativeServiceProcessOperation; readonly reservationKey?: string; readonly operationDigest?: string }
  | { readonly command: 'inspect' | 'cancel' | 'register_managed_writer' }
  | { readonly command: 'recover_after_reboot'; readonly recordedAt: string }
  | { readonly command: 'read_output'; readonly outputCursor?: NativeOutputCursor }
  | ({ readonly command: 'abort'; readonly reservationKey: string } & (
    | { readonly operation: NativeServiceProcessOperation; readonly operationDigest?: never }
    | { readonly operationDigest: string; readonly operation?: never }))
  | { readonly command: 'control'; readonly controlCommand: NativeControlCommand; readonly controlRequest: unknown }
  | { readonly command: 'inspect_control'; readonly controlCommand: NativeControlCommand }
)) | { readonly protocol: 3; readonly command: 'mcp_child' | 'mcp_close_connection'; readonly connection: NativeAttemptBinding }
  | { readonly protocol: 3; readonly command: 'mcp_close_child'; readonly connection: NativeAttemptBinding; readonly identity: NativeAttemptBinding }
  | WindowsUpdateServiceRequest;

export type WindowsUpdateServiceRequest = { readonly protocol: 3 } & (
  | { readonly command: 'update_capabilities'; readonly update: Record<string, never> }
  | { readonly command: 'update_enroll'; readonly update: { readonly packageDirectory: string } }
  | { readonly command: 'update_prepare'; readonly update: {
    readonly packageDirectory: string; readonly requestId: string;
    readonly tunnel: { readonly enabled: boolean; readonly wasConnected: boolean; readonly profileDigest: string };
  } }
  | { readonly command: 'update_execute' | 'update_abort'; readonly update: { readonly transactionId: string; readonly challenge: string } }
  | { readonly command: 'update_status'; readonly update: { readonly transactionId: string } }
  | { readonly command: 'update_boot'; readonly update: { readonly launchId: string; readonly challenge: string } }
  | { readonly command: 'update_health'; readonly update: {
    readonly transactionId: string; readonly challenge: string; readonly version: string; readonly dataGenerationId: string;
    readonly tunnelConnected: boolean; readonly profileDigest: string; readonly migrationReady: boolean; readonly runtimeReady: boolean;
  } }
);
export interface WindowsContainmentServiceClient {
  request<T = unknown>(request: WindowsContainmentRpcRequest): Promise<T>;
  inspectUpdateStartup?(): Promise<unknown>;
  startWatcher(child: ChildProcess, identity: NativeAttemptBinding): Promise<void>;
}
export type WindowsUpdateStartupDisposition =
  | { readonly kind: 'unmanaged'; readonly reason: 'MANUAL_INSTALLATION' }
  | { readonly kind: 'held'; readonly reason: string };
interface AttemptLocation { readonly directory?: string; readonly binding: NativeAttemptBinding }
const BINDING_FIELDS = ['taskId', 'reservationId', 'attemptId', 'generation', 'requestDigest', 'ownerClientId', 'ownerSessionId', 'workspaceId'] as const;
const REGISTERED_SERVICE_PHASE = 6;
const MAX_RPC_BYTES = 1024 * 1024;

export function createWindowsNativeAuthority(configuration: WindowsNativeAuthorityConfiguration, client?: WindowsContainmentServiceClient): WindowsNativeAuthority {
  return new WindowsNativeAuthority(configuration, client);
}

/** Host-created authority. Process state and terminal proof come only from the installed SCM service. */
export class WindowsNativeAuthority {
  private readonly client: WindowsContainmentServiceClient;
  private readonly injectedClient: boolean;
  private readonly submissions = new Map<string, { readonly binding: NativeAttemptBinding; readonly fingerprint: string; readonly promise: Promise<NativeProcessSubmission> }>();
  public constructor(public readonly configuration: WindowsNativeAuthorityConfiguration, client?: WindowsContainmentServiceClient) {
    if (!path.isAbsolute(configuration.helper.executable)
      || !/^[a-f0-9]{64}$/i.test(configuration.helper.sha256) || configuration.helper.buildId !== 'lnwjud-containment-v2'
      || !path.isAbsolute(configuration.pin.modulePath) || !/^[a-f0-9]{64}$/i.test(configuration.pin.sha256)) throw new Error('NATIVE_TRUST_CONFIG_INVALID');
    this.injectedClient = client !== undefined;
    this.client = client ?? new ProcessWindowsContainmentServiceClient(configuration);
  }
  public get config(): WindowsNativeAuthorityConfiguration { return this.configuration; }

  public requestUpdate(request: WindowsUpdateServiceRequest): Promise<unknown> {
    return this.client.request(request);
  }

  public async inspectUpdateStartup(): Promise<WindowsUpdateStartupDisposition> {
    try {
      const result = await this.client.inspectUpdateStartup?.();
      if (isRecord(result) && Object.keys(result).length === 2) {
        if (result.kind === 'unmanaged' && result.reason === 'MANUAL_INSTALLATION') {
          return { kind: 'unmanaged', reason: 'MANUAL_INSTALLATION' };
        }
        if (result.kind === 'held' && typeof result.reason === 'string' && /^[A-Z][A-Z0-9_]{0,127}$/.test(result.reason)) {
          return { kind: 'held', reason: result.reason };
        }
      }
    } catch { /* An unreadable footprint cannot authorize writable startup. */ }
    return { kind: 'held', reason: 'UPDATE_STARTUP_INSPECTION_UNAVAILABLE' };
  }

  public async clearStaleTunnelAlias(request: StaleTunnelAliasCleanupRequest): Promise<void> {
    if (process.platform !== 'win32') throw new Error('TUNNEL_STALE_WINDOWS_REQUIRED');
    const payload = Buffer.from(JSON.stringify(request), 'utf8');
    if (payload.length > 16 * 1024) throw new Error('TUNNEL_STALE_REQUEST_TOO_LARGE');
    const pinned = await pinVerifiedHelper(this.configuration);
    const child = spawn(this.configuration.helper.executable, ['clear-stale-tunnel-alias'], {
      windowsHide: true, shell: false, env: helperEnvironment(), stdio: ['pipe', 'pipe', 'pipe'],
    });
    let complete = false;
    try {
      const output: Buffer[] = [];
      let outputBytes = 0;
      let overflow = false;
      child.stdout.on('data', (chunk: Buffer) => {
        outputBytes += chunk.length;
        if (outputBytes > 16 * 1024) { overflow = true; child.kill(); return; }
        output.push(Buffer.from(chunk));
      });
      child.stderr.resume();
      const completion = childCompletion(child, 15_000);
      child.stdin.on('error', (): void => undefined);
      child.stdin.end(payload);
      const exitCode = await completion;
      complete = true;
      if (overflow || outputBytes === 0) throw new Error('TUNNEL_STALE_RESPONSE_INVALID');
      const result: unknown = JSON.parse(Buffer.concat(output).toString('utf8'));
      if (!isRecord(result)) throw new Error('TUNNEL_STALE_RESPONSE_INVALID');
      if (exitCode !== 0 || result.ok !== true) {
        throw new Error(typeof result.error === 'string' && /^TUNNEL_STALE_[A-Z_]+$/.test(result.error)
          ? result.error : 'TUNNEL_STALE_CLEANUP_FAILED');
      }
      if (request.recoveryOnly === true && result.recovered === false) return;
      if (typeof result.processesSha256 !== 'string' || !/^[a-f0-9]{64}$/i.test(result.processesSha256)
        || typeof result.aliasesSha256 !== 'string' || !/^[a-f0-9]{64}$/i.test(result.aliasesSha256)) {
        throw new Error('TUNNEL_STALE_RESPONSE_INVALID');
      }
    } finally {
      if (!complete) child.kill();
      pinned.close();
    }
  }

  /** Stops only the positively identified lnwjud alias process through the pinned local helper. */
  public async stopOwnedTunnel(request: StopOwnedTunnelRequest): Promise<void> {
    if (process.platform !== 'win32') throw new Error('TUNNEL_STOP_WINDOWS_REQUIRED');
    if (request.alias !== 'lnwjud' || !path.isAbsolute(request.stateRoot) || !path.isAbsolute(request.profileDirectory)
      || !path.isAbsolute(request.clientPath) || !/^tunnel_[A-Za-z0-9_-]{8,128}$/.test(request.expectedTunnelId)
      || !Number.isSafeInteger(request.expectedPid) || request.expectedPid <= 0
      || !/^[a-f0-9]{64}$/i.test(request.expectedAliasesSha256) || !/^[a-f0-9]{64}$/i.test(request.expectedProcessesSha256)) {
      throw new Error('TUNNEL_STOP_REQUEST_INVALID');
    }
    const payload = Buffer.from(JSON.stringify(request), 'utf8');
    if (payload.length > 16 * 1024) throw new Error('TUNNEL_STOP_REQUEST_TOO_LARGE');
    const pinned = await pinVerifiedHelper(this.configuration);
    const child = spawn(this.configuration.helper.executable, ['stop-owned-tunnel'], {
      windowsHide: true, shell: false, env: helperEnvironment(), stdio: ['pipe', 'pipe', 'pipe'],
    });
    let complete = false;
    try {
      const output: Buffer[] = [];
      let outputBytes = 0;
      let overflow = false;
      child.stdout.on('data', (chunk: Buffer) => {
        outputBytes += chunk.length;
        if (outputBytes > 16 * 1024) { overflow = true; child.kill(); return; }
        output.push(Buffer.from(chunk));
      });
      child.stderr.resume();
      const completion = childCompletion(child, 20_000);
      child.stdin.on('error', (): void => undefined);
      child.stdin.end(payload);
      const exitCode = await completion;
      complete = true;
      if (overflow || outputBytes === 0) throw new Error('TUNNEL_STOP_RESPONSE_INVALID');
      const result: unknown = JSON.parse(Buffer.concat(output).toString('utf8'));
      if (!isRecord(result)) throw new Error('TUNNEL_STOP_RESPONSE_INVALID');
      if (exitCode !== 0 || result.ok !== true) {
        throw new Error(typeof result.error === 'string' && /^TUNNEL_STOP_[A-Z_]+$/.test(result.error)
          ? result.error : 'TUNNEL_STOP_REFUSED');
      }
      if (result.stopped !== true
        || typeof result.aliasesSha256 !== 'string' || !/^[a-f0-9]{64}$/i.test(result.aliasesSha256)
        || result.aliasesSha256.toLowerCase() !== request.expectedAliasesSha256.toLowerCase()
        || typeof result.processesSha256 !== 'string' || !/^[a-f0-9]{64}$/i.test(result.processesSha256)
        || result.processesSha256.toLowerCase() === request.expectedProcessesSha256.toLowerCase()) {
        throw new Error('TUNNEL_STOP_RESPONSE_INVALID');
      }
    } finally {
      if (!complete) child.kill();
      pinned.close();
    }
  }

  public attachProcess(input: NativeAttemptBinding): NativeAttemptHandle {
    const binding = parseNativeAttemptBinding(input);
    if (binding === undefined) throw new Error('NATIVE_BINDING_INVALID');
    Object.freeze(binding);
    return Object.freeze({
      binding,
      observe: (): Promise<NativeProcessObservation> => this.inspect({ binding }),
      cancel: (): Promise<NativeProcessObservation> => this.cancel({ binding }),
      abortBeforeDispatch: (): Promise<NativeProcessObservation> => this.abortBeforeLaunch({ binding }),
      readOutput: (cursor: NativeOutputCursor): Promise<NativeOutputRead> => this.readAttemptOutput(binding, cursor),
    });
  }

  public async submitProcess(input: NativeProcessRequest): Promise<NativeProcessSubmission> {
    const handle = this.attachProcess(input.binding);
    const operation = processOperation(input);
    const fingerprint = createHash('sha256').update(JSON.stringify(operation)).digest('hex');
    const previous = this.submissions.get(handle.binding.attemptId);
    if (previous !== undefined) {
      if (!sameBinding(previous.binding, handle.binding) || previous.fingerprint !== fingerprint) return Promise.reject(new Error('NATIVE_ATTEMPT_CONFLICT'));
      return previous.promise;
    }
    const promise = this.submitOwnedAttempt(handle, operation, input.signal);
    this.submissions.set(handle.binding.attemptId, { binding: handle.binding, fingerprint, promise });
    return promise;
  }

  private async submitOwnedAttempt(handle: NativeAttemptHandle, operation: NativeServiceProcessOperation, signal?: AbortSignal): Promise<NativeProcessSubmission> {
    const identity = handle.binding;
    try {
      if (submissionAborted(signal)) return { handle, observation: await this.abortBeforeLaunch({ binding: identity, operation }) };
      const prepared = await this.client.request<unknown>({ protocol: 3, command: 'prepare', identity, reservationKey: 'global-managed-writers', operation });
      if (!isPreparedObservation(prepared, identity)) return { handle, observation: toObservation(prepared, identity) };
      if (submissionAborted(signal)) return { handle, observation: await this.abortBeforeLaunch({ binding: identity, operation }) };
      const result = await this.client.request<unknown>({ protocol: 3, command: 'run', identity, operation });
      return { handle, observation: toObservation(result, identity) };
    } catch (error: unknown) {
      if (error instanceof Error && /^(?:ATTEMPT_ID_CONFLICT|SERVICE_OPERATION_DIGEST_MISMATCH)$/.test(error.message)) throw error;
      return { handle, observation: unknown(identity, serviceFailureCode(error, 'NATIVE_SERVICE_SUBMISSION_UNRESOLVED')) };
    }
  }

  private async readAttemptOutput(binding: NativeAttemptBinding, cursor: NativeOutputCursor): Promise<NativeOutputRead> {
    if (!isOutputCursor(cursor)) return { state: 'unavailable', binding, reason: 'NATIVE_OUTPUT_CURSOR_INVALID' };
    const requested = { stdoutOffset: cursor.stdoutOffset, stderrOffset: cursor.stderrOffset };
    try {
      const value = await this.client.request<unknown>({ protocol: 3, command: 'read_output', identity: binding, outputCursor: requested });
      return parseAttemptOutput(value, binding, requested);
    } catch { return { state: 'unavailable', binding, reason: 'NATIVE_SERVICE_OUTPUT_UNAVAILABLE' }; }
  }

  public async prepare(input: Omit<WindowsContainedLaunchInput, 'authority' | 'binding'> & { readonly binding: NativeAttemptBinding }): Promise<WindowsContainedLaunch> {
    if (!path.isAbsolute(input.directory) || !path.isAbsolute(input.executable) || !path.isAbsolute(input.cwd)
      || !Number.isSafeInteger(input.timeoutMs) || input.timeoutMs < 1 || input.timeoutMs > 604_800_000
      || input.args.some((arg) => arg.includes('\0'))) throw new Error('NATIVE_PROCESS_REQUEST_INVALID');
    validateBinding(input.binding);
    const operation: NativeServiceProcessOperation = {
      kind: 'run_process', executable: input.executable, args: [...input.args], cwd: input.cwd,
      timeoutMs: input.timeoutMs, windowsVerbatimArguments: input.windowsVerbatimArguments === true,
      environment: definedEnvironment(input.environment ?? process.env),
      maximumOutputBytes: 128 * 1024,
    };
    const reservationKey = 'global-managed-writers';
    let pinned: ExecutablePin = { close: (): void => undefined };
    if (!this.injectedClient) pinned = await pinVerifiedHelper(this.config);
    let disposed = false;
    const releasePin = (): void => { if (disposed) return; disposed = true; pinned.close(); };
    try {
      const prepared = await this.client.request<unknown>({ protocol: 3, command: 'prepare', identity: input.binding, reservationKey, operation });
      if (!isPreparedObservation(prepared, input.binding)) throw new Error('NATIVE_SERVICE_PREPARE_UNVERIFIED');
      let connected = false;
      return {
        executable: this.config.helper.executable, args: ['service-watch', this.config.helper.sha256.toLowerCase()],
        environment: helperEnvironment(),
        connect: async (child): Promise<NativeProcessObservation> => {
          if (connected) throw new Error('NATIVE_ATTEMPT_ALREADY_CONNECTED');
          connected = true;
          try {
            await this.client.startWatcher(child, input.binding);
            const response = await this.client.request<unknown>({ protocol: 3, command: 'run', identity: input.binding, operation });
            const observation = toObservation(response, input.binding);
            if (observation.state === 'launch_not_started' || observation.state === 'termination_unknown') child.stdin?.end();
            return observation;
          } catch (error: unknown) {
            child.stdin?.destroy();
            // Never turn a failed/ambiguous native dispatch into terminal proof. Preserve
            // only service-issued symbolic error codes; OS errors may contain private paths.
            return unknown(input.binding, serviceFailureCode(error, 'NATIVE_SERVICE_START_UNRESOLVED'));
          } finally { releasePin(); }
        },
        inspect: () => this.inspect(input),
        cancel: () => this.cancel(input),
        abortBeforeLaunch: () => this.abortBeforeLaunch({ directory: input.directory, binding: input.binding, operation }),
        dispose: releasePin,
      };
    } catch (error) { releasePin(); throw error; }
  }

  public async inspect(input: AttemptLocation): Promise<NativeProcessObservation> {
    try {
      validateBinding(input.binding);
      return toObservation(await this.client.request<unknown>({ protocol: 3, command: 'inspect', identity: input.binding }), input.binding);
    } catch (error) {
      return unknown(input.binding, error instanceof Error && (error.message === 'SERVICE_ENDPOINT_PACKAGE_MISMATCH'
        || error.message === 'SERVICE_ENDPOINT_NOT_INSTALLED' || error.message === 'SERVICE_RECOVERY_NATIVE_EVIDENCE_MISSING')
        ? error.message : 'NATIVE_SERVICE_PROOF_UNAVAILABLE');
    }
  }

  /** Register the exact attempt in the protected service before publishing its application reservation. */
  public async registerManagedWriter(binding: NativeAttemptBinding): Promise<boolean | string> {
    try {
      validateBinding(binding);
      const value = await this.client.request({ protocol: 3, command: 'register_managed_writer', identity: binding });
      if (!isRecord(value) || value.phase !== REGISTERED_SERVICE_PHASE || value.reservationHeld !== false) return false;
      const identity = parseNativeAttemptBinding(value.identity);
      return identity !== undefined && sameBinding(identity, binding);
    } catch (error) {
      const reason = serviceFailureCode(error, 'NATIVE_SERVICE_REGISTRATION_UNVERIFIED');
      switch (reason) {
        case 'ATTEMPT_STORE_SIZE_LIMIT':
        case 'ATTEMPT_STORE_UNAVAILABLE':
        case 'ATTEMPT_STORE_CORRUPT':
        case 'ATTEMPT_ID_CONFLICT':
        case 'SERVICE_OWNER_MISMATCH':
        case 'SERVICE_MANAGED_WRITER_REGISTRATION_INVALID':
        case 'SERVICE_ENDPOINT_PACKAGE_MISMATCH':
        case 'SERVICE_ENDPOINT_NOT_INSTALLED':
          return reason;
        default:
          return false;
      }
    }
  }

  public async recoverAfterReboot(input: AttemptLocation & { readonly recordedAt: string }): Promise<NativeProcessObservation> {
    try {
      validateBinding(input.binding);
      if (!Number.isFinite(Date.parse(input.recordedAt)) || !input.recordedAt.endsWith('Z'))
        return unknown(input.binding, 'NATIVE_RECOVERY_TIME_INVALID');
      return toObservation(await this.client.request<unknown>({
        protocol: 3, command: 'recover_after_reboot', identity: input.binding, recordedAt: input.recordedAt,
      }), input.binding);
    } catch (error) {
      return unknown(input.binding, serviceFailureCode(error, 'NATIVE_RECOVERY_PROOF_UNAVAILABLE'));
    }
  }

  public async cancel(input: AttemptLocation): Promise<NativeProcessObservation> {
    try {
      validateBinding(input.binding);
      const initial = toObservation(await this.client.request<unknown>({ protocol: 3, command: 'cancel', identity: input.binding }), input.binding);
      if (initial.state === 'terminal_verified' || initial.state === 'launch_not_started') return initial;
      const deadline = Date.now() + 12_000;
      while (Date.now() < deadline) {
        const observation = await this.inspect(input);
        if (observation.state === 'terminal_verified' || observation.state === 'launch_not_started') return observation;
        await delay(50);
      }
    } catch { return unknown(input.binding, 'NATIVE_SERVICE_CANCEL_UNRESOLVED'); }
    return unknown(input.binding, 'NATIVE_TERMINATION_PROOF_UNAVAILABLE');
  }

  /** The service records an abort before preparation so a later prepare cannot replay the attempt. */
  public async abortBeforeLaunch(input: AttemptLocation & { readonly operation?: NativeServiceProcessOperation }): Promise<NativeProcessObservation> {
    try {
      validateBinding(input.binding);
      const request: WindowsContainmentRpcRequest = input.operation === undefined
        ? {
          protocol: 3, command: 'abort', identity: input.binding, reservationKey: 'global-managed-writers',
          operationDigest: input.binding.requestDigest.toLowerCase(),
        }
        : {
          protocol: 3, command: 'abort', identity: input.binding, reservationKey: 'global-managed-writers',
          operation: input.operation,
        };
      return toObservation(await this.client.request<unknown>(request), input.binding);
    } catch (error) { return unknown(input.binding, serviceFailureCode(error, 'NATIVE_PRELAUNCH_ABORT_UNVERIFIED')); }
  }

  public async control(input: AttemptLocation & { readonly command: NativeControlCommand; readonly request: unknown }): Promise<NativeControlObservation> {
    try {
      validateBinding(input.binding);
      const value = await this.client.request<unknown>({ protocol: 3, command: 'control', identity: input.binding,
        controlCommand: input.command, controlRequest: input.request });
      return toControlObservation(value, input.binding, input.command, isRecord(input.request) ? input.request.commit : undefined);
    } catch { return unknown(input.binding, 'NATIVE_SERVICE_CONTROL_UNVERIFIED'); }
  }
  public async inspectControl(input: AttemptLocation & { readonly command: NativeControlCommand }): Promise<NativeControlObservation> {
    try {
      validateBinding(input.binding);
      return toControlObservation(await this.client.request<unknown>({ protocol: 3, command: 'inspect_control', identity: input.binding,
        controlCommand: input.command }), input.binding, input.command);
    } catch { return unknown(input.binding, 'NATIVE_SERVICE_CONTROL_PROOF_UNAVAILABLE'); }
  }
}

class ProcessWindowsContainmentServiceClient implements WindowsContainmentServiceClient {
  public constructor(private readonly configuration: WindowsNativeAuthorityConfiguration) {}
  public request<T>(request: WindowsContainmentRpcRequest): Promise<T> {
    return this.invoke(request);
  }
  public async inspectUpdateStartup(): Promise<unknown> {
    try {
      const result = await this.invoke<unknown>({ protocol: 3, command: 'update_startup' });
      if (!isRecord(result) || Object.keys(result).length !== 2
        || result.kind !== 'unmanaged' || result.reason !== 'MANUAL_INSTALLATION') return result;
    } catch { /* Only a fresh local footprint can permit an unavailable service's manual installation. */ }
    return this.invoke({ protocol: 3, command: 'update_startup' }, 'update-startup-footprint');
  }
  private async invoke<T>(request: WindowsContainmentRpcRequest | { readonly protocol: 3; readonly command: 'update_startup' },
    command: 'service-rpc' | 'update-startup-footprint' = 'service-rpc'): Promise<T> {
    if (process.platform !== 'win32') throw new Error('NATIVE_WINDOWS_REQUIRED');
    const payload = Buffer.from(JSON.stringify(request), 'utf8');
    if (payload.length > MAX_RPC_BYTES) throw new Error('NATIVE_SERVICE_REQUEST_TOO_LARGE');
    const pinned = await pinVerifiedHelper(this.configuration);
    let child: ChildProcess;
    try {
      child = spawn(this.configuration.helper.executable, command === 'service-rpc'
        ? [command, this.configuration.helper.sha256.toLowerCase()] : [command], {
        windowsHide: true, shell: false, env: helperEnvironment(), stdio: ['pipe', 'pipe', 'pipe'],
      });
    } catch (error) { pinned.close(); throw error; }
    child.once('close', () => pinned.close());
    if (child.stdout === null) { child.kill(); throw new Error('NATIVE_SERVICE_STDOUT_UNAVAILABLE'); }
    const chunks: Buffer[] = [];
    let outputBytes = 0;
    let overflow = false;
    child.stdout.on('data', (chunk: Buffer) => {
      outputBytes += chunk.length;
      if (outputBytes > MAX_RPC_BYTES) { overflow = true; child.kill(); return; }
      chunks.push(Buffer.from(chunk));
    });
    child.stderr?.resume();
    let completed = false;
    try {
      // A Windows service process launch can incur antivirus/profile activation
      // latency. Bound run separately from short observation RPCs; failure
      // remains termination_unknown and never authorizes a duplicate launch.
      const completion = childCompletion(child, request.command === 'control' ? 120_000
        : ['run', 'mcp_close_child', 'mcp_close_connection'].includes(request.command) ? 40_000 : 15_000);
      const input = command === 'service-rpc' ? writePrivateFrame(child, payload, true) : Promise.resolve().then(() => {
        child.stdin?.on('error', () => undefined);
        child.stdin?.end();
      });
      const [exitCode] = await Promise.all([completion, input]);
      completed = true;
      if (overflow || outputBytes === 0) throw new Error('NATIVE_SERVICE_RPC_FAILED');
      const output = Buffer.concat(chunks, outputBytes);
      if (exitCode !== 0) throw new Error(serviceEndpointFailure(exitCode, output) ?? 'NATIVE_SERVICE_RPC_FAILED');
      const envelope: unknown = JSON.parse(output.toString('utf8'));
      if (command === 'update-startup-footprint') {
        if (!isRecord(envelope) || Object.keys(envelope).length !== 3 || envelope.protocol !== 3
          || !Object.hasOwn(envelope, 'kind') || !Object.hasOwn(envelope, 'reason')) throw new Error('NATIVE_SERVICE_RESPONSE_INVALID');
        return { kind: envelope.kind, reason: envelope.reason } as T;
      }
      if (!isRecord(envelope) || envelope.protocol !== 3 || typeof envelope.ok !== 'boolean') throw new Error('NATIVE_SERVICE_RESPONSE_INVALID');
      if (!envelope.ok) throw new Error(serviceResponseFailure(envelope.error));
      if (!Object.hasOwn(envelope, 'result')) throw new Error('NATIVE_SERVICE_RESPONSE_INVALID');
      return envelope.result as T;
    } finally { if (!completed) child.kill(); }
  }
  public startWatcher(child: ChildProcess, identity: NativeAttemptBinding): Promise<void> {
    const payload = Buffer.from(JSON.stringify({ protocol: 3, command: 'watch', identity }), 'utf8');
    if (payload.length > MAX_RPC_BYTES) return Promise.reject(new Error('NATIVE_SERVICE_REQUEST_TOO_LARGE'));
    return writePrivateFrame(child, payload, false);
  }
}

interface ExecutablePin { close(): void }
const requireNative = createRequire(import.meta.url);

export interface WindowsMcpStdioTarget {
  readonly command: string;
  readonly args?: readonly string[];
  readonly cwd?: string;
  readonly env?: Readonly<Record<string, string>>;
}
export interface WindowsMcpStdioLaunch {
  readonly containment: 'unisolated_same_user';
  readonly cleanupScope: 'owned_job' | 'local_resource';
  prepareChild(): Promise<WindowsMcpStdioChildLaunch>;
  closeOwnedConnection(): Promise<WindowsMcpCleanupResult>;
  release(): void;
}
export interface WindowsMcpCleanupResult {
  readonly scope: 'owned_job' | 'local_resource';
  readonly containment: 'unisolated_same_user';
  readonly writerDrainVerified: false;
}
export interface WindowsMcpStdioChildLaunch {
  readonly command: string;
  readonly args: readonly string[];
  readonly env: Readonly<Record<string, string>>;
  closeResource(child?: ChildProcess): Promise<WindowsMcpCleanupResult>;
}
export interface WindowsMcpStdioOwner {
  prepare(target: WindowsMcpStdioTarget): Promise<WindowsMcpStdioLaunch>;
}

export function createWindowsMcpStdioOwner(configuration: WindowsNativeAuthorityConfiguration, mode: 'ordinary_manual' | 'require_service' = 'ordinary_manual'): WindowsMcpStdioOwner {
  return {
    async prepare(target: WindowsMcpStdioTarget): Promise<WindowsMcpStdioLaunch> {
      if (process.platform !== 'win32') throw new Error('NATIVE_WINDOWS_REQUIRED');
      if (typeof target.command !== 'string' || target.command.trim().length === 0 || target.command.includes('\0'))
        throw new Error('MCP_TARGET_EXECUTABLE_UNAVAILABLE');
      const cwd = path.resolve(target.cwd ?? process.cwd());
      let cwdInfo;
      try { cwdInfo = await stat(cwd); } catch { throw new Error('MCP_TARGET_WORKING_DIRECTORY_UNAVAILABLE'); }
      if (!cwdInfo.isDirectory()) throw new Error('MCP_TARGET_WORKING_DIRECTORY_UNAVAILABLE');
      const environment = new Map<string, [string, string]>();
      for (const [key, value] of Object.entries(definedEnvironment(process.env))) {
        const normalized = key.toUpperCase();
        environment.set(normalized, [['PATH', 'PATHEXT'].includes(normalized) ? normalized : key, value]);
      }
      for (const [key, value] of Object.entries(target.env ?? {})) {
        if (typeof value !== 'string') throw new Error('MCP_TARGET_ENVIRONMENT_INVALID');
        const normalized = key.toUpperCase();
        environment.set(normalized, [['PATH', 'PATHEXT'].includes(normalized) ? normalized : key, value]);
      }
      const targetEnvironment = Object.fromEntries(environment.values());
      const environmentEntries = Object.entries(targetEnvironment);
      if (environmentEntries.length > 512 || environmentEntries.some(([key, value]) =>
        key.length === 0 || key.length > 32_000 || key.includes('=') || key.includes('\0') || value.includes('\0')))
        throw new Error('MCP_TARGET_ENVIRONMENT_INVALID');
      if (Object.keys(targetEnvironment).some((key) => key.toUpperCase() === 'LNWJUD_MCP_STDIO_PROXY_CONFIG'))
        throw new Error('MCP_PROXY_RESERVED_ENVIRONMENT_VARIABLE');
      if (!path.win32.isAbsolute(target.command) && /^[a-z]:/i.test(target.command))
        throw new Error('MCP_TARGET_EXECUTABLE_UNAVAILABLE');
      const commandRoot = path.win32.parse(target.command).root;
      const commandIsDriveOrUncQualified = commandRoot.length > 1;
      const command = /[\\/]/.test(target.command) && !commandIsDriveOrUncQualified
        ? path.win32.resolve(cwd, target.command)
        : target.command;
      const pathEntries = (targetEnvironment.PATH ?? '').split(path.win32.delimiter).filter(Boolean)
        .map((entry) => path.win32.resolve(cwd, entry));
      const pathEnvironment = { ...targetEnvironment, PATH: [cwd, ...pathEntries].join(path.win32.delimiter) };
      const resolved = await new PathExecutableResolver(pathEnvironment, 'win32').resolve(command);
      if (!resolved.ok) throw new Error('MCP_TARGET_EXECUTABLE_UNAVAILABLE');
      const extension = path.win32.extname(resolved.value).toLowerCase();
      if (!['.exe', '.cmd', '.bat'].includes(extension)) throw new Error('MCP_TARGET_EXECUTABLE_UNAVAILABLE');
      const targetArgs = [...(target.args ?? [])];
      if (targetArgs.length > 512 || targetArgs.some((argument) => typeof argument !== 'string' || argument.includes('\0')))
        throw new Error('MCP_TARGET_COMMAND_UNAVAILABLE');
      const invocation = toWindowsSpawnInvocation(resolved.value, targetArgs, {}, 'win32');
      if (!invocation.ok) throw new Error('MCP_TARGET_COMMAND_UNAVAILABLE');
      const operation = {
        kind: 'run_mcp_stdio', executable: invocation.value.executable,
        args: [...invocation.value.args],
        cwd,
        environment: targetEnvironment,
        windowsVerbatimArguments: invocation.value.windowsVerbatimArguments === true,
        timeoutMs: 0, maximumOutputBytes: 0,
      };
      const request = JSON.stringify(operation);
      const requestCharacters = invocation.value.executable.length + cwd.length
        + invocation.value.args.reduce((total, argument) => total + argument.length + 1, 0)
        + environmentEntries.reduce((total, [key, value]) => total + key.length + value.length + 2, 0);
      if (requestCharacters >= 32_000) throw new Error('MCP_PROXY_CONFIGURATION_TOO_LARGE');
      if (Buffer.byteLength(request, 'utf8') > 64 * 1024) throw new Error('MCP_PROXY_CONFIGURATION_TOO_LARGE');
      const pinned = await pinVerifiedHelper(configuration);
      if (mode === 'ordinary_manual') {
        let closed = false;
        let released = false;
        const localRequest = JSON.stringify({ command: operation.executable, args: operation.args, cwd,
          environment: targetEnvironment, windowsVerbatimArguments: operation.windowsVerbatimArguments });
        const proof: WindowsMcpCleanupResult = Object.freeze({ scope: 'local_resource', containment: 'unisolated_same_user', writerDrainVerified: false });
        return {
          containment: 'unisolated_same_user', cleanupScope: 'local_resource',
          async prepareChild(): Promise<WindowsMcpStdioChildLaunch> {
            if (closed) throw new Error('MCP_LOCAL_CONNECTION_CLOSED');
            return {
              command: configuration.helper.executable, args: ['mcp-stdio-local-resource', configuration.helper.sha256.toLowerCase()],
              env: { ...helperEnvironment(), LNWJUD_MCP_STDIO_PROXY_CONFIG: localRequest },
              async closeResource(child?: ChildProcess): Promise<WindowsMcpCleanupResult> {
                if (child === undefined) return proof;
                if (child.exitCode !== null || child.signalCode !== null) {
                  if (child.exitCode === 0 && child.signalCode === null) return proof;
                  throw new Error('MCP_LOCAL_RESOURCE_UNVERIFIED');
                }
                child.stdin?.end();
                if (await childCompletion(child, 15_000) !== 0 || child.signalCode !== null) throw new Error('MCP_LOCAL_RESOURCE_UNVERIFIED');
                return proof;
              },
            };
          },
          async closeOwnedConnection(): Promise<WindowsMcpCleanupResult> { closed = true; return proof; },
          release(): void {
            if (released) return;
            if (!closed) throw new Error('MCP_LOCAL_CONNECTION_UNVERIFIED');
            released = true; pinned.close();
          },
        };
      }
      const client = new ProcessWindowsContainmentServiceClient(configuration);
      let owner: ChildProcess;
      try { owner = spawn(configuration.helper.executable, ['mcp-stdio-owner', configuration.helper.sha256.toLowerCase()], {
        windowsHide: true, shell: false, env: helperEnvironment(), stdio: ['pipe', 'pipe', 'pipe'],
      }); } catch (error) { pinned.close(); throw error; }
      let ownerClosed = false;
      let preparingFailed = false;
      owner.once('close', () => { ownerClosed = true; if (preparingFailed) pinned.close(); });
      owner.stderr?.resume();
      let connection: NativeAttemptBinding;
      try {
        [connection] = await Promise.all([readMcpConnection(owner), writePrivateFrame(owner, Buffer.from(request), false)]);
      } catch (error) {
        preparingFailed = true;
        if (ownerClosed) pinned.close();
        owner.kill();
        throw error;
      }
      let released = false;
      let closed = false;
      let closing: Promise<WindowsMcpCleanupResult> | undefined;
      const proof: WindowsMcpCleanupResult = Object.freeze({ scope: 'owned_job', containment: 'unisolated_same_user', writerDrainVerified: false });
      return {
        containment: 'unisolated_same_user', cleanupScope: 'owned_job',
        async prepareChild(): Promise<WindowsMcpStdioChildLaunch> {
          if (closed || closing !== undefined || owner.exitCode !== null || owner.signalCode !== null) throw new Error('MCP_NATIVE_CONNECTION_CLOSED');
          const identity = requireMcpBinding(await client.request({ protocol: 3, command: 'mcp_child', connection }));
          if (!belongsToMcpConnection(connection, identity)) throw new Error('MCP_NATIVE_CHILD_INVALID');
          const payload = JSON.stringify({ connection, identity, operation });
          if (Buffer.byteLength(payload) > 64 * 1024) throw new Error('MCP_PROXY_CONFIGURATION_TOO_LARGE');
          return {
            command: configuration.helper.executable,
            args: ['mcp-stdio-proxy', configuration.helper.sha256.toLowerCase()],
            env: { ...helperEnvironment(), LNWJUD_MCP_STDIO_PROXY_CONFIG: payload },
            async closeResource(child?: ChildProcess): Promise<WindowsMcpCleanupResult> {
              const value = await client.request({ protocol: 3, command: 'mcp_close_child', connection, identity });
              requireMcpOwnedJob(value, identity);
              if (child !== undefined && child.exitCode === null && child.signalCode === null) {
                child.stdin?.end();
                try { await childCompletion(child, 5_000); }
                catch { child.kill(); await childCompletion(child, 5_000); }
              }
              return proof;
            },
          };
        },
        closeOwnedConnection(): Promise<WindowsMcpCleanupResult> {
          closing ??= (async (): Promise<WindowsMcpCleanupResult> => {
            const value = await client.request({ protocol: 3, command: 'mcp_close_connection', connection });
            if (!isRecord(value) || value.scope !== 'owned_job' || value.containment !== 'unisolated_same_user'
              || value.writerDrainVerified !== false || value.state !== 'closed_verified'
              || !sameBinding(requireMcpBinding(value.connection), connection) || !Array.isArray(value.children) || value.children.length > 64)
              throw new Error('MCP_NATIVE_CONNECTION_UNVERIFIED');
            const generations = new Set<number>();
            for (const child of value.children) {
              if (!isRecord(child) || !isRecord(child.process)) throw new Error('MCP_NATIVE_CHILD_INVALID');
              const identity = requireMcpBinding(child.process.identity);
              if (!belongsToMcpConnection(connection, identity) || generations.has(identity.generation)) throw new Error('MCP_NATIVE_CHILD_INVALID');
              generations.add(identity.generation);
              requireMcpOwnedJob(child, identity);
            }
            owner.stdin?.end();
            if (owner.exitCode === null && owner.signalCode === null) await childCompletion(owner, 10_000);
            closed = true;
            return proof;
          })().catch((error: unknown) => { closing = undefined; throw error; });
          return closing;
        },
        release(): void {
          if (released) return;
          if (!closed) throw new Error('MCP_NATIVE_CONNECTION_UNVERIFIED');
          released = true;
          pinned.close();
        },
      };
    },
  };
}

function belongsToMcpConnection(connection: NativeAttemptBinding, child: NativeAttemptBinding): boolean {
  return connection.generation === 1 && connection.taskId.startsWith('mcp:') && child.taskId === connection.taskId
    && child.attemptId !== connection.attemptId && child.generation >= 2 && child.requestDigest === connection.requestDigest
    && child.ownerClientId === connection.ownerClientId && child.ownerSessionId === connection.ownerSessionId && child.workspaceId === connection.workspaceId;
}
function requireMcpBinding(value: unknown): NativeAttemptBinding {
  const binding = parseNativeAttemptBinding(value);
  if (binding === undefined) throw new Error('MCP_NATIVE_BINDING_INVALID');
  return binding;
}
function requireMcpOwnedJob(value: unknown, identity: NativeAttemptBinding): void {
  if (!isRecord(value) || value.scope !== 'owned_job' || value.containment !== 'unisolated_same_user' || value.writerDrainVerified !== false)
    throw new Error('MCP_NATIVE_JOB_UNVERIFIED');
  const observation = toObservation(value.process, identity);
  if (observation.state !== 'terminal_verified' && observation.state !== 'launch_not_started') throw new Error('MCP_NATIVE_JOB_UNVERIFIED');
}
function readMcpConnection(child: ChildProcess): Promise<NativeAttemptBinding> {
  return new Promise((resolve, reject) => {
    let text = '';
    const timer = setTimeout(() => finish(new Error('MCP_NATIVE_CONNECTION_UNAVAILABLE')), 30_000);
    const failed = (): void => finish(new Error('MCP_NATIVE_CONNECTION_UNAVAILABLE'));
    const finish = (error?: Error, value?: NativeAttemptBinding): void => {
      clearTimeout(timer); child.off('error', failed); child.off('close', failed); child.stdout?.off('data', data);
      child.stdout?.resume();
      if (error !== undefined) reject(error); else resolve(value!);
    };
    const data = (chunk: Buffer): void => {
      text += chunk.toString('utf8');
      if (Buffer.byteLength(text) > 8192) { finish(new Error('MCP_NATIVE_CONNECTION_UNAVAILABLE')); return; }
      if (!text.includes('\n')) return;
      try {
        const unavailable = serviceEndpointFailure(125, Buffer.from(text));
        if (unavailable !== undefined) { finish(new Error(unavailable)); return; }
        const value = requireMcpBinding(JSON.parse(text.trim()));
        if (!value.taskId.startsWith('mcp:') || value.generation !== 1) throw new Error('MCP_NATIVE_CONNECTION_UNAVAILABLE');
        finish(undefined, value);
      } catch { finish(new Error('MCP_NATIVE_CONNECTION_UNAVAILABLE')); }
    };
    child.once('error', failed); child.once('close', failed); child.stdout?.on('data', data);
  });
}

async function pinVerifiedHelper(config: WindowsNativeAuthorityConfiguration): Promise<ExecutablePin> {
  await assertPlainPath(config.pin.modulePath, false);
  if (createHash('sha256').update(await readFile(config.pin.modulePath)).digest('hex') !== config.pin.sha256.toLowerCase()) throw new Error('NATIVE_PIN_BOOTSTRAP_INTEGRITY_FAILED');
  const loaded: unknown = requireNative(config.pin.modulePath);
  if (!isRecord(loaded) || typeof loaded.pinExecutable !== 'function') throw new Error('NATIVE_PIN_BOOTSTRAP_INVALID');
  const nativePin: unknown = loaded.pinExecutable(path.normalize(config.helper.executable));
  if (!isRecord(nativePin) || typeof nativePin.close !== 'function') throw new Error('NATIVE_PIN_BOOTSTRAP_INVALID');
  const close = nativePin.close;
  const pinned: ExecutablePin = { close: () => { Reflect.apply(close, nativePin, []); } };
  try { await verifyHelper(config); return pinned; } catch (error) { pinned.close(); throw error; }
}
async function verifyHelper(config: WindowsNativeAuthorityConfiguration): Promise<void> {
  await assertPlainPath(config.helper.executable, false);
  if (createHash('sha256').update(await readFile(config.helper.executable)).digest('hex') !== config.helper.sha256.toLowerCase()) throw new Error('NATIVE_HELPER_INTEGRITY_FAILED');
}
async function assertPlainPath(filename: string, directory: boolean): Promise<void> {
  if (!path.isAbsolute(filename)) throw new Error('NATIVE_ABSOLUTE_PATH_REQUIRED');
  let current = path.resolve(filename); let first = true;
  while (true) {
    const info = await lstat(current);
    if (info.isSymbolicLink() || (first && !directory ? !info.isFile() : !info.isDirectory())) throw new Error('NATIVE_REPARSE_PATH_REFUSED');
    const parent = path.dirname(current);
    if (parent === current) return;
    current = parent;
    first = false;
  }
}
export function parseNativeAttemptBinding(value: unknown): NativeAttemptBinding | undefined {
  if (!isRecord(value) || Object.keys(value).length !== BINDING_FIELDS.length || !isInteger(value.generation) || value.generation < 1
    || typeof value.requestDigest !== 'string' || !/^[a-f0-9]{64}$/.test(value.requestDigest)) return undefined;
  const strings = ['taskId', 'reservationId', 'attemptId', 'ownerClientId', 'ownerSessionId', 'workspaceId'] as const;
  if (strings.some((field) => typeof value[field] !== 'string' || value[field].length < 1 || value[field].length > 256 || [...value[field]].some(character => character.charCodeAt(0) < 32))) return undefined;
  if (typeof value.taskId !== 'string' || typeof value.reservationId !== 'string' || typeof value.attemptId !== 'string' || typeof value.ownerClientId !== 'string' || typeof value.ownerSessionId !== 'string' || typeof value.workspaceId !== 'string') return undefined;
  return { taskId: value.taskId, reservationId: value.reservationId, attemptId: value.attemptId, generation: value.generation, requestDigest: value.requestDigest, ownerClientId: value.ownerClientId, ownerSessionId: value.ownerSessionId, workspaceId: value.workspaceId };
}
function validateBinding(binding: NativeAttemptBinding): void { if (parseNativeAttemptBinding(binding) === undefined) throw new Error('NATIVE_BINDING_INVALID'); }
function isPreparedObservation(value: unknown, binding: NativeAttemptBinding): boolean {
  if (!isRecord(value) || value.phase !== 0 || value.reservationHeld !== true) return false;
  const identity = parseNativeAttemptBinding(value.identity);
  return identity !== undefined && sameBinding(identity, binding);
}
function toObservation(value: unknown, binding: NativeAttemptBinding): NativeProcessObservation {
  if (!isRecord(value)) return unknown(binding, 'NATIVE_SERVICE_RESPONSE_INVALID');
  const identity = parseNativeAttemptBinding(value.identity);
  if (identity === undefined || !sameBinding(identity, binding) || !isInteger(value.phase)) return unknown(binding, 'NATIVE_SERVICE_IDENTITY_MISMATCH');
  if (value.phase === 2) return value.reservationHeld === false
    ? { state: 'launch_not_started', binding } : unknown(binding, 'NATIVE_PRELAUNCH_RESERVATION_RETAINED');
  if (value.phase === 3 && isInteger(value.targetPid) && value.targetPid > 0) return { state: 'running', binding, targetPid: value.targetPid };
  if (value.phase === 4) {
    const outcome = value.outcome === 0 ? 'completed' : value.outcome === 1 ? 'cancelled' : value.outcome === 2 ? 'timed_out' : value.outcome === 3 ? 'interrupted' : undefined;
    if (outcome !== undefined && isInteger(value.exitCode) && value.activeProcesses === 0 && value.reservationHeld === false
      && (outcome !== 'interrupted' || value.exitCode === 125))
      return { state: 'terminal_verified', binding, outcome, exitCode: value.exitCode, activeProcesses: 0 };
    return unknown(binding, 'NATIVE_TERMINAL_PROOF_INCOMPLETE');
  }
  if (value.phase === 5) return unknown(binding, safeReason(value.reason) ?? 'NATIVE_SERVICE_TERMINATION_UNKNOWN');
  if (value.phase === 0 || (value.phase === REGISTERED_SERVICE_PHASE && value.reservationHeld === false))
    return unknown(binding, 'NATIVE_SERVICE_ATTEMPT_NOT_DISPATCHED');
  return unknown(binding, 'NATIVE_SERVICE_DISPATCH_UNVERIFIED');
}
function sameBinding(candidate: NativeAttemptBinding, binding: NativeAttemptBinding): boolean { return BINDING_FIELDS.every((field) => candidate[field] === binding[field]); }
function toControlObservation(value: unknown, binding: NativeAttemptBinding, command: NativeControlCommand, expectedCommit?: unknown): NativeControlObservation {
  if (!isRecord(value) || value.verified !== true || value.command !== command) return unknown(binding, 'NATIVE_SERVICE_CONTROL_RESPONSE_INVALID');
  const identity = parseNativeAttemptBinding(value.identity);
  if (identity === undefined || !sameBinding(identity, binding)) return unknown(binding, 'NATIVE_SERVICE_CONTROL_IDENTITY_MISMATCH');
  const result = value.result;
  if (!isRecord(result) || result.version !== 2 || result.state !== (command === 'prepare_import' ? 'prepared' : 'published')
    || typeof result.nativeIdentity !== 'string' || !/^[0-9A-F]{16}-[0-9A-F]{32}$/.test(result.nativeIdentity)
    || typeof result.commit !== 'string' || !/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(result.commit)
    || expectedCommit !== undefined && result.commit !== expectedCommit) return unknown(binding, 'NATIVE_SERVICE_CONTROL_PROOF_INVALID');
  return { state: 'control_verified', binding, command, result };
}
function safeReason(value: unknown): string | undefined { return typeof value === 'string' && value.length > 0 && value.length <= 128 && [...value].every(character => character.charCodeAt(0) >= 32) ? value : undefined; }
function serviceFailureCode(error: unknown, fallback: string): string {
  const message = error instanceof Error ? error.message : undefined;
  return typeof message === 'string' && /^(?:SERVICE|PIPE|WRITER|ATTEMPT|NATIVE|TERMINAL)_[A-Z0-9_]{1,80}$/.test(message)
    ? message : fallback;
}
function processOperation(input: NativeProcessRequest): NativeServiceProcessOperation {
  if (!path.isAbsolute(input.executable) || !path.isAbsolute(input.cwd)
    || !Number.isSafeInteger(input.timeoutMs) || input.timeoutMs < 1 || input.timeoutMs > 604_800_000
    || !Array.isArray(input.args) || input.args.some((arg) => typeof arg !== 'string' || arg.includes('\0'))
    || input.maximumOutputBytes !== undefined && (!Number.isSafeInteger(input.maximumOutputBytes) || input.maximumOutputBytes < 0 || input.maximumOutputBytes > 262_144)) throw new Error('NATIVE_PROCESS_REQUEST_INVALID');
  const environment = Object.fromEntries(Object.entries(definedEnvironment(input.environment ?? process.env)).sort(([left], [right]) => left.localeCompare(right)));
  return Object.freeze({ kind: 'run_process', executable: input.executable, args: Object.freeze([...input.args]), cwd: input.cwd,
    timeoutMs: input.timeoutMs, windowsVerbatimArguments: input.windowsVerbatimArguments === true,
    environment: Object.freeze(environment), maximumOutputBytes: input.maximumOutputBytes ?? 128 * 1024 });
}
function submissionAborted(signal: AbortSignal | undefined): boolean { return signal?.aborted === true; }
function isOutputCursor(value: unknown): value is NativeOutputCursor {
  return isRecord(value) && isInteger(value.stdoutOffset) && value.stdoutOffset >= 0 && value.stdoutOffset <= 262_144
    && isInteger(value.stderrOffset) && value.stderrOffset >= 0 && value.stderrOffset <= 262_144;
}
function outputBytes(value: unknown): Buffer | undefined {
  if (typeof value !== 'string' || value.length > 349_528) return undefined;
  const bytes = Buffer.from(value, 'base64');
  return bytes.toString('base64') === value && bytes.length <= 262_144 ? bytes : undefined;
}
function parseAttemptOutput(value: unknown, binding: NativeAttemptBinding, cursor: NativeOutputCursor): NativeOutputRead {
  const invalid: NativeOutputRead = { state: 'unavailable', binding, reason: 'NATIVE_SERVICE_OUTPUT_INVALID' };
  if (!isRecord(value) || !isOutputCursor(value.nextCursor) || typeof value.stdoutTruncated !== 'boolean'
    || typeof value.stderrTruncated !== 'boolean' || typeof value.complete !== 'boolean' || typeof value.persisted !== 'boolean') return invalid;
  const identity = parseNativeAttemptBinding(value.identity);
  if (identity === undefined || !sameBinding(identity, binding)) return invalid;
  const stdout = outputBytes(value.stdoutBase64), stderr = outputBytes(value.stderrBase64);
  if (stdout === undefined || stderr === undefined || cursor.stdoutOffset + stdout.length !== value.nextCursor.stdoutOffset
    || cursor.stderrOffset + stderr.length !== value.nextCursor.stderrOffset) return invalid;
  const persisted = value.persisted && value.persistenceStatus === 'persisted';
  if (value.persisted !== persisted || !persisted && value.persistenceStatus !== 'unavailable') return invalid;
  let finalCursor: NativeOutputCursor | null = null;
  if (value.complete) {
    if (!persisted || !isOutputCursor(value.finalCursor) || value.finalCursor.stdoutOffset !== value.nextCursor.stdoutOffset
      || value.finalCursor.stderrOffset !== value.nextCursor.stderrOffset || value.incompleteReason !== null) return invalid;
    finalCursor = { stdoutOffset: value.finalCursor.stdoutOffset, stderrOffset: value.finalCursor.stderrOffset };
  } else if (value.finalCursor !== null) return invalid;
  const reason = safeReason(value.incompleteReason);
  if (!persisted && reason === undefined) return invalid;
  return { state: 'available', binding, stdout, stderr, stdoutTruncated: value.stdoutTruncated, stderrTruncated: value.stderrTruncated,
    complete: value.complete, nextCursor: { stdoutOffset: value.nextCursor.stdoutOffset, stderrOffset: value.nextCursor.stderrOffset }, finalCursor,
    persistence: persisted ? { state: 'persisted' } : { state: 'unavailable', reason: reason ?? 'NATIVE_OUTPUT_PERSISTENCE_UNAVAILABLE' } };
}
function definedEnvironment(input: NodeJS.ProcessEnv): Record<string, string> { return Object.fromEntries(Object.entries(input).filter((entry): entry is [string, string] => entry[1] !== undefined)); }
function helperEnvironment(): NodeJS.ProcessEnv {
  const allowed = new Set(['systemroot', 'windir', 'temp', 'tmp', 'localappdata', 'userprofile']);
  return Object.fromEntries(Object.entries(process.env).filter(([key, value]) => allowed.has(key.toLowerCase()) && value !== undefined));
}
function isRecord(value: unknown): value is Record<string, unknown> { return typeof value === 'object' && value !== null && !Array.isArray(value); }
function isInteger(value: unknown): value is number { return typeof value === 'number' && Number.isSafeInteger(value); }
function unknown(binding: NativeAttemptBinding, reason: string): Extract<NativeProcessObservation, { state: 'termination_unknown' }> { return { state: 'termination_unknown', binding, reason }; }
function delay(ms: number): Promise<void> { return new Promise((resolve) => setTimeout(resolve, ms)); }
function childCompletion(child: ChildProcess, timeoutMs: number): Promise<number | null> {
  return new Promise((resolve, reject) => {
    const cleanup = (): void => { clearTimeout(timer); child.removeListener('error', onError); child.removeListener('close', onClose); };
    const onError = (error: Error): void => { clearTimeout(timer); reject(error); };
    const onClose = (code: number | null): void => { cleanup(); resolve(code); };
    const timer = setTimeout(() => { reject(new Error('NATIVE_SERVICE_RPC_TIMEOUT')); child.kill(); }, timeoutMs);
    timer.unref();
    child.on('error', onError);
    child.once('close', onClose);
  });
}
async function writePrivateFrame(child: ChildProcess, payload: Buffer, end: boolean): Promise<void> {
  if (child.stdin === null) throw new Error('NATIVE_PRIVATE_PIPE_REQUIRED');
  const prefix = Buffer.alloc(4); prefix.writeInt32LE(payload.length);
  const frame = Buffer.concat([prefix, payload]);
  await new Promise<void>((resolve, reject) => {
    const input = child.stdin;
    if (input === null) { reject(new Error('NATIVE_PRIVATE_PIPE_REQUIRED')); return; }
    const onError = (error: Error): void => { reject(error); };
    input.on('error', onError);
    input.once('close', () => {
      input.removeListener('error', onError);
      reject(new Error('NATIVE_PRIVATE_PIPE_CLOSED'));
    });
    input.write(frame, (error?: Error | null) => {
      if (error) { reject(error); return; }
      if (end) input.end(resolve);
      else resolve();
    });
  });
}
