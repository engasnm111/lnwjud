using System.Text.RegularExpressions;
using System.Text.Json;

namespace Lnwjud.Containment;

internal enum ServiceAttemptPhase
{
    Prepared,
    DispatchCommitted,
    LaunchNotStarted,
    Running,
    TerminalVerified,
    TerminationUnknown,
    Registered,
}

internal enum ServiceProcessOutcome
{
    Completed,
    Cancelled,
    TimedOut,
    // Zero live Job processes after a service restart; actual target exit status was not observed.
    Interrupted,
}

internal enum ReservationRelease
{
    Released,
    AlreadyReleased,
    Retained,
}

internal sealed record ServiceAttemptIdentity(
    string TaskId,
    string ReservationId,
    string AttemptId,
    int Generation,
    string RequestDigest,
    string OwnerClientId,
    string OwnerSessionId,
    string WorkspaceId);

internal sealed record ServiceAttemptObservation(
    ServiceAttemptIdentity Identity,
    ServiceAttemptPhase Phase,
    int? TargetPid,
    ServiceProcessOutcome? Outcome,
    int? ExitCode,
    int? ActiveProcesses,
    string? Reason,
    bool ReservationHeld,
    bool CancellationRequested = false,
    bool PublicationCommitted = false);

internal sealed record ServiceAttemptRequest(
    ServiceAttemptIdentity Identity,
    string AuthenticatedCallerSid,
    string ReservationKey,
    string OperationDigest,
    bool Shared = false,
    bool HoldForImport = false,
    bool CancellationRequested = false,
    bool PublicationCommitted = false,
    bool RegistryOnly = false);

internal sealed class ServiceAttemptLedger
{
    private sealed class Entry(ServiceAttemptRequest request)
    {
        internal ServiceAttemptRequest Request = request;
        internal ServiceAttemptPhase Phase = ServiceAttemptPhase.Prepared;
        internal int? TargetPid;
        internal ServiceProcessOutcome? Outcome;
        internal int? ExitCode;
        internal int? ActiveProcesses;
        internal string? Reason;
        internal bool ReservationHeld = true;
    }

    private static readonly Regex Digest = new("^[a-f0-9]{64}$", RegexOptions.CultureInvariant | RegexOptions.Compiled);
    private static readonly Regex Sid = new("^S-1-[0-9]+(?:-[0-9]+)+$", RegexOptions.CultureInvariant | RegexOptions.Compiled);
    private const string ManagedWriterPrefix = "managed-writer-";
    private const string RegisteredWriterPrefix = "managed-writer-v2-";
    private const string RegistrationReason = "SERVICE_MANAGED_WRITER_REGISTERED";
    private const string NativeEvidenceMissing = "SERVICE_RECOVERY_NATIVE_EVIDENCE_MISSING";
    private static readonly string RegistrationDigest = new('0', 64);
    private readonly object gate = new();
    private readonly Dictionary<string, Entry> attempts = new(StringComparer.Ordinal);
    private readonly ServiceAttemptLedgerPersistence? persistence;
    private string? unavailable;
#if NATIVE_CONTAINMENT_TESTS
    internal Action? AfterImportHoldClearedForTest { get; set; }
#endif

    internal ServiceAttemptLedger() { }

    internal static string GlobalReservationKey { get; } = Path.Combine(
#if NATIVE_CONTAINMENT_TESTS
        Path.GetFullPath(Path.GetTempPath()),
#else
        Environment.GetFolderPath(Environment.SpecialFolder.CommonApplicationData),
#endif
        "lnwjud-containment",
        "managed-writers");

    internal string? ImportStoreDirectory { get; }
    internal string? OutputStoreDirectory => persistence?.OutputStoreDirectory;

