import Foundation

enum PaneKind: String, Codable, Sendable {
    case shell
    case agent
}

enum PaneRuntimeState: String, Codable, Sendable {
    case live
    case ended
}

enum AgentAttention: String, Codable, Sendable {
    case working
    case needsInput = "needs_input"
    case idle
}

enum AgentBackend: String, Codable, CaseIterable, Identifiable, Sendable {
    case claude
    case droid
    case codex
    case gemini
    case antigravity

    var id: String { rawValue }
    var displayName: String { rawValue.capitalized }
}

struct Pane: Codable, Identifiable, Equatable, Sendable {
    let id: String
    var title: String
    let kind: PaneKind
    let createdAtMs: UInt64

    enum CodingKeys: String, CodingKey {
        case id, title, kind
        case createdAtMs = "created_at_ms"
    }
}

struct AgentPaneSpec: Codable, Equatable, Sendable {
    var backend: AgentBackend = .claude
    var model: String?
}

/// What the program in a pane says about itself (OSC 7501), as the daemon
/// sends it in `status`. The text is the program's own: show it as plain text.
struct AgentStatusNote: Codable, Equatable, Sendable {
    /// `idle`, `working`, `done`, `blocked` or `error`.
    var state: String
    /// `permission`, `question` or `auth`; only with `blocked`.
    var kind: String?
    var msg: String?
    var title: String?
    /// 0 to 100; only with `working` or `blocked`. Nil means busy with no
    /// percentage to report.
    var progress: Int?

    init(state: String, kind: String? = nil, msg: String? = nil, title: String? = nil, progress: Int? = nil) {
        self.state = state
        self.kind = kind
        self.msg = msg
        self.title = title
        self.progress = Self.validProgress(progress, state: state)
    }

    init?(json: JSONValue?) {
        guard let state = json?["state"]?.stringValue, !state.isEmpty else { return nil }
        let number = json?["progress"]?.numberValue
        self.init(
            state: state,
            kind: json?["kind"]?.stringValue,
            msg: json?["msg"]?.stringValue,
            title: json?["title"]?.stringValue,
            progress: number.flatMap { $0 == $0.rounded() && abs($0) <= 1000 ? Int($0) : nil }
        )
    }

    private enum CodingKeys: String, CodingKey {
        case state, kind, msg, title, progress
    }

    /// A bad `progress` is dropped rather than failing the whole snapshot.
    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        self.init(
            state: try container.decode(String.self, forKey: .state),
            kind: try container.decodeIfPresent(String.self, forKey: .kind),
            msg: try container.decodeIfPresent(String.self, forKey: .msg),
            title: try container.decodeIfPresent(String.self, forKey: .title),
            progress: (try? container.decodeIfPresent(Int.self, forKey: .progress)) ?? nil
        )
    }

    private static func validProgress(_ value: Int?, state: String) -> Int? {
        guard let value, (0...100).contains(value), state == "working" || state == "blocked" else { return nil }
        return value
    }

    /// One line for a sidebar row or a notification: "title: msg", or
    /// whichever of them the program sent. Nil when it sent neither.
    var line: String? {
        let parts = [title, msg].compactMap { $0?.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
        return parts.isEmpty ? nil : parts.joined(separator: ": ")
    }

    /// "40%" when the program reported progress.
    var progressText: String? { progress.map { "\($0)%" } }

    var isError: Bool { state == "error" }
}

struct AgentPaneInfo: Codable, Equatable, Sendable {
    var agent: String?
    var attention: AgentAttention?
    /// The agent's observed permission mode (`auto`, `bypass`, …); nil when unknown.
    var mode: String?
    /// True when tools run without a person approving them (auto / bypass).
    var unattended: Bool?
    /// The program's own report while it decides `attention`; nil otherwise.
    var status: AgentStatusNote?

    init(
        agent: String?, attention: AgentAttention?, mode: String? = nil,
        unattended: Bool? = nil, status: AgentStatusNote? = nil
    ) {
        self.agent = agent
        self.attention = attention
        self.mode = mode
        self.unattended = unattended
        self.status = status
    }

