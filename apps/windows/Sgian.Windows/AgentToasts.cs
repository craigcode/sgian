using Microsoft.Windows.AppNotifications;
using Microsoft.Windows.AppNotifications.Builder;
using Sgian.Protocol;
using Sgian.Windows.ViewModels;

namespace Sgian.Windows;

/// <summary>
/// Windows toast notifications for agent panes (docs/design/native-notifications.md),
/// through the Windows App SDK. A click comes back as <see cref="PaneInvoked"/>
/// with the pane id; the window that shows that workspace reveals it.
/// </summary>
internal static class AgentToasts
{
    private static bool _registered;

    /// <summary>A notification was clicked: the workspace key and the pane id it named.</summary>
    public static event EventHandler<(string WorkspaceKey, string PaneId)>? PaneInvoked;

    /// <summary>
    /// Register for notifications. Call once at startup, before the window.
    /// The unpackaged build (the installer) registers itself here; a packaged
    /// (MSIX) build would need its manifest to declare the activator, so where
    /// registering fails the app runs on without notifications.
    /// </summary>
    public static void Register()
    {
        if (_registered) return;
        try
        {
            if (!AppNotificationManager.IsSupported())
            {
                App.TraceSmoke("Notifications not supported here");
                return;
            }
            // The handler goes on before Register so a click that launched
            // the app is not lost.
            AppNotificationManager.Default.NotificationInvoked += OnInvoked;
            AppNotificationManager.Default.Register();
            _registered = true;
            App.TraceSmoke("Notifications registered");
        }
        catch (Exception error)
        {
            App.TraceSmoke($"Notifications unavailable: {error.Message}");
        }
    }

    /// <summary>
    /// Stop receiving clicks in this process. A click after the app quits
    /// then starts it again instead of reaching a process that is gone.
    /// </summary>
    public static void Unregister()
    {
        if (!_registered) return;
        _registered = false;
        try { AppNotificationManager.Default.Unregister(); }
        catch (Exception error) { App.TraceSmoke($"Notifications unregister failed: {error.Message}"); }
    }

    public static void Show(AgentNotificationEventArgs args)
    {
        if (!_registered || args.Message is not { } message) return;
        try
        {
            // The text is the agent's or the program's own: the builder puts
            // it in the toast as text, never as markup.
            var builder = new AppNotificationBuilder()
                .AddArgument("pane", args.PaneId)
                .AddArgument("workspace", AgentNotificationPolicy.WorkspaceKey(args.Workspace))
                .AddText(message.Title)
                .AddText(message.Body);
            // "Needs you" plays the default sound; a finished turn is silent.
            if (message.Kind == AgentNotificationKind.Finished) builder.MuteAudio();
            var notification = builder.BuildNotification();
            notification.Tag = Tag(args.PaneId);
            notification.Group = AgentNotificationPolicy.Group(args.Workspace, message.Kind);
            AppNotificationManager.Default.Show(notification);
        }
        catch (Exception error)
        {
            App.TraceSmoke($"Notification failed: {error.Message}");
        }
    }

    /// <summary>Take back a notification once the pane no longer needs it.</summary>
    public static void Withdraw(AgentNotificationEventArgs args)
    {
        if (!_registered) return;
        _ = WithdrawAsync(Tag(args.PaneId), AgentNotificationPolicy.Group(args.Workspace, args.Kind));
    }

    private static async Task WithdrawAsync(string tag, string group)
    {
        try { await AppNotificationManager.Default.RemoveByTagAndGroupAsync(tag, group); }
        catch (Exception error) { App.TraceSmoke($"Notification withdraw failed: {error.Message}"); }
    }

    private static string Tag(string paneId) => paneId.Length <= 64 ? paneId : paneId[..64];

    private static void OnInvoked(AppNotificationManager sender, AppNotificationActivatedEventArgs args)
    {
        if (args.Arguments.TryGetValue("pane", out var paneId) &&
            args.Arguments.TryGetValue("workspace", out var workspace))
        {
            PaneInvoked?.Invoke(null, (workspace, paneId));
        }
    }
}
