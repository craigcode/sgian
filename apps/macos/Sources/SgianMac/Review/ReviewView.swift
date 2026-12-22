import SwiftUI

/// The Review window: worktrees, changed files and checkpoints on the left,
/// the selected file's diff on the right, with comments on its lines that go
/// to an agent together. State lives in ReviewModel.
struct ReviewView: View {
    @ObservedObject var model: WorkspaceModel
    @ObservedObject var review: ReviewModel

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider()
            if !review.error.isEmpty || !review.notice.isEmpty { messageBar }
            HSplitView {
                ScrollView {
                    VStack(alignment: .leading, spacing: 18) {
                        WorktreeSection(review: review)
                        FilesSection(review: review)
                        BranchSection(review: review)
                        CommentsSection(model: model, review: review)
                        CheckpointSection(review: review)
                    }
                    .padding(14)
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(minWidth: 280, idealWidth: 320, maxWidth: 420)
                Group {
                    if let setup = review.pendingSetup {
                        SetupApprovalPane(review: review, setup: setup)
                    } else if let log = review.checkLog {
                        CheckLogPane(model: model, review: review, log: log)
                    } else {
                        FileDiffView(review: review)
                    }
                }
                .frame(minWidth: 420, maxWidth: .infinity, maxHeight: .infinity)
                .background(Color(nsColor: .textBackgroundColor))
            }
        }
        .frame(minWidth: 980, idealWidth: 1120, minHeight: 620, idealHeight: 760)
        .task { await review.open() }
        .onDisappear { review.closed() }
    }

    private var header: some View {
        HStack(spacing: 12) {
            Text("Review changes").font(.title3.weight(.semibold))
            Spacer()
            if review.loading || review.busy != nil { ProgressView().controlSize(.small) }
            if let branch = review.diff?.branch ?? review.selectedWorktree?.branch {
                Text(branch)
                    .font(.callout.monospaced())
                    .foregroundStyle(.green)
                    .accessibilityLabel("Branch \(branch)")
            }
            Picker("Show", selection: Binding(
                get: { review.scope },
                set: { scope in Task { await review.setScope(scope) } }
            )) {
                ForEach(ReviewScope.fixed, id: \.self) { Text($0.label).tag($0) }
                if case .sinceCheckpoint = review.scope { Text(review.scope.label).tag(review.scope) }
            }
            .labelsHidden()
            .frame(width: 230)
            .accessibilityLabel("Changes to show")
            Button("Refresh") { Task { await review.refresh() } }
                .keyboardShortcut("r", modifiers: .command)
                .disabled(review.loading)
            Button("Done") { model.showingReview = false }
                .keyboardShortcut(.cancelAction)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
    }

    private var messageBar: some View {
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: review.error.isEmpty ? "checkmark.circle" : "exclamationmark.triangle")
                .foregroundStyle(review.error.isEmpty ? Color.green : Color.orange)
                .accessibilityHidden(true)
            Text(review.error.isEmpty ? review.notice : review.error)
                .textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .font(.callout)
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
        .background(review.error.isEmpty ? Color.green.opacity(0.08) : Color.orange.opacity(0.1))
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.updatesFrequently)
    }
}

private struct SectionTitle: View {
    let title: String
    var trailing: String?

    var body: some View {
        HStack {
            Text(title).font(.headline).accessibilityAddTraits(.isHeader)
            Spacer()
            if let trailing { Text(trailing).font(.caption).foregroundStyle(.secondary) }
        }
    }
}

// MARK: Worktrees

