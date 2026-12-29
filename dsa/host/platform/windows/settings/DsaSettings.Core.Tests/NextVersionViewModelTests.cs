using System.Globalization;
using Xunit;

namespace Dsa.Settings.Core.Tests;

/// <summary>The next major version on the Updates page: its explanation, the user's answer, and
/// the update that runs only when the user starts it.</summary>
public class NextVersionViewModelTests
{
    private const string Offered =
        "{\"version\":\"2.0.0\",\"answer\":null,\"needs\":[{\"volume\":\"C:\\\\\",\"needed_bytes\":5368709120," +
        "\"free_bytes\":10737418240,\"short_bytes\":0}],\"other_accounts\":[],\"obstacle\":null}";

    private const string Ask = "next-version --json";

    public NextVersionViewModelTests()
    {
        CultureInfo.CurrentCulture = CultureInfo.InvariantCulture;
    }

    private static (NextVersionViewModel Next, ProgramUpdateViewModel Update) Models(FakeCli cli, ITextSource? text = null)
    {
        var service = new DsaService(cli);
        var update = new ProgramUpdateViewModel(service, text ?? new KeyText());
        return (new NextVersionViewModel(service, text ?? new KeyText(), update), update);
    }

    [Fact]
    public async Task Fr55_nothing_is_shown_until_a_next_version_is_offered()
    {
        var (vm, _) = Models(new FakeCli().Answer(Ask,
            "{\"version\":null,\"answer\":null,\"needs\":[],\"other_accounts\":[],\"obstacle\":null}"));
        Assert.False(vm.IsOffered);
        await vm.LoadAsync();
        Assert.False(vm.IsOffered);
        Assert.False(vm.CanUpdate);

        // An older service does not know the question.
        (vm, _) = Models(new FakeCli().Fail(Ask, "dsa: unknown command"));
        await vm.LoadAsync();
        Assert.False(vm.IsOffered);
        Assert.False(vm.HasError);
    }

    [Theory]
    [MemberData(nameof(StringTables.Files), MemberType = typeof(StringTables))]
    public async Task Fr55_the_explanation_says_its_four_points_in_every_language(string file)
    {
        Assert.Equal(new[] { "NextVersion_Structure", "NextVersion_Move", "NextVersion_Time", "NextVersion_Support" },
            NextVersionViewModel.Points);
        var (vm, _) = Models(new FakeCli().Answer(Ask, Offered), TableText.Of(file));
        await vm.LoadAsync();
        Assert.True(vm.IsOffered);
        var points = new[] { vm.StructureText, vm.MoveText, vm.TimeText, vm.SupportText };
        Assert.Equal(4, points.Distinct().Count());
        Assert.All(points, point => Assert.DoesNotContain("NextVersion_", point));
        Assert.Contains("2.0.0", vm.Title);
        Assert.Contains("2.0.0", vm.StructureText);
        Assert.Contains("2.0.0", vm.MoveText);
        Assert.Contains("C:\\", vm.NeedText);
        Assert.Contains("5.00 GB", vm.NeedText);
    }

    [Theory]
    [InlineData("Strings.resx", "without a virtual machine", "apps and data move", "takes time", "about one more year")]
    [InlineData("Strings.ko.resx", "가상 머신 없이", "앱과 데이터를 함께 옮깁니다", "시간이 걸립니다", "약 1년 더 지원")]
    public void Fr55_english_and_korean_say_the_same_four_things(string file, string structure, string move, string time, string support)
    {
        var said = new[] { structure, move, time, support };
        var strings = StringTables.Load(file);
        for (var i = 0; i < said.Length; i++)
        {
            Assert.Contains(said[i], strings[NextVersionViewModel.Points[i]]);
        }
    }

    [Theory]
    [InlineData(NextVersionAnswer.Later, "later", "NextVersion_AnsweredLater")]
    [InlineData(NextVersionAnswer.Stay, "stay", "NextVersion_AnsweredStay")]
    public async Task Fr55_an_answer_is_kept_and_the_update_can_still_be_chosen(NextVersionAnswer answer, string word, string said)
    {
        var cli = new FakeCli().Answer(Ask, Offered);
        var (vm, _) = Models(cli);
        await vm.LoadAsync();
        Assert.False(vm.HasAnswer);
        cli.Answer($"next-version {word} --json", $"{{\"answer\":\"{word}\"}}")
            .Answer(Ask, Offered.Replace("\"answer\":null", $"\"answer\":\"{word}\""));
        await vm.AnswerAsync(answer);
        Assert.Contains($"next-version {word} --json", cli.Calls);
        Assert.Equal(said, vm.AnswerText);
        Assert.True(vm.IsOffered);
        Assert.True(vm.CanUpdate);
    }

