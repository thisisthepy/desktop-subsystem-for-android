using System.Runtime.InteropServices;

namespace Dsa.Settings.Core;

/// <summary>Passes Windows' right to take the foreground to the DSA window manager before a dsa
/// command opens a window, so the Android app's window comes to the front instead of opening
/// behind Settings or the APK Installer. The window manager passes the right on to the one
/// window host that opens the window; no other process gets it.</summary>
public static class ForegroundHandoff
{
    /// <summary>The class of the window manager's hidden window, which names its process. It is
    /// the window manager's own name for it (<c>foreground::WINDOW_MANAGER_CLASS</c>).</summary>
    public const string WindowManagerClass = "DsaSystemSettings";

    private static bool IsWindows => Environment.OSVersion.Platform == PlatformID.Win32NT;

    /// <summary>Whether running <c>dsa</c> with <paramref name="args"/> asks DSA to open a
    /// window for the user.</summary>
    public static bool OpensWindow(IReadOnlyList<string> args)
    {
        if (args.Count == 0)
        {
            return false;
        }
        return args[0] switch
        {
            "launch" => true,
            "apps" => args.Count >= 2 && args[1] == "settings",
            "background" => args.Count >= 2 && args[1] == "open",
            "widgets" => args.Count >= 2 && args[1] == "add",
            "files" => args.Count >= 2 && args[1] == "open",
            _ => false,
        };
    }

    /// <summary>The process that should get the right before <c>dsa</c> runs with
    /// <paramref name="args"/>: the window manager (<paramref name="windowManager"/>) when the
    /// command opens a window and it runs, otherwise none.</summary>
    public static uint? Recipient(IReadOnlyList<string> args, uint? windowManager) =>
        OpensWindow(args) && windowManager.HasValue && windowManager.Value != 0 ? windowManager : (uint?)null;

    /// <summary>Passes the right to take the foreground to the window manager when
    /// <paramref name="args"/> opens a window. Does nothing for other commands, when the window
    /// manager does not run, or off Windows.</summary>
    public static void AllowIfOpeningWindow(IReadOnlyList<string> args)
    {
        if (!IsWindows || !OpensWindow(args))
        {
            return;
        }
        if (Recipient(args, WindowManagerProcessId()) is uint process)
        {
            AllowSetForegroundWindow(process);
        }
    }

    /// <summary>The window manager's process in this session, while it runs.</summary>
    public static uint? WindowManagerProcessId()
    {
        if (!IsWindows)
        {
            return null;
        }
        var window = FindWindowW(WindowManagerClass, null);
        if (window == IntPtr.Zero)
        {
            return null;
        }
        _ = GetWindowThreadProcessId(window, out var process);
        return process == 0 ? (uint?)null : process;
    }

    [DllImport("user32.dll", SetLastError = false)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool AllowSetForegroundWindow(uint dwProcessId);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = false)]
    private static extern IntPtr FindWindowW(string lpClassName, string? lpWindowName);

    [DllImport("user32.dll", SetLastError = false)]
    private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);
}