    internal ServiceAttemptLedger(ServiceAttemptLedgerPersistence persistence, string? importStoreDirectory = null)
    {
        this.persistence = persistence ?? throw new ArgumentNullException(nameof(persistence));
        ImportStoreDirectory = importStoreDirectory;
        var recovered = false;
        foreach (var stored in persistence.Load())
        {
            ValidateStored(stored);
            var entry = RestoreEntry(stored);
            if (entry.Phase is ServiceAttemptPhase.DispatchCommitted or ServiceAttemptPhase.Running)
            {
                entry.Phase = ServiceAttemptPhase.TerminationUnknown;
                entry.Reason = "SERVICE_RESTART_REQUIRES_RECONCILIATION";
                entry.ActiveProcesses = null;
                recovered = true;
            }
            if (IsMcp(entry.Request.Identity) && entry.Phase == ServiceAttemptPhase.Prepared)
            {
                entry.Phase = ServiceAttemptPhase.LaunchNotStarted;
                entry.ReservationHeld = false;
                recovered = true;
            }
            if (persistence.ContainsArchivedAttempt(entry.Request.Identity.AttemptId)
                || !attempts.TryAdd(entry.Request.Identity.AttemptId, entry))
                throw new IOException("ATTEMPT_STORE_CORRUPT");
            if (entry.ReservationHeld && HasConflict(entry.Request, entry.Request.Identity.AttemptId))
                throw new IOException("ATTEMPT_STORE_CORRUPT");
        }
        if (recovered) Persist();
    }

    internal ServiceAttemptObservation RegisterManagedWriter(ServiceAttemptIdentity identity, string callerSid)
    {
        var request = new ServiceAttemptRequest(identity, callerSid, GlobalReservationKey, RegistrationDigest, Shared: true);
        Validate(request);
        if (!UsesManagedWriterRegistration(identity)) throw new IOException("SERVICE_MANAGED_WRITER_REGISTRATION_INVALID");
        lock (gate)
        {
            EnsureAvailable();
            if (persistence is null) throw new IOException("ATTEMPT_STORE_UNAVAILABLE");
            if (FindAttempt(identity.AttemptId) is { } previous) return Observe(RequireOwner(previous, identity, callerSid));
            // A registration cannot dispatch and does not reserve the native writer slot.
            // A crash before the application marker is published leaves no slot to reclaim.
            var entry = new Entry(request) { Phase = ServiceAttemptPhase.Registered, ReservationHeld = false };
            attempts.Add(identity.AttemptId, entry);
            Persist();
            return Observe(entry);
        }
    }

    internal ServiceAttemptObservation Prepare(ServiceAttemptRequest request)
    {
        Validate(request);
        lock (gate)
        {
            EnsureAvailable();
            if (FindAttempt(request.Identity.AttemptId) is { } existing)
            {
                if (existing.Request.OperationDigest == RegistrationDigest && UsesManagedWriterRegistration(existing.Request.Identity)
                    && existing.Phase is ServiceAttemptPhase.Registered or ServiceAttemptPhase.LaunchNotStarted)
                {
                    if (!request.Shared || !SameRequest(existing.Request, request with { OperationDigest = RegistrationDigest }))
                        throw new IOException("ATTEMPT_ID_CONFLICT");
                    if (existing.Phase == ServiceAttemptPhase.LaunchNotStarted) return Observe(existing);
                    if (HasConflict(request)) throw new IOException("WRITER_RESERVATION_BUSY");
                    existing.Request = request;
                    existing.Phase = ServiceAttemptPhase.Prepared;
                    existing.ReservationHeld = true;
                    Persist();
                    return Observe(existing);
                }
                if (!SameRequest(existing.Request, request)) throw new IOException("ATTEMPT_ID_CONFLICT");
                return Observe(existing);
            }
            if (IsManagedWriter(request.Identity)) throw new IOException("SERVICE_MANAGED_WRITER_REGISTRATION_REQUIRED");
            if (HasConflict(request)) throw new IOException("WRITER_RESERVATION_BUSY");
            var entry = new Entry(request) { ReservationHeld = !request.RegistryOnly };
            attempts.Add(request.Identity.AttemptId, entry);
            Persist();
            return Observe(entry);
        }
    }

