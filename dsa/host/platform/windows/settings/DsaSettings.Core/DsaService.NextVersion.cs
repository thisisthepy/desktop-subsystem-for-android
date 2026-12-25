using System.Text.Json;

namespace Dsa.Settings.Core;

/// <summary>What the user answered when DSA offered its next major version.</summary>
public enum NextVersionAnswer
{
    /// <summary>Nothing yet.</summary>
    None,
    /// <summary>DSA asks again after a while.</summary>
    Later,
    /// <summary>DSA does not ask again.</summary>
    Stay,
}

/// <summary>The free space the move to the next major version needs on one volume.</summary>
public sealed record VolumeNeed(string Volume, long NeededBytes, long FreeBytes, long ShortBytes);

/// <summary>The next major version of DSA, as <c>dsa next-version --json</c> prints it.
/// <see cref="Version"/> is null when none is offered, <see cref="Obstacle"/> when nothing
/// keeps it from starting.</summary>
public sealed record NextVersionInfo(
    string? Version,
    NextVersionAnswer Answer,
    IReadOnlyList<VolumeNeed> Needs,
    IReadOnlyList<string> OtherAccounts,
    string? Obstacle);

/// <summary>A backup of all of Android's data in one file.</summary>
public sealed record DataBackupInfo(string Path, long Bytes, DateTimeOffset MadeAt, string DsaVersion);

/// <summary>The choice of DSA's next major version, and the backup of Android's data as one
/// file.</summary>
public sealed partial class DsaService
{
    private static NextVersionInfo ReadNextVersion(JsonElement json) => new(
        OptionalString(json, "version") is { Length: > 0 } version ? version : null,
        OptionalString(json, "answer") switch
        {
            "later" => NextVersionAnswer.Later,
            "stay" => NextVersionAnswer.Stay,
            _ => NextVersionAnswer.None,
        },
        json.TryGetProperty("needs", out var needs) && needs.ValueKind == JsonValueKind.Array
            ? needs.EnumerateArray().Select(need => new VolumeNeed(
                String(need, "volume"),
                Long(need, "needed_bytes"),
                Long(need, "free_bytes"),
                Long(need, "short_bytes"))).ToList()
            : new List<VolumeNeed>(),
        OptionalStrings(json, "other_accounts") ?? Array.Empty<string>(),
        OptionalString(json, "obstacle") is { Length: > 0 } obstacle ? obstacle : null);

    private static DataBackupInfo ReadDataBackup(JsonElement json) => new(
        String(json, "path"),
        Long(json, "bytes"),
        DateTimeOffset.FromUnixTimeSeconds(Long(json, "made_at")),
        String(json, "dsa_version"));

    /// <summary>The next major version, if one is offered, and what the move to it needs.</summary>
    public async Task<NextVersionInfo> NextVersionAsync() =>
        ReadNextVersion(await RunJsonAsync("next-version").ConfigureAwait(true));

    /// <summary>Keeps what the user answered: ask again later, or stay on this version.</summary>
    public Task AnswerNextVersionAsync(NextVersionAnswer answer) => answer switch
    {
        NextVersionAnswer.Later => RunJsonAsync("next-version", "later"),
        NextVersionAnswer.Stay => RunJsonAsync("next-version", "stay"),
        _ => throw new ArgumentOutOfRangeException(nameof(answer)),
    };

    /// <summary>Starts the update to the next major version, after a backup to
    /// <paramref name="backup"/>, or without one when it is null. Returns once the data has
    /// moved and the installation begins.</summary>
    public async Task<ProgramUpdateAnswer> StartNextVersionAsync(string? backup, bool otherAccounts)
    {
        var args = new List<string> { "next-version", "update" };
        if (backup is null)
        {
            args.Add("--without-backup");
        }
        else
        {
            args.Add("--backup");
            args.Add(backup);
        }
        if (otherAccounts)
        {
            args.Add("--other-accounts");
        }
        return ReadProgramUpdateAnswer(await RunJsonAsync(args.ToArray()).ConfigureAwait(true));
    }

    /// <summary>Stops Android and writes all of its data to one file.</summary>
    public async Task<DataBackupInfo> BackUpDataAsync(string path) =>
        ReadDataBackup(await RunJsonAsync("data-backup", path).ConfigureAwait(true));

    /// <summary>Stops Android and replaces its data with the backup's. The page asks the user
    /// first.</summary>
    public async Task<DataBackupInfo> RestoreDataAsync(string path) =>
        ReadDataBackup(await RunJsonAsync("data-backup", "restore", path, "--yes").ConfigureAwait(true));
}
