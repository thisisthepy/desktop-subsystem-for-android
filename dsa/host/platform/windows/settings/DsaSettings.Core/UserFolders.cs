#nullable enable
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text;
using Microsoft.Win32;

namespace Dsa.Settings.Core;

/// <summary>
/// The folders of the user this program runs as. The environment is not asked, nor
/// <see cref="Environment.GetFolderPath(Environment.SpecialFolder)"/>, which goes by it: a program
/// started as another user can have the environment of the one who started it. The host's programs
/// find the folders by the same rules (user_folders.rs).
///
/// Setup compiles this file in, as it does UiLanguage.
/// </summary>
public static class UserFolders
{
    /// <summary>The folder that <c>LOCALAPPDATA</c>, <c>APPDATA</c> or <c>USERPROFILE</c> names, or
    /// null when Windows has no profile for the user.</summary>
    public static string? Find(string variable)
    {
        using var user = WindowsIdentity.GetCurrent(TokenAccessLevels.Query
            | TokenAccessLevels.Impersonate | TokenAccessLevels.Duplicate);
        var sid = user.User?.Value;
        using var machine = RegistryKey.OpenBaseKey(RegistryHive.LocalMachine, RegistryView.Registry64);
        using var list = machine.OpenSubKey(
            @"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\" + sid);
        if (list?.GetValue("ProfileImagePath") is not string profile || profile.Length == 0)
        {
            return null;
        }

        using var users = RegistryKey.OpenBaseKey(RegistryHive.Users, RegistryView.Registry64);
        using var settings = users.OpenSubKey(
            sid + @"\Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders");
        string? Setting(string name) =>
            settings?.GetValue(name, null, RegistryValueOptions.DoNotExpandEnvironmentNames) as string;
        string? Expand(string text)
        {
            // The most characters a path can have.
            var room = new StringBuilder(32768);
            return ExpandEnvironmentStringsForUser(user.Token, text, room, room.Capacity)
                ? room.ToString()
                : null;
        }

        return variable switch
        {
            "USERPROFILE" => profile,
            "LOCALAPPDATA" => Resolve(profile, Setting("Local AppData"), @"AppData\Local", Expand),
            "APPDATA" => Resolve(profile, Setting("AppData"), @"AppData\Roaming", Expand),
            _ => throw new ArgumentException("not one of the user's folders", nameof(variable)),
        };
    }

    /// <summary>Where a folder is by the user's own setting for it, or its usual place below their
    /// profile folder when the setting is missing or cannot be read.</summary>
    internal static string Resolve(
        string profile, string? setting, string usual, Func<string, string?> expand)
    {
        const string own = "%USERPROFILE%";
        var moved = setting;
        if (moved != null && moved.StartsWith(own, StringComparison.OrdinalIgnoreCase))
        {
            moved = profile + moved.Substring(own.Length);
        }

        if (moved != null && moved.IndexOf('%') >= 0)
        {
            moved = expand(moved);
        }

        var full = moved != null && moved.IndexOf('%') < 0
            && (moved.StartsWith(@"\\", StringComparison.Ordinal)
                || (moved.Length >= 3 && moved[1] == ':' && (moved[2] == '\\' || moved[2] == '/')));
        return full ? moved! : Path.Combine(profile, usual);
    }

    [DllImport("userenv.dll", EntryPoint = "ExpandEnvironmentStringsForUserW",
        CharSet = CharSet.Unicode, SetLastError = true)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool ExpandEnvironmentStringsForUser(
        IntPtr token, string text, StringBuilder room, int length);
}