    // The old process may have run before reboot. Never call this LaunchNotStarted.
    internal ServiceAttemptObservation RecoverAfterReboot(
        ServiceAttemptIdentity identity, string callerSid, DateTimeOffset recordedAt,
        DateTimeOffset bootTime, ContainedProcess.JobProbeResult job)
    {
        var request = new ServiceAttemptRequest(identity, callerSid, GlobalReservationKey, identity.RequestDigest, Shared: true);
        Validate(request);
        lock (gate)
        {
            var existing = RequireOriginalAttempt(identity, callerSid);
            if (recordedAt.Offset != TimeSpan.Zero || recordedAt > DateTimeOffset.UtcNow
                || bootTime <= recordedAt.AddSeconds(5))
                throw new IOException("SERVICE_RECOVERY_NEW_BOOT_REQUIRED");
            if (job.Status != ContainedProcess.JobProbeStatus.NotFound)
                throw new IOException("SERVICE_RECOVERY_JOB_UNVERIFIED");
            if (existing.Phase is ServiceAttemptPhase.TerminalVerified or ServiceAttemptPhase.LaunchNotStarted)
            {
                if (existing.ReservationHeld) _ = Release(identity, callerSid);
                return Observe(existing);
            }
            // The exact original service record is required even after a new boot.
            if (existing.Phase != ServiceAttemptPhase.TerminationUnknown)
                throw new IOException("SERVICE_RECOVERY_EXISTING_ATTEMPT_UNVERIFIED");
            if (existing.Request.HoldForImport) throw new IOException("SERVICE_RECOVERY_IMPORT_HOLD_UNVERIFIED");
            existing.Phase = ServiceAttemptPhase.TerminalVerified;
            existing.Outcome = ServiceProcessOutcome.Interrupted;
            existing.ExitCode = 125;
            existing.ActiveProcesses = 0;
            existing.Reason = null;
            existing.ReservationHeld = false;
            Persist();
            return Observe(existing);
        }
    }

    internal bool TryCommitDispatch(ServiceAttemptIdentity identity, string callerSid, string operationDigest)
    {
        lock (gate)
        {
            var entry = Require(identity, callerSid);
            if (!string.Equals(entry.Request.OperationDigest, operationDigest, StringComparison.Ordinal))
                throw new IOException("SERVICE_OPERATION_DIGEST_MISMATCH");
            if (entry.Phase == ServiceAttemptPhase.Prepared)
            {
                entry.Phase = ServiceAttemptPhase.DispatchCommitted;
                Persist();
                return true;
            }
            if (entry.Phase == ServiceAttemptPhase.LaunchNotStarted) throw new IOException("ATTEMPT_ALREADY_ABORTED");
            return false;
        }
    }

    internal ServiceAttemptObservation MarkRunning(ServiceAttemptIdentity identity, string callerSid, int targetPid)
    {
        if (targetPid <= 0) throw new IOException("TARGET_PID_INVALID");
        lock (gate)
        {
            var entry = Require(identity, callerSid);
            if (entry.Phase == ServiceAttemptPhase.Running && entry.TargetPid == targetPid) return Observe(entry);
            if (entry.Phase != ServiceAttemptPhase.DispatchCommitted) throw new IOException("ATTEMPT_PHASE_CONFLICT");
            entry.TargetPid = targetPid;
            entry.Phase = ServiceAttemptPhase.Running;
            Persist();
            return Observe(entry);
        }
    }

    internal ServiceAttemptObservation AbortBeforeLaunch(ServiceAttemptRequest request)
    {
        Validate(request);
        lock (gate)
        {
            EnsureAvailable();
            var identity = request.Identity;
            if (FindAttempt(identity.AttemptId) is { } existing)
            {
                if (existing.Request.Identity != identity
                    || !String.Equals(existing.Request.AuthenticatedCallerSid, request.AuthenticatedCallerSid, StringComparison.Ordinal)
                    || !String.Equals(existing.Request.ReservationKey, request.ReservationKey, StringComparison.OrdinalIgnoreCase))
                    throw new IOException("ATTEMPT_ID_CONFLICT");
                if (!String.Equals(existing.Request.OperationDigest, request.OperationDigest, StringComparison.Ordinal)
                    && !String.Equals(identity.RequestDigest, request.OperationDigest, StringComparison.Ordinal))
                    throw new IOException("SERVICE_OPERATION_DIGEST_MISMATCH");
                if (existing.Phase is ServiceAttemptPhase.Registered or ServiceAttemptPhase.Prepared)
                {
                    existing.Phase = ServiceAttemptPhase.LaunchNotStarted;
                    Persist();
                }
                return Observe(existing);
            }

            if (IsManagedWriter(identity)) throw new IOException(NativeEvidenceMissing);
            if (HasConflict(request)) throw new IOException("WRITER_RESERVATION_BUSY");
            var tombstone = new Entry(request) { Phase = ServiceAttemptPhase.LaunchNotStarted };
            attempts.Add(identity.AttemptId, tombstone);
            Persist();
            return Observe(tombstone);
        }
    }

