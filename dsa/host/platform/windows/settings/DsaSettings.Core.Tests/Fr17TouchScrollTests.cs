using System.Xml.Linq;
using Xunit;

namespace Dsa.Settings.Core.Tests;

/// <summary>Every page of the settings app scrolls by touch. A page is shown in the navigation
/// view's frame, and a frame's content does not inherit properties from the window, so the
/// window's SmoothScroll.IsEnabled never reached a page's scroll viewer: it kept WPF's default
/// PanningMode of None, and a drag did nothing. Each page turns it on itself.</summary>
public class Fr17TouchScrollTests
{
    private static readonly XNamespace Wpf = "http://schemas.microsoft.com/winfx/2006/xaml/presentation";

    private static string PagesFolder()
    {
        string[] relative = { "DsaSettings", Path.Combine("host", "platform", "windows", "settings", "DsaSettings") };
        for (var dir = new DirectoryInfo(AppContext.BaseDirectory); dir is not null; dir = dir.Parent)
        {
            var found = relative.Select(r => Path.Combine(dir.FullName, r))
                .FirstOrDefault(p => File.Exists(Path.Combine(p, "DsaSettings.csproj")));
            if (found is not null)
            {
                return Path.Combine(found, "Pages");
            }
        }
        throw new DirectoryNotFoundException("the settings app's source was not found above " + AppContext.BaseDirectory);
    }

    public static IEnumerable<object[]> Pages() =>
        Directory.EnumerateFiles(PagesFolder(), "*.xaml").Select(f => new object[] { Path.GetFileName(f) });

    [Theory]
    [MemberData(nameof(Pages))]
    public void Fr17_every_page_scrolls_by_touch(string page)
    {
        var root = XDocument.Load(Path.Combine(PagesFolder(), page)).Root!;
        Assert.Equal("Page", root.Name.LocalName);
        Assert.Equal("True", root.Attributes()
            .FirstOrDefault(a => a.Name.LocalName == "SmoothScroll.IsEnabled")?.Value);
        // No scroll viewer of the page turns panning off again.
        var off = root.Descendants(Wpf + "ScrollViewer")
            .Where(v => (string?)v.Attribute("PanningMode") == "None"
                || (string?)v.Attribute("IsManipulationEnabled") == "False")
            .ToList();
        Assert.Empty(off);
    }
}
