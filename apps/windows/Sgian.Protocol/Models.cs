using System.Globalization;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace Sgian.Protocol;

public sealed record NativeIpcEndpoint
{
    [JsonPropertyName("transport")]
    public string Transport { get; init; } = "";

    [JsonPropertyName("endpoint")]
    public string Endpoint { get; init; } = "";

    [JsonPropertyName("token_path")]
    public string TokenPath { get; init; } = "";

    [JsonPropertyName("workspace")]
    public string Workspace { get; init; } = "";

    [JsonPropertyName("workspace_key")]
    public string WorkspaceKey { get; init; } = "";

    [JsonPropertyName("protocol_version")]
    public int ProtocolVersion { get; init; }

    [JsonPropertyName("capabilities")]
    public IReadOnlyList<string> Capabilities { get; init; } = [];

    [JsonPropertyName("loopback_port")]
    public ushort? LoopbackPort { get; init; }

    [JsonPropertyName("tunnel_process")]
    public TunnelProcess? TunnelProcess { get; init; }
}

public sealed record SavedMachine
{
    [JsonPropertyName("name")]
    public string Name { get; init; } = "";

    [JsonPropertyName("transport")]
    public string Transport { get; init; } = "ssh";

    [JsonPropertyName("host")]
    public string? Host { get; init; }

    [JsonPropertyName("port")]
    public ushort? Port { get; init; }

    [JsonPropertyName("workspace")]
    public string Workspace { get; init; } = "";

    [JsonPropertyName("target")]
    public string? Target { get; init; }

    [JsonPropertyName("token_file")]
    public string? TokenFile { get; init; }

    // Shared with Rust MachineEntry::destination_id and macOS SavedMachine.
    [JsonIgnore]
    public string DestinationId
    {
        get
        {
            var fields = string.Join("\0", Name, Transport, Host ?? "",
                Port?.ToString(CultureInfo.InvariantCulture) ?? "", Workspace, Target ?? "");
            return Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(fields))).ToLowerInvariant();
        }
    }

    [JsonIgnore]
    public string CredentialAccount => $"machine:v2:{DestinationId}";

    [JsonIgnore]
    public string DisplaySubtitle
    {
        get
        {
            if (!string.IsNullOrEmpty(Host))
            {
                var endpoint = Port is { } port ? $"{Host}:{port}" : Host;
                return $"{endpoint} \u00B7 {Workspace}";
            }
            if (!string.IsNullOrEmpty(Target))
            {
                return $"{Target} \u00B7 {Workspace}";
            }
            return Workspace;
        }
    }
}

public sealed record Pane
{
    [JsonPropertyName("id")]
    public string Id { get; init; } = "";

    [JsonPropertyName("title")]
    public string Title { get; init; } = "";

    [JsonPropertyName("kind")]
    public string Kind { get; init; } = "shell";

    [JsonPropertyName("created_at_ms")]
    public ulong CreatedAtMilliseconds { get; init; }
}

public sealed record PaneSize
{
    [JsonPropertyName("cols")]
    public ushort Columns { get; init; } = 80;

    [JsonPropertyName("rows")]
    public ushort Rows { get; init; } = 24;
}

public sealed record AgentPaneInfo
{
    [JsonPropertyName("agent")]
    public string? Agent { get; init; }

    [JsonPropertyName("attention")]
    public string? Attention { get; init; }

    /// <summary>The agent's observed permission mode (auto, bypass, …); null when unknown.</summary>
    [JsonPropertyName("mode")]
    public string? Mode { get; init; }

    /// <summary>True when tools run without a person approving them (auto / bypass).</summary>
    /// <summary>Modes in which tools run without a person approving them; mirrors the daemon's list so a client can derive the flag from an older daemon's event.</summary>
    public static bool IsUnattendedMode(string? mode) =>
        mode is "auto" or "bypass" or "bypassPermissions" or "dontAsk"
            or "yolo" or "danger-full-access" or "workspace-write" or "full-auto" or "never";

    [JsonPropertyName("unattended")]
    public bool Unattended { get; init; }