    internal ServiceAttemptObservation MarkJobCollisionBeforeLaunch(ServiceAttemptIdentity identity, string callerSid, ContainedProcess.JobNameInUseException proof)
    {
        ArgumentNullException.ThrowIfNull(proof);
        lock (gate)
        {
            var entry = Require(identity, callerSid);
            if (!proof.Consume(identity)
                || entry.Phase is not (ServiceAttemptPhase.DispatchCommitted or ServiceAttemptPhase.TerminationUnknown)
                || entry.TargetPid is not null || !entry.ReservationHeld)
                throw new IOException("ATTEMPT_PHASE_CONFLICT");
            entry.Phase = ServiceAttemptPhase.LaunchNotStarted;
            entry.Reason = "CONTAINMENT_JOB_NAME_IN_USE";
            entry.ReservationHeld = entry.Request.HoldForImport;
            Persist();
            return Observe(entry);
        }
    }

    internal ServiceAttemptObservation MarkUnknown(ServiceAttemptIdentity identity, string callerSid, string reason)
    {
        if (string.IsNullOrWhiteSpace(reason) || reason.Length > 128) throw new IOException("ATTEMPT_REASON_INVALID");
        lock (gate)
        {
            var entry = Require(identity, callerSid);
            if (entry.Phase is ServiceAttemptPhase.DispatchCommitted or ServiceAttemptPhase.Running)
            {
                entry.Phase = ServiceAttemptPhase.TerminationUnknown;
                entry.Reason = reason;
                Persist();
            }
            return Observe(entry);
        }
    }

    internal ServiceAttemptObservation RecordTerminal(
        ServiceAttemptIdentity identity,
        string callerSid,
        ServiceProcessOutcome outcome,
        int exitCode,
        int activeProcesses)
    {
        if (activeProcesses != 0) throw new IOException("ACTIVE_PROCESSES_REMAIN");
        lock (gate)
        {
            var entry = Require(identity, callerSid);
            if (entry.Phase == ServiceAttemptPhase.TerminalVerified)
            {
                if (entry.Outcome != outcome || entry.ExitCode != exitCode) throw new IOException("TERMINAL_PROOF_CONFLICT");
                return Observe(entry);
            }
            if (entry.Phase is not (ServiceAttemptPhase.DispatchCommitted or ServiceAttemptPhase.Running or ServiceAttemptPhase.TerminationUnknown))
                throw new IOException("ATTEMPT_PHASE_CONFLICT");
            entry.Phase = ServiceAttemptPhase.TerminalVerified;
            entry.Outcome = outcome;
            entry.ExitCode = exitCode;
            entry.ActiveProcesses = 0;
            entry.Reason = null;
            if (outcome is ServiceProcessOutcome.Cancelled or ServiceProcessOutcome.TimedOut)
                entry.Request = entry.Request with { CancellationRequested = true };
            Persist();
            return Observe(entry);
        }
    }

    internal ReservationRelease Release(ServiceAttemptIdentity identity, string callerSid)
    {
        lock (gate)
        {
            var entry = Require(identity, callerSid);
            if (!entry.ReservationHeld) return ReservationRelease.AlreadyReleased;
            if (entry.Request.HoldForImport) return ReservationRelease.Retained;
            if (entry.Phase is not (ServiceAttemptPhase.LaunchNotStarted or ServiceAttemptPhase.TerminalVerified))
                return ReservationRelease.Retained;
            entry.ReservationHeld = false;
            Persist();
            return ReservationRelease.Released;
        }
    }

    internal void AcquireImportReservation(ServiceAttemptIdentity identity, string callerSid)
    {
        lock (gate)
        {
            var entry = Require(identity, callerSid);
            if (entry.Request.CancellationRequested) throw new IOException("SERVICE_IMPORT_CANCELLED");
            if (entry.Request.HoldForImport) return;
            if (!entry.ReservationHeld || entry.Phase is not (ServiceAttemptPhase.DispatchCommitted or ServiceAttemptPhase.Running))
                throw new IOException("ATTEMPT_IMPORT_PHASE_INVALID");
            var exclusive = entry.Request with { ReservationKey = GlobalReservationKey, Shared = false, HoldForImport = true };
            if (HasConflict(exclusive, identity.AttemptId)) throw new IOException("WRITER_RESERVATION_BUSY");
            entry.Request = exclusive;
            Persist();
        }
    }