    var isUnattended: Bool { unattended == true }

    /// Modes in which tools run without a person approving them; mirrors the
    /// daemon's list so a client can derive `unattended` from an older
    /// daemon's event that lacks the key.
    static func isUnattendedMode(_ mode: String?) -> Bool {
        switch mode {
        case "auto", "bypass", "bypassPermissions", "dontAsk",
             "yolo", "danger-full-access", "workspace-write", "full-auto", "never":
            true
        default:
            false
        }
    }

    /// Fold one `agent_state` event into the per-pane map: the event replaces
    /// the entry, and `unattended` is derived from `mode` when the daemon did
    /// not send it. False when malformed.
    @discardableResult
    static func apply(event: JSONValue, to states: inout [String: AgentPaneInfo]) -> Bool {
        guard let paneID = event["pane_id"]?.stringValue, !paneID.isEmpty else { return false }
        let mode = event["mode"]?.stringValue
        states[paneID] = AgentPaneInfo(
            agent: event["agent"]?.stringValue,
            attention: event["attention"]?.stringValue.flatMap(AgentAttention.init(rawValue:)),
            mode: mode,
            unattended: event["unattended"]?.boolValue ?? isUnattendedMode(mode),
            status: AgentStatusNote(json: event["status"])
        )
        return true
    }
}

/// A pane's keyboard lease (docs/design/keyboard-lease-and-ledger.md).
/// `holder == nil` means unheld.
struct LeaseInfo: Codable, Equatable, Sendable {
    var holder: String?
    var sinceMs: UInt64?
    var generation: UInt64?
    /// Why the holder took the keyboard, when it said.
    var why: String?

    enum CodingKeys: String, CodingKey {
        case holder, generation
        case sinceMs = "since_ms"
        case why
    }

    init(holder: String?, sinceMs: UInt64? = nil, generation: UInt64? = nil, why: String? = nil) {
        self.holder = holder
        self.sinceMs = sinceMs
        self.generation = generation
        self.why = LeaseInfo.cleaned(why)
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        holder = try container.decodeIfPresent(String.self, forKey: .holder)
        sinceMs = try container.decodeIfPresent(UInt64.self, forKey: .sinceMs)
        generation = try container.decodeIfPresent(UInt64.self, forKey: .generation)
        why = LeaseInfo.cleaned(try? container.decodeIfPresent(String.self, forKey: .why))
    }

    static func agentRequest(
        _ command: String, paneID: String, holder: String, lease: LeaseInfo?,
        fields: [String: JSONValue] = [:]
    ) -> [String: JSONValue] {
        var request = fields
        request["command"] = .string(command)
        request["pane_id"] = .string(paneID)
        request["holder"] = .string(holder)
        if lease?.holder != nil, let generation = lease?.generation, let exact = Double(exactly: generation) {
            request["generation"] = .number(exact)
        }
        return request
    }

    private static func cleaned(_ why: String?) -> String? {
        guard let trimmed = why?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmed.isEmpty else { return nil }
        return trimmed
    }

    /// One line saying who holds the keyboard and, when they said, why. A
    /// holder that starts with `mcp:` is an agent writing through `sgian mcp`
    /// (docs/design/mcp-pane-control.md), and is named as one.
    func summary(mine: Bool) -> String {
        guard let holder else { return "" }
        if mine { return "You hold this pane's keyboard" }
        let who = holder.hasPrefix("mcp:") ? "the agent \(holder.dropFirst(4)) (over MCP)" : holder
        guard let why else { return "Keyboard held by \(who)" }
        return "Keyboard held by \(who): \(why)"
    }