    [Fact]
    public async Task Fr56_the_missing_space_is_shown_and_nothing_starts()
    {
        var (vm, _) = Models(new FakeCli().Answer(Ask,
            Offered.Replace("\"short_bytes\":0", "\"short_bytes\":2147483648")
                .Replace("\"obstacle\":null", "\"obstacle\":\"there is not enough free space\"")),
            TableText.Of("Strings.resx"));
        await vm.LoadAsync();
        Assert.False(vm.CanUpdate);
        Assert.True(vm.CanAnswer);
        Assert.Equal("C:\\ needs 2.00 GB more free space.", vm.ObstacleText);
    }

    [Fact]
    public async Task Fr56_another_reason_not_to_start_is_shown_as_the_service_says_it()
    {
        var (vm, _) = Models(new FakeCli().Answer(Ask,
            Offered.Replace("\"obstacle\":null", "\"obstacle\":\"PC\\\\bob is not signed in\"")));
        await vm.LoadAsync();
        Assert.False(vm.CanUpdate);
        Assert.Equal("PC\\bob is not signed in", vm.ObstacleText);
    }

    [Theory]
    [InlineData("E:\\a.dsabackup", "next-version update --backup E:\\a.dsabackup --json")]
    [InlineData(null, "next-version update --without-backup --json")]
    public async Task Fr56_the_update_starts_with_a_backup_or_says_there_is_none(string? backup, string call)
    {
        var cli = new FakeCli().Answer(Ask, Offered).Answer(call, "{\"installing\":\"2.0.0\",\"detail\":\"installing\"}");
        var (vm, update) = Models(cli);
        await vm.LoadAsync();
        await vm.UpdateAsync(backup);
        Assert.Contains(call, cli.Calls);
        Assert.Equal(ProgramUpdatePhase.Installing, update.Phase);
        Assert.False(vm.IsOffered, "the page shows the progress instead");
        Assert.False(vm.HasError);
    }

    [Fact]
    public async Task Fr56_other_accounts_are_named_before_their_data_moves()
    {
        const string call = "next-version update --without-backup --other-accounts --json";
        var cli = new FakeCli()
            .Answer(Ask, Offered.Replace("\"other_accounts\":[]", "\"other_accounts\":[\"PC\\\\bob\"]"))
            .Answer(call, "{\"installing\":\"2.0.0\",\"detail\":\"\"}");
        var (vm, _) = Models(cli, TableText.Of("Strings.resx"));
        await vm.LoadAsync();
        Assert.True(vm.HasOthers);
        Assert.Contains("PC\\bob", vm.OthersText);
        Assert.Contains("PC\\bob", vm.OthersWarning);
        await vm.UpdateAsync(null);
        Assert.Contains(call, cli.Calls);
    }

    [Fact]
    public async Task Fr56_a_refused_update_says_why_and_can_be_tried_again()
    {
        var (vm, update) = Models(new FakeCli().Answer(Ask, Offered)
            .Fail("next-version update --without-backup --json", "dsa: the backup could not be written"));
        await vm.LoadAsync();
        await vm.UpdateAsync(null);
        Assert.Contains("could not be written", vm.Error);
        Assert.False(update.InProgress);
        Assert.True(vm.CanUpdate);
    }

    [Theory]
    [MemberData(nameof(StringTables.Files), MemberType = typeof(StringTables))]
    public void Fr56_going_on_without_a_backup_asks_again_in_every_language(string file)
    {
        var strings = StringTables.Load(file);
        // The warning opens with a sentence of its own: this cannot be undone.
        Assert.NotEqual(strings["NextVersion_BackupBody"], strings["NextVersion_NoBackupBody"]);
        Assert.Contains("{0}", strings["NextVersion_NoBackupBody"]);
    }

    [Theory]
    [InlineData("backing_up", ProgramUpdatePhase.BackingUp, "ProgramUpdate_BackingUp")]
    [InlineData("moving_data", ProgramUpdatePhase.MovingData, "ProgramUpdate_MovingData")]
    public async Task Fr56_the_backup_and_the_move_show_as_progress(string word, ProgramUpdatePhase phase, string said)
    {
        Assert.Equal(phase, DsaService.ReadProgramUpdatePhase(word));
        var cli = new FakeCli().Answer("status --no-start --json",
            "{\"state\":\"stopped\",\"program_update\":{\"phase\":\"" + word + "\",\"version\":\"2.0.0\"}}");
        var (_, update) = Models(cli);
        await update.PollAsync();
        Assert.Equal(phase, update.Phase);
        Assert.True(update.InProgress);
        Assert.Equal(said, update.PhaseText);
    }
}
