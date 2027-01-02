using System.Collections.ObjectModel;
using System.Text.Json;
using System.Text.Json.Nodes;
using Microsoft.UI.Dispatching;
using Sgian.Protocol;

namespace Sgian.Windows.ViewModels;

public sealed class WorkspaceViewModel : ObservableObject, IAsyncDisposable
{
    private readonly DispatcherQueue _dispatcher;
    private readonly Dictionary<string, AgentChatState> _chats = [];
    private readonly Dictionary<string, string> _scrollback = [];
    private readonly Dictionary<string, PaneSize> _sizes = [];
    /// <summary>Projects by name (ENHANCEMENTS "projects"); the sidebar shows them.</summary>
    private Dictionary<string, Project> _projects = new(StringComparer.Ordinal);
    /// <summary>Shared context notes per project (docs/design/shared-context-notes.md).</summary>
    private readonly Dictionary<string, IReadOnlyList<ProjectNote>> _notes = new(StringComparer.Ordinal);
    /// <summary>Panes whose output hid something (docs/design/keyboard-lease-and-ledger.md §7).</summary>
    private readonly Dictionary<string, OutputTricks> _outputWarnings = new(StringComparer.Ordinal);
    /// <summary>Per-pane usage from Claude Code's status line (<c>sgian ctl statusline</c>).</summary>
    private readonly Dictionary<string, AgentUsage> _agentUsage = new(StringComparer.Ordinal);
    private readonly Dictionary<string, IReadOnlyList<QueuedPrompt>> _agentQueues = new(StringComparer.Ordinal);
    /// <summary>Each pane's attention as last seen, so a change can be told apart from state replayed on connect.</summary>
    private Dictionary<string, string> _seenAttention = new(StringComparer.Ordinal);
    private DaemonClient? _client;
    private CancellationTokenSource? _connectionCancellation;
    private PaneViewModel? _selectedPane;
    private string _status = "Disconnected";
    private string? _errorMessage;
    private string _workspacePath;
    private string _localWorkspacePath;
    private SavedMachine? _activeMachine;
    private double _terminalFontSize;
    private Guid _generation;
    private CancellationTokenSource? _layoutSaveCancellation;
    private string? _leaseNotice;
    private CancellationTokenSource? _leaseNoticeCancellation;
    /// <summary>
    /// False once the daemon rejected <c>send_input_as</c> (a pre-lease daemon);
    /// input then falls back to the unattributed <c>write_to_pane</c>.
    /// </summary>
    private bool _daemonSupportsLeases = true;
    /// <summary>The holder label this client writes and takes leases as (docs/design/keyboard-lease-and-ledger.md).</summary>
    /// <summary>The credential's holder once connected with one, else <c>$SGIAN_HOLDER</c>/user@host.</summary>
    public string Holder { get; private set; } = LeaseState.DefaultHolder();
    public PaneLayout? Layout { get; private set; }
    public bool Zoomed { get; private set; }
    public string PermissionMode { get; private set; } = "manual";
    public IReadOnlyList<string> RecentWorkspaces { get; private set; }
    public IReadOnlyList<SavedMachine> SavedMachines { get; private set; } = [];
    public string LocalWorkspacePath => _localWorkspacePath;
    public Guid Generation => _generation;
    public event EventHandler? WorkspaceReset;
    public event EventHandler? LayoutRestored;

    public WorkspaceViewModel(DispatcherQueue dispatcher)
    {
        _dispatcher = dispatcher;
        DaemonClient.ClientTokenLookup ??= CredentialStore.Load;
        DaemonClient.MachineTokenLookup ??= CredentialStore.LoadMachine;
        var settings = AppSettings.Load();
        RecentWorkspaces = settings.RecentWorkspaces ?? [];
        var resolvedLocal = WorkspaceStartup.Resolve(
            Environment.GetEnvironmentVariable("SGIAN_WORKSPACE"),
            settings.WorkspacePath,
            settings.RecentWorkspaces,
            Environment.CurrentDirectory,
            Path.GetPathRoot(Environment.CurrentDirectory),
            Environment.GetFolderPath(Environment.SpecialFolder.UserProfile),
            Directory.Exists,
            [Environment.SystemDirectory, Environment.GetFolderPath(Environment.SpecialFolder.Windows), AppContext.BaseDirectory]);
        _workspacePath = resolvedLocal;
        _localWorkspacePath = resolvedLocal;
        SavedMachines = EndpointDiscovery.LoadSavedMachines();
        var requestedMachine = Environment.GetEnvironmentVariable("SGIAN_MACHINE")?.Trim();
        if (!string.IsNullOrEmpty(requestedMachine) &&
            SavedMachines.FirstOrDefault(machine => string.Equals(machine.Name, requestedMachine, StringComparison.Ordinal)) is { } matched)
        {
            _activeMachine = matched;
            _workspacePath = matched.Workspace;
        }
        _terminalFontSize = settings.TerminalFontSize is >= 9 and <= 30
            ? settings.TerminalFontSize
            : 13;
        _screenReaderMode = settings.ScreenReaderMode;
        _notifyNeedsInput = settings.NotifyNeedsInput;
        _notifyFinished = settings.NotifyFinished;
    }

    public ObservableCollection<PaneViewModel> Panes { get; } = [];
    public IReadOnlyDictionary<string, Project> Projects => _projects;

    /// <summary>
    /// One line per project with its attention roll-up ("feat: 2 panes · 1 needs input · ⌨ alice"),
    /// projects sorted by name, unassigned panes last; empty when there are no projects.
    /// </summary>
    public string ProjectSummary
    {
        get
        {
            if (_projects.Count == 0) return "";
            var facts = Panes.ToDictionary(
                pane => pane.Id,
                pane => new PaneFacts(pane.Id, pane.State, pane.Attention, pane.Unattended, pane.LeaseHolder, pane.OutputWarning is not null),
                StringComparer.Ordinal);
            var lines = ProjectBoard.Group(Panes.Select(pane => pane.Id), _projects)
                .Select(group => $"{group.Title}: {ProjectBoard.Rollup(group.PaneIds.Select(id => facts[id])).Text}");
            return string.Join("\n", lines);
        }
    }

    /// <summary>
    /// The shared context notes beside each project: "feature: 2 notes · 1 hid text" then the
    /// newest few, one line each; empty when no project has notes.
    /// </summary>
    public string ProjectNotesSummary
    {
        get
        {
            var blocks = new List<string>();
            foreach (var name in _projects.Keys.OrderBy(name => name, StringComparer.Ordinal))
            {
                if (!_notes.TryGetValue(name, out var notes) || notes.Count == 0) continue;
                var lines = ProjectNotes.Lines(notes);
                blocks.Add($"{name}: {lines[0]}\n  " + string.Join("\n  ", lines.Skip(1)));
            }
            return string.Join("\n", blocks);
        }
    }