    /// Fold one `lease_state` event into the held-pane map: `taken` records the
    /// holder, `released`/`revoked` clear it. Returns false for a malformed event.
    @discardableResult
    static func apply(event: JSONValue, to leases: inout [String: LeaseInfo]) -> Bool {
        guard let paneID = event["pane_id"]?.stringValue,
              let transition = event["transition"]?.stringValue
        else { return false }
        if transition == "taken", let holder = event["holder"]?.stringValue, !holder.isEmpty {
            leases[paneID] = LeaseInfo(
                holder: holder,
                sinceMs: event["since_ms"]?.numberValue.flatMap { UInt64(exactly: $0) },
                generation: event["generation"]?.numberValue.flatMap { UInt64(exactly: $0) },
                why: event["why"]?.stringValue
            )
        } else {
            leases.removeValue(forKey: paneID)
        }
        return true
    }
}

/// A named group of panes serving one goal (ENHANCEMENTS "projects").
/// `panes` lists member ids in project order; a pane is in at most one.
struct Project: Codable, Equatable, Sendable {
    var name: String
    var goal: String?
    var repo: String?
    var panes: [String]

    init(name: String, goal: String? = nil, repo: String? = nil, panes: [String] = []) {
        self.name = name
        self.goal = goal
        self.repo = repo
        self.panes = panes
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        name = try container.decode(String.self, forKey: .name)
        goal = try container.decodeIfPresent(String.self, forKey: .goal)
        repo = try container.decodeIfPresent(String.self, forKey: .repo)
        panes = try container.decodeIfPresent([String].self, forKey: .panes) ?? []
    }

    enum CodingKeys: String, CodingKey {
        case name, goal, repo, panes
    }

    /// Decode a `projects` table (bootstrap or `projects_changed`), dropping
    /// malformed entries and de-duplicating pane ids.
    static func table(from value: JSONValue?) -> [String: Project] {
        guard let entries = value?.objectValue else { return [:] }
        var table: [String: Project] = [:]
        for (name, entry) in entries {
            guard !name.isEmpty,
                  let data = try? JSONEncoder.ipc.encode(entry),
                  var project = try? JSONDecoder.ipc.decode(Project.self, from: data)
            else { continue }
            var seen = Set<String>()
            project.panes = project.panes.filter { !$0.isEmpty && seen.insert($0).inserted }
            project.name = name
            table[name] = project
        }
        return table
    }

    /// Fold one `projects_changed` event into the table: the daemon sends the
    /// whole table, so this replaces rather than diffs. False when malformed.
    @discardableResult
    static func apply(event: JSONValue, to projects: inout [String: Project]) -> Bool {
        guard event["projects"]?.objectValue != nil else { return false }
        projects = table(from: event["projects"])
        return true
    }
}

/// Output-guard counters (docs/design/keyboard-lease-and-ledger.md §7): the
/// tricks a pane's output used to hide something from a person. Counts only
/// grow for a pane's life.
struct OutputTricks: Codable, Equatable, Sendable {
    var conceal = 0
    var clipboard = 0
    var hyperlinkMismatch = 0
    var stringControls = 0
    var c1Controls = 0
    /// Bidi overrides, zero-width characters and the like in agent-pane text.
    var invisible = 0

    enum CodingKeys: String, CodingKey {
        case conceal, clipboard, invisible
        case hyperlinkMismatch = "hyperlink_mismatch"
        case stringControls = "string_controls"
        case c1Controls = "c1_controls"
    }

    init(conceal: Int = 0, clipboard: Int = 0, hyperlinkMismatch: Int = 0, stringControls: Int = 0, c1Controls: Int = 0, invisible: Int = 0) {
        self.conceal = conceal
        self.clipboard = clipboard
        self.hyperlinkMismatch = hyperlinkMismatch
        self.stringControls = stringControls
        self.c1Controls = c1Controls
        self.invisible = invisible
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        conceal = max(0, try container.decodeIfPresent(Int.self, forKey: .conceal) ?? 0)
        clipboard = max(0, try container.decodeIfPresent(Int.self, forKey: .clipboard) ?? 0)
        hyperlinkMismatch = max(0, try container.decodeIfPresent(Int.self, forKey: .hyperlinkMismatch) ?? 0)
        stringControls = max(0, try container.decodeIfPresent(Int.self, forKey: .stringControls) ?? 0)
        c1Controls = max(0, try container.decodeIfPresent(Int.self, forKey: .c1Controls) ?? 0)
        invisible = max(0, try container.decodeIfPresent(Int.self, forKey: .invisible) ?? 0)
    }

