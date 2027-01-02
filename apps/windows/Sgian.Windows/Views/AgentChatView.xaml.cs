using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Sgian.Protocol;
using Sgian.Windows.ViewModels;

namespace Sgian.Windows.Views;

public sealed partial class AgentChatView : UserControl
{
    private WorkspaceViewModel? _workspace;
    private PaneViewModel? _pane;
    private IReadOnlyList<QueuedPrompt> _shownQueue = Array.Empty<QueuedPrompt>();
    private EarlierAgentMessages? _history;
    private ulong? _historyStart;
    private bool _loadingHistory;

    public AgentChatView()
    {
        InitializeComponent();
    }

    public void Initialize(WorkspaceViewModel workspace, PaneViewModel pane)
    {
        _workspace = workspace;
        _pane = pane;
        Refresh();
    }

    public void Refresh()
    {
        if (_workspace is null || _pane is null) return;
        var chat = _workspace.ChatFor(_pane.Id);
        if (_historyStart != _pane.AgentHistoryBefore)
        {
            _historyStart = _pane.AgentHistoryBefore;
            _history = null;
        }
        HistoryBar.Visibility = _historyStart.HasValue ? Visibility.Visible : Visibility.Collapsed;
        EarlierButton.IsEnabled = !_loadingHistory && (_history is null || _history.NextBefore.HasValue);
        LiveButton.Visibility = _history is null ? Visibility.Collapsed : Visibility.Visible;
        LiveButton.IsEnabled = !_loadingHistory;
        ComposerBar.Visibility = _history is null ? Visibility.Visible : Visibility.Collapsed;
        if (_history is { } page)
        {
            // Keep the page and scroll position stable as live events arrive.
            var heading = _loadingHistory ? "Loading earlier messages…"
                : page.Messages.Count == 0 ? "No messages on this page"
                : page.NextBefore.HasValue ? "Earlier messages" : "Start of saved history";
            SessionStatus.Text = $"{heading} · Read-only · Live agent · {BuildStatus(chat)}";
            PermissionCard.Visibility = Visibility.Collapsed;
            PermissionModeNotice.Visibility = Visibility.Collapsed;
            QueueScroller.Visibility = Visibility.Collapsed;
            return;
        }
        Messages.ItemsSource = chat.Messages.ToList();
        SessionStatus.Text = _loadingHistory ? "Loading earlier messages…" : BuildStatus(chat);
        PermissionModeNotice.Text = $"Permission mode: {_workspace.PermissionMode}. Tools may run without asking.";
        PermissionModeNotice.Visibility = _workspace.PermissionMode == "manual" ? Visibility.Collapsed : Visibility.Visible;
        PermissionCard.Visibility = chat.PendingPermission is null ? Visibility.Collapsed : Visibility.Visible;
        if (chat.PendingPermission is { } permission)
        {
            PermissionTitle.Text = $"{permission.ToolName} is requesting permission";
            PermissionDetail.Text = permission.Input is { } input
                ? JsonSerializer.Serialize(input, new JsonSerializerOptions { WriteIndented = true })
                : "No additional details.";
        }
        StopButton.Visibility = chat.Busy ? Visibility.Visible : Visibility.Collapsed;
        // A prompt sent during a turn is added to it or queued by the daemon.
        SendButton.IsEnabled = !string.IsNullOrWhiteSpace(Composer.Text);
        SendButton.Content = chat.Busy ? "Queue" : "Send";
        Composer.PlaceholderText = chat.Busy ? "Message the agent while it works" : "Message the agent";
        RefreshQueue(_workspace.QueueFor(_pane.Id));
        if (Messages.Items.Count > 0)
        {
            Messages.ScrollIntoView(Messages.Items[Messages.Items.Count - 1]);
        }
    }

    private async void Earlier_Click(object sender, RoutedEventArgs e)
    {
        if (_workspace is null || _pane is null || _loadingHistory) return;
        var cursor = _history is null ? _historyStart : _history.NextBefore;
        if (cursor is not { } before) return;
        var start = _historyStart;
        var generation = _workspace.Generation;
        _loadingHistory = true;
        Refresh();
        var page = await _workspace.EarlierMessagesAsync(_pane, before);
        _loadingHistory = false;
        if (_workspace.Generation != generation || !_workspace.Panes.Contains(_pane)) return;
        if (page is not null && _pane.AgentHistoryBefore == start)
        {
            _history = page;
            Messages.ItemsSource = page.Messages;
            if (Messages.Items.Count > 0) Messages.ScrollIntoView(Messages.Items[0]);
        }
        Refresh();
        if (IsLoaded)
        {
            (EarlierButton.IsEnabled ? EarlierButton : LiveButton).Focus(FocusState.Programmatic);
        }
    }