    internal ServiceAttemptObservation RequestCancellation(ServiceAttemptIdentity identity, string callerSid)
    {
        lock (gate)
        {
            var entry = Require(identity, callerSid);
            if (!entry.ReservationHeld && entry.Phase != ServiceAttemptPhase.Registered) return Observe(entry);
            if (!entry.Request.CancellationRequested)
            {
                entry.Request = entry.Request with { CancellationRequested = true };
                if (entry.Phase is ServiceAttemptPhase.Registered or ServiceAttemptPhase.Prepared)
                    entry.Phase = ServiceAttemptPhase.LaunchNotStarted;
                Persist();
            }
            if (entry.Phase == ServiceAttemptPhase.LaunchNotStarted) _ = Release(identity, callerSid);
            return Observe(entry);
        }
    }

    internal T StartImportValidation<T>(ServiceAttemptIdentity identity, string callerSid, Func<T> start)
    {
        lock (gate)
        {
            EnsureImportMayValidate(Require(identity, callerSid));
            return start();
        }
    }

    internal void CheckImportValidation(ServiceAttemptIdentity identity, string callerSid)
    {
        lock (gate) EnsureImportMayValidate(Require(identity, callerSid));
    }

    internal void CommitImportPublication(ServiceAttemptIdentity identity, string callerSid, Action persistIntent)
    {
        lock (gate)
        {
            var entry = Require(identity, callerSid);
            EnsureImportMayValidate(entry);
            entry.Request = entry.Request with { PublicationCommitted = true };
            Persist();
            persistIntent();
        }
    }

    private static void EnsureImportMayValidate(Entry entry)
    {
        if (entry.Request.CancellationRequested) throw new IOException("SERVICE_IMPORT_CANCELLED");
        if (entry.Phase is not (ServiceAttemptPhase.DispatchCommitted or ServiceAttemptPhase.Running)
            || !entry.ReservationHeld || !entry.Request.HoldForImport) throw new IOException("SERVICE_IMPORT_OWNER_NOT_RUNNING");
        if (entry.Request.PublicationCommitted) throw new IOException("SERVICE_IMPORT_PUBLICATION_ALREADY_COMMITTED");
    }

    internal void CompleteImportReservation(ServiceAttemptIdentity identity, string callerSid)
    {
        lock (gate)
        {
            var entry = Require(identity, callerSid);
            if (entry.Request.HoldForImport)
            {
                entry.Request = entry.Request with { HoldForImport = false };
                Persist();
#if NATIVE_CONTAINMENT_TESTS
                AfterImportHoldClearedForTest?.Invoke();
#endif
            }
            if (entry.Phase is ServiceAttemptPhase.TerminalVerified or ServiceAttemptPhase.LaunchNotStarted)
                _ = Release(identity, callerSid);
        }
    }

    private bool HasConflict(ServiceAttemptRequest request, string? exceptAttemptId = null) => attempts.Values.Any(entry =>
        entry.Request.Identity.AttemptId != exceptAttemptId && entry.ReservationHeld
        && (String.Equals(entry.Request.ReservationKey, request.ReservationKey, StringComparison.OrdinalIgnoreCase)
            || String.Equals(entry.Request.ReservationKey, GlobalReservationKey, StringComparison.OrdinalIgnoreCase)
            || String.Equals(request.ReservationKey, GlobalReservationKey, StringComparison.OrdinalIgnoreCase))
        && !(entry.Request.Shared && request.Shared));

    internal ServiceAttemptObservation Inspect(ServiceAttemptIdentity identity, string callerSid)
    {
        lock (gate) return Observe(IsManagedWriter(identity) ? RequireOriginalAttempt(identity, callerSid) : Require(identity, callerSid));
    }

    internal static bool IsMcp(ServiceAttemptIdentity identity) => identity.TaskId.StartsWith("mcp:", StringComparison.Ordinal);
    private static bool IsManagedWriter(ServiceAttemptIdentity identity) =>
        identity.ReservationId.StartsWith(ManagedWriterPrefix, StringComparison.Ordinal);
    private static bool UsesManagedWriterRegistration(ServiceAttemptIdentity identity) =>
        identity.Generation == 1 && identity.ReservationId.StartsWith(RegisteredWriterPrefix, StringComparison.Ordinal)
        && Guid.TryParseExact(identity.ReservationId.AsSpan(RegisteredWriterPrefix.Length), "D", out _);

    internal ServiceAttemptIdentity PrepareMcpConnection(string callerSid, string operationDigest, uint sessionId = 0)
    {
        var id = Guid.NewGuid().ToString("N");
        var identity = new ServiceAttemptIdentity("mcp:" + id, id, id, 1, operationDigest, id,
            sessionId.ToString(System.Globalization.CultureInfo.InvariantCulture) + ":" + Convert.ToHexString(System.Security.Cryptography.RandomNumberGenerator.GetBytes(32)).ToLowerInvariant(), id);
        _ = Prepare(new(identity, callerSid, GlobalReservationKey, operationDigest, Shared: true, RegistryOnly: true));
        return identity;
    }

