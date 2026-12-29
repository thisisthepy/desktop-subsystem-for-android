using System.Windows;
using Microsoft.Win32;

namespace Dsa.Settings;

/// <summary>Picks the file that holds a backup of all of Android's data.</summary>
internal static class DataBackupFile
{
    private const string Extension = ".dsabackup";

    private static string Filter => App.Text.Get("DataBackup_FileFilter") + "|*" + Extension;

    /// <summary>Where to write a new backup, or null when cancelled.</summary>
    public static string? PickToSave(DependencyObject page) => Pick(page, new SaveFileDialog
    {
        Title = App.Text.Get("DataBackup_SaveTitle"),
        FileName = $"android-{DateTime.Now:yyyyMMdd-HHmmss}{Extension}",
        DefaultExt = Extension,
        Filter = Filter,
    });

    /// <summary>The backup to restore, or null when cancelled.</summary>
    public static string? PickToOpen(DependencyObject page) => Pick(page, new OpenFileDialog
    {
        Title = App.Text.Get("DataBackup_OpenTitle"),
        DefaultExt = Extension,
        Filter = Filter,
    });

    private static string? Pick(DependencyObject page, FileDialog dialog) =>
        dialog.ShowDialog(Window.GetWindow(page)) == true ? dialog.FileName : null;
}