    private void Live_Click(object sender, RoutedEventArgs e)
    {
        _history = null;
        Refresh();
        Composer.Focus(FocusState.Programmatic);
    }

    /// <summary>Rebuild the queue rows when the queue changed (not on every keystroke).</summary>
    private void RefreshQueue(IReadOnlyList<QueuedPrompt> queue)
    {
        QueueScroller.Visibility = queue.Count == 0 ? Visibility.Collapsed : Visibility.Visible;
        if (queue.SequenceEqual(_shownQueue)) return;
        _shownQueue = queue.ToList();
        QueuePanel.Children.Clear();
        for (var index = 0; index < queue.Count; index++)
        {
            var prompt = queue[index];
            var row = new Grid { ColumnSpacing = 8 };
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });

            var position = new TextBlock
            {
                Text = index == 0 ? "Next" : $"+{index}",
                FontSize = 12,
                MinWidth = 34,
                Opacity = 0.7,
                VerticalAlignment = VerticalAlignment.Center,
            };
            var text = new TextBlock
            {
                Text = prompt.Text,
                TextWrapping = TextWrapping.NoWrap,
                TextTrimming = TextTrimming.CharacterEllipsis,
                VerticalAlignment = VerticalAlignment.Center,
            };
            ToolTipService.SetToolTip(text, prompt.Text);
            var remove = new Button
            {
                Content = "Remove",
                Tag = prompt.Id,
                FontSize = 12,
                Padding = new Thickness(8, 2, 8, 2),
            };
            var spoken = prompt.Text.Length > 80 ? prompt.Text[..80] : prompt.Text;
            AutomationProperties.SetName(remove, $"Remove queued prompt: {spoken}");
            remove.Click += RemoveQueued_Click;

            Grid.SetColumn(text, 1);
            Grid.SetColumn(remove, 2);
            row.Children.Add(position);
            row.Children.Add(text);
            row.Children.Add(remove);
            QueuePanel.Children.Add(row);
        }
    }

    private async void RemoveQueued_Click(object sender, RoutedEventArgs e)
    {
        if (_workspace is null || _pane is null) return;
        if (sender is Button { Tag: string id })
        {
            await _workspace.RemoveQueuedPromptAsync(_pane, id);
        }
    }

    private static string BuildStatus(AgentChatState chat)
    {
        if (chat.PendingPermission is not null) return "Waiting for permission";
        if (chat.Busy) return "Agent is working…";
        if (chat.Exited) return chat.ExitCode is null ? "Agent stopped" : $"Agent exited ({chat.ExitCode})";
        var identity = string.Join(" · ", new[] { chat.Model, chat.LastTurn?.Label }
            .Where(value => !string.IsNullOrWhiteSpace(value)));
        return identity.Length == 0 ? "Ready" : identity;
    }

    private void Composer_TextChanged(object sender, TextChangedEventArgs e) => Refresh();

    private async void Send_Click(object sender, RoutedEventArgs e)
    {
        if (_workspace is null || _pane is null) return;
        var text = Composer.Text;
        if (string.IsNullOrWhiteSpace(text)) return;
        Composer.Text = "";
        var accepted = await _workspace.SendAgentMessageAsync(_pane, text);
        // Refused (a full queue, say): give the text back unless more was typed.
        if (!accepted && string.IsNullOrEmpty(Composer.Text)) Composer.Text = text;
        Refresh();
    }

    private async void Stop_Click(object sender, RoutedEventArgs e)
    {
        if (_workspace is not null && _pane is not null)
        {
            await _workspace.InterruptAgentAsync(_pane);
        }
    }

    private async void AllowPermission_Click(object sender, RoutedEventArgs e)
    {
        if (_workspace is not null && _pane is not null)
        {
            await _workspace.ResolvePermissionAsync(_pane, true);
        }
    }

    private async void DenyPermission_Click(object sender, RoutedEventArgs e)
    {
        if (_workspace is not null && _pane is not null)
        {
            await _workspace.ResolvePermissionAsync(_pane, false, "Denied in the Sgian Windows client.");
        }
    }
}
