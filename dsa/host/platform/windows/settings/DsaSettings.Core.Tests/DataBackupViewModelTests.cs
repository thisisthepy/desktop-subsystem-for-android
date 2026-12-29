using System.Globalization;
using Xunit;

namespace Dsa.Settings.Core.Tests;

/// <summary>The backup of all of Android's data as one file, on the Advanced page.</summary>
public class DataBackupViewModelTests
{
    private const string Settings =
        "{\"render_gpu\":\"display\",\"freeze\":false,\"program_updates\":true,\"image_updates\":true," +
        "\"program_updates_available\":true,\"image_updates_available\":false,\"version\":\"1.2.6\"}";

    private const string Made =
        "{\"path\":\"E:\\\\a.dsabackup\",\"bytes\":2147483648,\"made_at\":1800000000,\"dsa_version\":\"1.2.6\"}";

    public DataBackupViewModelTests()
    {
        CultureInfo.CurrentCulture = CultureInfo.InvariantCulture;
    }

    private static async Task<SettingsViewModel> Loaded(FakeCli cli)
    {
        cli.Answer("settings --json", Settings).Fail("gpus --json", "dsa: no GPU list");
        var vm = new SettingsViewModel(new DsaService(cli), TableText.Of("Strings.resx"));
        await vm.LoadAsync();
        return vm;
    }

    [Fact]
    public async Task Fr56_a_backup_is_written_where_the_user_picks()
    {
        var cli = new FakeCli().Answer("data-backup E:\\a.dsabackup --json", Made);
        var vm = await Loaded(cli);
        Assert.True(vm.CanUseDataBackup);
        await vm.SaveDataAsync("E:\\a.dsabackup");
        Assert.Equal("Backed up to E:\\a.dsabackup (2.00 GB)", vm.DataBackupDone);
        Assert.False(vm.HasError);
        Assert.True(vm.CanUseDataBackup);
    }

    [Fact]
    public async Task Fr56_a_restore_says_what_is_lost_and_which_backup_it_used()
    {
        var cli = new FakeCli().Answer("data-backup restore E:\\a.dsabackup --yes --json", Made);
        var vm = await Loaded(cli);
        Assert.Contains("cannot be undone", vm.DataRestoreWarning);
        await vm.RestoreDataAsync("E:\\a.dsabackup");
        Assert.True(vm.HasDataBackupDone);
        Assert.Contains("2027", vm.DataBackupDone);
    }

    [Fact]
    public async Task Fr56_a_failed_backup_or_restore_says_why()
    {
        var cli = new FakeCli()
            .Fail("data-backup E:\\a.dsabackup --json", "dsa: the disk is full")
            .Fail("data-backup restore E:\\a.dsabackup --yes --json", "dsa: the backup is damaged");
        var vm = await Loaded(cli);
        await vm.SaveDataAsync("E:\\a.dsabackup");
        Assert.Contains("the disk is full", vm.Error);
        Assert.False(vm.HasDataBackupDone);
        await vm.RestoreDataAsync("E:\\a.dsabackup");
        Assert.Contains("damaged", vm.Error);
        Assert.False(vm.HasDataBackupDone);
        Assert.True(vm.CanUseDataBackup, "the user can try again");
    }
}