    /// <summary>The program's own report (OSC 7501) as the daemon sent it; read it through <see cref="Status"/>.</summary>
    [JsonPropertyName("status")]
    public JsonElement? StatusJson { get; init; }

    /// <summary>What the program in the pane says about itself, or null when it reported nothing.</summary>
    [JsonIgnore]
    public AgentStatusNote? Status => AgentStatusNote.Parse(StatusJson);
}

/// <summary>
/// What the program in a pane says about itself (OSC 7501), as the daemon
/// sends it in <c>status</c>. The text is the program's own: show it as plain text.
/// </summary>
public sealed record AgentStatusNote(string State, string? Kind = null, string? Msg = null, string? Title = null, int? Progress = null)
{
    private static readonly HashSet<string> States = new(StringComparer.Ordinal) { "idle", "working", "done", "blocked", "error" };

    /// <summary>Read a <c>status</c> object; null when it is missing, malformed or names a state this client does not know.</summary>
    public static AgentStatusNote? Parse(JsonElement? element)
    {
        if (element is not { ValueKind: JsonValueKind.Object } value) return null;
        string? Text(string key) =>
            value.TryGetProperty(key, out var item) && item.ValueKind == JsonValueKind.String ? item.GetString() : null;
        var state = Text("state");
        if (state is null || !States.Contains(state)) return null;
        int? progress = null;
        if (state is "working" or "blocked"
            && value.TryGetProperty("progress", out var raw)
            && raw.ValueKind == JsonValueKind.Number
            && raw.TryGetInt32(out var number)
            && number is >= 0 and <= 100)
        {
            progress = number;
        }
        return new AgentStatusNote(state, Text("kind"), Text("msg"), Text("title"), progress);
    }

    /// <summary>"40%" when the program reported how far along it is.</summary>
    public string? ProgressText => Progress is int value ? $"{value}%" : null;

    /// <summary>One line for a sidebar row or a notification: "title: msg", or whichever the program sent; null when it sent neither.</summary>
    public string? Line
    {
        get
        {
            var parts = new[] { Title, Msg }
                .Select(part => part?.Trim())
                .Where(part => !string.IsNullOrEmpty(part))
                .ToArray();
            return parts.Length == 0 ? null : string.Join(": ", parts);
        }
    }

    public bool IsError => State == "error";

    /// <summary>The program is stuck on the person or has failed: the line should stand out.</summary>
    public bool IsLoud => State is "blocked" or "error";
}

public sealed record AgentPaneSpec
{
    [JsonPropertyName("backend")]
    public string Backend { get; init; } = "claude";

    [JsonPropertyName("model")]
    public string? Model { get; init; }
}

/// <summary>A named group of panes serving one goal (ENHANCEMENTS "projects"); a pane is in at most one.</summary>
public sealed record Project
{
    [JsonPropertyName("name")]
    public string Name { get; init; } = "";

    [JsonPropertyName("goal")]
    public string? Goal { get; init; }

    [JsonPropertyName("repo")]
    public string? Repo { get; init; }

    /// <summary>Member pane ids in project order.</summary>
    [JsonPropertyName("panes")]
    public IReadOnlyList<string> Panes { get; init; } = [];
}

/// <summary>
/// Output-guard counters (docs/design/keyboard-lease-and-ledger.md §7): the tricks a
/// pane's output used to hide something from a person. Counts only grow for a pane's life.
/// </summary>
public sealed record OutputTricks
{
    [JsonPropertyName("conceal")]
    public int Conceal { get; init; }

    [JsonPropertyName("clipboard")]
    public int Clipboard { get; init; }

    [JsonPropertyName("hyperlink_mismatch")]
    public int HyperlinkMismatch { get; init; }

    [JsonPropertyName("string_controls")]
    public int StringControls { get; init; }

    [JsonPropertyName("c1_controls")]
    public int C1Controls { get; init; }

    /// <summary>Bidi overrides, zero-width characters and the like in agent-pane text.</summary>
    [JsonPropertyName("invisible")]
    public int Invisible { get; init; }

