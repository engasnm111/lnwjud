using System.Text.Json;
using System.Security.Cryptography;

namespace Lnwjud.Containment;

internal static class AttemptHistoryCapacityTests
{
    private const int LegacyCap = 32 * 1024 * 1024;
    private const string Caller = "S-1-5-21-1000";
    private static readonly JsonSerializerOptions Json = new() { PropertyNamingPolicy = JsonNamingPolicy.CamelCase };

    internal static void Run()
    {
        var directory = Directory.CreateTempSubdirectory("lnwjud-attempt-history-test-");
        try
        {
            var path = Path.Combine(directory.FullName, "attempts.json");
            var (first, unknown, import) = SeedLegacyStore(path);
            var original = File.ReadAllBytes(path);
            var writer = Writer(0);
            var interrupted = new ServiceAttemptLedgerPersistence(path)
            {
                BeforeHistoryCommitForTest = () => throw new IOException("BEFORE_HISTORY_COMMIT"),
            };
            ExpectFailure<IOException>(() => new ServiceAttemptLedger(interrupted).RegisterManagedWriter(writer, Caller),
                "ATTEMPT_STORE_UNAVAILABLE", "BEFORE_HISTORY_COMMIT");
            if (!File.ReadAllBytes(path).AsSpan().SequenceEqual(original))
                throw new Exception("Before the commit, the old ledger must remain byte-identical");
            ExpectFailure<IOException>(() => new ServiceAttemptLedger(new ServiceAttemptLedgerPersistence(path))
                .Inspect(writer, Caller), "SERVICE_RECOVERY_NATIVE_EVIDENCE_MISSING");

            interrupted = new ServiceAttemptLedgerPersistence(path)
            {
                AfterHistoryCommitForTest = () => throw new IOException("AFTER_HISTORY_COMMIT"),
            };
            ExpectFailure<IOException>(() => new ServiceAttemptLedger(interrupted).RegisterManagedWriter(writer, Caller),
                "ATTEMPT_STORE_UNAVAILABLE", "AFTER_HISTORY_COMMIT");
            var reopened = new ServiceAttemptLedger(new ServiceAttemptLedgerPersistence(path));
            var registered = reopened.RegisterManagedWriter(writer, Caller);
            if (registered.Phase != ServiceAttemptPhase.Registered || registered.ReservationHeld)
                throw new Exception("A new registration must not acquire a process reservation");
            var observation = reopened.Inspect(first.Request.Identity, Caller);
            if (observation.Phase != ServiceAttemptPhase.TerminalVerified || observation.TargetPid != first.TargetPid
                || observation.Outcome != first.Outcome || observation.ExitCode != first.ExitCode || observation.ReservationHeld
                || reopened.Prepare(first.Request) != observation
                || reopened.TryCommitDispatch(first.Request.Identity, Caller, first.Request.OperationDigest))
                throw new Exception("Archived attempt lost proof or permitted replay");
            ExpectFailure<UnauthorizedAccessException>(() => reopened.Inspect(first.Request.Identity, "S-1-5-21-999"), "ATTEMPT_OWNER_MISMATCH");
            ExpectFailure<IOException>(() => reopened.Prepare(first.Request with { OperationDigest = new string('e', 64) }), "ATTEMPT_ID_CONFLICT");
            if (reopened.Release(unknown.Request.Identity, Caller) != ReservationRelease.Retained
                || reopened.Release(import.Request.Identity, Caller) != ReservationRelease.Retained)
                throw new Exception("Compaction released unverified or import-held work");

            Parallel.For(1, 12, index =>
            {
                var next = Writer(index);
                if (reopened.RegisterManagedWriter(next, Caller).Phase != ServiceAttemptPhase.Registered)
                    throw new Exception("Concurrent writer registration was lost");
            });
            var document = JsonSerializer.Deserialize<ServiceAttemptLedgerDocument>(File.ReadAllBytes(path), Json)!;
            var sha = Convert.ToHexString(SHA256.HashData(original)).ToLowerInvariant();
            if (document.SchemaVersion != 3 || document.History is not { Length: > 0 } || document.LegacySnapshotSha256 != sha
                || document.Attempts.Length != 14 || !document.Attempts.Contains(unknown) || !document.Attempts.Contains(import)
                || !File.ReadAllBytes(Path.Combine(path + ".history", sha + ".legacy.json")).AsSpan().SequenceEqual(original))
                throw new Exception("The committed snapshot must retain live records and the original legacy bytes");
            var digest = document.History[0];
            var segment = Path.Combine(path + ".history", digest + ".json");
            File.Move(segment, segment + ".damaged");
            ExpectFailure<IOException>(() => new ServiceAttemptLedger(new ServiceAttemptLedgerPersistence(path)), "ATTEMPT_STORE_CORRUPT");
            Console.WriteLine("Verified archival commit recovery, concurrent admission, stored owner proof, unresolved reservations, and corrupt-history refusal.");
        }
        finally { directory.Delete(true); }
    }

