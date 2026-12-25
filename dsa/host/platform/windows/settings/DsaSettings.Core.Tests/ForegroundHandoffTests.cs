using Dsa.Settings.Core;
using Xunit;

namespace Dsa.Settings.Core.Tests;

public sealed class ForegroundHandoffTests
{
    [Theory]
    [InlineData("launch", "com.example.app")]
    [InlineData("apps", "settings")]
    [InlineData("apps", "settings", "com.example.app")]
    [InlineData("background", "open", "com.example.app")]
    [InlineData("widgets", "add", "com.example.app/.Widget")]
    [InlineData("files", "open")]
    public void Fr3_commands_that_open_a_window_pass_the_foreground_right(params string[] args)
    {
        Assert.True(ForegroundHandoff.OpensWindow(args));
    }

    [Theory]
    [InlineData("status")]
    [InlineData("start", "--wait")]
    [InlineData("stop", "--wait")]
    [InlineData("apps", "list")]
    [InlineData("apps", "uninstall", "com.example.app")]
    [InlineData("background", "list")]
    [InlineData("background", "stop", "com.example.app")]
    [InlineData("widgets", "list", "--by-app")]
    [InlineData("widgets", "remove", "1")]
    [InlineData("settings")]
    [InlineData("memory")]
    public void Fr3_commands_that_do_not_open_a_window_leave_foreground_alone(params string[] args)
    {
        Assert.False(ForegroundHandoff.OpensWindow(args));
    }

    [Fact]
    public void Fr3_empty_arguments_do_not_open_a_window()
    {
        Assert.False(ForegroundHandoff.OpensWindow(Array.Empty<string>()));
    }

    [Fact]
    public void Fr3_a_command_that_opens_a_window_passes_the_right_to_the_window_manager_alone()
    {
        Assert.Equal(4242u, ForegroundHandoff.Recipient(new[] { "launch", "com.example.app" }, 4242u));
    }

    [Fact]
    public void Fr3_a_command_that_opens_no_window_passes_the_right_to_no_process()
    {
        Assert.Null(ForegroundHandoff.Recipient(new[] { "status" }, 4242u));
    }

    [Fact]
    public void Fr3_without_a_window_manager_no_process_gets_the_right()
    {
        Assert.Null(ForegroundHandoff.Recipient(new[] { "launch", "com.example.app" }, null));
        Assert.Null(ForegroundHandoff.Recipient(new[] { "launch", "com.example.app" }, 0u));
    }

    [Fact]
    public void Fr3_the_window_manager_is_found_by_its_own_window_class()
    {
        Assert.Equal("DsaSystemSettings", ForegroundHandoff.WindowManagerClass);
    }
}
