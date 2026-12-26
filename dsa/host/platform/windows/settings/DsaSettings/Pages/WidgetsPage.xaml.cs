using System.Threading;
using System.Windows;
using System.Windows.Controls;
using Dsa.Settings.Core;

namespace Dsa.Settings.Pages;

/// <summary>The Widgets page: the user places a widget an app in Android offers on the
/// desktop, or removes one placed. The widgets on offer are grouped by app, each app opened
/// on its own to show its widgets as a grid of cards. While the page is shown it watches the
/// placed widgets, so one placed or removed from its window's menu shows here at once.</summary>
public partial class WidgetsPage : Page
{
    private static WidgetsViewModel ViewModel => App.Widgets;

    /// <summary>The statuses the app's status watch says: a watch of the placed widgets that
    /// ended, as when Android stopped, starts again on the next one.</summary>
    private readonly StatusTurns _turns = new();

    private CancellationTokenSource? _watch;

    public WidgetsPage()
    {
        InitializeComponent();
        DataContext = ViewModel;
        var refreshOnStatus = StatusFollow.Once(async news =>
        {
            if (ViewModel.ShouldRefreshFor(news))
            {
                await ViewModel.RefreshAsync();
            }
        });
        StatusFollow.Attach(this, news =>
        {
            _turns.Tell(news);
            refreshOnStatus(news);
        });
        Loaded += async (_, _) =>
        {
            await ViewModel.RefreshAsync();
            if (_watch is null && IsLoaded)
            {
                var watch = new CancellationTokenSource();
                _watch = watch;
                // The watch runs dsa as a child process; it ends with the app, not after it.
                Dispatcher.ShutdownStarted -= OnShutdownStarted;
                Dispatcher.ShutdownStarted += OnShutdownStarted;
                try
                {
                    await ViewModel.WatchAsync(_turns, watch.Token);
                }
                finally
                {
                    Dispatcher.ShutdownStarted -= OnShutdownStarted;
                    if (ReferenceEquals(_watch, watch))
                    {
                        _watch = null;
                    }
                    watch.Dispose();
                }
            }
        };
        Unloaded += (_, _) =>
        {
            Dispatcher.ShutdownStarted -= OnShutdownStarted;
            StopWatching();
            // The previews are images of every widget the user looked at; a page that is not
            // shown keeps none of them.
            ViewModel.ReleasePreviews();
        };
    }

    private void OnShutdownStarted(object? sender, EventArgs e)
    {
        Dispatcher.ShutdownStarted -= OnShutdownStarted;
        StopWatching();
    }

    private void StopWatching()
    {
        var watch = _watch;
        _watch = null;
        if (watch is not null)
        {
            try
            {
                watch.Cancel();
            }
            catch (ObjectDisposedException)
            {
            }
        }
    }

    private async void OnRefresh(object sender, RoutedEventArgs e) => await ViewModel.RefreshAsync();

    private static string? PackageOf(object sender) => (sender as FrameworkElement)?.Tag as string;

    private async void OnAppExpanded(object sender, RoutedEventArgs e)
    {
        // A card's own expanders would bubble here too; only the app's counts.
        if (ReferenceEquals(e.OriginalSource, sender) && PackageOf(sender) is { } package)
        {
            await ViewModel.SetExpandedAsync(package, true);
        }
    }

    private async void OnAppCollapsed(object sender, RoutedEventArgs e)
    {
        if (ReferenceEquals(e.OriginalSource, sender) && PackageOf(sender) is { } package)
        {
            await ViewModel.SetExpandedAsync(package, false);
        }
    }

    private async void OnShowMore(object sender, RoutedEventArgs e)
    {
        if (PackageOf(sender) is { } package)
        {
            await ViewModel.ShowMoreAsync(package);
        }
    }

    private async void OnAdd(object sender, RoutedEventArgs e)
    {
        if (sender is FrameworkElement { Tag: string provider })
        {
            await ViewModel.AddAsync(provider);
        }
    }

    private void OnCancelStack(object sender, RoutedEventArgs e) => ViewModel.StackWith = 0;

    private async void OnRemove(object sender, RoutedEventArgs e)
    {
        if (sender is FrameworkElement { Tag: int id })
        {
            await ViewModel.RemoveAsync(id);
        }
    }
}