    var total: Int { conceal + clipboard + hyperlinkMismatch + stringControls + c1Controls + invisible }

    /// "2 concealed text, 1 clipboard writes": the non-zero counters in display order.
    var summary: String {
        [
            (conceal, "concealed text"),
            (clipboard, "clipboard writes"),
            (hyperlinkMismatch, "mismatched links"),
            (stringControls, "opaque control strings"),
            (c1Controls, "C1 controls"),
            (invisible, "invisible characters"),
        ]
        .filter { $0.0 > 0 }
        .map { "\($0.0) \($0.1)" }
        .joined(separator: ", ")
    }

    /// Fold one `output_warning` event into the per-pane map (its `total` is
    /// the running count). False when malformed.
    @discardableResult
    static func apply(event: JSONValue, to warnings: inout [String: OutputTricks]) -> Bool {
        guard let paneID = event["pane_id"]?.stringValue, !paneID.isEmpty,
              let total = event["total"],
              let data = try? JSONEncoder.ipc.encode(total),
              let tricks = try? JSONDecoder.ipc.decode(OutputTricks.self, from: data)
        else { return false }
        if tricks.total > 0 {
            warnings[paneID] = tricks
        } else {
            warnings.removeValue(forKey: paneID)
        }
        return true
    }
}

/// One rate-limit window from Claude Code's status line: percent used and
/// when it resets (unix seconds).
struct RateLimitWindow: Codable, Equatable, Sendable {
    var usedPercentage: Int
    var resetsAt: UInt64?

    enum CodingKeys: String, CodingKey {
        case usedPercentage = "used_percentage"
        case resetsAt = "resets_at"
    }

    init(usedPercentage: Int, resetsAt: UInt64? = nil) {
        self.usedPercentage = usedPercentage
        self.resetsAt = resetsAt
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        usedPercentage = min(100, max(0, try container.decodeIfPresent(Int.self, forKey: .usedPercentage) ?? 0))
        resetsAt = try container.decodeIfPresent(UInt64.self, forKey: .resetsAt)
    }
}

/// What the Claude Code session under a pane last said about itself through
/// `sgian ctl statusline`: model, context fill and the account's rate-limit
/// windows. Push from the CLI; `updatedAtMs` says how fresh it is.
struct AgentUsage: Codable, Equatable, Sendable {
    var model: String?
    var contextUsedPercentage: Int?
    var fiveHour: RateLimitWindow?
    var sevenDay: RateLimitWindow?
    var updatedAtMs: UInt64

    enum CodingKeys: String, CodingKey {
        case model
        case contextUsedPercentage = "context_used_percentage"
        case fiveHour = "five_hour"
        case sevenDay = "seven_day"
        case updatedAtMs = "updated_at_ms"
    }

    init(model: String? = nil, contextUsedPercentage: Int? = nil, fiveHour: RateLimitWindow? = nil, sevenDay: RateLimitWindow? = nil, updatedAtMs: UInt64 = 0) {
        self.model = model
        self.contextUsedPercentage = contextUsedPercentage
        self.fiveHour = fiveHour
        self.sevenDay = sevenDay
        self.updatedAtMs = updatedAtMs
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        model = try container.decodeIfPresent(String.self, forKey: .model).flatMap { $0.isEmpty ? nil : $0 }
        contextUsedPercentage = try container.decodeIfPresent(Int.self, forKey: .contextUsedPercentage).map { min(100, max(0, $0)) }
        fiveHour = try container.decodeIfPresent(RateLimitWindow.self, forKey: .fiveHour)
        sevenDay = try container.decodeIfPresent(RateLimitWindow.self, forKey: .sevenDay)
        updatedAtMs = try container.decodeIfPresent(UInt64.self, forKey: .updatedAtMs) ?? 0
    }