    internal ServiceAttemptIdentity PrepareMcpChild(ServiceAttemptIdentity connection, string callerSid)
    {
        lock (gate)
        {
            var owner = RequireMcpConnection(connection, callerSid);
            if (owner.Phase != ServiceAttemptPhase.Prepared) throw new IOException("SERVICE_MCP_CONNECTION_CLOSED");
            var siblings = McpChildren(connection, callerSid);
            if (siblings.Length >= 64) throw new IOException("SERVICE_MCP_CHILD_LIMIT");
            if (siblings.Any(child => child.Phase is not (ServiceAttemptPhase.TerminalVerified or ServiceAttemptPhase.LaunchNotStarted)))
                throw new IOException("SERVICE_MCP_SIBLING_UNRESOLVED");
            var id = Guid.NewGuid().ToString("N");
            var child = connection with { AttemptId = id, ReservationId = id, Generation = siblings.Length + 2 };
            _ = Prepare(new(child, callerSid, GlobalReservationKey, owner.Request.OperationDigest, Shared: true, RegistryOnly: true));
            return child;
        }
    }

    internal bool TryCommitMcpDispatch(ServiceAttemptIdentity connection, ServiceAttemptIdentity child, string callerSid, string digest)
    {
        lock (gate)
        {
            var owner = RequireMcpConnection(connection, callerSid);
            _ = RequireMcpChild(connection, child, callerSid);
            if (owner.Phase != ServiceAttemptPhase.Prepared)
            {
                _ = AbortBeforeLaunch(new(child, callerSid, GlobalReservationKey, digest, Shared: true, RegistryOnly: true));
                return false;
            }
            if (owner.Request.OperationDigest != digest) throw new IOException("SERVICE_MCP_OPERATION_MISMATCH");
            return TryCommitDispatch(child, callerSid, digest);
        }
    }

    internal ServiceAttemptObservation[] McpChildren(ServiceAttemptIdentity connection, string callerSid)
    {
        lock (gate)
        {
            _ = RequireMcpConnection(connection, callerSid);
            var current = attempts.Values.Where(entry => entry.Request.Identity.TaskId == connection.TaskId
                && entry.Request.Identity.AttemptId != connection.AttemptId);
            var archived = (persistence?.ArchivedMcpAttempts(connection.TaskId) ?? [])
                .Where(id => id != connection.AttemptId)
                .Select(id => FindAttempt(id) ?? throw new IOException("ATTEMPT_STORE_CORRUPT"));
            return current.Concat(archived)
                .Select(entry => Observe(VerifyMcpChild(connection, entry, callerSid))).ToArray();
        }
    }

    internal void CloseMcpConnection(ServiceAttemptIdentity connection, string callerSid)
    {
        lock (gate)
        {
            var owner = RequireMcpConnection(connection, callerSid);
            _ = AbortBeforeLaunch(owner.Request);
            _ = Release(connection, callerSid);
        }
    }

    internal ServiceAttemptObservation AbortMcpChild(ServiceAttemptIdentity connection, ServiceAttemptIdentity child, string callerSid)
    {
        lock (gate)
        {
            var entry = RequireMcpChild(connection, child, callerSid);
            var observation = AbortBeforeLaunch(entry.Request);
            if (observation.Phase == ServiceAttemptPhase.LaunchNotStarted) _ = Release(child, callerSid);
            return Inspect(child, callerSid);
        }
    }

    private Entry RequireMcpConnection(ServiceAttemptIdentity connection, string callerSid)
    {
        var owner = Require(connection, callerSid);
        if (!IsMcp(connection) || !owner.Request.RegistryOnly || connection.Generation != 1 || connection.ReservationId != connection.AttemptId)
            throw new IOException("SERVICE_MCP_CONNECTION_INVALID");
        return owner;
    }

    private Entry RequireMcpChild(ServiceAttemptIdentity connection, ServiceAttemptIdentity child, string callerSid)
    {
        _ = RequireMcpConnection(connection, callerSid);
        return VerifyMcpChild(connection, Require(child, callerSid), callerSid);
    }

