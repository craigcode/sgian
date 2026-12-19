import Foundation

/// What the Review window needs from the workspace around it. Closures, so a
/// test can stand in for the daemon and the panes.
@MainActor
struct ReviewHost {
    /// One daemon request; its `result`.
    var call: ([String: JSONValue]) async throws -> JSONValue
    /// The open panes, in order.
    var panes: () -> [Pane]
    var activePaneID: () -> String?
    /// Open a pane working in `path` and select it.
    var startPane: (_ path: String, _ kind: PaneKind, _ title: String) async throws -> Void
    /// Put text in front of a pane's agent; throws when it cannot.
    var deliver: (_ text: String, _ paneID: String) throws -> ReviewDelivery
    /// Select a pane and give it the keyboard.
    var focusPane: (_ paneID: String) -> Void
    /// Close the Review window.
    var dismiss: () -> Void
}

enum ReviewDelivery: Equatable {
    /// Sent to a chat agent.
    case sent
    /// Left in a chat agent's draft, because a turn is running.
    case drafted
    /// Pasted at a terminal's prompt, not submitted.
    case pasted
}

/// State and actions of the Review window: the workspace's git worktrees,
/// the changes in one of them, its checkpoints, and line comments for an
/// agent (docs/design/worktrees-diff-checkpoints.md). Mirrors the web
/// client's controller in ui/src/review.js.
@MainActor
final class ReviewModel: ObservableObject {
    @Published private(set) var worktrees: [WorktreeEntry]?
    /// A managed worktree's name, or nil for the workspace's own checkout.
    @Published private(set) var target: String?
    @Published private(set) var scope: ReviewScope = .uncommitted
    @Published private(set) var diff: DiffResult?
    /// Parsed patch per file path.
    @Published private(set) var patches: [String: [DiffLine]] = [:]
    @Published private(set) var selectedPath: String?
    @Published private(set) var checkpoints: [Checkpoint] = []
    @Published private(set) var loading = false
    /// The action in flight; one runs at a time.
    @Published private(set) var busy: String?
    @Published var error = ""
    @Published var notice = ""
    /// Comments not yet sent. They outlive the window, so closing it to look
    /// at something loses nothing.
    @Published private(set) var comments: [ReviewComment] = []

    private let host: ReviewHost
    /// Bumped whenever what is being looked at changes, so an answer for the
    /// previous worktree or scope cannot land on the current one.
    private var generation = 0

    init(host: ReviewHost) {
        self.host = host
    }

    // MARK: Reading

    var selectedWorktree: WorktreeEntry? {
        worktrees?.first { target == nil ? !$0.managed : ($0.managed && $0.name == target) }
    }

    var managedWorktrees: [WorktreeEntry] { (worktrees ?? []).filter(\.managed) }

    /// The comments written in the worktree being looked at, in reading order.
    var currentComments: [ReviewComment] { ReviewText.sorted(comments.filter { $0.target == target }) }

    func comment(at path: String, _ anchor: CommentAnchor) -> ReviewComment? {
        comments.first { $0.target == target && $0.isAt(path: path, anchor: anchor) }
    }

    func sendTargets() -> SendTargets {
        SendTargets(worktrees: worktrees ?? [], target: target, panes: host.panes(), activePaneID: host.activePaneID())
    }

    // MARK: Loading

    private var targetFields: [String: JSONValue] {
        target.map { ["target": .object(["worktree": .string($0)])] } ?? [:]
    }

    private func call<T: Decodable>(_ command: String, _ fields: [String: JSONValue] = [:], as type: T.Type) async throws -> T {
        var request = fields
        request["command"] = .string(command)
        let result = try await host.call(request)
        return try JSONDecoder.ipc.decode(T.self, from: JSONEncoder.ipc.encode(result))
    }

    private func diffFields(path: String? = nil) -> [String: JSONValue] {
        var fields = targetFields.merging(scope.requestFields) { $1 }
        if let path { fields["path"] = .string(path) }
        return fields
    }

    private func loadWorktrees() async throws {
        let listed = try await call("worktree_list", as: WorktreeListing.self)
        worktrees = listed.worktrees
        // Comments in a worktree that is gone have nowhere to go.
        let live = Set(listed.worktrees.filter(\.managed).compactMap(\.name))
        comments.removeAll { $0.target.map { !live.contains($0) } ?? false }
        if let target, !live.contains(target) {
            self.target = nil
            scope = .uncommitted
        }
    }