    var isEmpty: Bool { model == nil && contextUsedPercentage == nil && fiveHour == nil && sevenDay == nil }

    /// " ↻ 1h10m" until a window resets, or "" when unknown or past.
    static func formatReset(_ resetsAt: UInt64?, now: UInt64) -> String {
        guard let resetsAt, resetsAt > now else { return "" }
        let secs = resetsAt - now
        let h = secs / 3600
        let m = (secs % 3600) / 60
        if h >= 48 { return " ↻ \(h / 24)d" }
        if h > 0 { return " ↻ \(h)h\(String(format: "%02d", m))m" }
        return " ↻ \(m)m"
    }

    /// "Opus · 40% context · 5h 23% ↻ 1h10m · 7d 41%": the same line the
    /// daemon's `ctl agent` prints, so every surface agrees.
    func summary(now: UInt64 = UInt64(Date().timeIntervalSince1970)) -> String {
        var parts = readings(now: now)
        if let model { parts.insert(model, at: 0) }
        return parts.joined(separator: " · ")
    }

    /// The same line with the numbers first and the model last, for a narrow
    /// place that cuts the end off: a long model name must not hide a limit.
    func compactSummary(now: UInt64 = UInt64(Date().timeIntervalSince1970)) -> String {
        var parts = readings(now: now)
        if let model { parts.append(model) }
        return parts.joined(separator: " · ")
    }

    private func readings(now: UInt64) -> [String] {
        var parts: [String] = []
        if let contextUsedPercentage { parts.append("\(contextUsedPercentage)% context") }
        if let fiveHour { parts.append("5h \(fiveHour.usedPercentage)%" + Self.formatReset(fiveHour.resetsAt, now: now)) }
        if let sevenDay { parts.append("7d \(sevenDay.usedPercentage)%" + Self.formatReset(sevenDay.resetsAt, now: now)) }
        return parts
    }

    /// Context fill or the tightest rate-limit window is at or past 80%.
    var isHot: Bool {
        (contextUsedPercentage ?? 0) >= 80 || (fiveHour?.usedPercentage ?? 0) >= 80 || (sevenDay?.usedPercentage ?? 0) >= 80
    }

    /// Fold one `agent_usage` event into the per-pane map. False when malformed.
    @discardableResult
    static func apply(event: JSONValue, to usage: inout [String: AgentUsage]) -> Bool {
        guard let paneID = event["pane_id"]?.stringValue, !paneID.isEmpty,
              let value = event["usage"],
              let data = try? JSONEncoder.ipc.encode(value),
              let decoded = try? JSONDecoder.ipc.decode(AgentUsage.self, from: data)
        else { return false }
        if decoded.isEmpty {
            usage.removeValue(forKey: paneID)
        } else {
            usage[paneID] = decoded
        }
        return true
    }
}

struct PaneSize: Codable, Equatable, Sendable {
    var cols: Int
    var rows: Int
}

struct WorkspaceSnapshot: Codable, Sendable {
    var panes: [Pane]
    var activePaneID: String?
    var cwd: String
    var layout: JSONValue?
    var scrollback: [String: String]
    var sizes: [String: PaneSize]
    var paneStates: [String: PaneRuntimeState]
    var agentStates: [String: AgentPaneInfo]
    var agentEvents: [String: [JSONValue]]
    /// Only panes with omitted history. Zero means no events fit in the snapshot.
    var agentHistoryBefore: [String: UInt64]
    var agentSpecs: [String: AgentPaneSpec]
    /// Held keyboard leases only; absent from pre-lease daemons.
    var leases: [String: LeaseInfo]
    /// Projects by name; absent from pre-project daemons.
    var projects: [String: Project]
    /// Panes whose output hid something; absent from pre-guard daemons.
    var outputWarnings: [String: OutputTricks]
    /// Per-pane usage from Claude Code's status line; absent until reported.
    var agentUsage: [String: AgentUsage]
    /// Prompts waiting for a pane's running turn to end; only panes with any.
    var agentQueues: [String: [QueuedPrompt]]