    /// <summary>
    /// Keep the notes table aligned with the project table: drop projects that are gone, read
    /// those not read yet (or all projects when <paramref name="force"/> is true).
    /// </summary>
    private void SyncNotes(bool force = false)
    {
        foreach (var name in _notes.Keys.Where(name => !_projects.ContainsKey(name)).ToList())
        {
            _notes.Remove(name);
        }
        foreach (var name in _projects.Keys.Where(name => force || !_notes.ContainsKey(name)).ToList())
        {
            _ = RefreshNotesAsync(name);
        }
    }

    /// <summary>
    /// Re-read one project's notes. The listing is bounded by the daemon; a failure keeps the
    /// previous listing (the board is a glance, not a report) and is not surfaced.
    /// </summary>
    private async Task RefreshNotesAsync(string name)
    {
        if (_client is not { } client || !_projects.ContainsKey(name)) return;
        using var document = await RunRequestAsync(
            () => client.RequestAsync<JsonDocument>(Request(("command", "project_notes"), ("name", name))),
            showError: false);
        if (document is null || !_projects.ContainsKey(name)) return;
        var notes = ProjectNotes.Parse(document.RootElement);
        if (notes is null) return;
        if (_notes.TryGetValue(name, out var previous)
            && previous.Count == notes.Count
            && previous.Zip(notes).All(pair => pair.First.File == pair.Second.File && pair.First.Hash == pair.Second.Hash && pair.First.Guarded == pair.Second.Guarded))
        {
            return;
        }
        _notes[name] = notes;
        WorkspaceChanged?.Invoke(this, EventArgs.Empty);
    }

    public event EventHandler? WorkspaceChanged;
    public event EventHandler<ChatChangedEventArgs>? ChatChanged;
    public event EventHandler<TerminalOutputEventArgs>? TerminalOutput;
    public event EventHandler? TerminalSettingsChanged;
    /// <summary>A pane changed in a way worth a notification (docs/design/native-notifications.md).</summary>
    public event EventHandler<AgentNotificationEventArgs>? AgentNotification;
    /// <summary>A pane no longer needs the person: take back its "needs you" notification.</summary>
    public event EventHandler<AgentNotificationEventArgs>? AgentNotificationWithdrawn;

    /// <summary>Set by the window: whether the person is looking at a pane right now (window in front, pane selected).</summary>
    public Func<string, bool>? IsLooking { get; set; }

    /// <summary>Names this workspace in a notification, so a click finds the window that shows it.</summary>
    public string NotificationWorkspace => (ActiveMachine is null ? "" : $"{ActiveMachine.Name}:") + WorkspacePath;

    public PaneViewModel? SelectedPane
    {
        get => _selectedPane;
        private set => Set(ref _selectedPane, value);
    }

    public string Status
    {
        get => _status;
        private set => Set(ref _status, value);
    }

    /// <summary>A transient "read-only: held by …" notice after a refused keystroke.</summary>
    public string? LeaseNotice
    {
        get => _leaseNotice;
        private set => Set(ref _leaseNotice, value);
    }

    public string? ErrorMessage
    {
        get => _errorMessage;
        private set => Set(ref _errorMessage, value);
    }

    /// <summary>Surface a failure that happened in the view (a picker that could not open) in the error bar.</summary>
    public void ReportError(string message) => ErrorMessage = message;

    public string WorkspacePath
    {
        get => _workspacePath;
        private set => Set(ref _workspacePath, value);
    }

    public SavedMachine? ActiveMachine
    {
        get => _activeMachine;
        private set => Set(ref _activeMachine, value);
    }

    public void ReloadSavedMachines() => SavedMachines = EndpointDiscovery.LoadSavedMachines();

    /// <summary>Whether the terminals expose their screen to assistive technology (xterm's screen-reader mode); a per-PC preference.</summary>
    public bool ScreenReaderMode
    {
        get => _screenReaderMode;
        set
        {
            if (Set(ref _screenReaderMode, value))
            {
                SaveSettings();
                TerminalSettingsChanged?.Invoke(this, EventArgs.Empty);
            }
        }
    }
    private bool _screenReaderMode;

    /// <summary>Notify when an agent pane waits on the person; a per-PC preference.</summary>
    public bool NotifyNeedsInput
    {
        get => _notifyNeedsInput;
        set { if (Set(ref _notifyNeedsInput, value)) SaveSettings(); }
    }
    private bool _notifyNeedsInput = true;

    /// <summary>Notify when an agent pane's turn ends; a per-PC preference.</summary>
    public bool NotifyFinished
    {
        get => _notifyFinished;
        set { if (Set(ref _notifyFinished, value)) SaveSettings(); }
    }
    private bool _notifyFinished = true;

    public double TerminalFontSize
    {
        get => _terminalFontSize;
        set
        {
            var clamped = Math.Clamp(value, 9, 30);
            if (Set(ref _terminalFontSize, clamped))
            {
                SaveSettings();
                TerminalSettingsChanged?.Invoke(this, EventArgs.Empty);
            }
        }
    }

    public async Task StartAsync()
    {
        ReloadSavedMachines();
        if (ActiveMachine is { } machine)
        {
            var refreshed = SavedMachines.FirstOrDefault(item => item.DestinationId == machine.DestinationId);
            if (refreshed is null)
            {
                ErrorMessage = "The saved machine changed. Select its destination again.";
                return;
            }
            await ConnectMachineAsync(refreshed);
        }
        else
        {
            await ConnectAsync(WorkspacePath);
        }
    }

    public Task ConnectLocalWorkspaceAsync() => ConnectAsync(_localWorkspacePath);

    /// <summary>Whether the environment supplies the credential (it then overrides the vault).</summary>
    public bool CredentialFromEnvironment =>
        Environment.GetEnvironmentVariable("SGIAN_CLIENT_TOKEN") is not null ||
        Environment.GetEnvironmentVariable("SGIAN_CLIENT_TOKEN_FILE") is not null;

    public bool HasStoredCredential => ActiveMachine is { } machine
        ? CredentialStore.LoadMachine(machine) is not null
        : CredentialStore.Load(WorkspacePath) is not null;

