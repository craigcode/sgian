using Microsoft.UI.Xaml;
using Sgian.Protocol;

namespace Sgian.Windows.ViewModels;

public sealed class PaneViewModel : ObservableObject
{
    private string _title;
    private string _state = "live";
    private string? _attention;
    private string? _mode;
    private bool _unattended;
    private string? _leaseHolder;
    private bool _leaseIsMine;
    private string? _leaseSummary;
    private AgentPaneSpec? _agentSpec;
    private string? _projectName;
    private OutputTricks? _outputWarning;
    private AgentUsage? _usage;
    private string? _agentName;
    private AgentStatusNote? _statusNote;

    public PaneViewModel(Pane pane)
    {
        Id = pane.Id;
        Kind = pane.Kind;
        CreatedAtMilliseconds = pane.CreatedAtMilliseconds;
        _title = pane.Title;
    }

    public string Id { get; }
    public string Kind { get; }
    public ulong CreatedAtMilliseconds { get; }
    public bool IsAgent => Kind == "agent";
    public ulong? AgentHistoryBefore { get; internal set; }
    public string Glyph => IsAgent ? "\uE8BD" : "\uE756";

    public string Title
    {
        get => _title;
        set
        {
            if (Set(ref _title, value))
            {
                Raise(nameof(AccessibleSummary));
            }
        }
    }

    private void RaiseSummary()
    {
        Raise(nameof(Subtitle));
        Raise(nameof(AccessibleSummary));
    }

    public string State
    {
        get => _state;
        set
        {
            if (Set(ref _state, value))
            {
                RaiseSummary();
            }
        }
    }

    public string? Attention
    {
        get => _attention;
        set
        {
            if (Set(ref _attention, value))
            {
                RaiseSummary();
            }
        }
    }

    /// <summary>The agent the daemon detected in the pane (claude, codex, a program's own name), or null.</summary>
    public string? AgentName
    {
        get => _agentName;
        set => Set(ref _agentName, value);
    }

    /// <summary>What the program in the pane says about itself (OSC 7501), or null.</summary>
    public AgentStatusNote? StatusNote
    {
        get => _statusNote;
        set
        {
            if (Set(ref _statusNote, value))
            {
                Raise(nameof(StatusLine));
                Raise(nameof(QuietStatusVisibility));
                Raise(nameof(LoudStatusVisibility));
                Raise(nameof(StatusProgress));
                Raise(nameof(StatusProgressText));
                Raise(nameof(ProgressVisibility));
                Raise(nameof(AccessibleSummary));
            }
        }
    }

    /// <summary>The program's own line ("Deploy: Apply 3 changes?"), shown as plain text under the pane's name.</summary>
    public string? StatusLine => StatusNote?.Line;

    // Two text blocks, one plain and one in the caution colour, so the
    // template needs no converter: blocked or failed stands out.
    public Visibility QuietStatusVisibility =>
        StatusLine is not null && StatusNote?.IsLoud != true ? Visibility.Visible : Visibility.Collapsed;
    public Visibility LoudStatusVisibility =>
        StatusLine is not null && StatusNote?.IsLoud == true ? Visibility.Visible : Visibility.Collapsed;

    /// <summary>How far along the program says it is (0 to 100); 0 when it sent no percentage.</summary>
    public double StatusProgress => StatusNote?.Progress ?? 0;
    public string? StatusProgressText => StatusNote?.ProgressText;
    public Visibility ProgressVisibility =>
        StatusNote?.Progress is not null ? Visibility.Visible : Visibility.Collapsed;

    /// <summary>The agent's observed permission mode, or null when unknown.</summary>
    public string? Mode
    {
        get => _mode;
        set
        {
            if (Set(ref _mode, value))
            {
                RaiseSummary();
            }
        }
    }

    /// <summary>True when the agent runs tools without approval; the pane must show it.</summary>
    public bool Unattended
    {
        get => _unattended;
        set
        {
            if (Set(ref _unattended, value))
            {
                RaiseSummary();
            }
        }
    }

    internal ulong? LeaseGeneration { get; set; }

    /// <summary>Who holds this pane's keyboard, or null when unheld.</summary>
    public string? LeaseHolder
    {
        get => _leaseHolder;
        set
        {
            if (Set(ref _leaseHolder, value))
            {
                RaiseSummary();
                Raise(nameof(LeaseLabel));
            }
        }
    }

    /// <summary>Who holds the keyboard and why, in words; null when unheld.</summary>
    public string? LeaseSummary
    {
        get => _leaseSummary;
        set
        {
            if (Set(ref _leaseSummary, value))
            {
                RaiseSummary();
            }
        }
    }

    public bool LeaseIsMine
    {
        get => _leaseIsMine;
        set
        {
            if (Set(ref _leaseIsMine, value))
            {
                RaiseSummary();
                Raise(nameof(LeaseLabel));
            }
        }
    }

