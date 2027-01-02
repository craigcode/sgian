using System.Net;
using System.Net.Sockets;
using System.Security.AccessControl;
using System.Security.Principal;
using System.Text;
using System.Text.Json;
using Sgian.Protocol;

if (args is ["--integration", var backend, var workspace])
{
    Directory.CreateDirectory(workspace);
    await using var client = await DaemonClient.ConnectAsync(
        workspace,
        backend,
        onProgress: message => Console.WriteLine($"IPC {message}"));
    var snapshot = await client.RequestAsync<WorkspaceSnapshot>(new Dictionary<string, object?>
    {
        ["command"] = "bootstrap_workspace",
    }, onProgress: message => Console.WriteLine($"IPC {message}"));
    Equal(Path.GetFullPath(workspace), Path.GetFullPath(snapshot.CurrentDirectory));
    Console.WriteLine("PASS Live Windows named-pipe discovery, authentication, and bootstrap");
    return 0;
}

var tests = new (string Name, Action Body)[]
{
    ("Named-pipe endpoint parsing", PipeEndpointParsing),
    ("Agent stream reduction and replay dedupe", AgentStreamReduction),
    ("Earlier agent messages preserve live state and page exclusively", EarlierAgentHistory),
    ("Prompt persistence and correlated optimistic echoes", UserPromptReplay),
    ("Permission lifecycle", PermissionLifecycle),
    ("Workspace defaults", WorkspaceDefaults),
    ("Bounded IPC messages", BoundedMessages),
    ("Terminal bridge rejects foreign documents", TerminalBridgeOrigins),
    ("Native layout restoration and pane reconciliation", NativeLayouts),
    ("Keyboard lease model", KeyboardLease),
    ("Agent permission mode", AgentPermissionMode),
    ("Project board model", ProjectBoardModel),
    ("Agent usage from the status line", AgentUsageModel),
    ("Prompt queue from the snapshot and events", PromptQueueModel),
    ("A program's own status report", AgentStatusModel),
    ("Agent notification rules", AgentNotificationRules),
    ("Workspace startup resolution", WorkspaceStartupResolution),
    ("Output warning sample", OutputWarningSample),
    ("Project notes on the board", ProjectNotesModel),
    ("Saved machines and loopback TCP transport", SavedMachinesAndLoopbackTransport),
    ("Credential recovery and invalid overrides", CredentialRecovery),
};

var failures = new List<string>();
foreach (var test in tests)
{
    try
    {
        test.Body();
        Console.WriteLine($"PASS {test.Name}");
    }
    catch (Exception error)
    {
        failures.Add($"FAIL {test.Name}: {error.Message}");
    }
}

if (failures.Count > 0)
{
    failures.ForEach(Console.Error.WriteLine);
    return 1;
}

Console.WriteLine($"Sgian.Protocol: {tests.Length} checks passed");
return 0;

static void EarlierAgentHistory()
{
    var snapshot = JsonSerializer.Deserialize<WorkspaceSnapshot>("""
        {"agent_history_before":{"pane-1":40,"pane-2":0}}
        """)!;
    Equal(0, new WorkspaceSnapshot().AgentHistoryBefore.Count);
    var before = snapshot.AgentHistoryBefore["pane-1"];
    var request = AgentHistoryPage.Request("pane-1", before);
    Equal("agent_history", request["command"]);
    Equal("pane-1", request["pane_id"]);
    Equal(40UL, request["before_seq"]);
    Equal(false, AgentHistoryPage.Request("pane-2", snapshot.AgentHistoryBefore["pane-2"]).ContainsKey("before_seq"));

    var live = new AgentChatState();
    live.Apply(Json("""{"seq":40,"kind":"user_message","text":"current"}"""));
    live.Apply(Json("""{"seq":41,"kind":"permission_request","request_id":"live","tool_name":"active"}"""));
    var page = JsonSerializer.Deserialize<AgentHistoryPage>("""
        {"events":[{"seq":36,"kind":"text_delta","text":"earlier"},
                   {"seq":37,"kind":"text_delta","text":" response"},
                   {"seq":38,"kind":"permission_request","request_id":"stale","tool_name":"old"}],
         "has_more":true}
        """)!;
    var history = page.Read(before);
    Equal("earlier response", history.Messages.Single().Text);
    Equal(36UL, history.NextBefore);
    Equal(36UL, AgentHistoryPage.Request("pane-1", history.NextBefore!.Value)["before_seq"]);
    Equal("live", live.PendingPermission?.RequestId);
    Equal(41UL, live.LastSequence);
    Equal(true, live.Busy);
    Equal("current", live.Messages.Single().Text);
    live.Apply(Json("""{"seq":42,"kind":"turn_complete"}"""));
    Equal(false, live.Busy);
    Equal("earlier response", history.Messages.Single().Text);
    Equal(null, (page with { HasMore = false }).Read(0).NextBefore);
    Throws<DaemonProtocolException>(() => page.Read(38));
    Throws<DaemonProtocolException>(() => (page with { Events = [] }).Read(before));
    Throws<DaemonProtocolException>(() => (page with { Events = page.Events.Reverse().ToList() }).Read(before));
}

static void UserPromptReplay()
{
    var item = Json("""{"kind":"user_message","text":"hello","message_id":"send-1","seq":1}""");
    var chat = new AgentChatState();
    chat.AppendUserMessage("hello", "send-1");
    chat.Apply(item);
    chat.Replay(new[] { item });
    chat.RemoveLastUserMessage("hello", "send-1");
    Equal(1, chat.Messages.Count);
    Equal(false, chat.Messages[0].IsPending);
    var restored = new AgentChatState();
    restored.Replay(new[] { item });
    Equal("hello", restored.Messages[0].Text);
    restored.Apply(Json("""{"kind":"user_message","text":"hello","message_id":"send-2","seq":2}"""));
    Equal(2, restored.Messages.Count);
    restored.AppendUserMessage("failed", "send-3");
    restored.RemoveLastUserMessage("failed", "send-3");
    Equal(2, restored.Messages.Count);
}