    /// <summary>Store (or, with null, forget) this workspace or machine credential in the vault and reconnect so the daemon binds the connection to it.</summary>
    public async Task SetClientCredentialAsync(string? token)
    {
        if (ActiveMachine is { } machine)
        {
            if (!EndpointDiscovery.LoadSavedMachines().Any(item => item.DestinationId == machine.DestinationId))
            {
                ErrorMessage = "The saved machine changed. Select its destination again.";
                return;
            }
            try { CredentialStore.SaveMachine(machine, token); }
            catch (Exception error) { ErrorMessage = $"The credential could not be saved: {error.Message}"; return; }
            await ConnectMachineAsync(machine);
            return;
        }
        try { CredentialStore.Save(WorkspacePath, token); }
        catch (Exception error) { ErrorMessage = $"The credential could not be saved: {error.Message}"; return; }
        await ConnectAsync(WorkspacePath);
    }

    private void ResetActiveWorkspaceView()
    {
        ErrorMessage = null;
        Status = "Connecting";
        Panes.Clear();
        _chats.Clear();
        _scrollback.Clear();
        _sizes.Clear();
        _projects.Clear();
        _notes.Clear();
        _outputWarnings.Clear();
        _agentUsage.Clear();
        _agentQueues.Clear();
        _leaseNoticeCancellation?.Cancel();
        LeaseNotice = null;
        _daemonSupportsLeases = true;
        Holder = LeaseState.DefaultHolder();
        PermissionMode = "manual";
        SelectedPane = null;
        Layout = null;
        Zoomed = false;
        WorkspaceReset?.Invoke(this, EventArgs.Empty);
        WorkspaceChanged?.Invoke(this, EventArgs.Empty);
    }

    public async Task ConnectAsync(string workspace)
    {
        string fullPath;
        try { fullPath = Path.GetFullPath(workspace); }
        catch (Exception error) when (error is ArgumentException or NotSupportedException or PathTooLongException or System.Security.SecurityException)
        {
            ErrorMessage = $"Not a usable workspace path: {error.Message}";
            return;
        }
        if (!Directory.Exists(fullPath))
        {
            ErrorMessage = $"Workspace does not exist: {fullPath}";
            // Only a client with no live connection has failed to connect; a
            // stale entry picked while connected elsewhere leaves that
            // connection, and its status, alone.
            if (_client is null) Status = "Connection failed";
            // Forget a workspace that is gone so the next launch does not trip
            // over it again; the empty state offers the picker.
            RecentWorkspaces = RecentWorkspaces
                .Where(path => !string.Equals(path, fullPath, StringComparison.OrdinalIgnoreCase))
                .ToArray();
            SaveSettings(forgetWorkspace: string.Equals(_localWorkspacePath, fullPath, StringComparison.OrdinalIgnoreCase));
            return;
        }

        _connectionCancellation?.Cancel();
        _layoutSaveCancellation?.Cancel();
        _connectionCancellation?.Dispose();
        _connectionCancellation = new CancellationTokenSource();
        var token = _connectionCancellation.Token;
        var generation = _generation = Guid.NewGuid();
        if (_client is not null)
        {
            var previous = _client;
            _client = null;
            await previous.DisposeAsync();
            if (generation != _generation) return;
        }

        ActiveMachine = null;
        _localWorkspacePath = fullPath;
        WorkspacePath = fullPath;
        RecentWorkspaces = new[] { fullPath }.Concat(RecentWorkspaces)
            .Distinct(StringComparer.OrdinalIgnoreCase).Take(10).ToArray();
        SaveSettings();
        ResetActiveWorkspaceView();

        try
        {
            App.TraceSmoke("Starting daemon discovery and authentication");
            var client = await DaemonClient.ConnectAsync(
                fullPath,
                cancellationToken: token,
                onProgress: App.TraceSmoke);
            if (_generation != generation)
            {
                await client.DisposeAsync();
                return;
            }
            _client = client;
            Holder = client.IdentityHolder ?? LeaseState.DefaultHolder();
            App.TraceSmoke("Daemon client connected; requesting workspace bootstrap");
            var snapshot = await BootstrapAsync(client, token);
            if (_generation != generation) return;
            App.TraceSmoke($"Daemon bootstrap returned {snapshot.Panes.Count} pane(s)");
            Apply(snapshot, resetTerminals: true);
            Status = "Connected";
            App.TraceSmoke($"Workspace connected; selected pane is {SelectedPane?.Id ?? "none"}");
            _ = SubscribeLoopAsync(client, activeMachine: null, generation, token);
            await RefreshConfigurationAsync();
        }
        catch (OperationCanceledException) when (token.IsCancellationRequested)
        {
        }
        catch (Exception error)
        {
            if (_generation != generation) return;
            Fail(error);
        }
    }

    public async Task ConnectMachineAsync(SavedMachine machine)
    {
        _connectionCancellation?.Cancel();
        _layoutSaveCancellation?.Cancel();
        _connectionCancellation?.Dispose();
        _connectionCancellation = new CancellationTokenSource();
        var token = _connectionCancellation.Token;
        var generation = _generation = Guid.NewGuid();
        if (_client is not null)
        {
            var previous = _client;
            _client = null;
            await previous.DisposeAsync();
            if (generation != _generation) return;
        }

        ActiveMachine = machine;
        WorkspacePath = machine.Workspace;
        ResetActiveWorkspaceView();

        try
        {
            App.TraceSmoke($"Starting saved machine discovery and tunnel for {machine.Name}");
            var client = await DaemonClient.ConnectMachineAsync(
                machine,
                cancellationToken: token,
                onProgress: App.TraceSmoke);
            if (_generation != generation)
            {
                await client.DisposeAsync();
                return;
            }
            _client = client;
            Holder = client.IdentityHolder ?? LeaseState.DefaultHolder();
            var snapshot = await BootstrapAsync(client, token);
            if (_generation != generation) return;
            Apply(snapshot, resetTerminals: true);
            Status = "Connected";
            _ = SubscribeLoopAsync(client, activeMachine: machine, generation, token);
            await RefreshConfigurationAsync();
        }
        catch (OperationCanceledException) when (token.IsCancellationRequested)
        {
        }
        catch (Exception error)
        {
            if (_generation != generation) return;
            Fail(error);
        }
    }

    public async Task<EarlierAgentMessages?> EarlierMessagesAsync(PaneViewModel pane, ulong before)
    {
        var client = _client;
        if (client is null || !pane.IsAgent || !Panes.Contains(pane)) return null;
        var page = await RunRequestAsync(async () =>
        {
            var response = await client.RequestAsync<AgentHistoryPage>(AgentHistoryPage.Request(pane.Id, before));
            return response.Read(before);
        });
        // RunRequestAsync checks workspace generation. A closed pane or a
        // reconnect can also invalidate a page within the same generation.
        return _client == client && Panes.Contains(pane) ? page : null;
    }

