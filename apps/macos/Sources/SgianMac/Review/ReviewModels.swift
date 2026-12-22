import Foundation

// The Review window's data and the logic that needs no daemon: the shapes of
// the worktree, diff and checkpoint answers, patch parsing, and the message
// review comments become. It follows the web client's ui/src/review.js, so
// both clients read a diff and word a comment the same way
// (docs/design/worktrees-diff-checkpoints.md).

struct WorktreeEntry: Codable, Equatable, Identifiable, Sendable {
    /// Set for a managed worktree; nil for the main checkout and any other.
    var name: String?
    var path: String
    var branch: String?
    var head: String
    var base: String?
    var main: Bool
    var managed: Bool
    var dirty: Bool
    /// Panes started in this worktree (for the main checkout, in it or below).
    var panes: [String]?

    var id: String { path }
    var paneCount: Int { panes?.count ?? 0 }
}

struct WorktreeListing: Decodable, Sendable {
    var worktrees: [WorktreeEntry]
}

struct IncludeSkip: Codable, Equatable, Sendable {
    var path: String
    var reason: String
}

struct WorktreeCreated: Decodable, Sendable {
    var name: String?
    var path: String
    var branch: String?
    var skipped: [IncludeSkip]?
    /// nil without a `.worktreesetup`.
    var setup: SetupAnswer?
}

/// A worktree's `.worktreesetup`, as `worktree_create` and `worktree_setup`
/// return it: started (`paneID`), waiting for approval (`content`), or a
/// problem reading it (`error`).
struct SetupAnswer: Decodable, Equatable, Sendable {
    var file: String?
    var hash: String?
    var approved: Bool?
    var content: String?
    var paneID: String?
    var error: String?

    enum CodingKeys: String, CodingKey {
        case file, hash, approved, content, error
        case paneID = "pane_id"
    }
}

/// A setup script on show for the person to read and approve.
struct SetupApproval: Equatable, Sendable {
    /// The managed worktree it belongs to.
    var worktree: String
    var path: String
    var file: String
    var hash: String
    var content: String
    /// The pane to start in the worktree once the script is dealt with.
    var then: PaneKind?
}

struct WorktreeRemoved: Decodable, Sendable {
    var name: String
    var branch: String?
    var branchKept: String?

    enum CodingKeys: String, CodingKey {
        case name, branch
        case branchKept = "branch_kept"
    }
}

struct DiffFile: Codable, Equatable, Identifiable, Sendable {
    var path: String
    var oldPath: String?
    var status: String
    var additions: Int?
    var deletions: Int?
    var binary: Bool

    var id: String { path }

    /// The one-letter mark git uses for this status.
    var mark: String {
        switch status {
        case "added": "A"
        case "deleted": "D"
        case "renamed": "R"
        case "copied": "C"
        case "type_changed": "T"
        case "unmerged": "U"
        default: "M"
        }
    }

    enum CodingKeys: String, CodingKey {
        case path, status, additions, deletions, binary
        case oldPath = "old_path"
    }
}

struct DiffResult: Codable, Equatable, Sendable {
    var root: String
    var scope: String
    var branch: String?
    var base: String?
    var files: [DiffFile]
    var additions: Int
    var deletions: Int
    var patch: String
    var truncated: Bool
}

struct Checkpoint: Codable, Equatable, Identifiable, Sendable {
    var id: UInt64
    var commit: String
    var label: String
    var createdAtMs: UInt64

    enum CodingKeys: String, CodingKey {
        case id, commit, label
        case createdAtMs = "created_at_ms"
    }
}

struct CheckpointListing: Decodable, Sendable {
    var checkpoints: [Checkpoint]
}

struct CheckpointCreated: Decodable, Sendable {
    var id: UInt64
    var unchanged: Bool
}

struct CheckpointRestored: Decodable, Sendable {
    var undo: Checkpoint
}

/// What the diff compares.
enum ReviewScope: Hashable, Sendable {
    case uncommitted, staged, unstaged, branch
    /// Everything since a checkpoint of the worktree being looked at.
    case sinceCheckpoint(UInt64)

    static let fixed: [ReviewScope] = [.uncommitted, .staged, .unstaged, .branch]

    var label: String {
        switch self {
        case .uncommitted: "Uncommitted changes"
        case .staged: "Staged"
        case .unstaged: "Unstaged"
        case .branch: "Whole branch, since its base"
        case let .sinceCheckpoint(id): "Since checkpoint \(id)"
        }
    }

    /// The `git_diff` fields that ask for this scope.
    var requestFields: [String: JSONValue] {
        switch self {
        case .uncommitted: ["scope": .string("uncommitted")]
        case .staged: ["scope": .string("staged")]
        case .unstaged: ["scope": .string("unstaged")]
        case .branch: ["scope": .string("branch")]
        case let .sinceCheckpoint(id): ["from_checkpoint": .string(String(id))]
        }
    }

    var isCheckpoint: Bool {
        if case .sinceCheckpoint = self { return true }
        return false
    }
}

