using System.Text.Json;
using System.Text.Json.Serialization;
using System.Runtime.InteropServices;
using System.Security.AccessControl;
using System.Security.Cryptography;
using System.Security.Principal;

namespace Lnwjud.Containment;

internal sealed record PersistedServiceAttempt(
    ServiceAttemptRequest Request,
    ServiceAttemptPhase Phase,
    int? TargetPid,
    ServiceProcessOutcome? Outcome,
    int? ExitCode,
    int? ActiveProcesses,
    string? Reason,
    bool ReservationHeld);

internal sealed record ServiceAttemptLedgerDocument(int SchemaVersion, PersistedServiceAttempt[] Attempts,
    [property: JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull)] string[]? History = null,
    [property: JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull)] string? LegacySnapshotSha256 = null);

internal sealed class ServiceAttemptStoreCapacityException() : IOException("ATTEMPT_STORE_SIZE_LIMIT");

/// <summary>
/// Crash-safe snapshot storage. The caller must place this file in a directory whose
/// ACL permits writes only to the service identity and administrators.
/// </summary>
internal sealed class ServiceAttemptLedgerPersistence
{
    private const int LegacySchemaVersion = 2;
    private const int HistorySchemaVersion = 3;
    private const int MaximumStoreBytes = 32 * 1024 * 1024;
    private const int MaximumAttempts = 100_000;
    private const int CompactAfterBytes = 1024 * 1024;
    private const int ArchiveBatchSize = 2048;
    private const uint MoveReplaceExisting = 0x1;
    private const uint MoveWriteThrough = 0x8;
    private static readonly JsonSerializerOptions Json = new()
    {
        PropertyNamingPolicy = JsonNamingPolicy.CamelCase,
        UnmappedMemberHandling = JsonUnmappedMemberHandling.Disallow,
    };

    private readonly string filename;
    private readonly string historyDirectory;
    private readonly Dictionary<string, string> archivedAttempts = new(StringComparer.Ordinal);
    private readonly Dictionary<string, List<string>> archivedMcpAttempts = new(StringComparer.Ordinal);
    private string[] history = [];
    private string? legacySnapshotSha256;
    internal string OutputStoreDirectory => Path.Combine(Path.GetDirectoryName(filename)!, "output");

#if NATIVE_CONTAINMENT_TESTS
    internal Action? BeforeHistoryCommitForTest { get; set; }
    internal Action? AfterHistoryCommitForTest { get; set; }
#endif

    internal ServiceAttemptLedgerPersistence(string filename)
    {
        if (!Path.IsPathFullyQualified(filename)) throw new IOException("ATTEMPT_STORE_PATH_INVALID");
        this.filename = Path.GetFullPath(filename);
        historyDirectory = this.filename + ".history";
        var parent = Path.GetDirectoryName(this.filename);
        if (parent is null || !Directory.Exists(parent)) throw new IOException("ATTEMPT_STORE_DIRECTORY_UNAVAILABLE");
        EnsureNoReparsePoints(this.filename);
    }

    internal PersistedServiceAttempt[] Load()
    {
        EnsureNoReparsePoints(filename);

        try
        {
            archivedAttempts.Clear();
            archivedMcpAttempts.Clear();
            history = [];
            legacySnapshotSha256 = null;
            byte[] bytes;
            try { bytes = ReadBytes(filename); }
            catch (FileNotFoundException) when (!PathExists(historyDirectory)) { return []; }
            var document = Decode(bytes);
            if (document.SchemaVersion is 1 or LegacySchemaVersion)
            {
                if (document.History is not null || document.LegacySnapshotSha256 is not null
                    || document.SchemaVersion == 1 && document.Attempts.Any(attempt => attempt?.Request?.RegistryOnly == true))
                    throw new InvalidDataException("ATTEMPT_STORE_SCHEMA_INVALID");
                return document.Attempts;
            }
            if (document.SchemaVersion != HistorySchemaVersion || document.History is not { Length: > 0 } references
                || references.Distinct(StringComparer.Ordinal).Count() != references.Length)
                throw new InvalidDataException("ATTEMPT_STORE_SCHEMA_INVALID");

            foreach (var digest in references) IndexArchive(digest, ReadArchive(digest));
            if (document.LegacySnapshotSha256 is { } legacy)
                _ = ReadHashed(HistoryPath(legacy, ".legacy.json"), legacy);
            history = references;
            legacySnapshotSha256 = document.LegacySnapshotSha256;
            return document.Attempts;
        }
        catch (Exception exception) when (exception is JsonException or InvalidDataException or IOException or UnauthorizedAccessException or ArgumentException)
        {
            throw new IOException("ATTEMPT_STORE_CORRUPT", exception);
        }
    }

