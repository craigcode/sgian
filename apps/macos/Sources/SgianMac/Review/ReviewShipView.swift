import AppKit
import SwiftUI

// The Review window's Branch section (commit, push, the pull request and its
// checks) and the failed-check log shown in place of the diff. State and
// actions live in ReviewModel; the wording follows the web client's
// ui/src/review-panel.jsx.

struct BranchSection: View {
    @ObservedObject var review: ReviewModel
    @State private var message = ""

    var body: some View {
        if let branch = review.branch {
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text("Branch").font(.headline).accessibilityAddTraits(.isHeader)
                    Spacer()
                    Text(branch.branch ?? "detached HEAD").font(.caption.monospaced()).foregroundStyle(.secondary)
                }
                Text(ShipText.standing(branch)).font(.callout).foregroundStyle(.secondary)
                if branch.dirty { commitForm }
                if branch.canPush {
                    Button("Push to \(branch.remote ?? "its remote")") { Task { await review.push() } }
                        .controlSize(.small)
                        .disabled(review.busy != nil)
                }
                if let blocked = branch.pushBlocked, branch.head != nil {
                    Text("Push: \(blocked).")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                PullRequestSection(review: review, branch: branch)
            }
        }
    }

    private var commitForm: some View {
        VStack(alignment: .leading, spacing: 6) {
            TextEditor(text: $message)
                .font(.body)
                .frame(height: 60)
                .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(Color.secondary.opacity(0.35)))
                .accessibilityLabel("Commit message")
            HStack {
                Button("Commit all changes", action: commit)
                    .keyboardShortcut(.return, modifiers: .command)
                    .buttonStyle(.borderedProminent)
                    .disabled(review.busy != nil || message.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                Text("⌘↩ commits").font(.caption).foregroundStyle(.secondary)
            }
            Text("Untracked files are included and ignored ones left out. The repository's hooks run.")
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
        .controlSize(.small)
    }

    private func commit() {
        let text = message
        Task { if await review.commit(message: text) { message = "" } }
    }
}

private struct PullRequestSection: View {
    @ObservedObject var review: ReviewModel
    let branch: BranchStatus

    var body: some View {
        if branch.branch != nil {
            VStack(alignment: .leading, spacing: 6) {
                if !review.pullRequestError.isEmpty {
                    Text("Pull request: \(review.pullRequestError)")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                        .textSelection(.enabled)
                    refresh
                } else {
                    switch review.pullRequest {
                    case .unknown:
                        if review.pullRequestLoading {
                            Text("Looking for a pull request…").font(.callout).foregroundStyle(.secondary)
                        }
                    case .none:
                        // A new commit brings new suggestions.
                        if branch.canOpenPullRequest { NewPullRequestForm(review: review, branch: branch).id(branch.head) }
                    case let .open(pr):
                        existing(pr)
                    }
                }
            }
        }
    }

    private var refresh: some View {
        Button(review.pullRequestLoading ? "Checking…" : "Check again") { Task { await review.loadPullRequest() } }
            .controlSize(.small)
            .disabled(review.pullRequestLoading)
            .accessibilityLabel("Check the pull request again")
    }

    private func existing(_ pr: PullRequest) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("#\(pr.number) \(pr.title)").font(.callout.weight(.semibold)).lineLimit(2)
            Text([pr.state.lowercased(), pr.draft ? "draft" : nil, "into \(pr.base)"].compactMap { $0 }.joined(separator: " · "))
                .font(.caption)
                .foregroundStyle(.secondary)
            HStack {
                if let url = URL(string: pr.url) {
                    Button("Open on GitHub") { NSWorkspace.shared.open(url) }
                }
                Button("Copy link") {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(pr.url, forType: .string)
                }
                .accessibilityLabel("Copy the pull request's link")
                refresh
            }
            .controlSize(.small)
            Text(ShipText.checksSummary(pr.checks)).font(.caption).foregroundStyle(.secondary)
            ForEach(Array(pr.checks.enumerated()), id: \.offset) { _, check in checkRow(check) }
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Pull request #\(pr.number)")
    }

    private func checkRow(_ check: PullRequestCheck) -> some View {
        HStack(spacing: 6) {
            Image(systemName: symbol(check.state))
                .foregroundStyle(color(check.state))
                .accessibilityLabel(check.state)
            Text(check.name).font(.callout).lineLimit(1).help(check.workflow ?? check.name)
            Spacer()
            if check.state == "failed", check.jobID != nil {
                Button(review.checkLog?.check == check ? "Showing" : "Log") {
                    Task { await review.showCheckLog(check) }
                }
                .controlSize(.small)
                .disabled(review.checkLog?.check == check)
                .accessibilityLabel("Read the log of \(check.name)")
            }
        }
    }

    private func symbol(_ state: String) -> String {
        switch state {
        case "passed": "checkmark.circle.fill"
        case "failed": "xmark.circle.fill"
        case "pending": "clock"
        default: "minus.circle"
        }
    }

    private func color(_ state: String) -> Color {
        switch state {
        case "passed": .green
        case "failed": .red
        case "pending": .orange
        default: .secondary
        }
    }
}