struct DiffLine: Equatable, Sendable {
    enum Kind: Equatable, Sendable { case hunk, add, del, context, meta }
    var kind: Kind
    var oldLine: Int?
    var newLine: Int?
    var text: String
}

struct ParsedFilePatch: Equatable, Sendable {
    var path: String?
    var lines: [DiffLine]
}

enum ReviewPatch {
    /// Split a git patch into one entry per file. Hunk line counts decide
    /// what is content: a removed line reading "-- x" prints as "--- x",
    /// which would otherwise pass for a header.
    static func parse(_ patch: String) -> [ParsedFilePatch] {
        var files: [ParsedFilePatch] = []
        var oldLine = 0, newLine = 0, oldLeft = 0, newLeft = 0
        var lines = patch.components(separatedBy: "\n")
        if lines.last == "" { lines.removeLast() }
        for line in lines {
            if !files.isEmpty && (oldLeft > 0 || newLeft > 0) {
                let text = String(line.dropFirst())
                if line.hasPrefix("+") {
                    files[files.count - 1].lines.append(DiffLine(kind: .add, oldLine: nil, newLine: newLine, text: text))
                    newLine += 1; newLeft -= 1
                    continue
                }
                if line.hasPrefix("-") {
                    files[files.count - 1].lines.append(DiffLine(kind: .del, oldLine: oldLine, newLine: nil, text: text))
                    oldLine += 1; oldLeft -= 1
                    continue
                }
                if !line.hasPrefix("\\") {
                    files[files.count - 1].lines.append(DiffLine(kind: .context, oldLine: oldLine, newLine: newLine, text: text))
                    oldLine += 1; newLine += 1; oldLeft -= 1; newLeft -= 1
                    continue
                }
            }
            if line.hasPrefix("diff --") {
                files.append(ParsedFilePatch(path: samePath(line), lines: []))
                continue
            }
            guard !files.isEmpty else { continue }
            let last = files.count - 1
            if let hunk = hunkHeader(line) {
                oldLine = hunk.oldStart; oldLeft = hunk.oldCount
                newLine = hunk.newStart; newLeft = hunk.newCount
                files[last].lines.append(DiffLine(kind: .hunk, oldLine: nil, newLine: nil, text: line))
            } else if line.hasPrefix("+++ b/") {
                // git ends a name containing spaces with a tab here.
                var path = String(line.dropFirst(6))
                if path.hasSuffix("\t") { path.removeLast() }
                files[last].path = path
            } else if line.hasPrefix("rename to ") {
                files[last].path = String(line.dropFirst(10))
            } else if line.hasPrefix("\\") || metaPrefixes.contains(where: line.hasPrefix) {
                files[last].lines.append(DiffLine(kind: .meta, oldLine: nil, newLine: nil, text: line))
            }
        }
        return files
    }

    /// The changed paths' patches, keyed by path. The last file of a patch
    /// cut at its size limit is incomplete, so it is left out and fetched on
    /// its own when selected.
    static func byPath(_ diff: DiffResult?) -> [String: [DiffLine]] {
        guard let diff else { return [:] }
        var parsed = parse(diff.patch)
        if diff.truncated, !parsed.isEmpty { parsed.removeLast() }
        var result: [String: [DiffLine]] = [:]
        for file in parsed { if let path = file.path { result[path] = file.lines } }
        return result
    }

    private static let metaPrefixes = [
        "old mode", "new mode", "similarity index", "rename from", "Binary files", "new file mode", "deleted file mode",
    ]

    /// `diff --git a/P b/P` names P only when both sides agree.
    private static func samePath(_ line: String) -> String? {
        let prefix = "diff --git a/"
        guard line.hasPrefix(prefix) else { return nil }
        let rest = line.dropFirst(prefix.count)
        // "P b/P": the halves have equal length, so P is (count - 3) / 2 long.
        guard (rest.count - 3) >= 0, (rest.count - 3) % 2 == 0 else { return nil }
        let length = (rest.count - 3) / 2
        let left = rest.prefix(length)
        let right = rest.dropFirst(length)
        guard right == " b/" + left else { return nil }
        return String(left)
    }

    private static func hunkHeader(_ line: String) -> (oldStart: Int, oldCount: Int, newStart: Int, newCount: Int)? {
        guard line.hasPrefix("@@ -") else { return nil }
        let body = line.dropFirst(4)
        guard let end = body.range(of: " @@") else { return nil }
        let parts = body[..<end.lowerBound].split(separator: " ")
        guard parts.count == 2, parts[1].hasPrefix("+") else { return nil }
        func range(_ text: Substring) -> (Int, Int)? {
            let pieces = text.split(separator: ",", omittingEmptySubsequences: false)
            guard let start = Int(pieces[0]) else { return nil }
            if pieces.count == 1 { return (start, 1) }
            guard pieces.count == 2, let count = Int(pieces[1]) else { return nil }
            return (start, count)
        }
        guard let old = range(parts[0]), let new = range(parts[1].dropFirst()) else { return nil }
        return (old.0, old.1, new.0, new.1)
    }
}