    private func loadChanges(_ current: Int) async throws {
        async let listed = call("checkpoint_list", targetFields, as: CheckpointListing.self)
        async let changes = call("git_diff", diffFields(), as: DiffResult.self)
        let (checkpointList, newDiff) = try await (listed, changes)
        guard current == generation else { return }
        checkpoints = checkpointList.checkpoints
        diff = newDiff
        patches = ReviewPatch.byPath(newDiff)
        if !newDiff.files.contains(where: { $0.path == selectedPath }) {
            selectedPath = newDiff.files.first?.path
        }
        if let selectedPath { await loadPatch(selectedPath) }
    }

    /// Reload the listing and the changes; `keepMessage` leaves an action's
    /// result showing.
    func refresh(keepMessage: Bool = false, chooseTarget: Bool = false) async {
        generation += 1
        let current = generation
        loading = true
        if !keepMessage {
            error = ""
            notice = ""
        }
        defer { if current == generation { loading = false } }
        do {
            try await loadWorktrees()
            guard current == generation else { return }
            if chooseTarget {
                // Start where the active pane is working.
                let active = host.activePaneID()
                target = worktrees?.first { $0.managed && active != nil && ($0.panes ?? []).contains(active!) }?.name
            }
            try await loadChanges(current)
        } catch {
            guard current == generation else { return }
            self.error = error.localizedDescription
            diff = nil
            patches = [:]
            checkpoints = []
        }
    }

    /// Fetch one file's patch when the combined patch was cut before it.
    private func loadPatch(_ path: String) async {
        guard diff?.truncated == true, patches[path] == nil else { return }
        let current = generation
        do {
            let single = try await call("git_diff", diffFields(path: path), as: DiffResult.self)
            guard current == generation else { return }
            var lines = ReviewPatch.parse(single.patch).flatMap(\.lines)
            if single.truncated {
                lines.append(DiffLine(kind: .meta, oldLine: nil, newLine: nil,
                                      text: "The rest of this file's changes are too large to show."))
            }
            patches[path] = lines
        } catch {
            guard current == generation else { return }
            self.error = error.localizedDescription
        }
    }

    /// Opening the window: start where the active pane works, on its
    /// uncommitted changes.
    func open() async {
        scope = .uncommitted
        selectedPath = nil
        worktrees = nil
        diff = nil
        patches = [:]
        checkpoints = []
        busy = nil
        await refresh(chooseTarget: true)
    }

    /// The window closed: drop answers still on their way.
    func closed() {
        generation += 1
        loading = false
    }

    /// A different workspace: nothing here applies to it.
    func reset() {
        generation += 1
        worktrees = nil
        target = nil
        scope = .uncommitted
        diff = nil
        patches = [:]
        selectedPath = nil
        checkpoints = []
        loading = false
        busy = nil
        error = ""
        notice = ""
        comments = []
    }

    func setTarget(_ name: String?) async {
        guard busy == nil, target != name else { return }
        target = name
        // Checkpoint numbers belong to one worktree.
        if scope.isCheckpoint { scope = .uncommitted }
        diff = nil
        patches = [:]
        checkpoints = []
        selectedPath = nil
        await refresh()
    }

    func setScope(_ scope: ReviewScope) async {
        guard self.scope != scope else { return }
        self.scope = scope
        diff = nil
        patches = [:]
        await refresh()
    }

    func selectFile(_ path: String) async {
        selectedPath = path
        await loadPatch(path)
    }

    // MARK: Actions

    /// Run one action, then reload. True when it succeeded.
    @discardableResult
    private func act(_ name: String, _ action: () async throws -> String) async -> Bool {
        guard busy == nil else { return false }
        busy = name
        error = ""
        notice = ""
        var succeeded = false
        do {
            notice = try await action()
            succeeded = true
        } catch {
            self.error = error.localizedDescription
        }
        busy = nil
        await refresh(keepMessage: true)
        return succeeded
    }