    enum CodingKeys: String, CodingKey {
        case panes, cwd, layout, scrollback, sizes, leases, projects
        case outputWarnings = "output_warnings"
        case agentUsage = "agent_usage"
        case agentQueues = "agent_queues"
        case activePaneID = "active_pane_id"
        case paneStates = "pane_states"
        case agentStates = "agent_states"
        case agentEvents = "agent_events"
        case agentHistoryBefore = "agent_history_before"
        case agentSpecs = "agent_specs"
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        panes = try container.decode([Pane].self, forKey: .panes)
        activePaneID = try container.decodeIfPresent(String.self, forKey: .activePaneID)
        cwd = try container.decode(String.self, forKey: .cwd)
        layout = try container.decodeIfPresent(JSONValue.self, forKey: .layout)
        scrollback = try container.decodeIfPresent([String: String].self, forKey: .scrollback) ?? [:]
        sizes = try container.decodeIfPresent([String: PaneSize].self, forKey: .sizes) ?? [:]
        paneStates = try container.decodeIfPresent([String: PaneRuntimeState].self, forKey: .paneStates) ?? [:]
        agentStates = try container.decodeIfPresent([String: AgentPaneInfo].self, forKey: .agentStates) ?? [:]
        agentEvents = try container.decodeIfPresent([String: [JSONValue]].self, forKey: .agentEvents) ?? [:]
        agentHistoryBefore = try container.decodeIfPresent([String: UInt64].self, forKey: .agentHistoryBefore) ?? [:]
        agentSpecs = try container.decodeIfPresent([String: AgentPaneSpec].self, forKey: .agentSpecs) ?? [:]
        leases = try container.decodeIfPresent([String: LeaseInfo].self, forKey: .leases) ?? [:]
        projects = Project.table(from: try container.decodeIfPresent(JSONValue.self, forKey: .projects))
        let warnings = try container.decodeIfPresent([String: OutputTricks].self, forKey: .outputWarnings) ?? [:]
        outputWarnings = warnings.filter { $0.value.total > 0 }
        let usage = try container.decodeIfPresent([String: AgentUsage].self, forKey: .agentUsage) ?? [:]
        agentUsage = usage.filter { !$0.value.isEmpty }
        let queues = try container.decodeIfPresent([String: JSONValue].self, forKey: .agentQueues) ?? [:]
        agentQueues = queues.mapValues(QueuedPrompt.list(from:)).filter { !$0.value.isEmpty }
    }
}

/// A prompt sent while an agent pane's turn was running, waiting to be sent
/// as a turn of its own (`agent_queues` in the snapshot, `agent_queue`
/// events).
struct QueuedPrompt: Codable, Equatable, Sendable, Identifiable {
    /// Names the prompt for `remove_queued_agent_message`.
    let id: String
    let text: String
    /// The id this client sent the prompt with, when it was this client's.
    var messageID: String?

    enum CodingKeys: String, CodingKey {
        case id, text
        case messageID = "message_id"
    }

    /// A queue from the wire, oldest first. Entries without an id or text
    /// are dropped, so one bad entry never hides the rest.
    static func list(from value: JSONValue?) -> [QueuedPrompt] {
        (value?.arrayValue ?? []).compactMap { entry in
            guard let id = entry["id"]?.stringValue, !id.isEmpty,
                  let text = entry["text"]?.stringValue
            else { return nil }
            return QueuedPrompt(id: id, text: text, messageID: entry["message_id"]?.stringValue)
        }
    }