private struct WorktreeSection: View {
    @ObservedObject var review: ReviewModel
    @State private var newName = ""
    @State private var startKind: PaneKind? = .agent
    @State private var removing: WorktreeEntry?

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            SectionTitle(title: "Worktrees")
            if let worktrees = review.worktrees {
                ForEach(worktrees.filter { !$0.managed && $0.main } + worktrees.filter(\.managed)) { entry in
                    row(entry)
                }
            } else {
                Text("Loading…").foregroundStyle(.secondary)
            }
            if let selected = review.selectedWorktree { actions(selected) }
            create
        }
        .confirmationDialog(
            removing.map { "Remove \($0.name ?? "this worktree")?" } ?? "",
            isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }),
            titleVisibility: .visible,
            presenting: removing
        ) { entry in
            Button("Remove \(entry.name ?? "worktree")", role: .destructive) {
                Task { await review.removeWorktree(entry) }
            }
            Button("Cancel", role: .cancel) {}
        } message: { entry in
            let cost = ReviewText.removalCost(entry)
            Text(cost.isEmpty
                ? "Its branch is deleted too if it has been merged."
                : "This \(cost). Its branch is deleted too if it has been merged.")
        }
    }

    private func label(_ entry: WorktreeEntry) -> String { entry.managed ? (entry.name ?? entry.path) : "Workspace" }

    private func row(_ entry: WorktreeEntry) -> some View {
        let selected = entry.managed ? review.target == entry.name : review.target == nil
        let detail = [entry.dirty ? "changed" : nil, entry.paneCount > 0 ? "\(entry.paneCount) pane\(entry.paneCount == 1 ? "" : "s")" : nil]
            .compactMap { $0 }.joined(separator: " · ")
        return Button {
            Task { await review.setTarget(entry.managed ? entry.name : nil) }
        } label: {
            HStack {
                Text(label(entry)).lineLimit(1)
                Spacer()
                Text(detail).font(.caption).foregroundStyle(.secondary)
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 5)
            .contentShape(Rectangle())
            .background(selected ? Color.accentColor.opacity(0.15) : .clear, in: RoundedRectangle(cornerRadius: 6))
        }
        .buttonStyle(.plain)
        .disabled(review.busy != nil)
        .accessibilityLabel([label(entry), detail].filter { !$0.isEmpty }.joined(separator: ", "))
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    private func actions(_ entry: WorktreeEntry) -> some View {
        HStack {
            Button("New agent here") { Task { await review.startPane(in: entry, kind: .agent) } }
            Button("New shell here") { Task { await review.startPane(in: entry, kind: .shell) } }
            if entry.managed {
                Button("Run setup") { Task { await review.runSetup(in: entry) } }
                    .help("Run this worktree's .worktreesetup, or show it for approval first")
                Button("Remove…") { removing = entry }
            }
        }
        .controlSize(.small)
        .disabled(review.busy != nil)
    }

    private var create: some View {
        HStack {
            TextField("new worktree name", text: $newName)
                .textFieldStyle(.roundedBorder)
                .accessibilityLabel("New worktree name")
                .onSubmit(submit)
            Picker("Then start", selection: $startKind) {
                Text("with an agent").tag(PaneKind?.some(.agent))
                Text("with a shell").tag(PaneKind?.some(.shell))
                Text("nothing").tag(PaneKind?.none)
            }
            .labelsHidden()
            .frame(width: 120)
            .accessibilityLabel("Start in the new worktree")
            Button("Create", action: submit)
                .disabled(newName.trimmingCharacters(in: .whitespaces).isEmpty || review.busy != nil)
        }
        .controlSize(.small)
    }

    private func submit() {
        let name = newName
        guard !name.trimmingCharacters(in: .whitespaces).isEmpty else { return }
        Task {
            if await review.createWorktree(name: name, start: startKind) { newName = "" }
        }
    }
}

// MARK: Files