    internal string[] Save(PersistedServiceAttempt[] attempts)
    {
        var bytes = Encode(attempts, history, legacySnapshotSha256);
        if (bytes.Length <= CompactAfterBytes && attempts.Length <= MaximumAttempts)
        {
            WriteAtomically(filename, bytes, replace: true);
            return [];
        }

        var eligible = attempts.Where(CanArchive).ToArray();
        if (eligible.Length == 0)
        {
            CheckCapacity(bytes, attempts.Length);
            WriteAtomically(filename, bytes, replace: true);
            return [];
        }
        var active = attempts.Where(attempt => !CanArchive(attempt)).ToArray();
        CheckCapacity(Encode(active, history, legacySnapshotSha256), active.Length);
        EnsureNoReparsePoints(historyDirectory);
        Directory.CreateDirectory(historyDirectory);
        EnsureNoReparsePoints(historyDirectory);
        var legacyDigest = legacySnapshotSha256;
        if (history.Length == 0 && PathExists(filename))
            legacyDigest = SaveImmutable(ReadBytes(filename), ".legacy.json");
        var archived = new List<(string Digest, PersistedServiceAttempt[] Attempts)>();
        foreach (var batch in eligible.Chunk(ArchiveBatchSize)) StageArchive(batch, archived);
        var references = history.Concat(archived.Select(batch => batch.Digest)).ToArray();
        bytes = Encode(active, references, legacyDigest);
        CheckCapacity(bytes, active.Length);

        // The active snapshot is the commit point. Before its replacement, every
        // attempt still exists in the old ledger, regardless of staged segments.
#if NATIVE_CONTAINMENT_TESTS
        BeforeHistoryCommitForTest?.Invoke();
#endif
        WriteAtomically(filename, bytes, replace: true);
#if NATIVE_CONTAINMENT_TESTS
        AfterHistoryCommitForTest?.Invoke();
#endif
        foreach (var batch in archived) IndexArchive(batch.Digest, batch.Attempts);
        history = references;
        legacySnapshotSha256 = legacyDigest;
        return eligible.Select(attempt => attempt.Request.Identity.AttemptId).ToArray();
    }

    internal bool ContainsArchivedAttempt(string id) => archivedAttempts.ContainsKey(id);

    internal IEnumerable<string> ArchivedMcpAttempts(string taskId) =>
        archivedMcpAttempts.TryGetValue(taskId, out var ids) ? ids : [];

    internal PersistedServiceAttempt? ReadArchivedAttempt(string id)
    {
        if (!archivedAttempts.TryGetValue(id, out var digest)) return null;
        return ReadArchive(digest).FirstOrDefault(attempt => attempt.Request.Identity.AttemptId == id)
            ?? throw new IOException("ATTEMPT_STORE_CORRUPT");
    }