    private static Entry VerifyMcpChild(ServiceAttemptIdentity connection, Entry entry, string callerSid)
    {
        var child = entry.Request.Identity;
        RequireOwner(entry, child, callerSid);
        if (!entry.Request.RegistryOnly || child.TaskId != connection.TaskId || child.Generation < 2 || child.AttemptId == connection.AttemptId
            || child.OwnerClientId != connection.OwnerClientId || child.OwnerSessionId != connection.OwnerSessionId
            || child.WorkspaceId != connection.WorkspaceId || child.RequestDigest != connection.RequestDigest)
            throw new IOException("SERVICE_MCP_CHILD_INVALID");
        return entry;
    }

    private Entry Require(ServiceAttemptIdentity identity, string callerSid)
    {
        EnsureAvailable();
        return RequireOwner(FindAttempt(identity.AttemptId), identity, callerSid);
    }

    private static Entry RequireOwner(Entry? entry, ServiceAttemptIdentity identity, string callerSid)
    {
        if (entry is null || entry.Request.Identity != identity
            || !String.Equals(entry.Request.AuthenticatedCallerSid, callerSid, StringComparison.Ordinal))
            throw new UnauthorizedAccessException("ATTEMPT_OWNER_MISMATCH");
        return entry;
    }

    private Entry RequireOriginalAttempt(ServiceAttemptIdentity identity, string callerSid)
    {
        EnsureAvailable();
        var previous = FindAttempt(identity.AttemptId) ?? throw new IOException(NativeEvidenceMissing);
        var entry = RequireOwner(previous, identity, callerSid);
        // A legacy reboot-only result used the marker digest instead of the
        // digest of an original process operation. Preserve it as audit evidence.
        if (entry.Phase == ServiceAttemptPhase.TerminalVerified && entry.Outcome == ServiceProcessOutcome.Interrupted
            && entry.TargetPid is null && !entry.ReservationHeld && entry.Request.OperationDigest == identity.RequestDigest)
            throw new IOException(NativeEvidenceMissing);
        return entry;
    }

    private static ServiceAttemptObservation Observe(Entry entry) => new(
        entry.Request.Identity, entry.Phase, entry.TargetPid, entry.Outcome,
        entry.ExitCode, entry.ActiveProcesses, entry.Reason, entry.ReservationHeld,
        entry.Request.CancellationRequested, entry.Request.PublicationCommitted);

    private Entry? FindAttempt(string id)
    {
        if (attempts.TryGetValue(id, out var entry)) return entry;
        try
        {
            return persistence?.ReadArchivedAttempt(id) is { } archived ? RestoreEntry(archived) : null;
        }
        catch (Exception exception) when (exception is IOException or InvalidDataException or UnauthorizedAccessException or JsonException or ArgumentException)
        {
            unavailable = "ATTEMPT_STORE_CORRUPT";
            throw new IOException(unavailable, exception);
        }
    }

    private static Entry RestoreEntry(PersistedServiceAttempt stored)
    {
        var registered = stored.Reason == RegistrationReason;
        return new Entry(stored.Request)
        {
            Phase = registered ? ServiceAttemptPhase.Registered : stored.Phase,
            TargetPid = stored.TargetPid,
            Outcome = stored.Outcome,
            ExitCode = stored.ExitCode,
            ActiveProcesses = stored.ActiveProcesses,
            Reason = registered ? null : stored.Reason,
            ReservationHeld = !registered && stored.ReservationHeld,
        };
    }

    private static bool SameRequest(ServiceAttemptRequest left, ServiceAttemptRequest right) =>
        left.Identity == right.Identity
        && left.RegistryOnly == right.RegistryOnly
        && String.Equals(left.AuthenticatedCallerSid, right.AuthenticatedCallerSid, StringComparison.Ordinal)
        && String.Equals(left.ReservationKey, right.ReservationKey, StringComparison.OrdinalIgnoreCase)
        && String.Equals(left.OperationDigest, right.OperationDigest, StringComparison.Ordinal);