private struct FilesSection: View {
    @ObservedObject var review: ReviewModel

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            SectionTitle(title: "Files", trailing: review.diff.map {
                "\($0.files.count) · +\($0.additions) −\($0.deletions)"
            })
            if let diff = review.diff {
                if diff.files.isEmpty { Text("No changes").foregroundStyle(.secondary) }
                ForEach(diff.files) { file in row(file) }
            }
        }
    }

    private func row(_ file: DiffFile) -> some View {
        let selected = review.selectedPath == file.path
        let counts = file.binary ? "binary" : "+\(file.additions ?? 0) −\(file.deletions ?? 0)"
        return Button {
            Task { await review.selectFile(file.path) }
        } label: {
            HStack(spacing: 8) {
                Text(file.mark)
                    .font(.caption.monospaced().weight(.bold))
                    .foregroundStyle(file.status == "deleted" ? .red : file.status == "added" ? .green : .orange)
                Text(file.path).lineLimit(1).truncationMode(.head)
                Spacer()
                Text(counts).font(.caption.monospaced()).foregroundStyle(.secondary)
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            .contentShape(Rectangle())
            .background(selected ? Color.accentColor.opacity(0.15) : .clear, in: RoundedRectangle(cornerRadius: 6))
        }
        .buttonStyle(.plain)
        .help(file.oldPath.map { "Renamed from \($0)" } ?? file.path)
        .accessibilityLabel("\(file.path), \(file.status.replacingOccurrences(of: "_", with: " ")), \(counts)")
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

// MARK: Comments

/// A pane picker and a send button, for comments.
private struct CommentsSection: View {
    @ObservedObject var model: WorkspaceModel
    @ObservedObject var review: ReviewModel
    @State private var paneID: String?
    @State private var confirmingClear = false

    var body: some View {
        let comments = review.currentComments
        VStack(alignment: .leading, spacing: 8) {
            SectionTitle(title: "Comments", trailing: comments.isEmpty ? nil : "\(comments.count)")
            if comments.isEmpty {
                Text("Select + beside a line to comment on it, then send them to an agent together.")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            } else {
                ForEach(comments) { comment in item(comment) }
                send(count: comments.count)
            }
        }
        .confirmationDialog("Delete \(comments.count == 1 ? "this comment" : "these \(comments.count) comments")?",
                            isPresented: $confirmingClear, titleVisibility: .visible) {
            Button("Delete", role: .destructive) { review.clearComments() }
            Button("Cancel", role: .cancel) {}
        }
    }

    private func item(_ comment: ReviewComment) -> some View {
        let place = comment.anchor.side == .old
            ? "\(comment.path), removed line \(comment.anchor.line)"
            : "\(comment.path):\(comment.anchor.line)"
        return HStack(alignment: .top) {
            Button {
                Task { await review.selectFile(comment.path) }
            } label: {
                VStack(alignment: .leading, spacing: 2) {
                    Text(place).font(.caption.monospaced()).foregroundStyle(.secondary).lineLimit(1).truncationMode(.head)
                    Text(comment.body).lineLimit(3)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("\(place): \(comment.body)")
            Button { review.deleteComment(comment.id) } label: { Image(systemName: "xmark") }
                .buttonStyle(.plain)
                .foregroundStyle(.secondary)
                .help("Delete this comment")
                .accessibilityLabel("Delete the comment on \(place)")
        }
    }

    private func send(count: Int) -> some View {
        let targets = review.sendTargets()
        let chosen = paneID.flatMap { id in (targets.here + targets.others).contains(id) ? id : nil } ?? targets.preferred
        return VStack(alignment: .leading, spacing: 6) {
            Picker("Send to", selection: Binding(get: { chosen }, set: { paneID = $0 })) {
                if !targets.here.isEmpty {
                    Section("In this worktree") {
                        ForEach(targets.here, id: \.self) { Text(paneLabel($0)).tag(String?.some($0)) }
                    }
                }
                if !targets.others.isEmpty {
                    Section(targets.here.isEmpty ? "Panes" : "Other panes") {
                        ForEach(targets.others, id: \.self) { Text(paneLabel($0)).tag(String?.some($0)) }
                    }
                }
            }
            .accessibilityLabel("Send the comments to")
            HStack {
                Button(count == 1 ? "Send comment" : "Send \(count) comments") {
                    if let chosen { review.sendComments(to: chosen) }
                }
                .buttonStyle(.borderedProminent)
                .disabled(chosen == nil)
                Button("Delete all…") { confirmingClear = true }
            }
            Text("An agent pane gets them as a message. A terminal gets them pasted at its prompt without Enter.")
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
        .controlSize(.small)
    }

    private func paneLabel(_ id: String) -> String {
        guard let pane = model.panes.first(where: { $0.id == id }) else { return id }
        return pane.kind == .agent ? "\(pane.title) (agent)" : pane.title
    }
}

// MARK: Checkpoints

private struct CheckpointSection: View {
    @ObservedObject var review: ReviewModel
    @State private var restoring: Checkpoint?

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                SectionTitle(title: "Checkpoints")
                Button("Save one now") { Task { await review.createCheckpoint() } }
                    .controlSize(.small)
                    .disabled(review.busy != nil || review.loading)
            }
            if review.checkpoints.isEmpty {
                Text("None yet. Agent turns in a worktree save one automatically.")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            ForEach(review.checkpoints.reversed()) { checkpoint in row(checkpoint) }
        }
        .confirmationDialog(
            restoring.map { "Restore checkpoint \($0.id)?" } ?? "",
            isPresented: Binding(get: { restoring != nil }, set: { if !$0 { restoring = nil } }),
            titleVisibility: .visible,
            presenting: restoring
        ) { checkpoint in
            Button("Restore", role: .destructive) { Task { await review.restoreCheckpoint(checkpoint.id) } }
            Button("Cancel", role: .cancel) {}
        } message: { _ in
            Text("The working tree goes back to how it was then. A checkpoint of how it is now is saved first, so this can be undone.")
        }
    }

    private func row(_ checkpoint: Checkpoint) -> some View {
        let date = Date(timeIntervalSince1970: TimeInterval(checkpoint.createdAtMs) / 1000)
        let showing = review.scope == .sinceCheckpoint(checkpoint.id)
        return HStack(spacing: 8) {
            VStack(alignment: .leading, spacing: 1) {
                Text("\(checkpoint.id) · \(date.formatted(date: .omitted, time: .shortened))")
                    .font(.callout.monospacedDigit())
                Text(checkpoint.label).font(.caption).foregroundStyle(.secondary).lineLimit(1)
            }
            Spacer()
            Button(showing ? "Showing" : "Changes since") {
                Task { await review.setScope(.sinceCheckpoint(checkpoint.id)) }
            }
            .disabled(showing)
            .accessibilityLabel("Show the changes since checkpoint \(checkpoint.id)")
            Button("Restore…") { restoring = checkpoint }
                .disabled(review.busy != nil)
                .accessibilityLabel("Restore checkpoint \(checkpoint.id)")
        }
        .controlSize(.small)
    }
}

// MARK: Diff

private struct FileDiffView: View {
    @ObservedObject var review: ReviewModel
    /// The line whose comment is being written.
    @State private var editing: CommentAnchor?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if let path = review.selectedPath {
                Text(path)
                    .font(.headline.monospaced())
                    .lineLimit(1)
                    .truncationMode(.head)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 10)
                    .accessibilityAddTraits(.isHeader)
                Divider()
                if let lines = review.patches[path] {
                    if lines.isEmpty {
                        placeholder("No text changes to show.")
                    } else {
                        GeometryReader { geometry in
                            ScrollView([.vertical, .horizontal]) {
                                LazyVStack(alignment: .leading, spacing: 0) {
                                    ForEach(Array(lines.enumerated()), id: \.offset) { _, line in
                                        lineRow(line, path: path)
                                    }
                                }
                                .padding(.vertical, 6)
                                // A short diff starts at the top left, not in the middle.
                                .frame(minWidth: geometry.size.width, minHeight: geometry.size.height, alignment: .topLeading)
                            }
                        }
                        .id(path)
                    }
                } else {
                    placeholder(review.loading ? "Loading…" : "Loading this file…")
                }
            } else {
                placeholder(review.loading ? "Loading…" : "Nothing to show.")
            }
        }
        .background(Color(nsColor: .textBackgroundColor))
        .onChange(of: review.selectedPath) { _ in editing = nil }
    }

    private func placeholder(_ text: String) -> some View {
        Text(text)
            .foregroundStyle(.secondary)
            .padding(14)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }

    @ViewBuilder
    private func lineRow(_ line: DiffLine, path: String) -> some View {
        let anchor = CommentAnchor(line)
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 0) {
                if let anchor {
                    Button { editing = anchor } label: {
                        Image(systemName: "plus.bubble").font(.caption)
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(.secondary)
                    .frame(width: 24)
                    .help("Comment on this line")
                    .accessibilityLabel(anchor.side == .old
                        ? "Comment on removed line \(anchor.line)" : "Comment on line \(anchor.line)")
                } else {
                    Color.clear.frame(width: 24, height: 1)
                }
                number(line.oldLine)
                number(line.newLine)
                Text(prefix(line) + line.text)
                    .font(.system(size: 12, design: .monospaced))
                    .foregroundStyle(line.kind == .hunk || line.kind == .meta ? Color.secondary : Color.primary)
                    .fixedSize(horizontal: true, vertical: false)
                    .textSelection(.enabled)
                    .padding(.leading, 6)
                Spacer(minLength: 0)
            }
            .padding(.vertical, 1)
            .background(background(line))
            .accessibilityElement(children: .contain)
            if let anchor {
                if editing == anchor {
                    CommentEditor(
                        initial: review.comment(at: path, anchor)?.body ?? "",
                        place: anchor.side == .old ? "removed line \(anchor.line)" : "line \(anchor.line)",
                        save: { body in
                            review.saveComment(path: path, anchor: anchor, code: line.text, body: body)
                            editing = nil
                        },
                        cancel: { editing = nil }
                    )
                } else if let comment = review.comment(at: path, anchor) {
                    CommentNote(comment: comment, edit: { editing = anchor }, delete: { review.deleteComment(comment.id) })
                }
            }
        }
    }

    private func number(_ value: Int?) -> some View {
        Text(value.map(String.init) ?? "")
            .font(.system(size: 11, design: .monospaced))
            .foregroundStyle(.secondary)
            .frame(width: 44, alignment: .trailing)
            .accessibilityHidden(true)
    }

    private func prefix(_ line: DiffLine) -> String {
        switch line.kind {
        case .add: "+ "
        case .del: "− "
        case .context: "  "
        case .hunk, .meta: ""
        }
    }

    private func background(_ line: DiffLine) -> Color {
        switch line.kind {
        case .add: Color.green.opacity(0.14)
        case .del: Color.red.opacity(0.13)
        case .hunk: Color.secondary.opacity(0.08)
        default: .clear
        }
    }
}