    public AgentChatState ChatFor(string paneId)
    {
        if (!_chats.TryGetValue(paneId, out var chat))
        {
            chat = new AgentChatState();
            chat.Changed += (_, _) =>
            {
                var pane = Panes.FirstOrDefault(item => item.Id == paneId);
                var attentionChanged = false;
                if (pane is not null)
                {
                    var nextAttention = chat.PendingPermission is not null ? "needs_input" : chat.Busy ? "working" : "idle";
                    attentionChanged = !string.Equals(pane.Attention, nextAttention, StringComparison.Ordinal);
                    pane.Attention = nextAttention;
                }
                ChatChanged?.Invoke(this, new ChatChangedEventArgs(paneId));
                if (attentionChanged) WorkspaceChanged?.Invoke(this, EventArgs.Empty);
            };
            _chats[paneId] = chat;
        }
        return chat;
    }

    public string InitialScrollback(string paneId) =>
        _scrollback.TryGetValue(paneId, out var value) ? value : "";
    public PaneSize? InitialSize(string paneId) => _sizes.GetValueOrDefault(paneId);

    public async Task SelectAsync(PaneViewModel? pane)
    {
        SelectedPane = pane;
        WorkspaceChanged?.Invoke(this, EventArgs.Empty);
        if (pane is null || _client is null)
        {
            return;
        }
        await RunRequestAsync(() => _client.RequestAsync<CommandOk>(Request(
            ("command", "set_active_pane"), ("pane_id", pane.Id))));
    }

    public async Task CreateShellAsync(string direction = "row", string? profile = null)
    {
        if (_client is null) return;
        var anchor = SelectedPane?.Id;
        var pane = await RunRequestAsync(() => _client.RequestAsync<Pane>(Request(
            ("command", "create_pane"), ("title", null), ("profile", profile))));
        if (pane is not null)
        {
            var item = Upsert(pane);
            Layout = Layout?.Insert(pane.Id, anchor, direction) ?? PaneLayout.Leaf(pane.Id);
            Zoomed = false;
            SaveLayout();
            await SelectAsync(item);
        }
    }

    public async Task CreateAgentAsync(string backend, string? model = null)
    {
        if (_client is null) return;
        var pane = await RunRequestAsync(() => _client.RequestAsync<Pane>(Request(
            ("command", "create_agent_pane_with_spec"), ("title", null),
            ("backend", backend), ("model", model))));
        if (pane is not null)
        {
            var item = Upsert(pane);
            item.AgentSpec = new AgentPaneSpec { Backend = backend, Model = model };
            Zoomed = false;
            SaveLayout();
            ChatFor(pane.Id);
            await SelectAsync(item);
        }
    }

    public async Task CloseAsync(PaneViewModel pane)
    {
        if (_client is null) return;
        var snapshot = await RunRequestAsync(() => _client.RequestAsync<WorkspaceSnapshot>(Request(
            ("command", "close_pane"), ("pane_id", pane.Id))));
        if (snapshot is not null) { Apply(snapshot, resetTerminals: false); SaveLayout(); }
    }

    public async Task RenameAsync(PaneViewModel pane, string title)
    {
        if (_client is null || string.IsNullOrWhiteSpace(title)) return;
        var renamed = await RunRequestAsync(() => _client.RequestAsync<Pane>(Request(
            ("command", "rename_pane"), ("pane_id", pane.Id), ("title", title.Trim()))));
        if (renamed is not null) Upsert(renamed);
    }

    public async Task RestartAsync(PaneViewModel pane)
    {
        if (_client is null) return;
        var result = await RunRequestAsync(() => _client.RequestAsync<CommandOk>(Request(
            ("command", "restart_pane_terminal"), ("pane_id", pane.Id))));
        if (result is not null) { pane.State = "live"; WorkspaceChanged?.Invoke(this, EventArgs.Empty); }
    }

    public async Task EnsureTerminalAsync(string paneId)
    {
        if (Panes.FirstOrDefault(pane => pane.Id == paneId)?.State == "ended") return;
        if (_client is null) return;
        await RunRequestAsync(() => _client.RequestAsync<CommandOk>(Request(
            ("command", "ensure_pane_terminal"), ("pane_id", paneId))), showError: false);
    }

    public async Task WriteTerminalAsync(string paneId, string data)
    {
        if (_client is null || data.Length == 0) return;
        var generation = _generation;
        try
        {
            await SendInputAsync(paneId, data);
        }
        catch (Exception error) when (generation == _generation)
        {
            // A lease refusal is per keystroke and expected: a transient notice,
            // not the error bar (docs/design/keyboard-lease-and-ledger.md §6 M2).
            if (LeaseState.IsRefusal(error.Message)) ShowLeaseNotice(LeaseState.NoticeText(error.Message));
            else ErrorMessage = error.Message;
        }
    }

    /// <summary>Attributed input, falling back to the unattributed write against a pre-lease daemon.</summary>
    private async Task SendInputAsync(string paneId, string data)
    {
        if (_client is null) return;
        if (_daemonSupportsLeases)
        {
            try
            {
                await _client.RequestAsync<CommandOk>(Request(
                    ("command", "send_input_as"), ("pane_id", paneId), ("input", data), ("holder", Holder)));
                return;
            }
            catch (Exception error) when (LeaseState.IsUnsupported(error.Message))
            {
                _daemonSupportsLeases = false;
            }
        }
        await _client.RequestAsync<CommandOk>(Request(
            ("command", "write_to_pane"), ("pane_id", paneId), ("data", data)));
    }

    private void ShowLeaseNotice(string message)
    {
        LeaseNotice = message;
        _leaseNoticeCancellation?.Cancel();
        var cancellation = new CancellationTokenSource();
        _leaseNoticeCancellation = cancellation;
        _ = ClearLeaseNoticeLaterAsync(cancellation.Token);
    }

    private async Task ClearLeaseNoticeLaterAsync(CancellationToken token)
    {
        try
        {
            await Task.Delay(TimeSpan.FromSeconds(3), token);
            LeaseNotice = null;
        }
        catch (OperationCanceledException)
        {
        }
    }

    public enum LeaseOutcome { Applied, NeedsForce, Failed }