    /// <summary>What the pane's first opaque string control looked like, from the <c>output_warning</c> event; not part of the counts object.</summary>
    [JsonIgnore]
    public string? Sample { get; init; }

    [JsonIgnore]
    public int Total =>
        Math.Max(0, Conceal) + Math.Max(0, Clipboard) + Math.Max(0, HyperlinkMismatch)
        + Math.Max(0, StringControls) + Math.Max(0, C1Controls) + Math.Max(0, Invisible);

    /// <summary>"2 concealed text, 1 clipboard writes": the non-zero counters in display order.</summary>
    [JsonIgnore]
    public string Summary => string.Join(", ", new[]
        {
            (Conceal, "concealed text"),
            (Clipboard, "clipboard writes"),
            (HyperlinkMismatch, "mismatched links"),
            (StringControls, "opaque control strings"),
            (C1Controls, "C1 controls"),
            (Invisible, "invisible characters"),
        }
        .Where(entry => entry.Item1 > 0)
        .Select(entry => $"{entry.Item1} {entry.Item2}"));
}

/// <summary>One rate-limit window from Claude Code's status line: percent used and when it resets (unix seconds).</summary>
public sealed record RateLimitWindow
{
    [JsonPropertyName("used_percentage")]
    public int UsedPercentage { get; init; }

    [JsonPropertyName("resets_at")]
    public ulong? ResetsAt { get; init; }
}

/// <summary>
/// What the Claude Code session under a pane last said about itself through <c>sgian ctl statusline</c>:
/// model, context fill and the account's rate-limit windows. Push from the CLI, never polled.
/// </summary>
public sealed record AgentUsage
{
    [JsonPropertyName("model")]
    public string? Model { get; init; }

    [JsonPropertyName("context_used_percentage")]
    public int? ContextUsedPercentage { get; init; }

    [JsonPropertyName("five_hour")]
    public RateLimitWindow? FiveHour { get; init; }

    [JsonPropertyName("seven_day")]
    public RateLimitWindow? SevenDay { get; init; }

    [JsonPropertyName("updated_at_ms")]
    public ulong UpdatedAtMilliseconds { get; init; }

    [JsonIgnore]
    public bool IsEmpty => Model is null && ContextUsedPercentage is null && FiveHour is null && SevenDay is null;

    /// <summary>Context fill or the tightest rate-limit window is at or past 80%.</summary>
    [JsonIgnore]
    public bool IsHot => (ContextUsedPercentage ?? 0) >= 80 || (FiveHour?.UsedPercentage ?? 0) >= 80 || (SevenDay?.UsedPercentage ?? 0) >= 80;

    /// <summary>" ↻ 1h10m" until a window resets, or "" when unknown or past.</summary>
    public static string FormatReset(ulong? resetsAt, ulong now)
    {
        if (resetsAt is not { } at || at <= now) return "";
        var secs = at - now;
        var h = secs / 3600;
        var m = (secs % 3600) / 60;
        if (h >= 48) return $" \u21BB {h / 24}d";
        if (h > 0) return $" \u21BB {h}h{m:D2}m";
        return $" \u21BB {m}m";
    }

    /// <summary>"Opus · 40% context · 5h 23% ↻ 1h10m · 7d 41%": the same line the daemon's <c>ctl agent</c> prints.</summary>
    public string Summary(ulong? now = null)
    {
        var at = now ?? (ulong)DateTimeOffset.UtcNow.ToUnixTimeSeconds();
        var parts = new List<string>();
        if (Model is not null) parts.Add(Model);
        if (ContextUsedPercentage is { } context) parts.Add($"{context}% context");
        if (FiveHour is not null) parts.Add($"5h {FiveHour.UsedPercentage}%" + FormatReset(FiveHour.ResetsAt, at));
        if (SevenDay is not null) parts.Add($"7d {SevenDay.UsedPercentage}%" + FormatReset(SevenDay.ResetsAt, at));
        return string.Join(" \u00B7 ", parts);
    }