    private static void Validate(ServiceAttemptRequest request)
    {
        var identity = request.Identity;
        if (String.IsNullOrWhiteSpace(identity.TaskId) || identity.TaskId.Length > 256
            || String.IsNullOrWhiteSpace(identity.ReservationId) || identity.ReservationId.Length > 256
            || String.IsNullOrWhiteSpace(identity.AttemptId) || identity.AttemptId.Length > 256
            || identity.Generation < 1 || !Digest.IsMatch(identity.RequestDigest)
            || String.IsNullOrWhiteSpace(identity.OwnerClientId) || identity.OwnerClientId.Length > 256
            || String.IsNullOrWhiteSpace(identity.OwnerSessionId) || identity.OwnerSessionId.Length > 256
            || String.IsNullOrWhiteSpace(identity.WorkspaceId) || identity.WorkspaceId.Length > 256
            || !Sid.IsMatch(request.AuthenticatedCallerSid)
            || !Path.IsPathFullyQualified(request.ReservationKey)
            || request.HoldForImport && request.Shared
            || request.RegistryOnly != IsMcp(identity) || request.RegistryOnly && (!request.Shared || request.HoldForImport)
            || !Digest.IsMatch(request.OperationDigest))
            throw new IOException("ATTEMPT_REQUEST_INVALID");
    }

    private void Persist()
    {
        if (persistence is null) return;
        try
        {
            var snapshot = attempts.Values
                .OrderBy(entry => entry.Request.Identity.AttemptId, StringComparer.Ordinal)
                .Select(entry => new PersistedServiceAttempt(
                    entry.Request,
                    // Older helpers read a registration as a held, never-dispatched
                    // Prepared record. Its placeholder digest cannot bind a launch.
                    entry.Phase == ServiceAttemptPhase.Registered ? ServiceAttemptPhase.Prepared : entry.Phase,
                    entry.TargetPid,
                    entry.Outcome,
                    entry.ExitCode,
                    entry.ActiveProcesses,
                    entry.Phase == ServiceAttemptPhase.Registered ? RegistrationReason : entry.Reason,
                    entry.ReservationHeld || entry.Phase == ServiceAttemptPhase.Registered))
                .ToArray();
            foreach (var id in persistence.Save(snapshot)) attempts.Remove(id);
        }
        catch (ServiceAttemptStoreCapacityException exception)
        {
            unavailable = exception.Message;
            throw;
        }
        catch (Exception exception)
        {
            unavailable = "ATTEMPT_STORE_UNAVAILABLE";
            throw new IOException(unavailable, exception);
        }
    }

    private void EnsureAvailable()
    {
        if (unavailable is not null) throw new IOException(unavailable);
    }

    internal static bool IsServiceRestartSafe(PersistedServiceAttempt attempt) => !attempt.Request.HoldForImport
        && (attempt.Reason == RegistrationReason || attempt.Phase is ServiceAttemptPhase.LaunchNotStarted or ServiceAttemptPhase.TerminalVerified);

    internal static void ValidateStored(PersistedServiceAttempt stored)
    {
        if (stored is null) throw new IOException("ATTEMPT_STORE_CORRUPT");
        try { Validate(stored.Request); }
        catch { throw new IOException("ATTEMPT_STORE_CORRUPT"); }
        if (!Enum.IsDefined(stored.Phase) || stored.Phase == ServiceAttemptPhase.Registered
            || (stored.Reason == RegistrationReason && (stored.Phase != ServiceAttemptPhase.Prepared || !stored.ReservationHeld
                || !UsesManagedWriterRegistration(stored.Request.Identity) || stored.Request.OperationDigest != RegistrationDigest
                || !stored.Request.Shared || stored.Request.ReservationKey != GlobalReservationKey
                || stored.Request.CancellationRequested || stored.Request.PublicationCommitted))
            || (stored.Outcome is not null && !Enum.IsDefined(stored.Outcome.Value))
            || (stored.TargetPid is <= 0)
            || (stored.Reason is { Length: > 128 })
            || (stored.Phase == ServiceAttemptPhase.Running && stored.TargetPid is null)
            || (stored.Phase == ServiceAttemptPhase.TerminationUnknown && String.IsNullOrWhiteSpace(stored.Reason))
            || (stored.Phase == ServiceAttemptPhase.TerminalVerified
                ? stored.Outcome is null || stored.ExitCode is null || stored.ActiveProcesses != 0
                : stored.Outcome is not null || stored.ExitCode is not null || stored.ActiveProcesses is not null)
            || (stored.Phase is ServiceAttemptPhase.Prepared or ServiceAttemptPhase.DispatchCommitted or ServiceAttemptPhase.LaunchNotStarted
                && stored.TargetPid is not null)
            || (!stored.ReservationHeld && stored.Phase is not (ServiceAttemptPhase.LaunchNotStarted or ServiceAttemptPhase.TerminalVerified)
                && !stored.Request.RegistryOnly))
            throw new IOException("ATTEMPT_STORE_CORRUPT");
    }
}