    /// Create a worktree; with `start`, open a pane in it and close the window.
    @discardableResult
    func createWorktree(name: String, base: String = "", start: PaneKind? = nil) async -> Bool {
        let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let base = base.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return false }
        var dismissAfter = false
        let ok = await act("create") {
            var fields: [String: JSONValue] = ["name": .string(name)]
            if !base.isEmpty { fields["base"] = .string(base) }
            let created = try await call("worktree_create", fields, as: WorktreeCreated.self)
            let createdName = created.name ?? name
            target = createdName
            scope = .uncommitted
            if let start {
                try await host.startPane(created.path, start, createdName)
                dismissAfter = true
                return ""
            }
            let skipped = created.skipped?.count ?? 0
            let note = skipped == 0 ? "" :
                " \(skipped) file\(skipped == 1 ? "" : "s") in .worktreeinclude could not be copied."
            return "Created \(createdName) on branch \(created.branch ?? createdName).\(note)"
        }
        if dismissAfter { host.dismiss() }
        return ok
    }

    func startPane(in worktree: WorktreeEntry, kind: PaneKind) async {
        var dismissAfter = false
        await act("start") {
            try await host.startPane(worktree.path, kind, worktree.name ?? (worktree.branch ?? "worktree"))
            dismissAfter = true
            return ""
        }
        if dismissAfter { host.dismiss() }
    }

    func removeWorktree(_ worktree: WorktreeEntry) async {
        guard let name = worktree.name else { return }
        await act("remove") {
            // `force` covers closing panes and discarding changes alike, and
            // an agent may have been working since the list was read. Only go
            // ahead with what the confirmation named.
            let cost = ReviewText.removalCost(worktree)
            let listed = try await call("worktree_list", as: WorktreeListing.self)
            if let now = listed.worktrees.first(where: { $0.managed && $0.name == name }),
               ReviewText.removalCost(now) != cost
            {
                throw ReviewError("\(name) changed since this list was read, so it was not removed. Check it and try again.")
            }
            let removed = try await call("worktree_remove", [
                "name": .string(name),
                "force": .bool(!cost.isEmpty),
                "delete_branch": .bool(true),
            ], as: WorktreeRemoved.self)
            var message = "Removed \(name)."
            if let kept = removed.branchKept { message += " Its branch \(removed.branch ?? name) was kept: \(kept)" }
            return message
        }
    }

    func createCheckpoint() async {
        await act("checkpoint") {
            var fields = targetFields
            fields["label"] = .string("from the review window")
            let created = try await call("checkpoint_create", fields, as: CheckpointCreated.self)
            return created.unchanged ? "Nothing has changed since checkpoint \(created.id)." : "Saved checkpoint \(created.id)."
        }
    }

    func restoreCheckpoint(_ id: UInt64) async {
        await act("restore") {
            var fields = targetFields
            fields["id"] = .string(String(id))
            let restored = try await call("checkpoint_restore", fields, as: CheckpointRestored.self)
            scope = .uncommitted
            return "Restored checkpoint \(id). To undo this, restore checkpoint \(restored.undo.id)."
        }
    }

    // MARK: Comments

    /// Add a comment on `path` at `anchor`, or replace the one already there.
    /// An empty body removes it.
    func saveComment(path: String, anchor: CommentAnchor, code: String, body: String) {
        let index = comments.firstIndex { $0.target == target && $0.isAt(path: path, anchor: anchor) }
        if body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            if let index { comments.remove(at: index) }
        } else if let index {
            comments[index].body = body
        } else {
            comments.append(ReviewComment(target: target, path: path, anchor: anchor, code: code, body: body))
        }
    }

    func deleteComment(_ id: UUID) {
        comments.removeAll { $0.id == id }
    }

    func clearComments() {
        comments.removeAll { $0.target == target }
    }

    /// Send this worktree's comments to `paneID`, then close the window on
    /// that pane. The comments are kept if delivery fails.
    @discardableResult
    func sendComments(to paneID: String) -> Bool {
        let sending = currentComments
        guard !sending.isEmpty else { return false }
        error = ""
        notice = ""
        do {
            _ = try host.deliver(ReviewText.message(for: sending, target: target), paneID)
        } catch {
            self.error = error.localizedDescription
            return false
        }
        let sent = Set(sending.map(\.id))
        comments.removeAll { sent.contains($0.id) }
        host.dismiss()
        host.focusPane(paneID)
        return true
    }
}

struct ReviewError: LocalizedError {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}