static void NativeLayouts()
{
    using var document = JsonDocument.Parse("""
        {"type":"split","id":"split-1","direction":"column","ratio":0.3,
         "first":{"type":"leaf","id":"one"},"second":{"type":"leaf","id":"two"}}
        """);
    var tree = PaneLayout.Parse(document.RootElement) ?? throw new Exception("Layout did not decode");
    Equal("one,two", string.Join(",", tree.PaneIds));
    Equal(0.7, tree.Resize("split-1", 0.7).Ratio);
    var repaired = PaneLayout.Reconcile(tree, ["two", "three"])!;
    Equal("two,three", string.Join(",", repaired.PaneIds));
    Equal("two", repaired.Remove("three")!.Id);
    Equal(true, PaneLayout.Reconcile(tree, []) is null);
    var inserted = tree.Insert("three", "one", "row");
    Equal("one,three,two", string.Join(",", inserted.PaneIds));
    Equal("row", inserted.First!.Direction);
    var duplicate = JsonSerializer.SerializeToElement(PaneLayout.Join(PaneLayout.Leaf("one"), PaneLayout.Leaf("one"), "row"));
    Equal(true, PaneLayout.Parse(duplicate) is null);
    Equal(0.5, PaneLayout.Clamp(double.NaN));
    Equal(0.82, tree.Resize("split-1", 100).Ratio);
}

