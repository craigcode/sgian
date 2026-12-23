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
    /// Where the worktree's branch stands; nil until read, or when it cannot be.
    @Published private(set) var branch: BranchStatus?
    @Published private(set) var pullRequest: PullRequestState = .unknown
    @Published private(set) var pullRequestLoading = false
    @Published private(set) var pullRequestError = ""
    /// A failed check's log, shown in place of the diff.
    @Published private(set) var checkLog: CheckLogEntry?
    /// A setup script waiting to be read and approved, shown in place of the diff.
    @Published private(set) var pendingSetup: SetupApproval?

    private let host: ReviewHost
    /// Bumped whenever what is being looked at changes, so an answer for the
    /// previous worktree or scope cannot land on the current one.
    private var generation = 0
    /// The same for pull request answers, which come from `gh` and are slow.
    private var pullRequestGeneration = 0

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
        // Only the branch controls need it; the diff stands without it.
        async let standing = try? call("git_branch_status", targetFields, as: BranchStatus.self)
        let (checkpointList, newDiff) = try await (listed, changes)
        let newBranch = await standing
        guard current == generation else { return }
        branch = newBranch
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
        pendingSetup = nil
        clearShip()
        await refresh(chooseTarget: true)
        await loadPullRequest()
    }

    /// The window closed: drop answers still on their way.
    func closed() {
        generation += 1
        pullRequestGeneration += 1
        loading = false
        pullRequestLoading = false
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
        pendingSetup = nil
        clearShip()
    }

    private func clearShip() {
        pullRequestGeneration += 1
        branch = nil
        pullRequest = .unknown
        pullRequestLoading = false
        pullRequestError = ""
        checkLog = nil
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
        if pendingSetup?.worktree != name { pendingSetup = nil }
        clearShip()
        await refresh()
        await loadPullRequest()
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
        checkLog = nil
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
            pendingSetup = nil
            let skipped = created.skipped?.count ?? 0
            var message = "Created \(createdName) on branch \(created.branch ?? createdName)."
            if skipped > 0 {
                message += " \(skipped) file\(skipped == 1 ? "" : "s") in .worktreeinclude could not be copied."
            }
            if let setup = created.setup {
                if let waiting = Self.approval(setup, worktree: createdName, path: created.path, then: start) {
                    // Nothing runs, and no pane starts, until the person has
                    // read the script and decided.
                    pendingSetup = waiting
                    return message + " Its \(waiting.file) needs your approval before it runs."
                }
                message += " " + Self.setupNote(setup, worktree: createdName)
            }
            if let start {
                try await host.startPane(created.path, start, createdName)
                dismissAfter = true
                return ""
            }
            return message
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

    // MARK: Setup scripts

    /// The approval to show for `setup`, when it is waiting for one.
    private static func approval(_ setup: SetupAnswer, worktree: String, path: String, then: PaneKind?) -> SetupApproval? {
        guard setup.approved == false, let hash = setup.hash, let content = setup.content else { return nil }
        return SetupApproval(worktree: worktree, path: path, file: setup.file ?? ".worktreesetup",
                             hash: hash, content: content, then: then)
    }

    /// A started script or a setup problem, in words.
    private static func setupNote(_ setup: SetupAnswer, worktree: String) -> String {
        if let error = setup.error { return "Setup did not run: \(error)" }
        if setup.paneID != nil { return "Its \(setup.file ?? ".worktreesetup") is running in the pane setup \(worktree)." }
        return ""
    }

    /// Run `worktree`'s setup script if its content is approved, else show
    /// it for approval.
    func runSetup(in worktree: WorktreeEntry) async {
        guard let name = worktree.name else { return }
        await runSetup(name: name, path: worktree.path)
    }

    /// Read the script on show again, after it changed.
    func rereadSetup() async {
        guard let waiting = pendingSetup else { return }
        await runSetup(name: waiting.worktree, path: waiting.path, then: waiting.then)
    }

    private func runSetup(name: String, path: String, then: PaneKind? = nil) async {
        await act("setup") {
            let setup = try await call("worktree_setup", ["name": .string(name)], as: SetupAnswer.self)
            if let waiting = Self.approval(setup, worktree: name, path: path, then: then) {
                pendingSetup = waiting
                return "Read \(waiting.file) before approving it."
            }
            pendingSetup = nil
            return Self.setupNote(setup, worktree: name)
        }
    }

    /// Approve the script on show, exactly as read, and run it; then start
    /// the pane that was waiting for it.
    func approveSetup() async {
        guard let waiting = pendingSetup else { return }
        var dismissAfter = false
        await act("setup") {
            let setup = try await call("worktree_setup", [
                "name": .string(waiting.worktree),
                "approve": .string(waiting.hash),
            ], as: SetupAnswer.self)
            pendingSetup = nil
            let note = Self.setupNote(setup, worktree: waiting.worktree)
            if let then = waiting.then {
                try await host.startPane(waiting.path, then, waiting.worktree)
                dismissAfter = true
            }
            return note
        }
        if dismissAfter { host.dismiss() }
    }

    /// Leave the script unapproved; start the pane that was waiting for it.
    func skipSetup() async {
        guard let waiting = pendingSetup else { return }
        pendingSetup = nil
        guard let then = waiting.then else {
            notice = "\(waiting.file) was not run. Run setup from the worktree when you want it."
            return
        }
        var dismissAfter = false
        await act("start") {
            try await host.startPane(waiting.path, then, waiting.worktree)
            dismissAfter = true
            return ""
        }
        if dismissAfter { host.dismiss() }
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

    // MARK: Commit, push and pull requests

    /// Read the branch's pull request and its checks through `gh`.
    func loadPullRequest() async {
        pullRequestGeneration += 1
        let current = pullRequestGeneration
        let target = target
        guard branch?.branch != nil else {
            pullRequest = .unknown
            pullRequestLoading = false
            return
        }
        pullRequestLoading = true
        pullRequestError = ""
        defer { if current == pullRequestGeneration { pullRequestLoading = false } }
        do {
            let answer = try await call("pr_status", targetFields, as: PullRequestStatus.self)
            guard current == pullRequestGeneration, self.target == target else { return }
            pullRequest = answer.pullRequest.map { .open($0) } ?? PullRequestState.none
            if let newer = answer.branch { branch = newer }
        } catch {
            guard current == pullRequestGeneration, self.target == target else { return }
            pullRequest = .unknown
            pullRequestError = error.localizedDescription
        }
    }

    /// Commit every change in the worktree (untracked in, ignored out),
    /// with the repository's own hooks.
    @discardableResult
    func commit(message: String) async -> Bool {
        guard !message.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return false }
        return await act("commit") {
            var fields = targetFields
            fields["message"] = .string(message)
            let committed = try await call("git_commit", fields, as: Committed.self)
            let files = "\(committed.files) file\(committed.files == 1 ? "" : "s")"
            return "Committed \(committed.commit.prefix(7)) to \(committed.branch ?? "a detached HEAD"): \(committed.subject) (\(files))."
        }
    }

    /// Push the branch to the same name on its remote. Never forced.
    @discardableResult
    func push() async -> Bool {
        let pushed = await act("push") {
            let result = try await call("git_push", targetFields, as: Pushed.self)
            return "Pushed \(result.branch) to \(result.remote)."
        }
        if pushed { await loadPullRequest() }
        return pushed
    }

    /// Push what the remote lacks, then open a pull request.
    @discardableResult
    func openPullRequest(title: String, body: String, base: String, draft: Bool) async -> Bool {
        let title = title.trimmingCharacters(in: .whitespacesAndNewlines)
        let base = base.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !title.isEmpty else { return false }
        let opened = await act("pr") {
            if branch?.needsPush ?? true {
                _ = try await call("git_push", targetFields, as: Pushed.self)
            }
            var fields = targetFields
            fields["title"] = .string(title)
            fields["body"] = .string(body)
            fields["draft"] = .bool(draft)
            if !base.isEmpty { fields["base"] = .string(base) }
            let created = try await call("pr_create", fields, as: PullRequestCreated.self)
            return "Opened \(created.url)"
        }
        if opened { await loadPullRequest() }
        return opened
    }

    /// Read a failed check's log and show it in place of the diff, for the
    /// person to read before any of it goes to an agent.
    func showCheckLog(_ check: PullRequestCheck) async {
        guard let jobID = check.jobID else { return }
        let target = target
        let entry = CheckLogEntry(check: check)
        checkLog = entry
        var fields = targetFields
        fields["job_id"] = .number(Double(jobID))
        do {
            let log = try await call("pr_check_log", fields, as: CheckLogAnswer.self)
            guard checkLog == entry, self.target == target else { return }
            checkLog = CheckLogEntry(check: check, text: log.text, truncated: log.truncated, loading: false)
        } catch {
            guard checkLog == entry, self.target == target else { return }
            checkLog = CheckLogEntry(check: check, loading: false, error: error.localizedDescription)
        }
    }

    func closeCheckLog() {
        checkLog = nil
    }

    /// Send the shown log to `paneID`, quoted as the build's output, then
    /// close the window on that pane. The log stays on show if it fails.
    @discardableResult
    func sendCheckLog(to paneID: String) -> Bool {
        guard let log = checkLog, !log.text.isEmpty else { return false }
        var open: PullRequest?
        if case let .open(pr) = pullRequest { open = pr }
        let text = ShipText.checkFailure(log, pullRequest: open, branch: branch?.branch)
        error = ""
        notice = ""
        do {
            _ = try host.deliver(text, paneID)
        } catch {
            self.error = error.localizedDescription
            return false
        }
        checkLog = nil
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
