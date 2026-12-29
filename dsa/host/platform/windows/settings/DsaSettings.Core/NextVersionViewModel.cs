using System.Globalization;

namespace Dsa.Settings.Core;

/// <summary>The next major version of DSA on the Updates page: what it changes, the free space
/// the move needs, whose data moves, and the user's answer. Nothing starts unless the user
/// chooses it here.</summary>
public sealed class NextVersionViewModel : ObservableObject
{
    private readonly DsaService _service;
    private readonly ITextSource _text;
    private readonly ProgramUpdateViewModel _update;
    private NextVersionInfo? _info;
    private bool _answering;
    private string? _error;

    public NextVersionViewModel(DsaService service, ITextSource text, ProgramUpdateViewModel update)
    {
        _service = service;
        _text = text;
        _update = update;
        _update.PropertyChanged += (_, _) => ChangedAll();
    }

    /// <summary>The four points of the explanation, in the order they are read: the structure
    /// changes, apps and data move, how long it takes, how long this version is supported.
    /// Every language says the same four.</summary>
    public static readonly IReadOnlyList<string> Points = new[]
    {
        "NextVersion_Structure", "NextVersion_Move", "NextVersion_Time", "NextVersion_Support",
    };

    private string Version => _info?.Version ?? "";

    /// <summary>Whether a next major version is there to choose. The section stays away while
    /// the update runs: the page then shows its progress.</summary>
    public bool IsOffered => Version.Length > 0 && !_update.InProgress;

    public string Title => Fill("NextVersion_Title");
    public string StructureText => Fill(Points[0]);
    public string MoveText => Fill(Points[1]);
    public string TimeText => Fill(Points[2]);
    public string SupportText => Fill(Points[3]);

    /// <summary>The free space the move needs, one line for each volume.</summary>
    public string NeedText => string.Join("\n", Needs.Select(need => string.Format(
        CultureInfo.CurrentCulture, _text.Get("NextVersion_Need"), need.Volume, Bytes(need.NeededBytes), Bytes(need.FreeBytes))));

    public bool HasNeed => Needs.Count > 0;

    private IReadOnlyList<VolumeNeed> Needs => _info?.Needs ?? Array.Empty<VolumeNeed>();

    private IReadOnlyList<string> Others => _info?.OtherAccounts ?? Array.Empty<string>();

    /// <summary>The other accounts of this computer whose Android data moves too.</summary>
    public string OthersText => HasOthers
        ? string.Format(CultureInfo.CurrentCulture, _text.Get("NextVersion_Others"), string.Join(", ", Others))
        : "";

    public bool HasOthers => Others.Count > 0;

    /// <summary>What the user answered before, if anything.</summary>
    public string AnswerText => _info?.Answer switch
    {
        NextVersionAnswer.Later => _text.Get("NextVersion_AnsweredLater"),
        NextVersionAnswer.Stay => _text.Get("NextVersion_AnsweredStay"),
        _ => "",
    };

    public bool HasAnswer => AnswerText.Length > 0;

    /// <summary>Why the update cannot start now: how much space is missing on which volume, or
    /// what else the service says.</summary>
    public string ObstacleText
    {
        get
        {
            var missing = Needs.Where(need => need.ShortBytes > 0).ToList();
            return missing.Count > 0
                ? string.Join("\n", missing.Select(need => string.Format(
                    CultureInfo.CurrentCulture, _text.Get("NextVersion_Short"), need.Volume, Bytes(need.ShortBytes))))
                : _info?.Obstacle ?? "";
        }
    }

    public bool HasObstacle => IsOffered && ObstacleText.Length > 0;

    public bool CanUpdate => IsOffered && !HasObstacle && !_answering;

    /// <summary>Whether an answer can be given: it changes nothing but when DSA asks again.</summary>
    public bool CanAnswer => IsOffered && !_answering;

    /// <summary>What the question for a backup says.</summary>
    public string BackupQuestion => Fill("NextVersion_BackupBody");

    /// <summary>What the user agrees to when going on without a backup.</summary>
    public string NoBackupWarning => Fill("NextVersion_NoBackupBody");

    /// <summary>What the user agrees to when other accounts' data moves too.</summary>
    public string OthersWarning => string.Format(
        CultureInfo.CurrentCulture, _text.Get("NextVersion_OthersBody"), string.Join(", ", Others));

    public string Error => _error ?? "";
    public bool HasError => _error is not null;

    private string Fill(string key) => string.Format(CultureInfo.CurrentCulture, _text.Get(key), Version);

    private static string Bytes(long bytes) => Format.Size((ulong)Math.Max(0, bytes) / 1024);

    /// <summary>Asks the service whether a next major version is offered. A service that cannot
    /// say offers none: the page's other cards say what is wrong with it.</summary>
    public async Task LoadAsync()
    {
        try
        {
            _info = await _service.NextVersionAsync().ConfigureAwait(true);
        }
        catch (DsaException)
        {
            _info = null;
        }
        ChangedAll();
    }

    /// <summary>Keeps the user's answer, later or stay.</summary>
    public async Task AnswerAsync(NextVersionAnswer answer)
    {
        if (_answering)
        {
            return;
        }
        _answering = true;
        _error = null;
        ChangedAll();
        try
        {
            await _service.AnswerNextVersionAsync(answer).ConfigureAwait(true);
            await LoadAsync().ConfigureAwait(true);
        }
        catch (Exception e)
        {
            _error = Format.Problem(_text, e);
        }
        finally
        {
            _answering = false;
            ChangedAll();
        }
    }

    /// <summary>Starts the update, after a backup to <paramref name="backup"/>, or without one
    /// when it is null, which the page asks the user twice about. Other accounts' data moves
    /// only as the page has confirmed it. A refusal is in <see cref="Error"/>, and nothing has
    /// changed then.</summary>
    public async Task UpdateAsync(string? backup)
    {
        _error = null;
        await _update.StartNextVersionAsync(backup, HasOthers).ConfigureAwait(true);
        if (_update.HasError)
        {
            _error = _update.Error;
            // What kept it from starting may have changed what is needed.
            await LoadAsync().ConfigureAwait(true);
        }
        ChangedAll();
    }
}