    /// <summary>
    /// Take a pane's keyboard. Unheld or already ours, the daemon answers at once;
    /// held by someone else, it refuses without force and the caller asks for a why.
    /// </summary>
    public async Task<LeaseOutcome> TakeLeaseAsync(PaneViewModel pane, bool force = false, string? why = null)
    {
        if (_client is null) return LeaseOutcome.Failed;
        var generation = _generation;
        try
        {
            var request = Request(("command", "take_lease"), ("pane_id", pane.Id), ("holder", Holder), ("force", force));
            if (why is not null) request["why"] = why;
            var info = await _client.RequestAsync<LeaseInfo>(request);
            if (generation != _generation) return LeaseOutcome.Failed;
            ApplyLease(pane, info);
            return LeaseOutcome.Applied;
        }
        catch (Exception error)
        {
            if (generation != _generation) return LeaseOutcome.Failed;
            if (!force && LeaseState.NeedsForce(error.Message)) return LeaseOutcome.NeedsForce;
            ErrorMessage = error.Message;
            return LeaseOutcome.Failed;
        }
    }

    public async Task<bool> ReleaseLeaseAsync(PaneViewModel pane, string note)
    {
        if (_client is null) return false;
        var generation = _generation;
        try
        {
            var info = await _client.RequestAsync<LeaseInfo>(Request(
                ("command", "release_lease"), ("pane_id", pane.Id), ("holder", Holder), ("note", note)));
            if (generation != _generation) return false;
            ApplyLease(pane, info);
            return true;
        }
        catch (Exception error)
        {
            if (generation == _generation) ErrorMessage = error.Message;
            return false;
        }
    }

    private void ApplyLease(PaneViewModel pane, LeaseInfo? info)
    {
        pane.LeaseGeneration = info?.IsHeld == true ? info.Generation : null;
        pane.LeaseHolder = info?.IsHeld == true ? info.Holder : null;
        pane.LeaseIsMine = pane.LeaseHolder is not null && pane.LeaseHolder == Holder;
        pane.LeaseSummary = info?.IsHeld == true ? info.Summary(pane.LeaseIsMine) : null;
    }

    public async Task ResizeTerminalAsync(string paneId, ushort columns, ushort rows)
    {
        if (_client is null) return;
        await RunRequestAsync(() => _client.RequestAsync<CommandOk>(Request(
            ("command", "resize_pane_terminal"), ("pane_id", paneId),
            ("cols", columns), ("rows", rows))), showError: false);
    }

    /// <summary>Prompts waiting for the pane's running turn to end, oldest first.</summary>
    public IReadOnlyList<QueuedPrompt> QueueFor(string paneId) =>
        _agentQueues.TryGetValue(paneId, out var queue) ? queue : Array.Empty<QueuedPrompt>();

    /// <summary>
    /// Send a prompt. During a turn the daemon adds it to the turn or queues it; it joins the conversation
    /// when the daemon says so, and until then it shows in the queue list. False when the daemon refused it.
    /// </summary>
    public async Task<bool> SendAgentMessageAsync(PaneViewModel pane, string text)
    {
        if (_client is null || string.IsNullOrWhiteSpace(text)) return false;
        var chat = ChatFor(pane.Id);
        var body = text.Trim();
        var messageId = Guid.NewGuid().ToString();
        var wasBusy = chat.Busy;
        if (!wasBusy) chat.AppendUserMessage(body, messageId);
        var request = LeaseState.AgentRequest("send_agent_message", pane.Id, Holder, pane.LeaseGeneration,
            ("text", body), ("message_id", messageId));
        var result = await RunRequestAsync(() => _client.RequestAsync<CommandOk>(request));
        if (result is null && !wasBusy) chat.RemoveLastUserMessage(body, messageId);
        return result is not null;
    }

    /// <summary>Take one waiting prompt off a pane's queue.</summary>
    public async Task RemoveQueuedPromptAsync(PaneViewModel pane, string id)
    {
        if (_client is null) return;
        var request = LeaseState.AgentRequest("remove_queued_agent_message", pane.Id, Holder, pane.LeaseGeneration,
            ("id", id));
        await RunRequestAsync(() => _client.RequestAsync<CommandOk>(request));
    }

    public async Task InterruptAgentAsync(PaneViewModel pane)
    {
        if (_client is null) return;
        var request = LeaseState.AgentRequest("interrupt_agent", pane.Id, Holder, pane.LeaseGeneration);
        await RunRequestAsync(() => _client.RequestAsync<CommandOk>(request));
    }

    public async Task ResolvePermissionAsync(PaneViewModel pane, bool allow, string? message = null)
    {
        if (_client is null) return;
        var permission = ChatFor(pane.Id).PendingPermission;
        if (permission is null) return;
        var request = LeaseState.AgentRequest("agent_approval", pane.Id, Holder, pane.LeaseGeneration,
            ("request_id", permission.RequestId), ("allow", allow), ("message", message));
        await RunRequestAsync(() => _client.RequestAsync<CommandOk>(request));
    }

    public async ValueTask DisposeAsync()
    {
        _connectionCancellation?.Cancel();
        _layoutSaveCancellation?.Cancel();
        _connectionCancellation?.Dispose();
        if (_client is not null) await _client.DisposeAsync();
    }

