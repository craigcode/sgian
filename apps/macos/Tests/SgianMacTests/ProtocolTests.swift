import Foundation
import Security
import Testing

@testable import SgianMac

@Test func userPromptsSurviveReplayWithoutDuplicatingOptimisticMessages() throws {
    let event = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"kind":"user_message","text":"hello","message_id":"send-1","seq":1}"#.utf8))
    var chat = AgentChatState()
    chat.appendUserMessage("hello", messageID: "send-1")
    chat.apply(event)
    chat.replay([event])
    chat.removeLastUserMessage(matching: "hello", messageID: "send-1")
    #expect(chat.messages.count == 1)
    #expect(chat.messages[0].isPending == false)
    var reopened = AgentChatState()
    reopened.replay([event])
    #expect(reopened.messages.first?.text == "hello")
    let other = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"kind":"user_message","text":"hello","message_id":"send-2","seq":2}"#.utf8))
    reopened.apply(other)
    #expect(reopened.messages.count == 2)
    reopened.appendUserMessage("failed", messageID: "send-3")
    reopened.removeLastUserMessage(matching: "failed", messageID: "send-3")
    #expect(reopened.messages.count == 2)
}

@Test func terminalLinksOnlyOpenWebURLs() {
    #expect(TerminalLinkPolicy.externalURL("https://example.com/docs") != nil)
    #expect(TerminalLinkPolicy.externalURL("http://localhost:8080/") != nil)
    for link in ["file:///Applications/Calculator.app", "javascript:alert(1)", "data:text/html,test",
                 "ssh://example.com", "custom-app://run", "https://trusted.example@evil.example/", "/relative"] {
        #expect(TerminalLinkPolicy.externalURL(link) == nil)
    }
}

@Test func fnvWorkspaceKeysMatchTheRustAlgorithm() {
    #expect(WorkspaceLocator.fnvWorkspaceKey("") == "cbf29ce484222325")
    #expect(WorkspaceLocator.fnvWorkspaceKey("a") == "af63dc4c8601ec8c")
    #expect(WorkspaceLocator.fnvWorkspaceKey("hello") == "a430d84680aabd0b")
}

@Test func locatorUsesPOSIXCanonicalPath() throws {
    let root = FileManager.default.temporaryDirectory
        .appendingPathComponent("sgian-native-locator-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: root) }

    var buffer = [CChar](repeating: 0, count: Int(PATH_MAX))
    #expect(realpath(root.path, &buffer) != nil)
    let canonical = String(cString: buffer)
    let locator = WorkspaceLocator(workspaceURL: root)
    #expect(locator.workspaceURL.path == canonical)
    #expect(locator.workspaceKey == WorkspaceLocator.fnvWorkspaceKey(canonical))
}

@Test func locatorFallsBackToLegacyDirectoryByPersistedWorkspacePath() throws {
    let root = FileManager.default.temporaryDirectory
        .appendingPathComponent("sgian-native-legacy-\(UUID().uuidString)", isDirectory: true)
    let workspace = root.appendingPathComponent("project", isDirectory: true)
    let workspacesRoot = root.appendingPathComponent("workspaces", isDirectory: true)
    let legacy = workspacesRoot.appendingPathComponent("legacy-hash", isDirectory: true)
    try FileManager.default.createDirectory(at: workspace, withIntermediateDirectories: true)
    try FileManager.default.createDirectory(at: legacy, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: root) }

    let state = try JSONSerialization.data(withJSONObject: ["cwd": workspace.path])
    try state.write(to: legacy.appendingPathComponent("workspace.json"))
    let key = WorkspaceLocator.fnvWorkspaceKey(workspace.path)
    let resolved = WorkspaceLocator.resolveDataDirectory(
        workspacesRoot: workspacesRoot,
        workspaceURL: workspace,
        workspaceKey: key
    )
    #expect(resolved.resolvingSymlinksInPath() == legacy.resolvingSymlinksInPath())

    let current = workspacesRoot.appendingPathComponent(key, isDirectory: true)
    try FileManager.default.createDirectory(at: current, withIntermediateDirectories: true)
    #expect(
        WorkspaceLocator.resolveDataDirectory(
            workspacesRoot: workspacesRoot,
            workspaceURL: workspace,
            workspaceKey: key
        ) == current
    )
}

