using System.Xml.Linq;
using Xunit;

namespace Dsa.Settings.Core.Tests;

/// <summary>A message that a list is empty is a row of that list, as in the Windows Settings
/// app: a card in the page's stack of cards, whose text wraps inside the card. A bare note
/// placed between the cards does not line up with them and looks like it slipped out of the
/// layout. The drag-and-drop note on the Advanced page was moved into a card for this once,
/// and the allowlist's empty message on the same page came back the same way, so every page
/// is checked here.</summary>
public class Fr17NotePlacementTests
{
    private static readonly XNamespace Wpf = "http://schemas.microsoft.com/winfx/2006/xaml/presentation";

    private static readonly XNamespace Ui = "http://schemas.lepo.co/wpfui/2022/xaml";

    private const string NoteStyle = "{StaticResource Note}";

    /// <summary>Notes that may stand between the cards. Each is a footer or an introduction for
    /// a whole section, like the text under a group of cards in Windows Settings, and stays in
    /// view whatever the page shows. An empty-list message is never one of them.</summary>
    private static readonly HashSet<string> Footers = new()
    {
        // About: who makes DSA, the trademark notice and the robot's attribution, at the page's foot.
        "{l:Text AboutIndependent.Text}",
        "{l:Text AboutTrademark.Text}",
        "{l:Text AboutRobotAttribution.Text}",
        // Advanced: what root access means, under the Root cards.
        "{l:Text RootNote.Text}",
        // Advanced: who the traces apply to, under the Diagnostics cards.
        "{l:Text DiagnosticsNote.Text}",
        // Device identity: a note on the computer's identity, under its cards.
        "{l:Text IdentityComputerNote.Text}",
        // Games: what the Controllers section lists, under its header.
        "{l:Text GamesControllersIntro.Text}",
        // Updates: a note on choosing the Android version, under its cards.
        "{l:Text AndroidChooseNote.Text}",
        // Updates: a note that updates are the computer's, at the page's foot.
        "{l:Text UpdatesMachineNote.Text}",
    };

    private static readonly string[] Cards = { "CardControl", "CardAction", "CardExpander" };

    private static string Pages()
    {
        // The tests run from dsa/target/settings/..., outside the source tree, so each folder
        // above is tried both as the settings folder and as the repository's dsa folder.
        string[] relative = { "DsaSettings", Path.Combine("host", "platform", "windows", "settings", "DsaSettings") };
        for (var dir = new DirectoryInfo(AppContext.BaseDirectory); dir is not null; dir = dir.Parent)
        {
            var found = relative.Select(r => Path.Combine(dir.FullName, r))
                .FirstOrDefault(d => File.Exists(Path.Combine(d, "App.xaml")) && File.Exists(Path.Combine(d, "DsaSettings.csproj")));
            if (found is not null)
            {
                return Path.Combine(found, "Pages");
            }
        }
        Assert.Fail("the settings app's source was not found above " + AppContext.BaseDirectory);
        return "";
    }

    /// <summary>A stack of the page's cards: a panel with a card or a list of rows directly in it,
    /// and not itself inside a card. A panel inside a card (the Games page's app picker, a bordered
    /// card with a search box and its list) is that card's content, so a note in it is already in
    /// the card of its list.</summary>
    private static bool IsCardStack(XElement panel) =>
        panel.Name == Wpf + "StackPanel"
        && panel.Elements().Any(e => (e.Name.Namespace == Ui && Cards.Contains(e.Name.LocalName)) || e.Name.LocalName == "RowList")
        && !panel.Ancestors().Any(IsCard);

    /// <summary>A card: one of the card controls, or a border drawn with the card's own fill.</summary>
    private static bool IsCard(XElement element) =>
        (element.Name.Namespace == Ui && Cards.Contains(element.Name.LocalName))
        || (element.Name == Wpf + "Border"
            && ((string?)element.Attribute("Background") ?? "").Contains("CardBackgroundFillColorDefaultBrush"));

    private static IEnumerable<XElement> Notes(XDocument doc) =>
        doc.Descendants(Wpf + "TextBlock").Where(t => (string?)t.Attribute("Style") == NoteStyle);

    [Fact]
    public void Fr17_no_note_stands_loose_between_a_pages_cards()
    {
        var files = Directory.GetFiles(Pages(), "*.xaml");
        Assert.Contains(files, f => Path.GetFileName(f) == "AdvancedPage.xaml");
        var loose = files
            .SelectMany(file => Notes(XDocument.Load(file))
                .Where(note => note.Parent is { } parent && IsCardStack(parent))
                .Select(note => (file: Path.GetFileName(file), text: (string?)note.Attribute("Text") ?? "")))
            .Where(n => !Footers.Contains(n.text))
            .Select(n => n.file + ": " + n.text)
            .ToList();
        Assert.True(loose.Count == 0,
            "these notes stand between the cards; an empty-list message belongs in a card of its list:\n" + string.Join("\n", loose));
    }

    [Fact]
    public void Fr17_every_allowed_footer_is_still_on_a_page()
    {
        // A footer that was moved or renamed leaves a stale entry, which would let a new note
        // of that name through unchecked.
        var texts = Directory.GetFiles(Pages(), "*.xaml")
            .SelectMany(f => Notes(XDocument.Load(f)))
            .Select(t => (string?)t.Attribute("Text"))
            .ToHashSet();
        Assert.All(Footers, f => Assert.Contains(f, texts));
    }

    [Fact]
    public void Fr17_the_allowlists_empty_message_is_a_card_with_its_name_and_visibility()
    {
        var page = XDocument.Load(Path.Combine(Pages(), "AdvancedPage.xaml"));
        var text = page.Descendants(Wpf + "TextBlock").Single(e => (string?)e.Attribute("Text") == "{l:Text AllowlistNone.Text}");
        Assert.Equal("{StaticResource CardDescription}", (string?)text.Attribute("Style"));
        var card = text.Ancestors(Ui + "CardControl").First();
        Assert.Equal("{l:Text AllowlistNone.Text}", (string?)card.Attribute("AutomationProperties.Name"));
        Assert.Contains("HasNoAllowlist", (string?)card.Attribute("Visibility") ?? "");
    }
}