    private async Task SubscribeLoopAsync(
        DaemonClient initialClient,
        SavedMachine? activeMachine,
        Guid generation,
        CancellationToken token)
    {
        var client = initialClient;
        var attempt = 0;
        while (!token.IsCancellationRequested && _generation == generation)
        {
            var subscribed = client;
            try
            {
                await subscribed.SubscribeAsync(
                    onEvent: item =>
                    {
                        _dispatcher.TryEnqueue(() => { if (_generation == generation && ReferenceEquals(_client, subscribed)) Apply(item); });
                        return Task.CompletedTask;
                    },
                    onReady: async () =>
                    {
                        var snapshot = await BootstrapAsync(subscribed, token);
                        _dispatcher.TryEnqueue(() =>
                        {
                            if (_generation != generation || !ReferenceEquals(_client, subscribed)) return;
                            Holder = subscribed.IdentityHolder ?? LeaseState.DefaultHolder();
                            Apply(snapshot, resetTerminals: true);
                            Status = "Connected";
                            attempt = 0;
                            ErrorMessage = null;
                            _ = RefreshConfigurationAsync();
                        });
                    },
                    cancellationToken: token);
            }
            catch (OperationCanceledException) when (token.IsCancellationRequested)
            {
                return;
            }
            catch (Exception error)
            {
                _dispatcher.TryEnqueue(() =>
                {
                    if (_generation != generation) return;
                    Status = "Reconnecting";
                    ErrorMessage = error.Message;
                });
            }

            if (_generation != generation || token.IsCancellationRequested) return;
            if (ReferenceEquals(_client, client)) _client = null;
            await client.DisposeAsync();
            // A failed discovery must retry discovery, never SubscribeAsync on
            // a disposed client with an endpoint from a previous helper.
            while (!token.IsCancellationRequested && _generation == generation)
            {
                var delay = TimeSpan.FromMilliseconds(Math.Min(750 * (1 << Math.Min(attempt++, 4)), 10000));
                try
                {
                    await Task.Delay(delay, token);
                    var refreshed = activeMachine is not null
                        ? await DaemonClient.ConnectMachineAsync(activeMachine, cancellationToken: token)
                        : await DaemonClient.ConnectAsync(WorkspacePath, cancellationToken: token);
                    if (_generation != generation || token.IsCancellationRequested)
                    {
                        await refreshed.DisposeAsync();
                        return;
                    }
                    _client = client = refreshed;
                    break;
                }
                catch (OperationCanceledException) when (token.IsCancellationRequested)
                {
                    return;
                }
                catch (Exception error)
                {
                    if (_generation == generation) ErrorMessage = error.Message;
                }
            }
        }
    }

    private static Task<WorkspaceSnapshot> BootstrapAsync(DaemonClient client, CancellationToken token) =>
        client.RequestAsync<WorkspaceSnapshot>(Request(("command", "bootstrap_workspace")), token);

    private void Apply(WorkspaceSnapshot snapshot, bool resetTerminals)
    {
        var previousSelection = SelectedPane?.Id;
        var liveIds = snapshot.Panes.Select(pane => pane.Id).ToHashSet(StringComparer.Ordinal);
        foreach (var stale in Panes.Where(pane => !liveIds.Contains(pane.Id)).ToList())
        {
            Panes.Remove(stale);
            _chats.Remove(stale.Id);
            _scrollback.Remove(stale.Id);
            _sizes.Remove(stale.Id);
            _outputWarnings.Remove(stale.Id);
            _agentUsage.Remove(stale.Id);
            _agentQueues.Remove(stale.Id);
        }
        _projects = new Dictionary<string, Project>(snapshot.Projects, StringComparer.Ordinal);
        SyncNotes(force: resetTerminals);
        // The snapshot carries the counts only; the description of the first
        // opaque string arrives on the event, so keep the one already held.
        var previousWarnings = new Dictionary<string, OutputTricks>(_outputWarnings);
        _outputWarnings.Clear();
        foreach (var (warnedPaneId, warning) in snapshot.OutputWarnings)
        {
            if (warning.Total > 0)
                _outputWarnings[warnedPaneId] = warning with
                {
                    Sample = warning.Sample ?? (previousWarnings.TryGetValue(warnedPaneId, out var held) ? held.Sample : null),
                };
        }
        _agentUsage.Clear();
        foreach (var (usagePaneId, usage) in snapshot.AgentUsage)
        {
            if (!usage.IsEmpty) _agentUsage[usagePaneId] = usage;
        }
        _agentQueues.Clear();
        foreach (var (queuePaneId, queue) in snapshot.AgentQueues)
        {
            _agentQueues[queuePaneId] = queue;
        }
        foreach (var pane in snapshot.Panes)
        {
            var item = Upsert(pane);
            item.ProjectName = ProjectBoard.ProjectFor(pane.Id, _projects);
            item.OutputWarning = _outputWarnings.GetValueOrDefault(pane.Id);
            item.Usage = _agentUsage.GetValueOrDefault(pane.Id);
            item.State = snapshot.PaneStates.TryGetValue(pane.Id, out var state) ? state : "live";
            item.Attention = snapshot.AgentStates.TryGetValue(pane.Id, out var info)
                ? info.Attention
                : null;
            item.Mode = info?.Mode;
            item.AgentName = info?.Agent;
            item.StatusNote = info?.Status;
            // An older daemon's snapshot may lack the flag; derive it from the mode as the event path does.
            item.Unattended = info is not null && (info.Unattended || AgentPaneInfo.IsUnattendedMode(info.Mode));
            item.AgentSpec = snapshot.AgentSpecs.TryGetValue(pane.Id, out var spec) ? spec : null;
            ApplyLease(item, snapshot.Leases.TryGetValue(pane.Id, out var lease) ? lease : null);
            if (pane.Kind == "agent")
            {
                item.AgentHistoryBefore = snapshot.AgentHistoryBefore.TryGetValue(pane.Id, out var cursor) ? cursor : null;
                var chat = ChatFor(pane.Id);
                if (snapshot.AgentEvents.TryGetValue(pane.Id, out var events)) chat.Replay(events);
                if (item.State == "ended") chat.MarkPaneEnded();
            }
            else
            {
                var scrollback = snapshot.Scrollback.TryGetValue(pane.Id, out var value) ? value : "";
                _scrollback[pane.Id] = scrollback;
                var size = snapshot.Sizes.GetValueOrDefault(pane.Id);
                if (size is not null) _sizes[pane.Id] = size;
                if (resetTerminals)
                {
                    TerminalOutput?.Invoke(this, new TerminalOutputEventArgs(pane.Id, scrollback, true, size));
                }
            }
        }
        Layout = PaneLayout.Reconcile(PaneLayout.Parse(snapshot.Layout), snapshot.Panes.Select(pane => pane.Id));
        LayoutRestored?.Invoke(this, EventArgs.Empty);
        var selectedId = previousSelection is not null && liveIds.Contains(previousSelection)
            ? previousSelection
            : snapshot.ActivePaneId ?? snapshot.Panes.FirstOrDefault()?.Id;
        SelectedPane = Panes.FirstOrDefault(pane => pane.Id == selectedId);
        // State replayed on connect is not news: record it without notifying.
        NoteAttentionChanges(notify: false);
        WorkspaceChanged?.Invoke(this, EventArgs.Empty);
    }

    private void Apply(DaemonEvent item)
    {
        ApplyEvent(item);
        if (item.Kind is "agent_state" or "agent_event" or "pane_ended" or "pane_created" or "pane_closed")
            NoteAttentionChanges(notify: true);
    }