    /// <summary>Fold one <c>agent_usage</c> payload into the per-pane map. Returns the pane id, or null when malformed.</summary>
    public static string? Apply(JsonElement payload, IDictionary<string, AgentUsage> usage)
    {
        if (payload.ValueKind != JsonValueKind.Object) return null;
        if (!payload.TryGetProperty("pane_id", out var idElement) || idElement.ValueKind != JsonValueKind.String) return null;
        if (!payload.TryGetProperty("usage", out var usageElement) || usageElement.ValueKind != JsonValueKind.Object) return null;
        AgentUsage? decoded;
        try { decoded = usageElement.Deserialize<AgentUsage>(); }
        catch (JsonException) { return null; }
        var paneId = idElement.GetString()!;
        if (paneId.Length == 0 || decoded is null) return null;
        if (decoded.IsEmpty) usage.Remove(paneId);
        else usage[paneId] = decoded;
        return paneId;
    }
}

public sealed record WorkspaceSnapshot
{
    [JsonPropertyName("panes")]
    public IReadOnlyList<Pane> Panes { get; init; } = [];

    [JsonPropertyName("active_pane_id")]
    public string? ActivePaneId { get; init; }

    [JsonPropertyName("cwd")]
    public string CurrentDirectory { get; init; } = "";

    [JsonPropertyName("layout")]
    public JsonElement? Layout { get; init; }

    [JsonPropertyName("scrollback")]
    public IReadOnlyDictionary<string, string> Scrollback { get; init; }
        = new Dictionary<string, string>();

    [JsonPropertyName("sizes")]
    public IReadOnlyDictionary<string, PaneSize> Sizes { get; init; }
        = new Dictionary<string, PaneSize>();

    [JsonPropertyName("pane_states")]
    public IReadOnlyDictionary<string, string> PaneStates { get; init; }
        = new Dictionary<string, string>();

    [JsonPropertyName("agent_states")]
    public IReadOnlyDictionary<string, AgentPaneInfo> AgentStates { get; init; }
        = new Dictionary<string, AgentPaneInfo>();

    [JsonPropertyName("agent_events")]
    public IReadOnlyDictionary<string, IReadOnlyList<JsonElement>> AgentEvents { get; init; }
        = new Dictionary<string, IReadOnlyList<JsonElement>>();

    [JsonPropertyName("agent_history_before")]
    public IReadOnlyDictionary<string, ulong> AgentHistoryBefore { get; init; }
        = new Dictionary<string, ulong>();

    [JsonPropertyName("agent_specs")]
    public IReadOnlyDictionary<string, AgentPaneSpec> AgentSpecs { get; init; }
        = new Dictionary<string, AgentPaneSpec>();

    /// <summary>Held keyboard leases only; absent from pre-lease daemons.</summary>
    [JsonPropertyName("leases")]
    public IReadOnlyDictionary<string, LeaseInfo> Leases { get; init; }
        = new Dictionary<string, LeaseInfo>();

    /// <summary>Projects by name; absent from pre-project daemons.</summary>
    [JsonPropertyName("projects")]
    public IReadOnlyDictionary<string, Project> Projects { get; init; }
        = new Dictionary<string, Project>();

    /// <summary>Panes whose output hid something; absent from pre-guard daemons.</summary>
    [JsonPropertyName("output_warnings")]
    public IReadOnlyDictionary<string, OutputTricks> OutputWarnings { get; init; }
        = new Dictionary<string, OutputTricks>();

    /// <summary>Per-pane usage from Claude Code's status line; absent until a session reports.</summary>
    [JsonPropertyName("agent_usage")]
    public IReadOnlyDictionary<string, AgentUsage> AgentUsage { get; init; }
        = new Dictionary<string, AgentUsage>();

    /// <summary>The wire form of <see cref="AgentQueues"/>: pane id to a JSON list of waiting prompts.</summary>
    [JsonPropertyName("agent_queues")]
    public IReadOnlyDictionary<string, JsonElement> AgentQueueValues { get; init; }
        = new Dictionary<string, JsonElement>();