    private void StageArchive(PersistedServiceAttempt[] attempts,
        List<(string Digest, PersistedServiceAttempt[] Attempts)> archived)
    {
        var bytes = Encode(attempts, [], null);
        if (bytes.Length > MaximumStoreBytes && attempts.Length > 1)
        {
            var middle = attempts.Length / 2;
            StageArchive(attempts[..middle], archived);
            StageArchive(attempts[middle..], archived);
            return;
        }
        CheckCapacity(bytes, attempts.Length);
        archived.Add((SaveImmutable(bytes, ".json"), attempts));
    }

    private PersistedServiceAttempt[] ReadArchive(string digest)
    {
        var document = Decode(ReadHashed(HistoryPath(digest, ".json"), digest));
        if (document.SchemaVersion != LegacySchemaVersion || document.Attempts.Length == 0
            || document.History is not null || document.LegacySnapshotSha256 is not null)
            throw new InvalidDataException("ATTEMPT_STORE_SCHEMA_INVALID");
        return document.Attempts;
    }

    private void IndexArchive(string digest, PersistedServiceAttempt[] attempts)
    {
        foreach (var attempt in attempts)
        {
            ServiceAttemptLedger.ValidateStored(attempt);
            var identity = attempt.Request.Identity;
            if (!CanArchive(attempt) || !archivedAttempts.TryAdd(identity.AttemptId, digest))
                throw new InvalidDataException("ATTEMPT_STORE_CORRUPT");
            if (attempt.Request.RegistryOnly)
            {
                if (!archivedMcpAttempts.TryGetValue(identity.TaskId, out var ids))
                    archivedMcpAttempts.Add(identity.TaskId, ids = []);
                ids.Add(identity.AttemptId);
            }
        }
    }

    private static bool CanArchive(PersistedServiceAttempt attempt) => !attempt.ReservationHeld
        && !attempt.Request.HoldForImport
        && (attempt.Phase == ServiceAttemptPhase.LaunchNotStarted
            || (attempt.Phase == ServiceAttemptPhase.TerminalVerified
                && (attempt.Outcome != ServiceProcessOutcome.Interrupted || attempt.TargetPid is not null
                    || attempt.Request.OperationDigest != attempt.Request.Identity.RequestDigest)));

    private string SaveImmutable(byte[] bytes, string suffix)
    {
        var digest = Hash(bytes);
        var target = HistoryPath(digest, suffix);
        if (PathExists(target)) _ = ReadHashed(target, digest);
        else WriteAtomically(target, bytes, replace: false);
        return digest;
    }

    private string HistoryPath(string digest, string suffix)
    {
        if (digest is null || digest.Length != 64 || digest.Any(character => character is not (>= 'a' and <= 'f' or >= '0' and <= '9')))
            throw new InvalidDataException("ATTEMPT_STORE_HISTORY_DIGEST_INVALID");
        return Path.Combine(historyDirectory, digest + suffix);
    }

    private static byte[] ReadHashed(string path, string digest)
    {
        var bytes = ReadBytes(path);
        if (Hash(bytes) != digest) throw new InvalidDataException("ATTEMPT_STORE_HISTORY_HASH_MISMATCH");
        return bytes;
    }

    private static string Hash(byte[] bytes) => Convert.ToHexString(SHA256.HashData(bytes)).ToLowerInvariant();

    private static ServiceAttemptLedgerDocument Decode(byte[] bytes)
    {
        var document = JsonSerializer.Deserialize<ServiceAttemptLedgerDocument>(bytes, Json)
            ?? throw new InvalidDataException("ATTEMPT_STORE_EMPTY");
        if (document.Attempts is null || document.Attempts.Length > MaximumAttempts)
            throw new InvalidDataException("ATTEMPT_STORE_SCHEMA_INVALID");
        return document;
    }

    private static byte[] Encode(PersistedServiceAttempt[] attempts, string[] references, string? legacy) =>
        JsonSerializer.SerializeToUtf8Bytes(references.Length == 0
            ? new ServiceAttemptLedgerDocument(LegacySchemaVersion, attempts)
            : new ServiceAttemptLedgerDocument(HistorySchemaVersion, attempts, references, legacy), Json);