    private void ApplyEvent(DaemonEvent item)
    {
        switch (item.Kind)
        {
            case "pty_output":
                var paneId = item.String("pane_id");
                var data = item.String("data");
                if (paneId is not null && data is not null)
                {
                    AppendScrollback(paneId, data);
                    TerminalOutput?.Invoke(this, new TerminalOutputEventArgs(paneId, data, false));
                }
                break;
            case "pane_ended":
                MarkEnded(item.String("pane_id"), item.Integer("exit_code"));
                break;
            case "pane_created":
            case "pane_renamed":
                if (item.Value("pane") is { } paneValue && paneValue.Deserialize<Pane>() is { } pane)
                {
                    Upsert(pane);
                    WorkspaceChanged?.Invoke(this, EventArgs.Empty);
                }
                break;
            case "pane_closed":
                var closedId = item.String("pane_id");
                var closed = Panes.FirstOrDefault(pane => pane.Id == closedId);
                if (closed is not null)
                {
                    Panes.Remove(closed);
                    _chats.Remove(closed.Id);
                    _scrollback.Remove(closed.Id);
                    _sizes.Remove(closed.Id);
                    _outputWarnings.Remove(closed.Id);
                    _agentUsage.Remove(closed.Id);
                    _agentQueues.Remove(closed.Id);
                    Layout = Layout?.Remove(closed.Id);
                    if (SelectedPane == closed) SelectedPane = Panes.FirstOrDefault();
                    WorkspaceChanged?.Invoke(this, EventArgs.Empty);
                }
                break;
            case "agent_state":
                var statePane = Panes.FirstOrDefault(pane => pane.Id == item.String("pane_id"));
                if (statePane is not null)
                {
                    statePane.Attention = item.String("attention");
                    statePane.Mode = item.String("mode");
                    statePane.AgentName = item.String("agent");
                    statePane.StatusNote = AgentStatusNote.Parse(
                        item.Payload.TryGetProperty("status", out var statusJson) ? statusJson : null);
                    // A current daemon always sends the flag; derive it for an
                    // older one so a live transition never shows a plain shield
                    // for a mode that runs tools without approval.
                    statePane.Unattended = item.Payload.TryGetProperty("unattended", out var flag)
                        ? flag.ValueKind == JsonValueKind.True
                        : AgentPaneInfo.IsUnattendedMode(statePane.Mode);
                    WorkspaceChanged?.Invoke(this, EventArgs.Empty);
                }
                break;
            case "projects_changed":
                var projects = ProjectBoard.ParseProjects(item.Payload);
                if (projects is not null)
                {
                    _projects = new Dictionary<string, Project>(projects, StringComparer.Ordinal);
                    foreach (var member in Panes) member.ProjectName = ProjectBoard.ProjectFor(member.Id, _projects);
                    SyncNotes();
                    WorkspaceChanged?.Invoke(this, EventArgs.Empty);
                }
                break;
            case "project_notes_changed":
                var notedProject = ProjectNotes.ChangedProject(item.Payload);
                if (notedProject is not null && _projects.ContainsKey(notedProject))
                {
                    _ = RefreshNotesAsync(notedProject);
                }
                break;
            case "output_warning":
                var warnedId = ProjectBoard.ApplyWarning(item.Payload, _outputWarnings);
                var warned = warnedId is null ? null : Panes.FirstOrDefault(pane => pane.Id == warnedId);
                if (warned is not null)
                {
                    warned.OutputWarning = _outputWarnings.GetValueOrDefault(warnedId!);
                    WorkspaceChanged?.Invoke(this, EventArgs.Empty);
                }
                break;
            case "agent_usage":
                var usagePaneId = AgentUsage.Apply(item.Payload, _agentUsage);
                var usagePane = usagePaneId is null ? null : Panes.FirstOrDefault(pane => pane.Id == usagePaneId);
                if (usagePane is not null)
                {
                    usagePane.Usage = _agentUsage.GetValueOrDefault(usagePaneId!);
                    WorkspaceChanged?.Invoke(this, EventArgs.Empty);
                }
                break;
            case "lease_state":
                var leaseMap = new Dictionary<string, LeaseInfo>(StringComparer.Ordinal);
                var leasePaneId = LeaseState.Apply(item.Payload, leaseMap);
                var leasePane = leasePaneId is null ? null : Panes.FirstOrDefault(pane => pane.Id == leasePaneId);
                if (leasePane is not null)
                {
                    ApplyLease(leasePane, leaseMap.GetValueOrDefault(leasePaneId!));
                    WorkspaceChanged?.Invoke(this, EventArgs.Empty);
                }
                break;
            case "agent_queue":
                var queuePaneId = QueuedPrompt.Apply(item.Payload, _agentQueues);
                if (queuePaneId is not null)
                {
                    if (_chats.TryGetValue(queuePaneId, out var queuedChat))
                    {
                        queuedChat.DropQueuedBubbles(QueueFor(queuePaneId));
                    }
                    ChatChanged?.Invoke(this, new ChatChangedEventArgs(queuePaneId));
                }
                break;
            case "agent_event":
                var agentId = item.String("pane_id");
                if (agentId is not null && item.Value("payload") is { } payload)
                {
                    ChatFor(agentId).Apply(payload);
                }
                break;
            case "config_changed":
                _ = RefreshConfigurationAsync();
                break;
        }
    }

    private PaneViewModel Upsert(Pane pane)
    {
        var existing = Panes.FirstOrDefault(item => item.Id == pane.Id);
        if (existing is not null)
        {
            existing.Title = pane.Title;
            return existing;
        }
        var created = new PaneViewModel(pane);
        Panes.Add(created);
        Layout = PaneLayout.Reconcile(Layout, Panes.Select(item => item.Id));
        return created;
    }

    /// <summary>
    /// Compare each pane's attention with what was last seen; raise or
    /// withdraw notifications for the changes when <paramref name="notify"/>,
    /// else only record them.
    /// </summary>
    private void NoteAttentionChanges(bool notify)
    {
        var next = new Dictionary<string, string>(StringComparer.Ordinal);
        foreach (var pane in Panes)
        {
            if (pane.Attention is { } attention) next[pane.Id] = attention;
        }
        var previous = _seenAttention;
        _seenAttention = next;
        if (!notify) return;
        var workspace = NotificationWorkspace;
        foreach (var (goneId, attention) in previous)
        {
            if (attention == "needs_input" && !Panes.Any(pane => pane.Id == goneId))
                AgentNotificationWithdrawn?.Invoke(this, new AgentNotificationEventArgs(workspace, goneId, AgentNotificationKind.NeedsInput, null));
        }
        foreach (var pane in Panes)
        {
            var from = previous.GetValueOrDefault(pane.Id);
            var to = next.GetValueOrDefault(pane.Id);
            if (string.Equals(from, to, StringComparison.Ordinal)) continue;
            if (from == "needs_input")
                AgentNotificationWithdrawn?.Invoke(this, new AgentNotificationEventArgs(workspace, pane.Id, AgentNotificationKind.NeedsInput, null));
            var context = new AgentNotificationContext(
                NotifyNeedsInput, NotifyFinished,
                Looking: IsLooking?.Invoke(pane.Id) ?? false,
                Exited: pane.State == "ended");
            var tool = pane.IsAgent && _chats.TryGetValue(pane.Id, out var chat) ? chat.PendingPermission?.ToolName : null;
            var message = AgentNotificationPolicy.Message(
                from, to, pane.Title, pane.AgentName ?? pane.AgentSpec?.Backend, tool, pane.StatusNote, context);
            if (message is not null)
                AgentNotification?.Invoke(this, new AgentNotificationEventArgs(workspace, pane.Id, message.Kind, message));
        }
    }