    /// <summary>Prompts waiting for a pane's running turn to end, oldest first; only panes with any.</summary>
    [JsonIgnore]
    public IReadOnlyDictionary<string, IReadOnlyList<QueuedPrompt>> AgentQueues
    {
        get
        {
            var queues = new Dictionary<string, IReadOnlyList<QueuedPrompt>>(StringComparer.Ordinal);
            foreach (var (paneId, value) in AgentQueueValues)
            {
                var queue = QueuedPrompt.List(value);
                if (queue.Count > 0) queues[paneId] = queue;
            }
            return queues;
        }
    }
}

/// <summary>
/// A prompt sent while an agent pane's turn was running, waiting to be sent as a turn of its own
/// (<c>agent_queues</c> in the snapshot, <c>agent_queue</c> events).
/// </summary>
/// <param name="Id">Names the prompt for <c>remove_queued_agent_message</c>.</param>
/// <param name="MessageId">The id this client sent the prompt with, when it was this client's.</param>
public sealed record QueuedPrompt(string Id, string Text, string? MessageId = null)
{
    /// <summary>A queue from the wire, oldest first. Entries without an id or text are dropped.</summary>
    public static IReadOnlyList<QueuedPrompt> List(JsonElement value)
    {
        var queue = new List<QueuedPrompt>();
        if (value.ValueKind != JsonValueKind.Array) return queue;
        foreach (var entry in value.EnumerateArray())
        {
            if (entry.ValueKind != JsonValueKind.Object) continue;
            if (!entry.TryGetProperty("id", out var id) || id.ValueKind != JsonValueKind.String) continue;
            if (!entry.TryGetProperty("text", out var text) || text.ValueKind != JsonValueKind.String) continue;
            var idText = id.GetString()!;
            if (idText.Length == 0) continue;
            var messageId = entry.TryGetProperty("message_id", out var message) && message.ValueKind == JsonValueKind.String
                ? message.GetString()
                : null;
            queue.Add(new QueuedPrompt(idText, text.GetString()!, messageId));
        }
        return queue;
    }

    /// <summary>
    /// Fold one <c>agent_queue</c> payload into the per-pane map: the payload holds the pane's whole queue.
    /// Returns the pane id, or null when malformed.
    /// </summary>
    public static string? Apply(JsonElement payload, IDictionary<string, IReadOnlyList<QueuedPrompt>> queues)
    {
        if (payload.ValueKind != JsonValueKind.Object) return null;
        if (!payload.TryGetProperty("pane_id", out var idElement) || idElement.ValueKind != JsonValueKind.String) return null;
        if (!payload.TryGetProperty("queue", out var queueElement) || queueElement.ValueKind != JsonValueKind.Array) return null;
        var paneId = idElement.GetString()!;
        if (paneId.Length == 0) return null;
        var queue = List(queueElement);
        if (queue.Count == 0) queues.Remove(paneId);
        else queues[paneId] = queue;
        return paneId;
    }
}

public sealed record CommandOk
{
    [JsonPropertyName("ok")]
    public bool Ok { get; init; }
}

internal sealed record IpcResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; init; }

    [JsonPropertyName("result")]
    public JsonElement Result { get; init; }

    [JsonPropertyName("error")]
    public string? Error { get; init; }
}

public sealed record DaemonEvent(string Kind, JsonElement Payload)
{
    public string? String(string name) =>
        Payload.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.String
            ? value.GetString()
            : null;

    public int? Integer(string name) =>
        Payload.TryGetProperty(name, out var value) && value.TryGetInt32(out var result)
            ? result
            : null;

    public JsonElement? Value(string name) =>
        Payload.TryGetProperty(name, out var value) ? value : null;

    internal static DaemonEvent Parse(string json)
    {
        using var document = JsonDocument.Parse(json);
        var payload = document.RootElement.Clone();
        if (!payload.TryGetProperty("event", out var eventName) ||
            eventName.ValueKind != JsonValueKind.String)
        {
            throw new DaemonProtocolException("Daemon event is missing its event tag.");
        }

        return new DaemonEvent(eventName.GetString()!, payload);
    }
}