/// Where a comment sits: a removed line by its old number, anything else by
/// its new one.
struct CommentAnchor: Hashable, Sendable {
    enum Side: String, Sendable { case old, new }
    var side: Side
    var line: Int

    init(side: Side, line: Int) {
        self.side = side
        self.line = line
    }

    /// Nil for hunk headers and notes, which cannot take a comment.
    init?(_ line: DiffLine) {
        switch line.kind {
        case .del: guard let number = line.oldLine else { return nil }; self.init(side: .old, line: number)
        case .add, .context: guard let number = line.newLine else { return nil }; self.init(side: .new, line: number)
        case .hunk, .meta: return nil
        }
    }
}

struct ReviewComment: Equatable, Identifiable, Sendable {
    var id = UUID()
    /// The managed worktree it was written in; nil for the main checkout.
    var target: String?
    var path: String
    var anchor: CommentAnchor
    var code: String
    var body: String

    func isAt(path: String, anchor: CommentAnchor) -> Bool {
        self.path == path && self.anchor == anchor
    }
}

enum ReviewText {
    /// A quoted line of code is cut here: the agent has the file, the quote
    /// only has to say which line.
    static let quoteLimit = 200

    /// Comments in reading order: by file, then by line, a removed line first.
    static func sorted(_ comments: [ReviewComment]) -> [ReviewComment] {
        comments.sorted { a, b in
            if a.path != b.path { return a.path < b.path }
            if a.anchor.line != b.anchor.line { return a.anchor.line < b.anchor.line }
            return a.anchor.side == .old && b.anchor.side == .new
        }
    }

    private static func indent(_ text: String, _ prefix: String) -> String {
        text.components(separatedBy: "\n")
            .map { line in
                var out = prefix + line
                while out.last?.isWhitespace == true { out.removeLast() }
                return out
            }
            .joined(separator: "\n")
    }

    /// The message an agent gets for `comments`, written in `target`.
    static func message(for comments: [ReviewComment], target: String?) -> String {
        let place = target.map { "worktree \($0)" } ?? "this workspace"
        let count = comments.count == 1 ? "a comment" : "\(comments.count) comments"
        let items = sorted(comments).enumerated().map { index, comment in
            let location = comment.anchor.side == .old
                ? "\(comment.path), removed line \(comment.anchor.line)"
                : "\(comment.path):\(comment.anchor.line)"
            let code = comment.code.count > quoteLimit ? String(comment.code.prefix(quoteLimit)) + "…" : comment.code
            let body = comment.body.trimmingCharacters(in: .whitespacesAndNewlines)
            return "\(index + 1). \(location)\n\(indent(code, "   > "))\n\(indent(body, "   "))"
        }
        return "I reviewed the changes in \(place) and left \(count). "
            + "Please address each one, then tell me what you changed.\n\n"
            + items.joined(separator: "\n\n")
    }

    /// What removing a worktree would destroy, in words; "" when nothing.
    static func removalCost(_ worktree: WorktreeEntry) -> String {
        var costs: [String] = []
        if worktree.dirty { costs.append("discards its uncommitted changes") }
        let panes = worktree.paneCount
        if panes > 0 { costs.append("closes \(panes) pane\(panes == 1 ? "" : "s")") }
        return costs.joined(separator: " and ")
    }

    /// Bracketed-paste payload for a terminal: Enter is a carriage return
    /// inside a paste, as a terminal's own paste sends it.
    static func bracketedPaste(_ text: String) -> String {
        let normalized = text.replacingOccurrences(of: "\r\n", with: "\r").replacingOccurrences(of: "\n", with: "\r")
        // The text cannot end the paste early.
        let safe = normalized.replacingOccurrences(of: "\u{1b}[201~", with: "")
        return "\u{1b}[200~" + safe + "\u{1b}[201~"
    }
}

/// The open panes to offer for sending comments: those started in `target`
/// first, then the rest, with a preferred one: the first agent pane in
/// `target`, else its first pane, else the active one.
struct SendTargets: Equatable {
    var here: [String]
    var others: [String]
    var preferred: String?

    init(worktrees: [WorktreeEntry], target: String?, panes: [Pane], activePaneID: String?) {
        let open = Set(panes.map(\.id))
        let entry = worktrees.first { target == nil ? !$0.managed : ($0.managed && $0.name == target) }
        let inManaged = Set(worktrees.filter(\.managed).flatMap { $0.panes ?? [] })
        // The checkout's own entry lists every pane under it, managed
        // worktrees included when they live inside it.
        here = (entry?.panes ?? []).filter { open.contains($0) && (target != nil || !inManaged.contains($0)) }
        let hereSet = Set(here)
        others = panes.map(\.id).filter { !hereSet.contains($0) }
        let fallback = activePaneID.flatMap { open.contains($0) ? $0 : nil } ?? others.first
        let kinds = Dictionary(uniqueKeysWithValues: panes.map { ($0.id, $0.kind) })
        preferred = here.first { kinds[$0] == .agent } ?? here.first ?? fallback
    }
}
