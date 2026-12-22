import Foundation
import Testing
@testable import SgianMac

private typealias Policy = AgentNotificationPolicy

@Test func needsInputNotifiesWithTheToolItWantsAndChimes() throws {
    let message = try #require(Policy.message(
        from: .working, to: .needsInput, pane: "api", agent: "claude", tool: "Bash", context: .init()
    ))
    #expect(message.kind == .needsInput)
    #expect(message.title == "api (claude) needs you")
    #expect(message.body.contains("Bash"))

    let plain = try #require(Policy.message(
        from: nil, to: .needsInput, pane: "api", agent: nil, tool: nil, context: .init()
    ))
    #expect(plain.title == "api needs you")
    #expect(plain.body == "Waiting for your input.")
}

@Test func onlyAnEndedTurnCountsAsFinished() throws {
    let done = try #require(Policy.message(
        from: .working, to: .idle, pane: "web", agent: "codex", tool: nil, context: .init()
    ))
    #expect(done.kind == .finished)
    #expect(done.title == "web (codex) finished")
    // A new pane settling, an answered question and an exit are not news.
    #expect(Policy.message(from: nil, to: .idle, pane: "web", agent: nil, tool: nil, context: .init()) == nil)
    #expect(Policy.message(from: .needsInput, to: .idle, pane: "web", agent: nil, tool: nil, context: .init()) == nil)
    #expect(Policy.message(from: .working, to: .idle, pane: "web", agent: nil, tool: nil,
                           context: .init(exited: true)) == nil)
    #expect(Policy.message(from: .idle, to: .working, pane: "web", agent: nil, tool: nil, context: .init()) == nil)
    #expect(Policy.message(from: .needsInput, to: .needsInput, pane: "web", agent: nil, tool: nil,
                           context: .init()) == nil)
}

@Test func settingsAndLookingAtThePaneSilenceNotifications() {
    let off = Policy.Context(notifyNeedsInput: false, notifyFinished: false)
    #expect(Policy.message(from: .working, to: .needsInput, pane: "p", agent: nil, tool: nil, context: off) == nil)
    #expect(Policy.message(from: .working, to: .idle, pane: "p", agent: nil, tool: nil, context: off) == nil)
    // Each setting is separate.
    let onlyInput = Policy.Context(notifyNeedsInput: true, notifyFinished: false)
    #expect(Policy.message(from: .working, to: .needsInput, pane: "p", agent: nil, tool: nil, context: onlyInput) != nil)
    #expect(Policy.message(from: .working, to: .idle, pane: "p", agent: nil, tool: nil, context: onlyInput) == nil)

    let looking = Policy.Context(looking: true)
    #expect(Policy.message(from: .working, to: .needsInput, pane: "p", agent: nil, tool: nil, context: looking) == nil)
    #expect(Policy.message(from: .working, to: .idle, pane: "p", agent: nil, tool: nil, context: looking) == nil)
}

@Test func identifiersReplacePerPaneAndKind() {
    let one = Policy.identifier(workspace: "/w", paneID: "pane-1", kind: .needsInput)
    #expect(one == Policy.identifier(workspace: "/w", paneID: "pane-1", kind: .needsInput))
    #expect(one != Policy.identifier(workspace: "/w", paneID: "pane-1", kind: .finished))
    #expect(one != Policy.identifier(workspace: "/w", paneID: "pane-2", kind: .needsInput))
    #expect(one != Policy.identifier(workspace: "/other", paneID: "pane-1", kind: .needsInput))
}

/// Outside an app bundle (swift test) the notifier posts nothing and does
/// not crash; the badge count follows the panes waiting.
@Test @MainActor func theNotifierIsInertWithoutABundleAndCountsWaitingPanes() {
    let model = WorkspaceModel()
    model.seenAttention = ["a": .needsInput, "b": .working, "c": .needsInput]
    #expect(model.panesNeedingInput == 2)
    let message = Policy.Message(kind: .needsInput, title: "t", body: "b")
    AgentNotifier.shared.post(message, workspace: model.notificationWorkspace, paneID: "a")
    AgentNotifier.shared.withdraw(workspace: model.notificationWorkspace, paneID: "a", kind: .needsInput)
    #expect(!model.isLooking(at: "a"))
    AgentNotifier.shared.unregister(model)
}
