import SwiftUI

/// A worktree's `.worktreesetup`, shown in place of the diff so it can be read
/// before it is approved. Nothing runs until Approve; the approval is for
/// this exact content (its SHA-256) in this repository
/// (docs/design/worktrees-diff-checkpoints.md, "Setup script").
struct SetupApprovalPane: View {
    @ObservedObject var review: ReviewModel
    let setup: SetupApproval

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text("\(setup.file) in \(setup.worktree)")
                .font(.headline)
                .lineLimit(1)
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .accessibilityAddTraits(.isHeader)
            Divider()
            Text("This script runs with your permissions, in a new shell pane in the worktree. Read it before approving. "
                + "The approval is for this exact content in this repository: later worktrees with the same script run it "
                + "without asking, and a changed script asks again.")
                .font(.callout)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.horizontal, 14)
                .padding(.vertical, 8)
            TopLeadingScroll {
                Text(setup.content)
                    .font(.system(size: 12, design: .monospaced))
                    .textSelection(.enabled)
                    .fixedSize()
                    .padding(14)
            }
            .background(Color.secondary.opacity(0.06))
            .accessibilityLabel("Contents of \(setup.file)")
            Divider()
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Button(setup.then == nil ? "Approve and run" : "Approve, run, then start the \(kind)") {
                        Task { await review.approveSetup() }
                    }
                    .buttonStyle(.borderedProminent)
                    Button(setup.then == nil ? "Not now" : "Skip it and start the \(kind)") {
                        Task { await review.skipSetup() }
                    }
                    if review.error.contains("changed since it was read") {
                        Button("Read it again") { Task { await review.rereadSetup() } }
                    }
                    Spacer()
                }
                .disabled(review.busy != nil)
                Text("SHA-256 \(setup.hash)")
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
            }
            .controlSize(.small)
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
        }
    }

    private var kind: String { setup.then == .shell ? "shell" : "agent" }
}

/// A two-way scroll view whose content starts at the top left when it is
/// smaller than the view, instead of in the middle.
struct TopLeadingScroll<Content: View>: View {
    @ViewBuilder let content: () -> Content

    var body: some View {
        GeometryReader { geometry in
            ScrollView([.vertical, .horizontal]) {
                content()
                    .frame(minWidth: geometry.size.width, minHeight: geometry.size.height, alignment: .topLeading)
            }
        }
    }
}
