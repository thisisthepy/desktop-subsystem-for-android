using Xunit;

namespace Dsa.Settings.Core.Tests;

public class UserFoldersTests
{
    private const string Profile = @"C:\Users\alice";

    [Theory]
    [InlineData(null, @"C:\Users\alice\AppData\Local")]
    [InlineData("", @"C:\Users\alice\AppData\Local")]
    [InlineData(@"%UserProfile%\Local", @"C:\Users\alice\Local")]
    [InlineData(@"D:\Profiles\alice", @"D:\Profiles\alice")]
    [InlineData(@"\\server\homes\%USERNAME%", @"\\server\homes\alice")]
    [InlineData(@"%HOMESHARE%\Local", @"C:\Users\alice\AppData\Local")]
    public void Pr5_a_folder_is_where_the_user_moved_it(string? setting, string expected)
    {
        string? Expand(string text) => text.Replace("%USERNAME%", "alice");
        Assert.Equal(expected, UserFolders.Resolve(Profile, setting, @"AppData\Local", Expand));
    }

    [Theory]
    [InlineData("USERPROFILE")]
    [InlineData("LOCALAPPDATA")]
    [InlineData("APPDATA")]
    public void Nfr5_the_environment_moves_no_folder(string variable)
    {
        var mine = UserFolders.Find(variable);
        var before = Environment.GetEnvironmentVariable(variable);
        Assert.Equal(before, mine, ignoreCase: true);
        try
        {
            Environment.SetEnvironmentVariable(variable, @"C:\Users\somebody-else");
            Assert.Equal(mine, UserFolders.Find(variable));
        }
        finally
        {
            Environment.SetEnvironmentVariable(variable, before);
        }
    }
}