    private static void CheckCapacity(byte[] bytes, int count)
    {
        if (bytes.Length > MaximumStoreBytes || count > MaximumAttempts)
            throw new ServiceAttemptStoreCapacityException();
    }

    private static byte[] ReadBytes(string path)
    {
        EnsureNoReparsePoints(path);
        using var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read | FileShare.Delete);
        if (stream.Length is < 2 or > MaximumStoreBytes) throw new InvalidDataException("ATTEMPT_STORE_SIZE_INVALID");
        var bytes = new byte[(int)stream.Length];
        stream.ReadExactly(bytes);
        if (stream.ReadByte() != -1) throw new IOException("ATTEMPT_STORE_READBACK_FAILED");
        return bytes;
    }

    private static bool PathExists(string path)
    {
        try { _ = File.GetAttributes(path); return true; }
        catch (FileNotFoundException) { return false; }
        catch (DirectoryNotFoundException) { return false; }
    }

    private static void WriteAtomically(string path, byte[] bytes, bool replace)
    {
        EnsureNoReparsePoints(path);
        var temporary = path + "." + Guid.NewGuid().ToString("N") + ".tmp";
        try
        {
            using (var stream = new FileStream(temporary, FileMode.CreateNew, FileAccess.Write, FileShare.None, 4096, FileOptions.WriteThrough))
            {
                stream.Write(bytes);
                stream.Flush(true);
            }
            if (!MoveFileExW(temporary, path, MoveWriteThrough | (replace ? MoveReplaceExisting : 0)))
                throw new IOException("ATTEMPT_STORE_PUBLISH_FAILED");
            if (!ReadBytes(path).AsSpan().SequenceEqual(bytes)) throw new IOException("ATTEMPT_STORE_READBACK_FAILED");
        }
        finally
        {
            if (File.Exists(temporary)) File.Delete(temporary);
        }
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool MoveFileExW(string existing, string destination, uint flags);

    internal static void EnsureNoReparsePoints(string target)
    {
        var current = Path.GetFullPath(target);
        while (true)
        {
            try
            {
                if ((File.GetAttributes(current) & FileAttributes.ReparsePoint) != 0) throw new IOException("ATTEMPT_STORE_REPARSE_PATH_REFUSED");
            }
            catch (FileNotFoundException) { }
            catch (DirectoryNotFoundException) { }
            var parent = Directory.GetParent(current);
            if (parent is null) return;
            current = parent.FullName;
        }
    }
}

internal sealed record ServiceOutputSnapshot(
    int SchemaVersion,
    ServiceAttemptIdentity Identity,
    string AuthenticatedCallerSid,
    byte[] Stdout,
    byte[] Stderr,
    bool StdoutTruncated,
    bool StderrTruncated,
    bool Complete,
    string? IncompleteReason);

internal sealed record ServiceOutputEnvelope(ServiceOutputSnapshot Snapshot, string Sha256);

internal sealed class ServiceOutputStore
{
    internal const int MaximumStreamBytes = 262_144;
    internal const int MaximumSnapshots = 256;
    internal const long MaximumStoreBytes = 128L * 1024 * 1024;
    private const int MaximumSnapshotBytes = 768 * 1024;
    private static readonly object Gate = new();
    private static readonly JsonSerializerOptions Json = new()
    {
        PropertyNamingPolicy = JsonNamingPolicy.CamelCase,
        UnmappedMemberHandling = JsonUnmappedMemberHandling.Disallow,
    };
    private readonly string directory;
    private readonly SecurityIdentifier serviceSid = CurrentServiceSid();

    private static SecurityIdentifier CurrentServiceSid()
    {
        using var identity = WindowsIdentity.GetCurrent();
        return identity.User ?? throw new IOException("SERVICE_OUTPUT_IDENTITY_UNAVAILABLE");
    }

