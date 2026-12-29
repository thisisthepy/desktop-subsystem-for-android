using System.Globalization;

namespace Dsa.Settings.Core;

/// <summary>Backing up all of Android's data to one file, and restoring it.</summary>
public sealed partial class SettingsViewModel
{
    private bool _savingData;
    private bool _restoringData;
    private string _dataBackupDone = "";

    /// <summary>What the confirmation of a restore says is lost.</summary>
    public string DataRestoreWarning => _text.Get("DataRestore_Warning");

    public bool IsSavingData => _savingData;

    public bool IsRestoringData => _restoringData;

    /// <summary>Whether a backup or a restore can start: not while either, or a reset, runs.</summary>
    public bool CanUseDataBackup => !_busy && !_resetting && !_savingData && !_restoringData;

    /// <summary>What the last backup or restore did, once it finished.</summary>
    public string DataBackupDone => _dataBackupDone;

    public bool HasDataBackupDone => _dataBackupDone.Length > 0;

    /// <summary>Writes all of Android's data to the file the user picked. Android stops
    /// first.</summary>
    public Task SaveDataAsync(string path) => RunDataBackupAsync(on => _savingData = on, async () =>
    {
        var made = await _service.BackUpDataAsync(path).ConfigureAwait(true);
        return string.Format(CultureInfo.CurrentCulture, _text.Get("DataBackup_Saved"), made.Path,
            Format.Size((ulong)Math.Max(0, made.Bytes) / 1024));
    });

    /// <summary>Replaces Android's data with the file's. The page asks the user first, with
    /// <see cref="DataRestoreWarning"/>; this does not ask again.</summary>
    public Task RestoreDataAsync(string path) => RunDataBackupAsync(on => _restoringData = on, async () =>
    {
        var used = await _service.RestoreDataAsync(path).ConfigureAwait(true);
        return string.Format(CultureInfo.CurrentCulture, _text.Get("DataBackup_Restored"),
            used.MadeAt.ToLocalTime().ToString("g", CultureInfo.CurrentCulture));
    });

    private async Task RunDataBackupAsync(Action<bool> running, Func<Task<string>> work)
    {
        running(true);
        _dataBackupDone = "";
        _error = null;
        ChangedAll();
        try
        {
            _dataBackupDone = await work().ConfigureAwait(true);
        }
        catch (Exception e)
        {
            _error = Format.Problem(_text, e);
        }
        finally
        {
            running(false);
            ChangedAll();
        }
    }
}