    /// Fold one `agent_queue` event into the per-pane map: the event holds
    /// the pane's whole queue. False when malformed.
    @discardableResult
    static func apply(event: JSONValue, to queues: inout [String: [QueuedPrompt]]) -> Bool {
        guard let paneID = event["pane_id"]?.stringValue, !paneID.isEmpty,
              event["queue"]?.arrayValue != nil
        else { return false }
        let queue = list(from: event["queue"])
        if queue.isEmpty {
            queues.removeValue(forKey: paneID)
        } else {
            queues[paneID] = queue
        }
        return true
    }
}

struct CommandOK: Codable, Sendable {
    let ok: Bool
}

struct IPCResponse: Codable, Sendable {
    let ok: Bool
    let result: JSONValue
    let error: String?
}

struct DaemonEvent: Decodable, Sendable {
    let kind: String
    let payload: [String: JSONValue]

    init(from decoder: Decoder) throws {
        let value = try JSONValue(from: decoder)
        guard case var .object(object) = value,
              let kind = object.removeValue(forKey: "event")?.stringValue
        else {
            throw DecodingError.dataCorrupted(
                .init(codingPath: decoder.codingPath, debugDescription: "daemon event is missing its event tag")
            )
        }
        self.kind = kind
        self.payload = object
    }

    subscript(key: String) -> JSONValue? { payload[key] }
}

enum ConnectionStatus: Equatable {
    case disconnected
    case connecting
    case connected
    case failed(String)

    var label: String {
        switch self {
        case .disconnected: "Disconnected"
        case .connecting: "Connecting"
        case .connected: "Connected"
        case .failed: "Connection failed"
        }
    }
}

/// One shared context note as the board shows it
/// (docs/design/shared-context-notes.md): who wrote it, when, and whether
/// the output guard removed hidden text. The body never reaches the board.
struct ProjectNote: Equatable, Sendable {
    var file: String
    var title: String
    /// `daemon` when the daemon wrote it with its front matter, `file` when
    /// something else did.
    var evidence: String
    var holder: String?
    var pane: String?
    var writtenAtMs: Double?
    var hash: String
    var guarded: Bool

    /// Decode a `project_notes` listing (newest first), dropping malformed
    /// entries.
    static func list(from value: JSONValue) -> [ProjectNote] {
        guard let entries = value["notes"]?.arrayValue else { return [] }
        var notes: [ProjectNote] = []
        for entry in entries {
            guard let file = entry["file"]?.stringValue, !file.isEmpty else { continue }
            let title = entry["title"]?.stringValue
            notes.append(ProjectNote(
                file: file,
                title: (title?.isEmpty == false) ? title! : file,
                evidence: entry["evidence"]?.stringValue == "daemon" ? "daemon" : "file",
                holder: entry["holder"]?.stringValue.flatMap { $0.isEmpty ? nil : $0 },
                pane: entry["pane"]?.stringValue.flatMap { $0.isEmpty ? nil : $0 },
                writtenAtMs: entry["written_at_ms"]?.numberValue,
                hash: entry["hash"]?.stringValue ?? "",
                guarded: entry["tricks"]?.objectValue != nil
            ))
        }
        return notes
    }

    /// The project a `project_notes_changed` event names, or nil when
    /// malformed. The event carries a file and a hash, never contents, so
    /// the client re-reads the listing.
    static func changedProject(event: JSONValue) -> String? {
        guard let project = event["project"]?.stringValue, !project.isEmpty else { return nil }
        return project
    }

    /// `YYYY-MM-DD` (UTC) for the daemon's timestamp, "–" when unknown.
    var dateText: String {
        guard let writtenAtMs else { return "–" }
        let date = Date(timeIntervalSince1970: writtenAtMs / 1000)
        return ProjectNote.dateFormatter.string(from: date)
    }

    /// "Flaky auth test — craig@mac · 2026-10-09 ⚠" (⚠ when the guard removed hidden text).
    var line: String {
        "\(title) — \(holder ?? "file") · \(dateText)\(guarded ? " ⚠" : "")"
    }

    private static let dateFormatter: DateFormatter = {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.timeZone = TimeZone(identifier: "UTC")
        formatter.dateFormat = "yyyy-MM-dd"
        return formatter
    }()
}