    internal ServiceOutputStore(string directory)
    {
        this.directory = Path.GetFullPath(directory);
        ServiceAttemptLedgerPersistence.EnsureNoReparsePoints(this.directory);
        var security = new DirectorySecurity();
        security.SetAccessRuleProtection(isProtected: true, preserveInheritance: false);
        security.SetOwner(serviceSid);
        foreach (var sid in new[] { serviceSid, new SecurityIdentifier(WellKnownSidType.LocalSystemSid, null), new SecurityIdentifier(WellKnownSidType.BuiltinAdministratorsSid, null) }.Distinct())
            security.AddAccessRule(new FileSystemAccessRule(sid, FileSystemRights.FullControl,
                InheritanceFlags.ContainerInherit | InheritanceFlags.ObjectInherit, PropagationFlags.None, AccessControlType.Allow));
        security.CreateDirectory(this.directory);
        ServiceAttemptLedgerPersistence.EnsureNoReparsePoints(this.directory);
        ValidateAcl(new DirectoryInfo(this.directory).GetAccessControl(AccessControlSections.Owner | AccessControlSections.Access));
    }

    private string Filename(ServiceAttemptIdentity identity) => Path.Combine(directory,
        Convert.ToHexString(System.Security.Cryptography.SHA256.HashData(
            System.Text.Encoding.UTF8.GetBytes(identity.AttemptId))).ToLowerInvariant() + ".json");

    internal void Save(ServiceOutputSnapshot snapshot)
    {
        lock (Gate)
        {
            var filename = Filename(snapshot.Identity);
            ServiceAttemptLedgerPersistence.EnsureNoReparsePoints(filename);
            ValidatePaths(filename);
            var digest = Convert.ToHexString(System.Security.Cryptography.SHA256.HashData(
                JsonSerializer.SerializeToUtf8Bytes(snapshot, Json)));
            var bytes = JsonSerializer.SerializeToUtf8Bytes(new ServiceOutputEnvelope(snapshot, digest), Json);
            if (bytes.Length > MaximumSnapshotBytes) throw new IOException("SERVICE_OUTPUT_SIZE_LIMIT");
            var temporary = Path.Combine(directory, "snapshot.tmp");
            ServiceAttemptLedgerPersistence.EnsureNoReparsePoints(temporary);
            if (File.Exists(temporary))
                ValidateAcl(new FileInfo(temporary).GetAccessControl(AccessControlSections.Owner | AccessControlSections.Access));
            Prune(filename, bytes.Length);
            try
            {
                using (var stream = new FileStream(temporary, FileMode.Create, FileAccess.Write, FileShare.None, 4096, FileOptions.WriteThrough))
                {
                    stream.Write(bytes);
                    stream.Flush(true);
                }
                File.Move(temporary, filename, true);
                ServiceAttemptLedgerPersistence.EnsureNoReparsePoints(filename);
                if (!File.ReadAllBytes(filename).AsSpan().SequenceEqual(bytes))
                    throw new IOException("SERVICE_OUTPUT_READBACK_FAILED");
            }
            finally
            {
                ServiceAttemptLedgerPersistence.EnsureNoReparsePoints(temporary);
                if (File.Exists(temporary)) File.Delete(temporary);
            }
        }
    }