@Test func bootstrapDecodesLegacyOptionalFields() throws {
    let payload = Data(#"{"panes":[{"id":"pane-1","title":"term-1","kind":"shell","created_at_ms":1}],"active_pane_id":"pane-1","cwd":"/tmp"}"#.utf8)
    let snapshot = try JSONDecoder.ipc.decode(WorkspaceSnapshot.self, from: payload)
    #expect(snapshot.panes.count == 1)
    #expect(snapshot.scrollback.isEmpty)
    #expect(snapshot.sizes.isEmpty)
    #expect(snapshot.agentEvents.isEmpty)
    #expect(snapshot.agentSpecs.isEmpty)
}

@Test func agentReducerStreamsAndDeduplicatesEvents() {
    var chat = AgentChatState()
    chat.apply(.object(["kind": .string("message_start"), "seq": .number(1)]))
    chat.apply(.object(["kind": .string("text_delta"), "text": .string("hello"), "seq": .number(2)]))
    chat.apply(.object(["kind": .string("text_delta"), "text": .string(" duplicated"), "seq": .number(2)]))
    chat.apply(.object(["kind": .string("message_complete"), "seq": .number(3)]))

    #expect(chat.messages.count == 1)
    #expect(chat.messages[0].text == "hello")
    #expect(chat.messages[0].isOpen == false)
    #expect(chat.busy == true)

    chat.apply(.object([
        "kind": .string("turn_complete"),
        "seq": .number(4),
        "subtype": .string("success"),
        "cost_usd": .number(0.0123),
    ]))
    #expect(chat.busy == false)
    #expect(chat.lastTurn?.label.contains("$0.0123") == true)
}

@Test func agentReducerTracksPermissionsByRequestID() {
    var chat = AgentChatState()
    chat.apply(.object([
        "kind": .string("permission_request"),
        "request_id": .string("request-1"),
        "tool_name": .string("Bash"),
        "input": .object(["command": .string("git status")]),
    ]))
    chat.apply(.object([
        "kind": .string("permission_resolved"),
        "request_id": .string("older-request"),
    ]))
    #expect(chat.pendingPermission?.requestID == "request-1")

    chat.apply(.object([
        "kind": .string("permission_resolved"),
        "request_id": .string("request-1"),
        "reason": .string("user"),
    ]))
    #expect(chat.pendingPermission == nil)
}

@Test func agentReducerAccumulatesElidedMessageCount() {
    var chat = AgentChatState()
    for i in 1...505 {
        chat.appendUserMessage("msg-\(i)", messageID: "id-\(i)")
    }
    #expect(chat.messages.count == 500)
    #expect(chat.messages[0].kind == .historyElided)
    #expect(chat.messages[0].text == "6 earlier messages are not shown")
    chat.appendUserMessage("msg-506", messageID: "id-506")
    #expect(chat.messages.count == 500)
    #expect(chat.messages[0].text == "7 earlier messages are not shown")
}

@Test func agentReplayPreservesLocalPromptsAndAppliesOnlyNewEvents() {
    var chat = AgentChatState()
    chat.appendUserMessage("keep this prompt")
    chat.replay([
        .object(["kind": .string("message_start"), "seq": .number(1)]),
        .object([
            "kind": .string("text_delta"),
            "text": .string("first"),
            "seq": .number(2),
        ]),
    ])

    chat.replay([
        .object(["kind": .string("message_start"), "seq": .number(1)]),
        .object([
            "kind": .string("text_delta"),
            "text": .string("first"),
            "seq": .number(2),
        ]),
        .object([
            "kind": .string("text_delta"),
            "text": .string(" second"),
            "seq": .number(3),
        ]),
        .object(["kind": .string("message_complete"), "seq": .number(4)]),
        .object(["kind": .string("turn_complete"), "seq": .number(5)]),
    ])

    #expect(chat.messages.count == 2)
    #expect(chat.messages[0].kind == .user)
    #expect(chat.messages[0].text == "keep this prompt")
    #expect(chat.messages[1].kind == .assistant)
    #expect(chat.messages[1].text == "first second")
    #expect(chat.busy == false)
    #expect(chat.lastSequence == 5)
}

@Test(
    "Native client performs a real daemon round-trip",
    .enabled(if: ProcessInfo.processInfo.environment["SGIAN_NATIVE_INTEGRATION"] == "1")
)
func daemonRoundTrip() async throws {
    let root = FileManager.default.temporaryDirectory
        .appendingPathComponent("sgian-native-integration-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: root) }

    let locator = WorkspaceLocator(workspaceURL: root)
    defer {
        try? FileManager.default.removeItem(at: locator.dataDirectoryURL)
        try? FileManager.default.removeItem(at: locator.runtimeDirectoryURL)
    }
    let client = DaemonIPCClient(locator: locator)
    try await client.connectOrLaunch()
    let snapshot: WorkspaceSnapshot = try await client.request(
        ["command": .string("bootstrap_workspace")],
        as: WorkspaceSnapshot.self
    )
    #expect(snapshot.panes.count == 1)

    let pane: Pane = try await client.request([
        "command": .string("create_pane"),
        "title": .string("native-test"),
    ], as: Pane.self)
    #expect(pane.title == "native-test")

    let resized: CommandOK = try await client.request([
        "command": .string("resize_pane_terminal"),
        "pane_id": .string(pane.id),
        "cols": .number(101),
        "rows": .number(31),
    ], as: CommandOK.self)
    #expect(resized.ok)
    let rawSnapshot: JSONValue = try await client.request(
        ["command": .string("bootstrap_workspace")],
        as: JSONValue.self
    )
    #expect(rawSnapshot["sizes"]?[pane.id]?["cols"]?.numberValue == 101)
    let resizedData = try JSONEncoder.ipc.encode(rawSnapshot)
    let resizedSnapshot = try JSONDecoder.ipc.decode(WorkspaceSnapshot.self, from: resizedData)
    #expect(resizedSnapshot.sizes[pane.id] == PaneSize(cols: 101, rows: 31))

    let stopped: CommandOK = try await client.request(
        ["command": .string("shutdown")],
        as: CommandOK.self
    )
    #expect(stopped.ok)
}


@Test func workspaceSnapshotDecodesHeldLeasesAndToleratesTheirAbsence() throws {
    let with = try JSONDecoder().decode(WorkspaceSnapshot.self, from: Data(#"{"panes":[],"cwd":"/w","leases":{"pane-1":{"holder":"bob","since_ms":42}}}"#.utf8))
    #expect(with.leases["pane-1"] == LeaseInfo(holder: "bob", sinceMs: 42))
    let without = try JSONDecoder().decode(WorkspaceSnapshot.self, from: Data(#"{"panes":[],"cwd":"/w"}"#.utf8))
    #expect(without.leases.isEmpty)
}

@Test func nativeAgentControlsUseOwnHolderAndCurrentLeaseGeneration() throws {
    let lease = try JSONDecoder().decode(LeaseInfo.self, from: Data(#"{"holder":"peer","generation":15}"#.utf8))
    for action in ["send_agent_message", "agent_approval", "interrupt_agent", "remove_queued_agent_message"] {
        let request = LeaseInfo.agentRequest(action, paneID: "pane-1", holder: "operator", lease: lease)
        #expect(request["holder"] == .string("operator"))
        #expect(request["generation"] == .number(15))
        let unheld = LeaseInfo.agentRequest(action, paneID: "pane-1", holder: "operator", lease: nil)
        #expect(unheld["generation"] == nil)
    }
}

@Test func leaseStateEventsFoldIntoTheHeldPaneMap() throws {
    var leases: [String: LeaseInfo] = [:]
    let taken = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"lease_state","pane_id":"pane-1","transition":"taken","holder":"amy","since_ms":7,"generation":11}"#.utf8))
    #expect(LeaseInfo.apply(event: taken, to: &leases))
    #expect(leases["pane-1"] == LeaseInfo(holder: "amy", sinceMs: 7, generation: 11))
    let released = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"lease_state","pane_id":"pane-1","transition":"released","holder":null,"note":"done"}"#.utf8))
    #expect(LeaseInfo.apply(event: released, to: &leases))
    #expect(leases.isEmpty)
    let malformed = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"lease_state"}"#.utf8))
    #expect(LeaseInfo.apply(event: malformed, to: &leases) == false)
}

@Test func leaseTextHelpersMatchTheDaemonRules() {
    #expect(LeaseText.isValidHolder("craig@mbp"))
    #expect(!LeaseText.isValidHolder("two words"))
    #expect(!LeaseText.isValidHolder(""))
    #expect(!LeaseText.isValidHolder(String(repeating: "x", count: 65)))
    #expect(LeaseText.noticeText(for: "pane keyboard is held by bob (pane-2)") == "Read-only: keyboard held by bob. ⇧⌘T to take it.")
    #expect(LeaseText.noticeText(for: "pane keyboard is unheld and lease_policy is required; take it first (pane-2)").contains("take the keyboard"))
    let holder = WorkspaceModel.defaultHolder()
    #expect(LeaseText.isValidHolder(holder))
}


@Test func agentPaneInfoDecodesModeAndUnattendedWithDefaults() throws {
    let flagged = try JSONDecoder().decode(AgentPaneInfo.self, from: Data(#"{"agent":"claude","attention":"idle","mode":"auto","unattended":true}"#.utf8))
    #expect(flagged.mode == "auto")
    #expect(flagged.isUnattended)
    let legacy = try JSONDecoder().decode(AgentPaneInfo.self, from: Data(#"{"agent":"claude","attention":"working"}"#.utf8))
    #expect(legacy.mode == nil)
    #expect(!legacy.isUnattended)
}

@Test func agentStateEventsDeriveUnattendedWhenTheDaemonOmitsIt() throws {
    var states: [String: AgentPaneInfo] = [:]
    let sent = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"agent_state","pane_id":"p1","agent":"claude","attention":"idle","mode":"auto","unattended":true}"#.utf8))
    #expect(AgentPaneInfo.apply(event: sent, to: &states))
    #expect(states["p1"]?.isUnattended == true)
    // An older daemon sends the mode alone; the client must not show a
    // plain shield for a mode that runs tools without approval.
    let legacy = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"agent_state","pane_id":"p1","agent":"claude","attention":"working","mode":"auto"}"#.utf8))
    #expect(AgentPaneInfo.apply(event: legacy, to: &states))
    #expect(states["p1"]?.attention == .working)
    #expect(states["p1"]?.isUnattended == true)
    let plan = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"agent_state","pane_id":"p1","agent":"claude","attention":"idle","mode":"plan"}"#.utf8))
    #expect(AgentPaneInfo.apply(event: plan, to: &states))
    #expect(states["p1"]?.isUnattended == false)
    // An explicit false wins over the derived value.
    let explicit = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"agent_state","pane_id":"p1","mode":"auto","unattended":false}"#.utf8))
    #expect(AgentPaneInfo.apply(event: explicit, to: &states))
    #expect(states["p1"]?.isUnattended == false)
    let malformed = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"agent_state"}"#.utf8))
    #expect(AgentPaneInfo.apply(event: malformed, to: &states) == false)
    #expect(AgentPaneInfo.isUnattendedMode("bypassPermissions"))
    #expect(AgentPaneInfo.isUnattendedMode("dontAsk"))
    #expect(AgentPaneInfo.isUnattendedMode("yolo"))
    #expect(AgentPaneInfo.isUnattendedMode("workspace-write"))
    #expect(AgentPaneInfo.isUnattendedMode("danger-full-access"))
    #expect(!AgentPaneInfo.isUnattendedMode("acceptEdits"))
    #expect(!AgentPaneInfo.isUnattendedMode("read-only"))
    #expect(!AgentPaneInfo.isUnattendedMode(nil))
}

@Test func agentProfilesUseTheDaemonFieldNames() throws {
    func profile(_ json: String) throws -> JSONValue { try JSONDecoder().decode(JSONValue.self, from: Data(json.utf8)) }
    let droid = WorkspaceModel.agentSpec(forProfile: try profile(#"{"name":"reviewer","kind":"agent","agent_backend":"droid","agent_model":"m1"}"#))
    #expect(droid?.backend == .droid)
    #expect(droid?.model == "m1")
    let codex = WorkspaceModel.agentSpec(forProfile: try profile(#"{"name":"coder","kind":"agent","agent_backend":"codex","agent_model":"gpt-5.4"}"#))
    #expect(codex?.backend == .codex)
    #expect(codex?.model == "gpt-5.4")
    let gemini = WorkspaceModel.agentSpec(forProfile: try profile(#"{"name":"fast","kind":"agent","agent_backend":"gemini","agent_model":"gemini-2.5-pro"}"#))
    #expect(gemini?.backend == .gemini)
    #expect(gemini?.model == "gemini-2.5-pro")
    // `kind` may be omitted; an agent field makes it an agent profile.
    let inferred = WorkspaceModel.agentSpec(forProfile: try profile(#"{"name":"a","agent_model":"m2"}"#))
    #expect(inferred?.backend == .claude)
    #expect(inferred?.model == "m2")
    #expect(WorkspaceModel.agentSpec(forProfile: try profile(#"{"name":"sh","kind":"shell","shell":"/bin/zsh"}"#)) == nil)
    #expect(WorkspaceModel.agentSpec(forProfile: try profile(#"{"name":"sh"}"#)) == nil)
    // A shell profile is not turned into an agent by a stray field.
    #expect(WorkspaceModel.agentSpec(forProfile: try profile(#"{"name":"sh","kind":"shell","agent_model":"m"}"#)) == nil)
}

@Test func startupWorkspaceForgetsAMissingSavedPath() {
    let existing: Set<String> = ["/w/alive", "/w/older"]
    let exists: (String) -> Bool = { existing.contains($0) }
    #expect(WorkspaceModel.startupWorkspacePath(environment: "/w/gone", saved: "/w/alive", recent: [], current: "/", home: "/home", exists: exists) == "/w/gone", "an explicit SGIAN_WORKSPACE is honoured even when missing")
    #expect(WorkspaceModel.startupWorkspacePath(environment: nil, saved: "/w/alive", recent: ["/w/older"], current: "/x", home: "/home", exists: exists) == "/w/alive")
    #expect(WorkspaceModel.startupWorkspacePath(environment: nil, saved: "/w/gone", recent: ["/w/gone", "/w/older", "/w/alive"], current: "/x", home: "/home", exists: exists) == "/w/older", "the most recent workspace that still exists")
    #expect(WorkspaceModel.startupWorkspacePath(environment: nil, saved: "/w/gone", recent: ["/w/gone"], current: "/x", home: "/home", exists: exists) == "/x")
    #expect(WorkspaceModel.startupWorkspacePath(environment: nil, saved: nil, recent: [], current: "/", home: "/home", exists: exists) == "/home")
    #expect(WorkspaceModel.startupWorkspacePath(environment: "", saved: nil, recent: [], current: "/x", home: "/home", exists: exists) == "/x", "an empty variable is ignored")
}

@Test func workspaceSnapshotDecodesProjectsAndOutputWarnings() throws {
    let json = #"{"panes":[],"cwd":"/w","projects":{"feat":{"name":"feat","goal":"ship","panes":["p1","p1","p2"],"created_at_ms":1},"bad":"no"},"output_warnings":{"p1":{"conceal":2,"c1_controls":1},"p2":{}}}"#
    let snapshot = try JSONDecoder().decode(WorkspaceSnapshot.self, from: Data(json.utf8))
    #expect(snapshot.projects["feat"] == Project(name: "feat", goal: "ship", panes: ["p1", "p2"]))
    #expect(snapshot.projects.count == 1)
    #expect(snapshot.outputWarnings["p1"] == OutputTricks(conceal: 2, c1Controls: 1))
    let agent = try JSONDecoder().decode(OutputTricks.self, from: Data(#"{"invisible":3,"conceal":1}"#.utf8))
    #expect(agent.total == 4)
    #expect(agent.summary == "1 concealed text, 3 invisible characters")
    #expect(snapshot.outputWarnings["p1"]?.summary == "2 concealed text, 1 C1 controls")
    #expect(snapshot.outputWarnings["p2"] == nil, "a zero total is not a warning")
    let bare = try JSONDecoder().decode(WorkspaceSnapshot.self, from: Data(#"{"panes":[],"cwd":"/w"}"#.utf8))
    #expect(bare.projects.isEmpty && bare.outputWarnings.isEmpty)
}

@Test func projectsChangedAndOutputWarningEventsFoldIntoTheirMaps() throws {
    var projects: [String: Project] = ["old": Project(name: "old")]
    let changed = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"projects_changed","projects":{"feat":{"name":"feat","panes":["p2"]}}}"#.utf8))
    #expect(Project.apply(event: changed, to: &projects))
    #expect(projects.keys.sorted() == ["feat"], "the whole table is replaced")
    #expect(projects["feat"]?.panes == ["p2"])
    let malformed = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"projects_changed"}"#.utf8))
    #expect(Project.apply(event: malformed, to: &projects) == false)
    #expect(projects["feat"] != nil)

    var warnings: [String: OutputTricks] = [:]
    let warning = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"output_warning","pane_id":"p1","added":{"clipboard":1},"total":{"conceal":2,"clipboard":1}}"#.utf8))
    #expect(OutputTricks.apply(event: warning, to: &warnings))
    #expect(warnings["p1"]?.total == 3)
    let bad = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"output_warning","pane_id":"p1"}"#.utf8))
    #expect(OutputTricks.apply(event: bad, to: &warnings) == false)
    #expect(warnings["p1"]?.total == 3)
}

@Test func projectBoardGroupsPanesAndRollsAttentionUp() {
    let panes = [
        Pane(id: "p1", title: "one", kind: .shell, createdAtMs: 1),
        Pane(id: "p2", title: "two", kind: .agent, createdAtMs: 2),
        Pane(id: "p3", title: "three", kind: .shell, createdAtMs: 3),
    ]
    let projects = [
        "zeta": Project(name: "zeta", panes: ["p3", "gone"]),
        "alpha": Project(name: "alpha", goal: "first", panes: ["p2"]),
        "empty": Project(name: "empty"),
    ]
    let groups = ProjectBoard.group(panes: panes, projects: projects)
    #expect(groups.map(\.name) == ["alpha", "empty", "zeta", nil])
    #expect(groups[0].panes.map(\.id) == ["p2"])
    #expect(groups[0].goal == "first")
    #expect(groups[2].panes.map(\.id) == ["p3"])
    #expect(groups[3].panes.map(\.id) == ["p1"])
    #expect(groups[3].title == "No project")
    let all = ProjectBoard.group(panes: panes, projects: ["a": Project(name: "a", panes: ["p1", "p2", "p3"])])
    #expect(all.map(\.name) == ["a"], "no trailing group when every pane is assigned")
    let none = ProjectBoard.group(panes: panes, projects: [:])
    #expect(none.count == 1 && none[0].name == nil && none[0].panes.count == 3)

    let rollup = ProjectBoard.rollup(
        panes: panes,
        paneStates: ["p3": .ended],
        attention: { ["p1": .needsInput, "p2": .working][$0] },
        agentStates: ["p2": AgentPaneInfo(agent: "claude", attention: .working, mode: "auto", unattended: true)],
        leases: ["p1": LeaseInfo(holder: "bob"), "p2": LeaseInfo(holder: "alice"), "p3": LeaseInfo(holder: "bob")],
        outputWarnings: ["p2": OutputTricks(conceal: 1)]
    )
    #expect(rollup == ProjectRollup(panes: 3, live: 2, needsInput: 1, working: 1, idle: 0, unattended: 1, held: 3, holders: ["alice", "bob"], warnings: 1))
    #expect(rollup.text == "3 panes · 2 live · 1 needs input · 1 working · ⚠ 1 unattended · 1 with output warnings · ⌨ alice, bob")
    #expect(ProjectRollup(panes: 1, live: 1).text == "1 pane")
}

@Test func agentUsageDecodesSummarisesAndFoldsEvents() throws {
    let json = #"{"panes":[],"cwd":"/w","agent_usage":{"p1":{"model":"Opus","context_used_percentage":40,"five_hour":{"used_percentage":23,"resets_at":1000000},"seven_day":{"used_percentage":41},"updated_at_ms":5},"p2":{"updated_at_ms":1}}}"#
    let snapshot = try JSONDecoder().decode(WorkspaceSnapshot.self, from: Data(json.utf8))
    let usage = try #require(snapshot.agentUsage["p1"])
    #expect(usage.model == "Opus")
    #expect(usage.fiveHour == RateLimitWindow(usedPercentage: 23, resetsAt: 1000000))
    #expect(usage.summary(now: 1000000 - 4200) == "Opus · 40% context · 5h 23% ↻ 1h10m · 7d 41%")
    #expect(usage.summary(now: 3000000) == "Opus · 40% context · 5h 23% · 7d 41%")
    // The narrow form leads with the numbers, so a cut-off loses the model.
    #expect(usage.compactSummary(now: 3000000) == "40% context · 5h 23% · 7d 41% · Opus")
    #expect(AgentUsage(model: "gpt-long-model-name", updatedAtMs: 1).compactSummary() == "gpt-long-model-name")
    #expect(usage.isHot == false)
    #expect(snapshot.agentUsage["p2"] == nil, "an empty reading is not a usage")
    #expect(AgentUsage.formatReset(100 + 90 * 60, now: 100) == " ↻ 1h30m")
    #expect(AgentUsage.formatReset(nil, now: 0) == "")

    var table: [String: AgentUsage] = [:]
    let event = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"agent_usage","pane_id":"p1","usage":{"model":"Opus","context_used_percentage":85,"updated_at_ms":9}}"#.utf8))
    #expect(AgentUsage.apply(event: event, to: &table))
    #expect(table["p1"]?.contextUsedPercentage == 85)
    #expect(table["p1"]?.isHot == true)
    let malformed = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"agent_usage","pane_id":"p1"}"#.utf8))
    #expect(AgentUsage.apply(event: malformed, to: &table) == false)
    #expect(table["p1"] != nil)
}

@Test func readOnlyCredentialRefusalsReadAsNotices() {
    #expect(LeaseText.noticeText(for: "read-only credential: 'write' scope required for send_input_as") == "Read-only: this credential cannot type (no write scope).")
    #expect(LeaseText.noticeText(for: "pane keyboard is held by bob (pane-2)") == "Read-only: keyboard held by bob. ⇧⌘T to take it.")
}

@Test func workspaceCredentialsOnlyFallbackForMissingKeychainItems() throws {
    let locator = WorkspaceLocator(workspaceURL: URL(fileURLWithPath: "/tmp/test-vault-errors"))
    let missing = try DaemonIPCClient.clientToken(for: locator, environment: [:], workspaceCredential: { _ in
        try CredentialStore.decodedToken(status: errSecItemNotFound, data: nil)
    })
    #expect(missing == nil)
    let failures: [(OSStatus, Data?)] = [
        (errSecInteractionNotAllowed, nil), (errSecAuthFailed, nil), (errSecNotAvailable, nil),
        (errSecSuccess, nil), (errSecSuccess, Data()), (errSecSuccess, Data([0xff])),
        (errSecSuccess, Data("invalid\ntoken".utf8))
    ]
    for (status, value) in failures {
        #expect(throws: DaemonClientError.self) {
            _ = try DaemonIPCClient.clientToken(for: locator, environment: [:], workspaceCredential: { _ in
                try CredentialStore.decodedToken(status: status, data: value)
            })
        }
    }
}

@Test func credentialStoreRoundTripsPerWorkspace() throws {
    let workspace = URL(fileURLWithPath: "/tmp/sgian-credential-test-\(UUID().uuidString)")
    defer { CredentialStore.save(nil, for: workspace) }
    #expect(try CredentialStore.load(for: workspace) == nil)
    guard CredentialStore.save("sgc_test_token", for: workspace) else {
        // A headless test runner without a login Keychain cannot store items;
        // that is the runner's limitation, not a regression.
        return
    }
    #expect(try CredentialStore.load(for: workspace) == "sgc_test_token")
    #expect(CredentialStore.save("sgc_second", for: workspace))
    #expect(try CredentialStore.load(for: workspace) == "sgc_second", "save replaces")
    #expect(CredentialStore.save("   ", for: workspace))
    #expect(try CredentialStore.load(for: workspace) == nil, "blank removes")
}

@Test func projectNotesDecodeAndRenderForTheBoard() throws {
    let listing = try JSONDecoder().decode(JSONValue.self, from: Data(#"""
    {"format":"sgian.notes.v1","project":"feature","total":2,"notes":[
      {"file":"2026-10-09-flaky-auth-test.md","title":"Flaky auth test","evidence":"daemon","holder":"craig@mac","pane":"pane-1","written_at_ms":1791633600000,"hash":"aa","body":"never shown","tricks":{"invisible":1}},
      {"file":"2020-01-01-raw.md","title":"2020-01-01-raw","evidence":"file","hash":"bb","body":"x"},
      {"title":"dropped"},
      "junk"]}
    """#.utf8))
    let notes = ProjectNote.list(from: listing)
    #expect(notes.map(\.file) == ["2026-10-09-flaky-auth-test.md", "2020-01-01-raw.md"])
    #expect(notes[0].holder == "craig@mac")
    #expect(notes[0].guarded)
    #expect(notes[0].line == "Flaky auth test — craig@mac · 2026-10-10 ⚠")
    #expect(notes[1].evidence == "file")
    #expect(notes[1].holder == nil)
    #expect(notes[1].line == "2020-01-01-raw — file · –")
    #expect(ProjectBoard.noteLines(notes) == [
        "2 notes · 1 hid text",
        "Flaky auth test — craig@mac · 2026-10-10 ⚠",
        "2020-01-01-raw — file · –",
    ])
    #expect(ProjectBoard.noteLines([]).isEmpty)
    #expect(ProjectBoard.noteLines(notes, limit: 1).count == 2)

    let changed = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"project_notes_changed","project":"feature","file":"a.md","hash":"aa"}"#.utf8))
    #expect(ProjectNote.changedProject(event: changed) == "feature")
    let malformed = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"project_notes_changed"}"#.utf8))
    #expect(ProjectNote.changedProject(event: malformed) == nil)
}

@Test func savedMachinesLoadFromGlobalConfigAndResolveTunnelPaths() throws {
    let root = FileManager.default.temporaryDirectory
        .appendingPathComponent("sgian-machines-test-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: root) }

    #expect(WorkspaceLocator.loadSavedMachines(appSupportURL: root).isEmpty)

    let configJSON = #"""
    {
      "machines": [
        {
          "name": "devbox",
          "host": "ubuntu@10.0.1.5",
          "port": 2222,
          "workspace": "/srv/repo"
        },
        {
          "name": "winbox",
          "transport": "ssh",
          "host": "dev@10.0.1.9",
          "workspace": "C:\\Users\\dev\\repo",
          "token_file": "/custom/winbox.token"
        }
      ]
    }
    """#
    try Data(configJSON.utf8).write(to: root.appendingPathComponent("config.json"))

    let machines = WorkspaceLocator.loadSavedMachines(appSupportURL: root)
    #expect(machines.count == 2)
    #expect(machines[0].name == "devbox")
    #expect(machines[0].transport == "ssh")
    #expect(machines[0].displaySubtitle == "ubuntu@10.0.1.5:2222 · /srv/repo")

    let defaultLocator = WorkspaceLocator(machine: machines[0], appSupportURL: root)
    #expect(defaultLocator.workspaceKey == "machine:devbox")
    let expectedID = "2ad0a95e4a5188b00c65084e9a5b5e2a65314a320179ea32260a3a8371654484"
    #expect(machines[0].destinationID == expectedID)
    #expect(defaultLocator.socketURL.path.utf8.count < 104)
    // The final NUL also occupies one byte of Darwin's 104-byte sun_path.
    func socket(_ account: String) -> URL {
        let app = URL(fileURLWithPath: "/Users/\(account)/Library/Application Support/Sgian")
        return WorkspaceLocator(machine: machines[0], appSupportURL: app).socketURL
    }
    let fits = socket("abcdefghijklmno")
    #expect(fits.path.utf8.count == 103)
    #expect(fits.path.hasSuffix("/runtime/m-\(expectedID.prefix(24))/daemon.sock"))
    let shortened = socket("abcdefghijklmnop")
    #expect(shortened.path.utf8.count < 104)
    #expect(shortened.deletingLastPathComponent().lastPathComponent == "sgian-d31b994ee9d74cddc252c667")
    #expect(shortened != socket("abcdefghijklmnoé"))
    #expect(defaultLocator.tokenURL.path == root.appendingPathComponent("machines/\(expectedID).token").path)
    let moved = SavedMachine(name: "devbox", host: "other", port: 2222, workspace: "/srv/repo")
    let movedLocator = WorkspaceLocator(machine: moved, appSupportURL: root)
    #expect(movedLocator.socketURL != defaultLocator.socketURL)
    #expect(movedLocator.tokenURL != defaultLocator.tokenURL)
    #expect(moved.credentialAccount != machines[0].credentialAccount)
    #expect(moved.id != machines[0].id)
    #expect(WorkspaceModel.canApplyMachineProbe(machines[0], saved: machines, active: machines[1]))
    #expect(!WorkspaceModel.canApplyMachineProbe(machines[0], saved: [moved], active: nil))
    #expect(!WorkspaceModel.canApplyMachineProbe(machines[0], saved: machines, active: machines[0]))
    let customLocator = WorkspaceLocator(machine: machines[1], appSupportURL: root)
    #expect(customLocator.tokenURL.path == "/custom/winbox.token")
}

@Test func backgroundSummaryClearsWhenTheTunnelSocketDisappears() async throws {
    let socket = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    try Data().write(to: socket)
    defer { try? FileManager.default.removeItem(at: socket) }
    let payload = Data(#"{"panes":[{"id":"pane-1","title":"term","kind":"shell","created_at_ms":1}],"cwd":"/tmp"}"#.utf8)
    let snapshot = try JSONDecoder.ipc.decode(WorkspaceSnapshot.self, from: payload)
    var row = await MachineSummary.probe(socket: socket) { snapshot }
    #expect(row.connected && row.paneCount == 1)
    row = await MachineSummary.probe(socket: socket) {
        try FileManager.default.removeItem(at: socket)
        return snapshot
    }
    #expect(row == MachineSummary(connected: false))
    let idle = await MachineSummary.probe(socket: socket) {
        Issue.record("A missing socket should never initiate a connection")
        return snapshot
    }
    #expect(idle == MachineSummary(connected: false))
}

@Test func backgroundSummariesNeverForwardTheSelectedCredential() throws {
    let root = FileManager.default.temporaryDirectory
    let active = WorkspaceLocator(machine: SavedMachine(name: "a", host: "first", workspace: "/one"), appSupportURL: root)
    let other = WorkspaceLocator(machine: SavedMachine(name: "b", host: "second", workspace: "/two"), appSupportURL: root)
    let environment = ["SGIAN_CLIENT_TOKEN": "selected"]
    let selected = try DaemonIPCClient.clientToken(for: active, environment: environment, machineCredential: { _, _ in nil })
    #expect(selected == "selected")
    let summary = try DaemonIPCClient.clientToken(for: other, backgroundProbe: true, environment: environment, machineCredential: { machine, _ in
        machine.name == "b" ? "other" : nil
    })
    #expect(summary == "other")
    let fileEnv = ["SGIAN_CLIENT_TOKEN_FILE": root.appendingPathComponent(UUID().uuidString).path]
    let skipped = try DaemonIPCClient.clientToken(for: other, backgroundProbe: true, environment: fileEnv, machineCredential: { _, _ in nil })
    #expect(skipped == nil)
    #expect(throws: DaemonClientError.self) {
        _ = try DaemonIPCClient.clientToken(for: active, environment: fileEnv, machineCredential: { _, _ in "fallback" })
    }
}

@Test func tokenReadsRequireBoundedPrivateRegularFiles() throws {
    let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
    try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: root) }
    let file = root.appendingPathComponent("test.token")
    let link = root.appendingPathComponent("link")
    try Data("sample\n".utf8).write(to: file)
    try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: file.path)
    #expect(try CredentialStore.readToken(at: file) == "sample")
    try FileManager.default.createSymbolicLink(at: link, withDestinationURL: file)
    #expect(throws: DaemonClientError.self) { try CredentialStore.readToken(at: link) }
    #expect(throws: DaemonClientError.self) { try CredentialStore.readToken(at: root) }
    try FileManager.default.setAttributes([.posixPermissions: 0o644], ofItemAtPath: file.path)
    #expect(throws: DaemonClientError.self) { try CredentialStore.readToken(at: file) }
    for data in [Data(), Data(repeating: 65, count: 4099)] {
        try data.write(to: file)
        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: file.path)
        #expect(throws: DaemonClientError.self) { try CredentialStore.readToken(at: file) }
    }
}

@Test func agentStateCarriesAProgramsOwnReport() throws {
    var states: [String: AgentPaneInfo] = [:]
    let sent = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"agent_state","pane_id":"p1","agent":"deploy","attention":"needs_input","unattended":false,"status":{"state":"blocked","kind":"permission","msg":"Apply 3 changes?","title":"Deploy"}}"#.utf8))
    #expect(AgentPaneInfo.apply(event: sent, to: &states))
    let note = try #require(states["p1"]?.status)
    #expect(note == AgentStatusNote(state: "blocked", kind: "permission", msg: "Apply 3 changes?", title: "Deploy"))
    #expect(note.line == "Deploy: Apply 3 changes?")
    // The next event without it clears it: each event replaces the entry.
    let cleared = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"agent_state","pane_id":"p1","agent":null,"attention":null}"#.utf8))
    #expect(AgentPaneInfo.apply(event: cleared, to: &states))
    #expect(states["p1"]?.status == nil)
    // The bootstrap map decodes it too, and a note without a state is dropped.
    let boot = try JSONDecoder().decode(AgentPaneInfo.self, from: Data(#"{"agent":"build","attention":"working","status":{"state":"working","msg":"Compiling"}}"#.utf8))
    #expect(boot.status?.line == "Compiling")
    #expect(AgentStatusNote(json: try JSONDecoder().decode(JSONValue.self, from: Data(#"{"msg":"x"}"#.utf8))) == nil)
    #expect(AgentStatusNote(state: "done").line == nil)
}

@Test func programProgressIsAWholePercentWhileBusy() throws {
    func event(_ status: String) throws -> AgentStatusNote? {
        var states: [String: AgentPaneInfo] = [:]
        let text = #"{"event":"agent_state","pane_id":"p1","agent":"build","attention":"working","status":"# + status + "}"
        let sent = try JSONDecoder().decode(JSONValue.self, from: Data(text.utf8))
        #expect(AgentPaneInfo.apply(event: sent, to: &states))
        return states["p1"]?.status
    }
    #expect(try event(#"{"state":"working","progress":40}"#)?.progress == 40)
    #expect(try event(#"{"state":"working","progress":40}"#)?.progressText == "40%")
    #expect(try event(#"{"state":"blocked","progress":0}"#)?.progress == 0)
    for bad in ["101", "-1", "4.5", "\"40\"", "null"] {
        #expect(try event(#"{"state":"working","progress":"# + bad + "}")?.progress == nil)
    }
    #expect(try event(#"{"state":"done","progress":50}"#)?.progress == nil)
    // A bad value in the bootstrap map is dropped, not fatal.
    let boot = try JSONDecoder().decode(AgentPaneInfo.self, from: Data(#"{"agent":"build","attention":"working","status":{"state":"working","msg":"Linking","progress":4.5}}"#.utf8))
    #expect(boot.status?.line == "Linking")
    #expect(boot.status?.progress == nil)
    let good = try JSONDecoder().decode(AgentPaneInfo.self, from: Data(#"{"agent":"build","attention":"working","status":{"state":"working","progress":75}}"#.utf8))
    #expect(good.status?.progress == 75)
}

@Test func promptQueueDecodesFoldsEventsAndDropsQueuedBubbles() throws {
    let json = #"{"panes":[],"cwd":"/w","agent_queues":{"p1":[{"id":"q1","text":"first"},{"id":"q2","text":"second","message_id":"m-2"},{"text":"no id"},7],"p2":[]}}"#
    let snapshot = try JSONDecoder().decode(WorkspaceSnapshot.self, from: Data(json.utf8))
    #expect(snapshot.agentQueues["p1"] == [
        QueuedPrompt(id: "q1", text: "first", messageID: nil),
        QueuedPrompt(id: "q2", text: "second", messageID: "m-2"),
    ], "a bad entry does not hide the rest")
    #expect(snapshot.agentQueues["p2"] == nil, "an empty queue is not listed")

    // A snapshot from a daemon without the queue still decodes.
    let old = try JSONDecoder().decode(WorkspaceSnapshot.self, from: Data(#"{"panes":[],"cwd":"/w"}"#.utf8))
    #expect(old.agentQueues.isEmpty)

    // Each event carries the pane's whole queue; an empty one clears it.
    var queues = snapshot.agentQueues
    let shorter = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"agent_queue","pane_id":"p1","queue":[{"id":"q2","text":"second"}]}"#.utf8))
    #expect(QueuedPrompt.apply(event: shorter, to: &queues))
    #expect(queues["p1"]?.map(\.id) == ["q2"])
    let malformed = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"agent_queue","pane_id":"p1"}"#.utf8))
    #expect(QueuedPrompt.apply(event: malformed, to: &queues) == false)
    #expect(queues["p1"]?.count == 1)
    let empty = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"event":"agent_queue","pane_id":"p1","queue":[]}"#.utf8))
    #expect(QueuedPrompt.apply(event: empty, to: &queues))
    #expect(queues["p1"] == nil)

    // A prompt this client showed at once, and the daemon queued, leaves the
    // conversation until the daemon sends it.
    var chat = AgentChatState()
    chat.appendUserMessage("shown early", messageID: "m-2")
    chat.appendUserMessage("sent for real", messageID: "m-3")
    chat.dropQueuedBubbles(snapshot.agentQueues["p1"] ?? [])
    #expect(chat.messages.map(\.text) == ["sent for real"])
    let sent = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"kind":"user_message","text":"shown early","message_id":"m-2","seq":1}"#.utf8))
    chat.apply(sent)
    #expect(chat.messages.map(\.text) == ["sent for real", "shown early"])
}

@Test func interruptedTurnLeavesANoteWhereItStopped() {
    var chat = AgentChatState()
    chat.apply(.object(["kind": .string("turn_complete"), "subtype": .string("success"), "seq": .number(1)]))
    #expect(chat.messages.isEmpty)
    chat.apply(.object(["kind": .string("turn_complete"), "subtype": .string("interrupted"), "seq": .number(2)]))
    #expect(chat.messages.count == 1)
    #expect(chat.messages[0].kind == .note)
    #expect(chat.messages[0].text == "Interrupted")
}

@Test func agentTextRendersInlineMarkdownAndOpensOnlyWebLinks() {
    let file = AgentMarkdown.inline("Created [allowed.txt](file:///tmp/allowed.txt).")
    #expect(String(file.characters) == "Created allowed.txt.")
    #expect(file.runs.allSatisfy { $0.link == nil })

    let web = AgentMarkdown.inline("See [the docs](https://example.com/a) and `code`.")
    #expect(String(web.characters) == "See the docs and code.")
    #expect(web.runs.compactMap(\.link).map(\.absoluteString) == ["https://example.com/a"])

    let custom = AgentMarkdown.inline("[open](someapp://do-it)")
    #expect(custom.runs.allSatisfy { $0.link == nil })

    // Line breaks and text that only looks like Markdown survive.
    let plain = AgentMarkdown.inline("one\n\ntwo snake_case_name 2 * 3")
    #expect(String(plain.characters) == "one\n\ntwo snake_case_name 2 * 3")
}

@Test func leaseCarriesTheReasonAndNamesAnMcpAgent() throws {
    var leases: [String: LeaseInfo] = [:]
    let taken = try JSONDecoder().decode(JSONValue.self, from: Data(#"""
    {"pane_id":"pane-1","transition":"taken","holder":"mcp:claude-code","since_ms":7,"why":" run the test suite "}
    """#.utf8))
    #expect(LeaseInfo.apply(event: taken, to: &leases))
    let lease = try #require(leases["pane-1"])
    #expect(lease.why == "run the test suite")
    #expect(lease.summary(mine: false) == "Keyboard held by the agent claude-code (over MCP): run the test suite")
    #expect(lease.summary(mine: true) == "You hold this pane's keyboard")
    #expect(LeaseInfo(holder: "bob").summary(mine: false) == "Keyboard held by bob")
    #expect(LeaseInfo(holder: "bob", why: "  ").why == nil)
    #expect(LeaseInfo(holder: nil).summary(mine: false) == "")

    // The same field decodes from a snapshot's lease, and is optional.
    let decoded = try JSONDecoder().decode(LeaseInfo.self, from: Data(#"{"holder":"bob","since_ms":1,"why":"deploying"}"#.utf8))
    #expect(decoded.summary(mine: false) == "Keyboard held by bob: deploying")
    let old = try JSONDecoder().decode(LeaseInfo.self, from: Data(#"{"holder":"bob","since_ms":1}"#.utf8))
    #expect(old.why == nil)

    let label = SidebarAccessibility.paneRowLabel(
        pane: Pane(id: "pane-1", title: "build", kind: .shell, createdAtMs: 0),
        runtime: .live,
        attention: nil,
        spec: nil,
        leaseHolder: lease.holder,
        leaseSummary: lease.summary(mine: false)
    )
    #expect(label.contains("Keyboard held by the agent claude-code (over MCP): run the test suite"))
}

@Test func credentialBindingUsesHelloBeforeAgentActions() async throws {
    let binding = ConnectionIdentity(credentialed: true, identity: .object(["holder": .string("remote")]))
    let holder = try await binding.resolveHolder { throw DaemonClientError.invalidResponse }
    let request = LeaseInfo.agentRequest("interrupt_agent", paneID: "pane-1", holder: try #require(holder), lease: nil)
    #expect(request["holder"] == .string("remote"))

    let local = ConnectionIdentity(credentialed: false, identity: nil)
    let unbound = try await local.resolveHolder { throw DaemonClientError.invalidResponse }
    #expect(unbound == nil)
}

@Test func credentialBindingWaitsForLegacyIdentityAndFailsClosed() async throws {
    let legacy = ConnectionIdentity(credentialed: true, identity: nil)
    let holder = try await legacy.resolveHolder {
        await Task.yield()
        return .object(["holder": .string("legacy")])
    }
    #expect(holder == "legacy")
    await #expect(throws: DaemonClientError.self) {
        try await legacy.resolveHolder { throw DaemonClientError.invalidResponse }
    }
    for identity in [JSONValue.object([:]), .object(["root": .bool(true)]),
                     .object(["holder": .string("invalid holder")])] {
        let invalid = ConnectionIdentity(credentialed: true, identity: identity)
        await #expect(throws: DaemonClientError.self) {
            try await invalid.resolveHolder { .object(["holder": .string("substitute")]) }
        }
    }
}

@Test @MainActor func delayedIdentityCannotReplaceCurrentSubscription() async {
    let root = FileManager.default.temporaryDirectory
    let old = DaemonIPCClient(locator: WorkspaceLocator(workspaceURL: root))
    let current = DaemonIPCClient(locator: WorkspaceLocator(workspaceURL: root))
    let oldGeneration = UUID()
    let generation = UUID()
    let delayedIdentity = Task { @MainActor in (old, oldGeneration) }
    let installed = (client: current, generation: generation)
    let (replyClient, replyGeneration) = await delayedIdentity.value
    #expect(!WorkspaceModel.canSubscribe(replyClient, replyGeneration, currentClient: installed.client, currentGeneration: installed.generation))
    #expect(!WorkspaceModel.canSubscribe(old, generation, currentClient: current, currentGeneration: generation))
    #expect(!WorkspaceModel.canSubscribe(current, oldGeneration, currentClient: current, currentGeneration: generation))
    #expect(WorkspaceModel.canSubscribe(current, generation, currentClient: current, currentGeneration: generation))
}