    /// <summary>"⌨ you" / "⌨ holder", or empty when the pane is unheld.</summary>
    public string LeaseLabel =>
        LeaseHolder is null ? "" : $"\u2328 {(LeaseIsMine ? "you" : LeaseHolder)}";

    public AgentPaneSpec? AgentSpec
    {
        get => _agentSpec;
        set
        {
            if (Set(ref _agentSpec, value))
            {
                RaiseSummary();
            }
        }
    }

    /// <summary>The project this pane serves, or null (ENHANCEMENTS "projects").</summary>
    public string? ProjectName
    {
        get => _projectName;
        set
        {
            if (Set(ref _projectName, value))
            {
                RaiseSummary();
            }
        }
    }

    /// <summary>Output-guard totals when the pane's output hid something, else null.</summary>
    public OutputTricks? OutputWarning
    {
        get => _outputWarning;
        set
        {
            if (Set(ref _outputWarning, value))
            {
                RaiseSummary();
                Raise(nameof(OutputWarningLabel));
                Raise(nameof(OutputWarningSummary));
            }
        }
    }

    /// <summary>What the session under this pane last said through the status line, or null.</summary>
    public AgentUsage? Usage
    {
        get => _usage;
        set
        {
            if (Set(ref _usage, value))
            {
                RaiseSummary();
                Raise(nameof(UsageLabel));
            }
        }
    }

    /// <summary>"Opus · 40% context · 5h 23% ↻ 1h10m" or empty.</summary>
    public string UsageLabel => Usage is null ? "" : Usage.Summary();

    /// <summary>"⚠ 3 hidden" or empty; the per-kind counts are in <see cref="OutputWarningSummary"/>.</summary>
    public string OutputWarningLabel =>
        OutputWarning is null ? "" : $"\u26A0 {OutputWarning.Total} hidden";

    public string OutputWarningSummary =>
        OutputWarning is null
            ? ""
            : $"Output hid something: {OutputWarning.Summary}" + (OutputWarning.Sample is null ? "" : $" · first seen: {OutputWarning.Sample}");

    public string Subtitle
    {
        get
        {
            var mode = Mode is null ? "" : Unattended ? $" · \u26A0 {Mode} (unattended)" : $" · {Mode}";
            var warning = OutputWarning is null ? "" : $" · {OutputWarningLabel}";
            var usage = Usage is null ? "" : $" · {UsageLabel}";
            var lease = (LeaseHolder is null ? "" : $" · {LeaseLabel}") + mode + warning + usage;
            var project = ProjectName is null ? "" : $"{ProjectName} · ";
            if (State == "ended")
            {
                return project + "Ended" + lease;
            }
            if (!IsAgent)
            {
                return project + (Attention is null ? "Terminal" : $"Terminal · {Attention.Replace('_', ' ')}") + lease;
            }
            var identity = AgentSpec is null
                ? "Agent"
                : string.Join(" · ", new[] { AgentSpec.Backend, AgentSpec.Model }
                    .Where(value => !string.IsNullOrWhiteSpace(value)));
            return project + (Attention is null ? identity : $"{identity} · {Attention.Replace('_', ' ')}") + lease;
        }
    }

    public string AccessibleSummary
    {
        get
        {
            var parts = new List<string> { Title };
            if (!string.IsNullOrEmpty(ProjectName)) parts.Add($"project {ProjectName}");
            if (State == "ended")
            {
                parts.Add("Session ended");
            }
            else if (!IsAgent)
            {
                parts.Add(Attention is null ? "Terminal" : $"Terminal, {Attention.Replace('_', ' ')}");
            }
            else
            {
                var identity = AgentSpec is null
                    ? "Agent"
                    : string.Join(" · ", new[] { AgentSpec.Backend, AgentSpec.Model }
                        .Where(value => !string.IsNullOrWhiteSpace(value)));
                if (string.IsNullOrWhiteSpace(identity)) identity = "Agent";
                parts.Add(Attention is null ? identity : $"{identity}, {Attention.Replace('_', ' ')}");
            }
            if (StatusLine is not null)
            {
                parts.Add(StatusLine);
            }
            if (StatusProgressText is not null)
            {
                parts.Add(StatusProgressText);
            }
            if (Mode is not null)
            {
                parts.Add(Unattended ? $"{Mode} mode, tools run without approval" : $"permission mode {Mode}");
            }
            if (OutputWarning is not null)
            {
                parts.Add($"Output hid something: {OutputWarning.Summary}");
            }
            if (LeaseHolder is not null)
            {
                parts.Add(LeaseSummary ?? (LeaseIsMine ? "You hold the keyboard" : $"Keyboard held by {LeaseHolder}"));
            }
            if (Usage is not null)
            {
                var usageSummary = Usage.Summary();
                if (!string.IsNullOrEmpty(usageSummary)) parts.Add(usageSummary);
            }
            return string.Join(", ", parts);
        }
    }
}