    internal ServiceOutputSnapshot Load(ServiceAttemptIdentity identity, string callerSid)
    {
        lock (Gate)
        {
            var filename = Filename(identity);
            ServiceAttemptLedgerPersistence.EnsureNoReparsePoints(filename);
            if (!File.Exists(filename)) throw new IOException("SERVICE_OUTPUT_UNAVAILABLE");
            ValidatePaths(filename);
            try
            {
                using var stream = new FileStream(filename, FileMode.Open, FileAccess.Read, FileShare.Read);
                if (stream.Length is < 2 or > MaximumSnapshotBytes) throw new InvalidDataException();
                var envelope = JsonSerializer.Deserialize<ServiceOutputEnvelope>(stream, Json) ?? throw new InvalidDataException();
                var snapshot = envelope.Snapshot ?? throw new InvalidDataException();
                var digest = Convert.ToHexString(System.Security.Cryptography.SHA256.HashData(
                    JsonSerializer.SerializeToUtf8Bytes(snapshot, Json)));
                if (!string.Equals(envelope.Sha256, digest, StringComparison.Ordinal)
                    || snapshot.SchemaVersion != 1 || snapshot.Identity != identity
                    || !string.Equals(snapshot.AuthenticatedCallerSid, callerSid, StringComparison.Ordinal)
                    || snapshot.Stdout is null || snapshot.Stderr is null
                    || snapshot.Stdout.Length > MaximumStreamBytes || snapshot.Stderr.Length > MaximumStreamBytes
                    || snapshot.Complete && snapshot.IncompleteReason is not null
                    || !snapshot.Complete && string.IsNullOrWhiteSpace(snapshot.IncompleteReason))
                    throw new InvalidDataException();
                return snapshot;
            }
            catch (Exception exception) when (exception is JsonException or InvalidDataException or IOException or UnauthorizedAccessException or ArgumentException)
            {
                throw new IOException("SERVICE_OUTPUT_CORRUPT", exception);
            }
        }
    }

    private void ValidatePaths(string filename)
    {
        ValidateAcl(new DirectoryInfo(directory).GetAccessControl(AccessControlSections.Owner | AccessControlSections.Access));
        if (File.Exists(filename))
            ValidateAcl(new FileInfo(filename).GetAccessControl(AccessControlSections.Owner | AccessControlSections.Access));
    }

    private void ValidateAcl(FileSystemSecurity security)
    {
        var system = new SecurityIdentifier(WellKnownSidType.LocalSystemSid, null);
        var administrators = new SecurityIdentifier(WellKnownSidType.BuiltinAdministratorsSid, null);
        bool Trusted(SecurityIdentifier sid) => sid.Equals(serviceSid) || sid.Equals(system) || sid.Equals(administrators);
        if (security.GetOwner(typeof(SecurityIdentifier)) is not SecurityIdentifier owner || !Trusted(owner))
            throw new IOException("SERVICE_OUTPUT_OWNER_REFUSED");
        const FileSystemRights mutation = FileSystemRights.Write | FileSystemRights.Delete
            | FileSystemRights.DeleteSubdirectoriesAndFiles | FileSystemRights.ChangePermissions | FileSystemRights.TakeOwnership
            | (FileSystemRights)0x40000000 | (FileSystemRights)0x10000000;
        foreach (FileSystemAccessRule rule in security.GetAccessRules(true, true, typeof(SecurityIdentifier)))
        {
            if (rule.AccessControlType == AccessControlType.Allow && !Trusted((SecurityIdentifier)rule.IdentityReference)
                && (rule.FileSystemRights & mutation) != 0)
                throw new IOException("SERVICE_OUTPUT_WRITE_ACL_REFUSED");
        }
    }

    private void Prune(string replacing, int incomingBytes)
    {
        ServiceAttemptLedgerPersistence.EnsureNoReparsePoints(directory);
        var files = new DirectoryInfo(directory).GetFiles("*.json").OrderBy(file => file.LastWriteTimeUtc).ToList();
        foreach (var file in files) ServiceAttemptLedgerPersistence.EnsureNoReparsePoints(file.FullName);
        files.RemoveAll(file => string.Equals(file.FullName, replacing, StringComparison.OrdinalIgnoreCase));
        var bytes = files.Sum(file => file.Length);
        var count = files.Count;
        foreach (var file in files)
        {
            if (count < MaximumSnapshots && bytes + incomingBytes <= MaximumStoreBytes) break;
            File.Delete(file.FullName);
            bytes -= file.Length;
            count--;
        }
    }
}