    internal static async Task RunRpcAsync()
    {
        var directory = Directory.CreateTempSubdirectory("lnwjud-attempt-rpc-test-");
        try
        {
            var archival = Path.Combine(directory.FullName, "history-attempts.json");
            _ = SeedLegacyStore(archival);
            await VerifyRegistrationAsync(archival, expectedError: null);

            var saturated = Path.Combine(directory.FullName, "unresolved-attempts.json");
            PersistedServiceAttempt Registered(int index)
            {
                var request = new ServiceAttemptRequest(Writer(index), Caller,
                    ServiceAttemptLedger.GlobalReservationKey, new string('0', 64), Shared: true);
                return new(request, ServiceAttemptPhase.Prepared, null, null, null, null,
                    "SERVICE_MANAGED_WRITER_REGISTERED", true);
            }
            SeedNearLimit(saturated, Registered, []);
            var previous = File.ReadAllBytes(saturated);
            await VerifyRegistrationAsync(saturated, "ATTEMPT_STORE_SIZE_LIMIT");
            if (!File.ReadAllBytes(saturated).AsSpan().SequenceEqual(previous))
                throw new Exception("A saturated unresolved ledger was modified or released");
            Console.WriteLine("Authenticated Windows RPC admitted a writer after archival and reported active capacity exhaustion symbolically.");
        }
        finally { directory.Delete(true); }
    }

    private static async Task VerifyRegistrationAsync(string path, string? expectedError)
    {
        var pipe = "lnwjud-attempt-rpc-fixture-" + Guid.NewGuid().ToString("N");
        var ledger = new ServiceAttemptLedger(new ServiceAttemptLedgerPersistence(path));
        using var stop = new CancellationTokenSource();
        var server = WindowsContainmentService.RunAuthenticatedTestPipeServerAsync(pipe, ledger, stop.Token);
        try
        {
            var request = JsonSerializer.SerializeToUtf8Bytes(new { protocol = 3, command = "register_managed_writer", identity = Writer(900000) }, Json);
            using var reply = await NativeTests.SendServiceRpcAsync(pipe, request);
            var envelope = reply.RootElement;
            if (envelope.GetProperty("protocol").GetInt32() != 3
                || envelope.GetProperty("ok").GetBoolean() != (expectedError is null)
                || (expectedError is not null && envelope.GetProperty("error").GetString() != expectedError))
                throw new Exception("Unexpected capacity reply " + envelope.GetRawText());
        }
        finally
        {
            stop.Cancel();
            await server;
        }
    }

    private static (PersistedServiceAttempt First, PersistedServiceAttempt Unknown, PersistedServiceAttempt Import) SeedLegacyStore(string path)
    {
        PersistedServiceAttempt Terminal(int index)
        {
            var id = $"released-{index:D6}";
            var identity = new ServiceAttemptIdentity("task-" + id, "reservation-" + id, id, 1,
                new string('a', 64), "fixture-client", "fixture-session", "fixture-workspace");
            var request = new ServiceAttemptRequest(identity, Caller, ServiceAttemptLedger.GlobalReservationKey,
                new string('b', 64), Shared: true);
            return new(request, ServiceAttemptPhase.TerminalVerified, 4321,
                ServiceProcessOutcome.Completed, 0, 0, null, false);
        }
        var first = Terminal(0);
        var unknown = Terminal(990001) with
        {
            Phase = ServiceAttemptPhase.TerminationUnknown, Outcome = null, ExitCode = null, ActiveProcesses = null,
            ReservationHeld = true, Reason = "SERVICE_RESTART_REQUIRES_RECONCILIATION",
        };
        var import = Terminal(990002);
        import = import with
        {
            ReservationHeld = true,
            Request = import.Request with { HoldForImport = true, Shared = false, ReservationKey = path + ".isolated-import" },
        };
        unknown = unknown with { Request = unknown.Request with { ReservationKey = path + ".unknown" } };
        SeedNearLimit(path, Terminal, [unknown, import]);
        return (first, unknown, import);
    }

    private static void SeedNearLimit(string path, Func<int, PersistedServiceAttempt> record, PersistedServiceAttempt[] fixedRecords)
    {
        var documentBytes = JsonSerializer.SerializeToUtf8Bytes(new ServiceAttemptLedgerDocument(2, fixedRecords), Json).Length;
        var entryBytes = JsonSerializer.SerializeToUtf8Bytes(record(0), Json).Length + 1;
        var count = (LegacyCap - documentBytes + (fixedRecords.Length == 0 ? 1 : 0)) / entryBytes;
        var attempts = Enumerable.Range(0, count).Select(record).Concat(fixedRecords).ToArray();
        var bytes = JsonSerializer.SerializeToUtf8Bytes(new ServiceAttemptLedgerDocument(2, attempts), Json);
        if (bytes.Length > LegacyCap || LegacyCap - bytes.Length >= entryBytes)
            throw new Exception("The fixture must fill the legacy limit to within one historical record");
        File.WriteAllBytes(path, bytes);
        Console.WriteLine($"Legacy capacity fixture has {count} history or registration records, {bytes.Length} bytes, and {LegacyCap - bytes.Length} bytes free.");
    }

    private static ServiceAttemptIdentity Writer(int index) => new(
        $"writer-{index:D6}-{new string('w', 140)}", "managed-writer-v2-" + Guid.NewGuid().ToString("D"),
        $"fresh-{index:D6}", 1, new string('c', 64), "fixture-client-" + new string('c', 140),
        "fixture-session-" + new string('s', 140), "fixture-workspace-" + new string('w', 140));

    private static void ExpectFailure<T>(Action step, string expected, string? cause = null) where T : Exception
    {
        try { step(); }
        catch (T exception) when (exception.Message == expected && (cause is null || exception.InnerException?.Message == cause)) { return; }
        throw new Exception("Expected " + expected);
    }
}
