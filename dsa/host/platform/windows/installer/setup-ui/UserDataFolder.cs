namespace Dsa.Setup
{
    using System;
    using System.IO;
    using Microsoft.Win32;

    /// <summary>Where each user's DSA folder is, as setup records it (UserDataFolder). A folder
    /// below %LOCALAPPDATA%, %APPDATA% or %USERPROFILE% is kept with the variable, so each user
    /// gets their own; any other full path is shared, and the service gives every user a private
    /// users\&lt;SID&gt; folder in it. The service reads the value by the same rules.</summary>
    internal static class UserDataFolder
    {
        internal const string Default = @"%LOCALAPPDATA%\DSA";

        private static readonly string[] Variables = { "LOCALAPPDATA", "APPDATA", "USERPROFILE" };

        /// <summary>The value an earlier installation recorded, or null.</summary>
        internal static string Installed()
        {
            try
            {
                using (var hive = RegistryKey.OpenBaseKey(RegistryHive.LocalMachine, RegistryView.Registry64))
                using (var key = hive.OpenSubKey(@"SOFTWARE\thisisthepy\DSA"))
                {
                    var value = key?.GetValue("UserDataFolder", null, RegistryValueOptions.DoNotExpandEnvironmentNames) as string;
                    return string.IsNullOrWhiteSpace(value) ? null : value.Trim();
                }
            }
            catch (Exception)
            {
                return null;
            }
        }

        /// <summary>The value to record for what the user typed or picked, or null when it is
        /// neither one of the variables above nor a full path to a folder. A folder inside the
        /// installing user's own folders becomes the variable form, the most specific first.</summary>
        internal static string Normalize(string text)
        {
            text = (text ?? string.Empty).Trim().Trim('"').Trim().TrimEnd('\\', '/');
            if (text.Length == 0)
            {
                return Default;
            }

            if (text.StartsWith("%", StringComparison.Ordinal))
            {
                var end = text.IndexOf('%', 1);
                if (end < 0)
                {
                    return null;
                }

                var name = text.Substring(1, end - 1).ToUpperInvariant();
                var rest = text.Substring(end + 1).TrimStart('\\', '/');
                if (Array.IndexOf(Variables, name) < 0 || rest.Contains("%"))
                {
                    return null;
                }

                return rest.Length == 0 ? "%" + name + "%" : "%" + name + "%\\" + rest;
            }

            // A folder whose folders are named after each user's SID, as portable mode keeps
            // them: the folder followed by \%USERSID%.
            const string sidSuffix = @"\%USERSID%";
            if (text.EndsWith(sidSuffix, StringComparison.OrdinalIgnoreCase))
            {
                var parent = Normalize(text.Substring(0, text.Length - sidSuffix.Length));
                return parent == null || parent.StartsWith("%", StringComparison.Ordinal) ? null : parent + sidSuffix;
            }

            if (text.Contains("%"))
            {
                return null;
            }

            string full;
            try
            {
                if (!Path.IsPathRooted(text) || text.Length < 3 || text.StartsWith(@"\\", StringComparison.Ordinal) == false && text[1] != ':')
                {
                    return null;
                }

                full = Path.GetFullPath(text).TrimEnd('\\');
            }
            catch (Exception)
            {
                return null;
            }

            if (full.Length <= 2)
            {
                return null;
            }

            string best = null;
            var bestLength = -1;
            foreach (var name in Variables)
            {
                var value = (Environment.GetEnvironmentVariable(name) ?? string.Empty).TrimEnd('\\', '/');
                if (value.Length == 0 || value.Length <= bestLength)
                {
                    continue;
                }

                var inside = string.Equals(full, value, StringComparison.OrdinalIgnoreCase)
                    || (full.StartsWith(value + "\\", StringComparison.OrdinalIgnoreCase));
                if (inside)
                {
                    var rest = full.Substring(value.Length).TrimStart('\\');
                    best = rest.Length == 0 ? "%" + name + "%" : "%" + name + "%\\" + rest;
                    bestLength = value.Length;
                }
            }

            return best ?? full;
        }
    }
}