static void PipeEndpointParsing()
{
    Equal("sgian2-S-1-5-21-abcd", EndpointDiscovery.PipeName(@"\\.\pipe\sgian2-S-1-5-21-abcd"));
    Throws<DaemonProtocolException>(() => EndpointDiscovery.PipeName("daemon.sock"));
    Throws<DaemonProtocolException>(() => EndpointDiscovery.PipeName(@"\\.\pipe\"));
}

static void BoundedMessages()
{
    using var lines = new BoundedLineReader(new StringReader("one\ntwo\r\n\n"), 4);
    Equal("one", lines.ReadLineAsync().GetAwaiter().GetResult());
    Equal("two", lines.ReadLineAsync().GetAwaiter().GetResult());
    Equal("", lines.ReadLineAsync().GetAwaiter().GetResult());
    Equal<string?>(null, lines.ReadLineAsync().GetAwaiter().GetResult());
    using var oversized = new BoundedLineReader(new StringReader(new string('x', 8192)), 32);
    Throws<DaemonProtocolException>(() => oversized.ReadLineAsync().GetAwaiter().GetResult());
    using var truncated = new BoundedLineReader(new StringReader("no-newline"));
    Throws<DaemonProtocolException>(() => truncated.ReadLineAsync().GetAwaiter().GetResult());
    using var cancelled = new CancellationTokenSource();
    cancelled.Cancel();
    using var pending = new BoundedLineReader(new StringReader("message\n"));
    Throws<OperationCanceledException>(() => pending.ReadLineAsync(cancelled.Token).GetAwaiter().GetResult());
}

static void TerminalBridgeOrigins()
{
    Equal(true, Sgian.Windows.Terminal.TerminalBridgePolicy.IsTrustedDocument("https://sgian.local/index.html"));
    foreach (var url in new string?[] { null, "", "https://evil.example/", "https://sgian.local.evil/index.html",
        "https://sgian.local@evil.example/index.html", "http://sgian.local/index.html", "file:///index.html",
        "https://sgian.local/other.html", "https://sgian.local:444/index.html", "https://sgian.local/index.html?x=1" })
        Equal(false, Sgian.Windows.Terminal.TerminalBridgePolicy.IsTrustedDocument(url));
}

static void AgentStreamReduction()
{
    var state = new AgentChatState();
    state.AppendUserMessage("hello");
    state.Replay(new[]
    {
        Json("""{"kind":"message_start","seq":1}"""),
        Json("""{"kind":"text_delta","seq":2,"text":"Hello"}"""),
        Json("""{"kind":"text_delta","seq":3,"text":" Windows"}"""),
        Json("""{"kind":"message_complete","seq":4}"""),
        Json("""{"kind":"turn_complete","seq":5,"subtype":"success","cost_usd":0.01}"""),
    });
    Equal(2, state.Messages.Count);
    Equal("Hello Windows", state.Messages[1].Text);
    Equal(false, state.Messages[1].IsOpen);
    Equal(false, state.Busy);
    Equal((ulong)5, state.LastSequence);

    state.Apply(Json("""{"kind":"text_delta","seq":3,"text":" duplicate"}"""));
    Equal("Hello Windows", state.Messages[1].Text);

    // An interrupted turn leaves a note where it stopped; a finished one does not.
    state.Apply(Json("""{"kind":"turn_complete","seq":6,"subtype":"interrupted"}"""));
    Equal(3, state.Messages.Count);
    Equal(ChatMessageKind.Note, state.Messages[2].Kind);
    Equal("Interrupted", state.Messages[2].Text);
}

static void PermissionLifecycle()
{
    var state = new AgentChatState();
    state.Apply(Json("""{"kind":"permission_request","seq":1,"request_id":"r1","tool_name":"Bash","input":{"command":"pwd"}}"""));
    Equal("r1", state.PendingPermission?.RequestId);
    Equal("Bash", state.PendingPermission?.ToolName);
    state.Apply(Json("""{"kind":"permission_resolved","seq":2,"request_id":"r1","reason":"user"}"""));
    Equal<PendingPermission?>(null, state.PendingPermission);
}

static void AgentPermissionMode()
{
    var flagged = JsonSerializer.Deserialize<AgentPaneInfo>("""{"agent":"claude","attention":"idle","mode":"auto","unattended":true}""")!;
    Equal("auto", flagged.Mode);
    Equal(true, flagged.Unattended);
    var legacy = JsonSerializer.Deserialize<AgentPaneInfo>("""{"agent":"claude","attention":"working"}""")!;
    Equal(null, legacy.Mode);
    Equal(false, legacy.Unattended);
    Equal(true, AgentPaneInfo.IsUnattendedMode("auto"));
    Equal(true, AgentPaneInfo.IsUnattendedMode("bypassPermissions"));
    Equal(true, AgentPaneInfo.IsUnattendedMode("dontAsk"));
    Equal(true, AgentPaneInfo.IsUnattendedMode("yolo"));
    Equal(true, AgentPaneInfo.IsUnattendedMode("workspace-write"));
    Equal(true, AgentPaneInfo.IsUnattendedMode("danger-full-access"));
    Equal(false, AgentPaneInfo.IsUnattendedMode("plan"));
    Equal(false, AgentPaneInfo.IsUnattendedMode("read-only"));
    Equal(false, AgentPaneInfo.IsUnattendedMode(null));
}

static void WorkspaceStartupResolution()
{
    var alive = new HashSet<string>(StringComparer.OrdinalIgnoreCase) { @"C:\w\alive", @"C:\w\older" };
    Func<string, bool> exists = alive.Contains;
    Equal(@"C:\w\gone", WorkspaceStartup.Resolve(@"C:\w\gone", @"C:\w\alive", null, @"C:\x", @"C:\", @"C:\Users\me", exists));
    Equal(@"C:\w\alive", WorkspaceStartup.Resolve(null, @"C:\w\alive", new[] { @"C:\w\older" }, @"C:\x", @"C:\", @"C:\Users\me", exists));
    Equal(@"C:\w\older", WorkspaceStartup.Resolve(null, @"C:\w\gone", new[] { @"C:\w\gone", @"C:\w\older", @"C:\w\alive" }, @"C:\x", @"C:\", @"C:\Users\me", exists));
    Equal(@"C:\x", WorkspaceStartup.Resolve(null, @"C:\w\gone", new[] { @"C:\w\gone" }, @"C:\x", @"C:\", @"C:\Users\me", exists));
    Equal(@"C:\Users\me", WorkspaceStartup.Resolve(null, null, null, @"C:\", @"C:\", @"C:\Users\me", exists));
    Equal(@"C:\x", WorkspaceStartup.Resolve("", null, null, @"C:\x", @"C:\", @"C:\Users\me", exists));
    // A Start-menu or packaged launch starts in the system or install directory: not a project.
    var nowhere = new[] { @"C:\Windows\System32", @"C:\Windows", @"C:\Program Files\WindowsApps\Sgian\", null };
    Equal(@"C:\Users\me", WorkspaceStartup.Resolve(null, null, null, @"C:\Windows\System32", @"C:\", @"C:\Users\me", exists, nowhere));
    Equal(@"C:\Users\me", WorkspaceStartup.Resolve(null, null, null, @"C:\WINDOWS\system32\wbem", @"C:\", @"C:\Users\me", exists, nowhere));
    Equal(@"C:\Users\me", WorkspaceStartup.Resolve(null, null, null, @"C:\Program Files\WindowsApps\Sgian", @"C:\", @"C:\Users\me", exists, nowhere));
    Equal(@"C:\WindowsApps", WorkspaceStartup.Resolve(null, null, null, @"C:\WindowsApps", @"C:\", @"C:\Users\me", exists, nowhere));
    Equal(@"C:\w\alive", WorkspaceStartup.Resolve(null, @"C:\w\alive", null, @"C:\Windows\System32", @"C:\", @"C:\Users\me", exists, nowhere));

    Equal(true, WorkspaceStartup.IsAgentProfile("agent", "droid", null));
    Equal(true, WorkspaceStartup.IsAgentProfile("agent", "codex", "gpt-5.4"));
    Equal(true, WorkspaceStartup.IsAgentProfile(null, "gemini", null));
    Equal(true, WorkspaceStartup.IsAgentProfile(null, null, "m1"));
    Equal(true, WorkspaceStartup.IsAgentProfile(null, "claude", null));
    Equal(false, WorkspaceStartup.IsAgentProfile("shell", "claude", "m1"));
    Equal(false, WorkspaceStartup.IsAgentProfile(null, null, null));

    // Panes placed by others share the width evenly instead of halving what came before.
    var four = PaneLayout.Reconcile(null, new[] { "a", "b", "c", "d" })!;
    static Dictionary<string, double> Widths(PaneLayout node, double share) => node.IsLeaf
        ? new() { [node.Id] = share }
        : Widths(node.First!, share * node.Ratio).Concat(Widths(node.Second!, share * (1 - node.Ratio))).ToDictionary(pair => pair.Key, pair => pair.Value);
    foreach (var share in Widths(four, 1).Values) Equal(true, Math.Abs(share - 0.25) < 0.001);
    Equal(0.5, PaneLayout.Join(PaneLayout.Leaf("x"), PaneLayout.Leaf("y"), "column").Ratio);
}

static void OutputWarningSample()
{
    var warnings = new Dictionary<string, OutputTricks>();
    Equal("p1", ProjectBoard.ApplyWarning(Json("""{"pane_id":"p1","added":{"string_controls":1},"total":{"string_controls":1},"sample":"APC \"Ga=T,f=100;iVBOR\""}"""), warnings));
    Equal("APC \"Ga=T,f=100;iVBOR\"", warnings["p1"].Sample);
    Equal("p1", ProjectBoard.ApplyWarning(Json("""{"pane_id":"p1","total":{"string_controls":2}}"""), warnings));
    Equal(2, warnings["p1"].Total);
    Equal("APC \"Ga=T,f=100;iVBOR\"", warnings["p1"].Sample);
    Equal("p1", ProjectBoard.ApplyWarning(Json("""{"pane_id":"p1","total":{"conceal":1},"sample":null}"""), warnings));
    Equal("APC \"Ga=T,f=100;iVBOR\"", warnings["p1"].Sample);
    Equal("p2", ProjectBoard.ApplyWarning(Json("""{"pane_id":"p2","total":{"conceal":1}}"""), warnings));
    Equal(null, warnings["p2"].Sample);
    var agent = JsonSerializer.Deserialize<OutputTricks>("""{"invisible":3,"conceal":1}""")!;
    Equal(4, agent.Total);
    Equal("1 concealed text, 3 invisible characters", agent.Summary);
}

static void KeyboardLease()
{
    var snapshot = JsonSerializer.Deserialize<WorkspaceSnapshot>("""
        {"panes":[],"cwd":"C:\\w","leases":{"pane-1":{"holder":"bob","since_ms":42}}}
        """) ?? throw new Exception("snapshot did not deserialize");
    Equal("bob", snapshot.Leases["pane-1"].Holder);
    Equal<ulong?>(42, snapshot.Leases["pane-1"].SinceMilliseconds);
    Equal(0, JsonSerializer.Deserialize<WorkspaceSnapshot>("""{"panes":[],"cwd":"C:\\w"}""")!.Leases.Count);
    var leases = new Dictionary<string, LeaseInfo>(StringComparer.Ordinal);
    Equal("pane-1", LeaseState.Apply(Json("""{"pane_id":"pane-1","transition":"taken","holder":"amy","since_ms":7,"generation":11}"""), leases));
    Equal<ulong?>(11, leases["pane-1"].Generation);
    foreach (var action in new[] { "send_agent_message", "agent_approval", "interrupt_agent", "remove_queued_agent_message" })
    {
        var request = LeaseState.AgentRequest(action, "pane-1", "operator", leases["pane-1"].Generation);
        Equal("operator", request["holder"] as string);
        Equal<ulong?>(11, request["generation"] as ulong?);
        Equal(false, LeaseState.AgentRequest(action, "pane-1", "operator", null).ContainsKey("generation"));
    }
    Equal("amy", leases["pane-1"].Holder);
    Equal("Keyboard held by amy", leases["pane-1"].Summary(mine: false));
    Equal("You hold the keyboard", leases["pane-1"].Summary(mine: true));
    Equal("pane-2", LeaseState.Apply(Json("""{"pane_id":"pane-2","transition":"taken","holder":"mcp:claude-code","since_ms":8,"why":" run the test suite "}"""), leases));
    Equal(" run the test suite ", leases["pane-2"].Why);
    Equal("Keyboard held by the agent claude-code (over MCP): run the test suite", leases["pane-2"].Summary(mine: false));
    Equal("", new LeaseInfo().Summary(mine: false));
    Equal("Keyboard held by bob: deploying", JsonSerializer.Deserialize<LeaseInfo>("""{"holder":"bob","since_ms":1,"why":"deploying"}""")!.Summary(mine: false));
    leases.Remove("pane-2");
    Equal("pane-1", LeaseState.Apply(Json("""{"pane_id":"pane-1","transition":"released","holder":null,"note":"done"}"""), leases));
    Equal(0, leases.Count);
    Equal(true, LeaseState.Apply(Json("""{"event":"lease_state"}"""), leases) is null);
    Equal(true, LeaseState.IsValidHolder("craig@pc"));
    Equal(false, LeaseState.IsValidHolder("two words"));
    Equal(false, LeaseState.IsValidHolder(new string('x', 65)));
    Equal(true, LeaseState.IsValidHolder(LeaseState.DefaultHolder()));
    Equal("Read-only: keyboard held by bob. Ctrl+Shift+T to take it.", LeaseState.NoticeText("pane keyboard is held by bob (pane-2)"));
    Equal(true, LeaseState.NoticeText("pane keyboard is unheld and lease_policy is required; take it first (pane-2)").Contains("take the keyboard"));
    Equal(true, LeaseState.NeedsForce("pane keyboard is held by bob; use --force --why REASON to revoke it"));
    Equal(true, LeaseState.IsRefusal("pane keyboard is held by bob (pane-2)"));
    Equal(true, LeaseState.IsRefusal("read-only credential: 'write' scope required for send_input"));
    Equal("Read-only: this credential cannot type (no write scope).", LeaseState.NoticeText("read-only credential: 'write' scope required for send_input"));
    Equal(false, LeaseState.IsRefusal("terminal session ended: pane-2"));
}

static void ProjectNotesModel()
{
    var listing = Json("""
    {"format":"sgian.notes.v1","project":"feature","total":2,"notes":[
      {"file":"2026-10-09-flaky-auth-test.md","title":"Flaky auth test","evidence":"daemon","holder":"craig@mac","pane":"pane-1","written_at_ms":1791633600000,"hash":"aa","body":"never shown","tricks":{"invisible":1}},
      {"file":"2020-01-01-raw.md","title":"2020-01-01-raw","evidence":"file","hash":"bb","body":"x"},
      {"title":"dropped"},
      "junk"]}
    """);
    var notes = ProjectNotes.Parse(listing) ?? throw new Exception("notes did not parse");
    Equal(2, notes.Count);
    Equal("craig@mac", notes[0].Holder);
    Equal(true, notes[0].Guarded);
    Equal("Flaky auth test — craig@mac · 2026-10-10 ⚠", notes[0].Line);
    Equal("file", notes[1].Evidence);
    Equal(null, notes[1].Holder);
    Equal("2020-01-01-raw — file · –", notes[1].Line);
    Equal("2 notes · 1 hid text|Flaky auth test — craig@mac · 2026-10-10 ⚠|2020-01-01-raw — file · –",
        string.Join("|", ProjectNotes.Lines(notes)));
    Equal(0, ProjectNotes.Lines([]).Count);
    Equal(2, ProjectNotes.Lines(notes, limit: 1).Count);
    Equal(true, ProjectNotes.Parse(Json("""{"project":"feature"}""")) is null);
    Equal("feature", ProjectNotes.ChangedProject(Json("""{"event":"project_notes_changed","project":"feature","file":"a.md","hash":"aa"}""")));
    Equal(null, ProjectNotes.ChangedProject(Json("""{"event":"project_notes_changed"}""")));
}

static void ProjectBoardModel()
{
    var snapshot = JsonSerializer.Deserialize<WorkspaceSnapshot>("""
        {"panes":[],"cwd":"C:\\w","projects":{"feat":{"name":"feat","goal":"ship","panes":["p1","p2"],"created_at_ms":1}},"output_warnings":{"p1":{"conceal":2,"c1_controls":1}}}
        """) ?? throw new Exception("snapshot did not deserialize");
    Equal("ship", snapshot.Projects["feat"].Goal);
    Equal(2, snapshot.Projects["feat"].Panes.Count);
    Equal(3, snapshot.OutputWarnings["p1"].Total);
    Equal("2 concealed text, 1 C1 controls", snapshot.OutputWarnings["p1"].Summary);
    Equal(0, JsonSerializer.Deserialize<WorkspaceSnapshot>("""{"panes":[],"cwd":"C:\\w"}""")!.Projects.Count);

    var projects = ProjectBoard.ParseProjects(Json("""{"projects":{"zeta":{"panes":["p3","gone","p3"]},"alpha":{"name":"alpha","goal":"first","panes":["p2"]},"empty":{},"bad":"no"}}"""))
        ?? throw new Exception("projects did not parse");
    Equal(3, projects.Count);
    Equal(2, projects["zeta"].Panes.Count);
    Equal("zeta", projects["zeta"].Name);
    Equal(true, ProjectBoard.ParseProjects(Json("""{"event":"projects_changed"}""")) is null);
    var groups = ProjectBoard.Group(["p1", "p2", "p3"], projects);
    Equal("alpha,empty,zeta,", string.Join(",", groups.Select(group => group.Name ?? "")));
    Equal("p2", groups[0].PaneIds[0]);
    Equal("first", groups[0].Goal);
    Equal("p3", groups[2].PaneIds[0]);
    Equal(1, groups[2].PaneIds.Count);
    Equal("p1", groups[3].PaneIds[0]);
    Equal("No project", groups[3].Title);
    Equal(1, ProjectBoard.Group(["p1"], new Dictionary<string, Project> { ["a"] = new Project { Name = "a", Panes = ["p1"] } }).Count);
    Equal(1, ProjectBoard.Group(["p1"], new Dictionary<string, Project>()).Count);
    Equal("alpha", ProjectBoard.ProjectFor("p2", projects));
    Equal(true, ProjectBoard.ProjectFor("p1", projects) is null);

    var rollup = ProjectBoard.Rollup(
    [
        new PaneFacts("p1", "live", "needs_input", false, "bob", false),
        new PaneFacts("p2", "live", "working", true, "alice", true),
        new PaneFacts("p3", "ended", null, false, "bob", false),
    ]);
    Equal("3 panes \u00B7 2 live \u00B7 1 needs input \u00B7 1 working \u00B7 \u26A0 1 unattended \u00B7 1 with output warnings \u00B7 \u2328 alice, bob", rollup.Text);
    Equal("1 pane", ProjectBoard.Rollup([new PaneFacts("p9", "live", null, false, null, false)]).Text);

    var warnings = new Dictionary<string, OutputTricks>(StringComparer.Ordinal);
    Equal("p1", ProjectBoard.ApplyWarning(Json("""{"pane_id":"p1","added":{"clipboard":1},"total":{"conceal":2,"clipboard":1}}"""), warnings));
    Equal(3, warnings["p1"].Total);
    Equal(true, ProjectBoard.ApplyWarning(Json("""{"pane_id":"p1"}"""), warnings) is null);
    Equal(3, warnings["p1"].Total);
    Equal("p1", ProjectBoard.ApplyWarning(Json("""{"pane_id":"p1","total":{}}"""), warnings));
    Equal(0, warnings.Count);
}

static void AgentUsageModel()
{
    var snapshot = JsonSerializer.Deserialize<WorkspaceSnapshot>("""
        {"panes":[],"cwd":"C:\\w","agent_usage":{"p1":{"model":"Opus","context_used_percentage":40,"five_hour":{"used_percentage":23,"resets_at":1000000},"seven_day":{"used_percentage":41},"updated_at_ms":5}}}
        """) ?? throw new Exception("snapshot did not deserialize");
    var usage = snapshot.AgentUsage["p1"];
    Equal("Opus", usage.Model);
    Equal(23, usage.FiveHour!.UsedPercentage);
    Equal("Opus \u00B7 40% context \u00B7 5h 23% \u21BB 1h10m \u00B7 7d 41%", usage.Summary(1000000 - 4200));
    Equal("Opus \u00B7 40% context \u00B7 5h 23% \u00B7 7d 41%", usage.Summary(3000000));
    Equal(false, usage.IsHot);
    Equal(" \u21BB 1h30m", AgentUsage.FormatReset(100 + 90 * 60, 100));
    Equal("", AgentUsage.FormatReset(null, 0));
    Equal(0, JsonSerializer.Deserialize<WorkspaceSnapshot>("""{"panes":[],"cwd":"C:\\w"}""")!.AgentUsage.Count);

    var table = new Dictionary<string, AgentUsage>(StringComparer.Ordinal);
    Equal("p1", AgentUsage.Apply(Json("""{"pane_id":"p1","usage":{"model":"Opus","context_used_percentage":85,"updated_at_ms":9}}"""), table));
    Equal(85, table["p1"].ContextUsedPercentage);
    Equal(true, table["p1"].IsHot);
    Equal(true, AgentUsage.Apply(Json("""{"pane_id":"p1"}"""), table) is null);
    Equal("p1", AgentUsage.Apply(Json("""{"pane_id":"p1","usage":{"updated_at_ms":1}}"""), table));
    Equal(0, table.Count);
}

static void PromptQueueModel()
{
    var snapshot = JsonSerializer.Deserialize<WorkspaceSnapshot>("""
        {"panes":[],"cwd":"C:\\w","agent_queues":{"p1":[{"id":"q1","text":"first"},{"id":"q2","text":"second","message_id":"m-2"},{"text":"no id"},7],"p2":[]}}
        """) ?? throw new Exception("snapshot did not deserialize");
    var queues = snapshot.AgentQueues;
    Equal(1, queues.Count);
    Equal(2, queues["p1"].Count);
    Equal(new QueuedPrompt("q1", "first"), queues["p1"][0]);
    Equal(new QueuedPrompt("q2", "second", "m-2"), queues["p1"][1]);
    Equal(0, JsonSerializer.Deserialize<WorkspaceSnapshot>("""{"panes":[],"cwd":"C:\\w"}""")!.AgentQueues.Count);

    // Each event carries the pane's whole queue; an empty one clears it.
    var table = new Dictionary<string, IReadOnlyList<QueuedPrompt>>(queues, StringComparer.Ordinal);
    Equal("p1", QueuedPrompt.Apply(Json("""{"pane_id":"p1","queue":[{"id":"q2","text":"second"}]}"""), table));
    Equal(1, table["p1"].Count);
    Equal("q2", table["p1"][0].Id);
    Equal(true, QueuedPrompt.Apply(Json("""{"pane_id":"p1"}"""), table) is null);
    Equal(1, table["p1"].Count);
    Equal("p1", QueuedPrompt.Apply(Json("""{"pane_id":"p1","queue":[]}"""), table));
    Equal(0, table.Count);

    // A prompt shown at once, which the daemon queued, leaves the conversation until it is sent.
    var chat = new AgentChatState();
    chat.AppendUserMessage("shown early", "m-2");
    chat.AppendUserMessage("sent for real", "m-3");
    chat.DropQueuedBubbles(queues["p1"]);
    Equal(1, chat.Messages.Count);
    Equal("sent for real", chat.Messages[0].Text);
    chat.Apply(Json("""{"kind":"user_message","text":"shown early","message_id":"m-2","seq":1}"""));
    Equal(2, chat.Messages.Count);
    Equal("shown early", chat.Messages[1].Text);
}

static void AgentStatusModel()
{
    var snapshot = JsonSerializer.Deserialize<WorkspaceSnapshot>("""
        {"panes":[],"cwd":"C:\\w","agent_states":{
          "p1":{"agent":"deploy","attention":"needs_input","status":{"state":"blocked","kind":"permission","msg":"Apply 3 changes?","title":"Deploy"}},
          "p2":{"agent":"claude","attention":"working"},
          "p3":{"agent":"x","attention":"idle","status":{"state":"exploded","msg":"no"}},
          "p4":{"agent":"x","attention":"idle","status":{"state":"done","msg":42}}}}
        """) ?? throw new Exception("snapshot did not deserialize");
    var note = snapshot.AgentStates["p1"].Status ?? throw new Exception("p1 has no status");
    Equal(new AgentStatusNote("blocked", "permission", "Apply 3 changes?", "Deploy"), note);
    Equal("Deploy: Apply 3 changes?", note.Line);
    Equal(true, note.IsLoud);
    Equal(false, note.IsError);
    // No report, an unknown state and a non-string field are all ignored or dropped.
    Equal(true, snapshot.AgentStates["p2"].Status is null);
    Equal(true, snapshot.AgentStates["p3"].Status is null);
    Equal(new AgentStatusNote("done"), snapshot.AgentStates["p4"].Status);
    Equal(true, snapshot.AgentStates["p4"].Status!.Line is null);
    // Whichever of title and msg the program sent; blanks count as unsent.
    Equal("Step 2", new AgentStatusNote("working", Msg: "Step 2", Title: "  ").Line);
    Equal("Build", new AgentStatusNote("working", Title: "Build").Line);
    // The live event carries the same object.
    Equal(new AgentStatusNote("error", Msg: "Migration 12 failed"),
        AgentStatusNote.Parse(Json("""{"state":"error","msg":"Migration 12 failed"}""")));
    Equal(true, AgentStatusNote.Parse(Json("null")) is null);
    Equal(true, AgentStatusNote.Parse(null) is null);
    // Progress: a whole percent from 0 to 100, only while working or blocked.
    Equal(40, AgentStatusNote.Parse(Json("""{"state":"working","progress":40}"""))!.Progress);
    Equal("40%", AgentStatusNote.Parse(Json("""{"state":"working","progress":40}"""))!.ProgressText);
    Equal(0, AgentStatusNote.Parse(Json("""{"state":"blocked","progress":0}"""))!.Progress);
    foreach (var bad in new[] { "101", "-1", "4.5", "\"40\"", "null" })
    {
        Equal(true, AgentStatusNote.Parse(Json($$"""{"state":"working","progress":{{bad}}}"""))!.Progress is null);
    }
    Equal(true, AgentStatusNote.Parse(Json("""{"state":"done","progress":50}"""))!.Progress is null);
    Equal(true, AgentStatusNote.Parse(Json("""{"state":"working","msg":"x"}"""))!.ProgressText is null);
}

static void AgentNotificationRules()
{
    var calm = new AgentNotificationContext();
    var blocked = new AgentStatusNote("blocked", "permission", "Apply 3 changes?", "Deploy");
    var asks = AgentNotificationPolicy.Message("working", "needs_input", "term-1", "deploy", null, blocked, calm)
        ?? throw new Exception("blocked did not notify");
    Equal(AgentNotificationKind.NeedsInput, asks.Kind);
    Equal("term-1 (deploy) asks permission", asks.Title);
    Equal("Deploy: Apply 3 changes?", asks.Body);
    Equal("term-1 (deploy) has a question",
        AgentNotificationPolicy.Message(null, "needs_input", "term-1", "deploy", null, blocked with { Kind = "question" }, calm)!.Title);
    Equal("term-1 (deploy) needs you to sign in",
        AgentNotificationPolicy.Message(null, "needs_input", "term-1", "deploy", null, blocked with { Kind = "auth" }, calm)!.Title);
    // Without a program's report, a chat pane names the tool.
    var tool = AgentNotificationPolicy.Message("working", "needs_input", "agent-1", "claude", "Bash", null, calm)!;
    Equal("agent-1 (claude) needs you", tool.Title);
    Equal("Wants to use Bash. Approve or deny it in the pane.", tool.Body);
    Equal("Waiting for your input.", AgentNotificationPolicy.Message("idle", "needs_input", "term-1", null, null, null, calm)!.Body);
    Equal("term-1 needs you", AgentNotificationPolicy.Message("idle", "needs_input", "term-1", null, null, null, calm)!.Title);

    var finished = AgentNotificationPolicy.Message("working", "idle", "term-1", "claude", null, null, calm)!;
    Equal(AgentNotificationKind.Finished, finished.Kind);
    Equal("term-1 (claude) finished", finished.Title);
    Equal("The agent's turn is done.", finished.Body);
    var failed = AgentNotificationPolicy.Message("working", "idle", "term-1", "deploy", null, new AgentStatusNote("error", Msg: "Migration 12 failed"), calm)!;
    Equal("term-1 (deploy) failed", failed.Title);
    Equal("Migration 12 failed", failed.Body);
    Equal("Shipped", AgentNotificationPolicy.Message("working", "idle", "term-1", "deploy", null, new AgentStatusNote("done", Msg: "Shipped"), calm)!.Body);

    // Not news: no change, idle from anything but working, the person looking,
    // the pane gone, or the setting off.
    Equal(true, AgentNotificationPolicy.Message("working", "working", "t", null, null, null, calm) is null);
    Equal(true, AgentNotificationPolicy.Message(null, "idle", "t", null, null, null, calm) is null);
    Equal(true, AgentNotificationPolicy.Message("needs_input", "working", "t", null, null, null, calm) is null);
    Equal(true, AgentNotificationPolicy.Message("working", "needs_input", "t", null, null, blocked, calm with { Looking = true }) is null);
    Equal(true, AgentNotificationPolicy.Message("working", "idle", "t", null, null, null, calm with { Exited = true }) is null);
    Equal(true, AgentNotificationPolicy.Message("working", "needs_input", "t", null, null, blocked, calm with { NotifyNeedsInput = false }) is null);
    Equal(true, AgentNotificationPolicy.Message("working", "idle", "t", null, null, null, calm with { NotifyFinished = false }) is null);

    // One group per workspace and kind, short enough for Windows' 64-character limit.
    var group = AgentNotificationPolicy.Group(@"C:\work\app", AgentNotificationKind.NeedsInput);
    Equal(true, group.StartsWith("needs_input-", StringComparison.Ordinal) && group.Length <= 64);
    Equal(group, AgentNotificationPolicy.Group(@"C:\work\app", AgentNotificationKind.NeedsInput));
    Equal(false, group == AgentNotificationPolicy.Group(@"C:\work\other", AgentNotificationKind.NeedsInput));
    Equal(true, group.EndsWith(AgentNotificationPolicy.WorkspaceKey(@"C:\work\app"), StringComparison.Ordinal));
}

static void WorkspaceDefaults()
{
    var snapshot = JsonSerializer.Deserialize<WorkspaceSnapshot>("""
        {"panes":[],"active_pane_id":null,"cwd":"C:\\work"}
        """) ?? throw new Exception("snapshot did not deserialize");
    Equal(0, snapshot.Scrollback.Count);
    Equal(0, snapshot.AgentEvents.Count);
    Equal(@"C:\work", snapshot.CurrentDirectory);
}

static void CredentialRecovery()
{
    Equal<string?>(null, CredentialEditor.FindVaultEntry<string>(() =>
        throw new System.Runtime.InteropServices.COMException("missing", unchecked((int)0x80070490))));
    Throws<DaemonProtocolException>(() => CredentialEditor.FindVaultEntry<string>(() => throw new UnauthorizedAccessException()));
    Throws<DaemonProtocolException>(() => CredentialEditor.FindVaultEntry<string>(() => throw new IOException()));
    foreach (var malformed in new[] { null, "", "  ", "line\nbreak", new string('x', 4097) })
        Throws<DaemonProtocolException>(() => CredentialEditor.ValidatePassword(malformed));
    Equal("reader", CredentialEditor.ValidatePassword(" reader "));
    var target = Guid.NewGuid();
    string? stored = "expired";
    Task Save(string? token) { stored = token; return Task.CompletedTask; }
    // No daemon or administrative configuration writer participates.
    CredentialEditor.ApplyAsync(target, target, false, " reader ", Save).GetAwaiter().GetResult();
    Equal("reader", stored);
    Throws<OperationCanceledException>(() => CredentialEditor.ApplyAsync(target, Guid.NewGuid(), true, "", Save).GetAwaiter().GetResult());
    Equal("reader", stored);
    CredentialEditor.ApplyAsync(target, target, true, "", Save).GetAwaiter().GetResult();
    Equal<string?>(null, stored);
    Equal<string?>(null, TokenFile.ResolveOverride(null, null));
    Throws<DaemonProtocolException>(() => TokenFile.ResolveOverride("", null));
    Throws<DaemonProtocolException>(() => TokenFile.ResolveOverride(null, Path.Combine(Path.GetTempPath(), Guid.NewGuid().ToString("N"))));
    if (!OperatingSystem.IsWindows()) return;

    // An elevated runner can default to a group owner. Construct the
    // expected private file explicitly, independent of the temp folder ACL.
    using var identity = WindowsIdentity.GetCurrent();
    var owner = identity.User ?? throw new Exception("Missing Windows user SID");
    var security = new FileSecurity();
    security.SetOwner(owner);
    security.SetAccessRuleProtection(isProtected: true, preserveInheritance: false);
    security.AddAccessRule(new FileSystemAccessRule(owner, FileSystemRights.FullControl, AccessControlType.Allow));
    var path = Path.Combine(Path.GetTempPath(), Path.GetRandomFileName());
    var file = new FileInfo(path);
    file.Create(FileMode.CreateNew, FileSystemRights.Write, FileShare.None, 4096,
        FileOptions.None, security).Dispose();
    try
    {
        Throws<DaemonProtocolException>(() => TokenFile.Read(path));
        File.WriteAllText(path, "reader\r\n");
        Equal("reader", TokenFile.Read(path));
        File.WriteAllText(path, new string('x', 4099));
        Throws<DaemonProtocolException>(() => TokenFile.Read(path));

        // The same valid bytes must be refused once another group can read.
        File.WriteAllText(path, "reader\r\n");
        var guests = new SecurityIdentifier(WellKnownSidType.BuiltinGuestsSid, null);
        security.AddAccessRule(new FileSystemAccessRule(guests, FileSystemRights.Read, AccessControlType.Allow));
        file.SetAccessControl(security);
        Throws<DaemonProtocolException>(() => TokenFile.Read(path));
    }
    finally { File.Delete(path); }
}

static void SavedMachinesAndLoopbackTransport()
{
    // 1. NativeIpcEndpoint loopback_port deserialization + ParseLoopbackEndpoint safety.
    var withPort = JsonSerializer.Deserialize<NativeIpcEndpoint>("""
        {"transport":"named_pipe","endpoint":"\\\\.\\pipe\\sgian2-test","token_path":"C:\\t","workspace":"C:\\w","workspace_key":"k","protocol_version":1,"capabilities":["subscribe-ack"],"loopback_port":49152}
        """)!;
    Equal<ushort?>(49152, withPort.LoopbackPort);
    var withoutPort = JsonSerializer.Deserialize<NativeIpcEndpoint>("""
        {"transport":"named_pipe","endpoint":"\\\\.\\pipe\\sgian2-test","token_path":"C:\\t","workspace":"C:\\w","workspace_key":"k","protocol_version":1}
        """)!;
    Equal<ushort?>(null, withoutPort.LoopbackPort);

    Equal(49152, EndpointDiscovery.ParseLoopbackEndpoint("127.0.0.1:49152").Port);
    Equal(49152, EndpointDiscovery.ParseLoopbackEndpoint("[::1]:49152").Port);
    Throws<DaemonProtocolException>(() => EndpointDiscovery.ParseLoopbackEndpoint("192.0.2.1:49152"));
    Throws<DaemonProtocolException>(() => EndpointDiscovery.ParseLoopbackEndpoint("0.0.0.0:49152"));
    Throws<DaemonProtocolException>(() => EndpointDiscovery.ParseLoopbackEndpoint("127.0.0.1:0"));
    Throws<DaemonProtocolException>(() => EndpointDiscovery.ParseLoopbackEndpoint("not-an-endpoint"));

    // 2. SavedMachine global config loading + token path resolution.
    var tempDir = Path.Combine(Path.GetTempPath(), $"sgian-machines-test-{Guid.NewGuid():N}");
    Directory.CreateDirectory(tempDir);
    try
    {
        Equal(0, EndpointDiscovery.LoadSavedMachines(tempDir).Count);
        File.WriteAllText(Path.Combine(tempDir, "config.json"), """
            {
              "machines": [
                {"name":"devbox","host":"ubuntu@10.0.1.5","port":2222,"workspace":"/srv/repo"},
                {"name":"winbox","transport":"ssh","host":"dev@10.0.1.9","workspace":"C:\\Users\\dev\\repo","token_file":"C:\\custom\\winbox.token"}
              ]
            }
            """);
        var machines = EndpointDiscovery.LoadSavedMachines(tempDir);
        Equal(2, machines.Count);
        Equal("devbox", machines[0].Name);
        Equal("ssh", machines[0].Transport);
        Equal("ubuntu@10.0.1.5:2222 \u00B7 /srv/repo", machines[0].DisplaySubtitle);
        const string destination = "2ad0a95e4a5188b00c65084e9a5b5e2a65314a320179ea32260a3a8371654484";
        Equal(destination, machines[0].DestinationId);
        Equal(Path.Combine(tempDir, "machines", $"{destination}.token"),
            EndpointDiscovery.DefaultMachineTokenPath(machines[0], tempDir));
        var moved = machines[0] with { Host = "other" };
        Equal(false, moved.CredentialAccount == machines[0].CredentialAccount);
        Equal(false, EndpointDiscovery.DefaultMachineTokenPath(moved) == EndpointDiscovery.DefaultMachineTokenPath(machines[0]));
        Equal(@"C:\custom\winbox.token",
            EndpointDiscovery.DefaultMachineTokenPath(machines[1], tempDir));
    }
    finally
    {
        try { Directory.Delete(tempDir, recursive: true); } catch { /* best effort */ }
    }

    // 3. A port number alone never authorizes sending a credential.
    RejectUnverifiedLoopbackAsync().GetAwaiter().GetResult();
    RunLoopbackRoundTripAsync().GetAwaiter().GetResult();
}

static async Task RejectUnverifiedLoopbackAsync()
{
    using var listener = new TcpListener(IPAddress.Loopback, 0);
    listener.Start();
    using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(5));
    using var current = System.Diagnostics.Process.GetCurrentProcess();
    foreach (var pin in new TunnelProcess?[] { null, new(current.Id, current.StartTime.ToFileTimeUtc() - 1) })
    {
        var endpoint = new NativeIpcEndpoint
        {
            Transport = "tcp_loopback",
            Endpoint = listener.LocalEndpoint.ToString()!,
            TunnelProcess = pin,
        };
        var connecting = DaemonClient.ConnectEndpointAsync(endpoint, "", "fixture", timeout.Token);
        using var accepted = await listener.AcceptTcpClientAsync(timeout.Token);
        Equal(0, await accepted.GetStream().ReadAsync(new byte[1], timeout.Token));
        try
        {
            await using var client = await connecting;
            throw new Exception("An unverified tunnel accepted a connection");
        }
        catch (DaemonProtocolException) { }
    }
}

static async Task RunLoopbackRoundTripAsync()
{
    // Positive verification uses the real Windows TCP ownership table. On
    // other platforms still exercise both IPC handshakes over a Unix socket.
    var windows = OperatingSystem.IsWindows();
    using var current = System.Diagnostics.Process.GetCurrentProcess();
    using var listener = new Socket(windows ? AddressFamily.InterNetwork : AddressFamily.Unix,
        SocketType.Stream, windows ? ProtocolType.Tcp : ProtocolType.Unspecified);
    listener.Bind(windows ? new IPEndPoint(IPAddress.Loopback, 0)
        : new UnixDomainSocketEndPoint($"/tmp/sgian-test-{Guid.NewGuid():N}.sock"));
    listener.Listen();
    using var stopCts = new CancellationTokenSource(TimeSpan.FromSeconds(10));

    var serverTask = Task.Run(async () =>
    {
        // Serve two connections: (1) initial ping from ConnectEndpointAsync, (2) SubscribeAsync.
        for (var connIndex = 0; connIndex < 2; connIndex++)
        {
            using var socket = await listener.AcceptAsync(stopCts.Token);
            await using var stream = new NetworkStream(socket, ownsSocket: false);
            using var reader = new StreamReader(stream, new UTF8Encoding(false), false, 4096, leaveOpen: true);
            await using var writer = new StreamWriter(stream, new UTF8Encoding(false), 4096, leaveOpen: true)
            {
                AutoFlush = true,
                NewLine = "\n",
            };

            var helloLine = await reader.ReadLineAsync(stopCts.Token) ?? throw new Exception("EOF before hello");
            using var helloDoc = JsonDocument.Parse(helloLine);
            var root = helloDoc.RootElement;
            Equal("", root.GetProperty("token").GetString() ?? "non-empty");
            var clientToken = root.TryGetProperty("client_token", out var ct) ? ct.GetString() : null;
            if (clientToken != "sgc_loopback_secret")
            {
                await writer.WriteLineAsync("""{"ok":false,"result":null,"error":"loopback IPC connections require a scoped client_token"}""");
                continue;
            }
            await writer.WriteLineAsync("""{"ok":true,"result":{"capabilities":["subscribe-ack"],"identity":{"holder":"remote-op"}},"error":null}""");

            var reqLine = await reader.ReadLineAsync(stopCts.Token) ?? throw new Exception("EOF before request");
            using var reqDoc = JsonDocument.Parse(reqLine);
            var command = reqDoc.RootElement.GetProperty("command").GetString();
            if (command == "ping")
            {
                await writer.WriteLineAsync("""{"ok":true,"result":{"ok":true},"error":null}""");
            }
            else if (command == "subscribe")
            {
                await writer.WriteLineAsync("""{"event":"subscribe_ack"}""");
                await writer.WriteLineAsync("""{"event":"pane_created","pane":{"id":"pane-9","title":"win-remote","kind":"shell","created_at_ms":1}}""");
            }
        }
    }, stopCts.Token);

    var endpoint = new NativeIpcEndpoint
    {
        Transport = windows ? "tcp_loopback" : "unix_socket",
        Endpoint = listener.LocalEndPoint!.ToString()!,
        TunnelProcess = windows ? new TunnelProcess(current.Id, current.StartTime.ToFileTimeUtc()) : null,
        TokenPath = "",
        Workspace = @"C:\Users\op\repo",
        WorkspaceKey = "machine:winbox",
        ProtocolVersion = 1,
        Capabilities = ["subscribe-ack"],
    };

    await using var client = await DaemonClient.ConnectEndpointAsync(
        endpoint,
        token: "",
        clientToken: "sgc_loopback_secret",
        cancellationToken: stopCts.Token);
    Equal("remote-op", client.IdentityHolder);

    using var subCts = CancellationTokenSource.CreateLinkedTokenSource(stopCts.Token);
    string? createdPaneTitle = null;
    try
    {
        await client.SubscribeAsync(
            onEvent: ev =>
            {
                if (ev.Kind == "pane_created" && ev.Value("pane") is { } paneEl)
                {
                    createdPaneTitle = paneEl.GetProperty("title").GetString();
                    subCts.Cancel();
                }
                return Task.CompletedTask;
            },
            cancellationToken: subCts.Token);
    }
    catch (OperationCanceledException) when (subCts.IsCancellationRequested)
    {
    }
    Equal("win-remote", createdPaneTitle);
    await serverTask;
    await client.DisposeAsync();
    Throws<ObjectDisposedException>(() => client.SubscribeAsync(_ => Task.CompletedTask).GetAwaiter().GetResult());
}

static JsonElement Json(string json)
{
    using var document = JsonDocument.Parse(json);
    return document.RootElement.Clone();
}

static void Equal<T>(T expected, T actual)
{
    if (!EqualityComparer<T>.Default.Equals(expected, actual))
    {
        throw new Exception($"expected {expected}, got {actual}");
    }
}

static void Throws<T>(Action body) where T : Exception
{
    try
    {
        body();
    }
    catch (T)
    {
        return;
    }
    throw new Exception($"expected {typeof(T).Name}");
}