private struct CommentNote: View {
    let comment: ReviewComment
    let edit: () -> Void
    let delete: () -> Void

    var body: some View {
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: "text.bubble").foregroundStyle(.blue).accessibilityHidden(true)
            Text(comment.body)
                .frame(maxWidth: 560, alignment: .leading)
                .fixedSize(horizontal: false, vertical: true)
            Button("Edit", action: edit)
            Button("Delete", action: delete)
        }
        .controlSize(.small)
        .padding(8)
        .background(Color.blue.opacity(0.07), in: RoundedRectangle(cornerRadius: 6))
        .padding(.leading, 116)
        .padding(.vertical, 4)
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Comment: \(comment.body)")
    }
}

private struct CommentEditor: View {
    let initial: String
    let place: String
    let save: (String) -> Void
    let cancel: () -> Void
    @State private var text = ""
    @FocusState private var focused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            TextEditor(text: $text)
                .font(.body)
                .frame(width: 520, height: 80)
                .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(Color.secondary.opacity(0.35)))
                .focused($focused)
                .accessibilityLabel("Comment on \(place)")
            HStack {
                Button(initial.isEmpty ? "Add comment" : "Save comment") { save(text) }
                    .keyboardShortcut(.return, modifiers: .command)
                    .disabled(initial.isEmpty && text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                Button("Cancel", action: cancel)
                Text("⌘↩ saves").font(.caption).foregroundStyle(.secondary)
            }
            .controlSize(.small)
        }
        .padding(8)
        .padding(.leading, 116)
        .onAppear {
            text = initial
            focused = true
        }
        .onExitCommand(perform: cancel)
    }
}