    private void MarkEnded(string? paneId, int? exitCode)
    {
        var pane = Panes.FirstOrDefault(item => item.Id == paneId);
        if (pane is null) return;
        pane.State = "ended";
        if (pane.IsAgent) ChatFor(pane.Id).MarkPaneEnded(exitCode);
        WorkspaceChanged?.Invoke(this, EventArgs.Empty);
    }

    private void AppendScrollback(string paneId, string data)
    {
        var next = (_scrollback.TryGetValue(paneId, out var prior) ? prior : "") + data;
        const int maximum = 4 * 1024 * 1024;
        _scrollback[paneId] = next.Length > maximum ? next[^maximum..] : next;
    }

    private async Task<T?> RunRequestAsync<T>(Func<Task<T>> operation, bool showError = true) where T : class
    {
        var generation = _generation;
        try
        {
            var result = await operation();
            return generation == _generation ? result : null;
        }
        catch (Exception error)
        {
            if (showError && generation == _generation) ErrorMessage = error.Message;
            return null;
        }
    }

    private static Dictionary<string, object?> Request(params (string Key, object? Value)[] values) =>
        values.ToDictionary(value => value.Key, value => value.Value, StringComparer.Ordinal);

    private void Fail(Exception error)
    {
        Status = "Connection failed";
        ErrorMessage = error.Message;
        App.CompleteSmoke(error);
    }

    public void DismissError() => ErrorMessage = null;

    public async Task<JsonObject> ReadConfigurationAsync()
    {
        var client = _client ?? throw new InvalidOperationException("Connect to a workspace first.");
        var generation = _generation;
        var config = await client.RequestAsync<JsonObject>(Request(("command", "get_config")));
        if (generation != _generation) throw new OperationCanceledException("Workspace changed.");
        PermissionMode = config["agent_permission_mode"]?.GetValue<string>() ?? "manual";
        WorkspaceChanged?.Invoke(this, EventArgs.Empty);
        return config;
    }

    private async Task RefreshConfigurationAsync()
    {
        try { await ReadConfigurationAsync(); }
        catch (Exception error) { App.TraceSmoke($"Workspace settings refresh: {error.Message}"); }
    }

    public async Task<WorkspaceSnapshot> ReadSnapshotAsync()
    {
        var client = _client ?? throw new InvalidOperationException("Connect to a workspace first.");
        return await BootstrapAsync(client, _connectionCancellation?.Token ?? CancellationToken.None);
    }

    public async Task WriteConfigurationAsync(JsonObject config, Guid generation)
    {
        if (generation != _generation) throw new OperationCanceledException("Workspace changed. Reopen settings.");
        var client = _client ?? throw new InvalidOperationException("Connect to a workspace first.");
        await client.RequestAsync<CommandOk>(Request(("command", "write_config"), ("config", config)));
        if (generation == _generation) await RefreshConfigurationAsync();
    }

    public void ToggleZoom() { Zoomed = !Zoomed; WorkspaceChanged?.Invoke(this, EventArgs.Empty); }

    public async Task FocusNextAsync(int offset)
    {
        var ids = Layout?.PaneIds.ToList() ?? Panes.Select(pane => pane.Id).ToList();
        if (ids.Count == 0) return;
        var index = Math.Max(0, ids.IndexOf(SelectedPane?.Id ?? ""));
        await SelectAsync(Panes.FirstOrDefault(pane => pane.Id == ids[(index + offset + ids.Count) % ids.Count]));
    }

    public void ResizeSplit(string id, double ratio)
    {
        Layout = Layout?.Resize(id, ratio);
        SaveLayout();
    }

    private async void SaveLayout()
    {
        _layoutSaveCancellation?.Cancel();
        _layoutSaveCancellation?.Dispose();
        _layoutSaveCancellation = new CancellationTokenSource();
        var token = _layoutSaveCancellation.Token;
        var client = _client;
        var generation = _generation;
        var layout = Layout;
        try
        {
            await Task.Delay(200, token);
            if (client is null || generation != _generation) return;
            await client.RequestAsync<CommandOk>(Request(("command", "update_workspace_layout"), ("layout", layout)), token);
        }
        catch (OperationCanceledException) when (token.IsCancellationRequested) { }
        catch (Exception error) { if (generation == _generation) ErrorMessage = error.Message; }
    }

    private void SaveSettings(bool forgetWorkspace = false)
    {
        try { new AppSettings(forgetWorkspace ? null : _localWorkspacePath, TerminalFontSize, RecentWorkspaces, ScreenReaderMode, NotifyNeedsInput, NotifyFinished).Save(); }
        catch (Exception error) when (error is IOException or UnauthorizedAccessException)
        { ErrorMessage = $"Could not save settings: {error.Message}"; }
    }
}

public sealed class AgentNotificationEventArgs(string workspace, string paneId, AgentNotificationKind kind, AgentNotificationMessage? message) : EventArgs
{
    public string Workspace { get; } = workspace;
    public string PaneId { get; } = paneId;
    public AgentNotificationKind Kind { get; } = kind;
    /// <summary>Null on a withdrawal.</summary>
    public AgentNotificationMessage? Message { get; } = message;
}

public sealed class ChatChangedEventArgs(string paneId) : EventArgs
{
    public string PaneId { get; } = paneId;
}

public sealed class TerminalOutputEventArgs(string paneId, string data, bool reset, PaneSize? size = null) : EventArgs
{
    public string PaneId { get; } = paneId;
    public string Data { get; } = data;
    public bool Reset { get; } = reset;
    public PaneSize? Size { get; } = size;
}