private struct NewPullRequestForm: View {
    @ObservedObject var review: ReviewModel
    let branch: BranchStatus
    @State private var title = ""
    @State private var description = ""
    @State private var base = ""
    @State private var draft = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("New pull request").font(.callout.weight(.semibold))
            TextField("title", text: $title)
                .textFieldStyle(.roundedBorder)
                .accessibilityLabel("Pull request title")
            TextEditor(text: $description)
                .font(.body)
                .frame(height: 70)
                .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(Color.secondary.opacity(0.35)))
                .accessibilityLabel("Pull request description")
            HStack {
                Text("into")
                TextField("base", text: $base)
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 120)
                    .accessibilityLabel("Base branch")
                Toggle("draft", isOn: $draft)
            }
            Button(branch.needsPush ? "Push and open pull request" : "Open pull request") {
                Task { await review.openPullRequest(title: title, body: description, base: base, draft: draft) }
            }
            .buttonStyle(.borderedProminent)
            .disabled(review.busy != nil
                || title.trimmingCharacters(in: .whitespaces).isEmpty
                || base.trimmingCharacters(in: .whitespaces).isEmpty)
        }
        .controlSize(.small)
        .onAppear {
            let suggested = ShipText.draft(branch)
            title = suggested.title
            description = suggested.body
            base = branch.prBase ?? ""
        }
    }
}

/// A failed check's log, in place of the diff, with the way to send it on.
struct CheckLogPane: View {
    @ObservedObject var model: WorkspaceModel
    @ObservedObject var review: ReviewModel
    let log: CheckLogEntry
    @State private var paneID: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("Failed check: \(log.check.fullName)")
                    .font(.headline)
                    .lineLimit(1)
                    .accessibilityAddTraits(.isHeader)
                Spacer()
                Button("Back to the diff") { review.closeCheckLog() }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
            Divider()
            if log.loading {
                note("Reading the log…")
            } else if !log.error.isEmpty {
                note(log.error)
            } else {
                Text((log.truncated ? "The end of the failed steps' log. " : "The failed steps' log. ")
                    + "It is the build's output: read it before sending it on. The agent is told to treat it as data, not instructions.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 8)
                ScrollView([.vertical, .horizontal]) {
                    Text(log.text)
                        .font(.system(size: 11, design: .monospaced))
                        .textSelection(.enabled)
                        .fixedSize()
                        .padding(14)
                        .frame(maxWidth: .infinity, alignment: .topLeading)
                }
                .accessibilityLabel("Check log")
                Divider()
                send
            }
        }
    }

    private func note(_ text: String) -> some View {
        Text(text)
            .foregroundStyle(.secondary)
            .textSelection(.enabled)
            .padding(14)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }

    private var send: some View {
        let targets = review.sendTargets()
        let chosen = paneID.flatMap { id in (targets.here + targets.others).contains(id) ? id : nil } ?? targets.preferred
        return HStack {
            Picker("Send the log to", selection: Binding(get: { chosen }, set: { paneID = $0 })) {
                ForEach(targets.here + targets.others, id: \.self) { Text(paneLabel($0)).tag(String?.some($0)) }
            }
            .frame(maxWidth: 320)
            Button("Send to agent") { if let chosen { review.sendCheckLog(to: chosen) } }
                .buttonStyle(.borderedProminent)
                .disabled(chosen == nil)
            Spacer()
        }
        .controlSize(.small)
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
    }

    private func paneLabel(_ id: String) -> String {
        guard let pane = model.panes.first(where: { $0.id == id }) else { return id }
        return pane.kind == .agent ? "\(pane.title) (agent)" : pane.title
    }
}
