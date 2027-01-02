import Foundation
import Testing

@testable import SgianMac

@Test func agentHistorySnapshotUsesExclusiveCursorsOnlyForClippedPanes() throws {
    let payload = Data(#"{"panes":[],"cwd":"/tmp","agent_history_before":{"partial":42,"omitted":0}}"#.utf8)
    let snapshot = try JSONDecoder.ipc.decode(WorkspaceSnapshot.self, from: payload)
    #expect(snapshot.agentHistoryBefore == ["partial": 42, "omitted": 0])
    let legacy = try JSONDecoder.ipc.decode(WorkspaceSnapshot.self, from: Data(#"{"panes":[],"cwd":"/tmp"}"#.utf8))
    #expect(legacy.agentHistoryBefore.isEmpty)

    let id = UUID()
    let partial = AgentHistoryTarget(generation: id, paneID: "partial", before: 42)
    let request = try partial.request(before: partial.before)
    #expect(request == ["command": .string("agent_history"), "pane_id": .string("partial"), "before_seq": .number(42)])
    #expect(partial != AgentHistoryTarget(generation: UUID(), paneID: "partial", before: 42))
    let omitted = AgentHistoryTarget(generation: id, paneID: "omitted", before: 0)
    let latest = try omitted.request(before: omitted.before)
    #expect(latest["before_seq"] == nil)
    #expect(latest["pane_id"] == .string("omitted"))
}

@Test func agentHistoryDisplaysOnePageWithoutReplayingArchivedApprovalsIntoLiveChat() throws {
    var live = AgentChatState()
    live.appendUserMessage("unsent", messageID: "local")
    live.apply(.object(["seq": .number(10), "kind": .string("permission_request"), "request_id": .string("current")]))
    let payload = Data(#"""
    {"events":[
      {"seq":5,"kind":"user_message","text":"first"},
      {"seq":6,"kind":"text_delta","text":"reply"},
      {"seq":7,"kind":"permission_request","request_id":"old"}
    ],"has_more":true}
    """#.utf8)
    let page = try JSONDecoder.ipc.decode(AgentHistoryPage.self, from: payload)
    let transcript = try page.transcript(before: 10)
    #expect(transcript.messages.map(\.text) == ["first", "reply"])
    #expect(transcript.before == 5)
    let cursor = try #require(transcript.before)
    let earlier = AgentHistoryPage(events: [
        .object(["seq": .number(3), "kind": .string("user_message"), "text": .string("earliest")]),
    ], hasMore: false)
    let first = try earlier.transcript(before: cursor)
    #expect(first.messages.map(\.text) == ["earliest"])
    #expect(first.before == nil)
    #expect(live.messages.map(\.text) == ["unsent"])
    #expect(live.pendingPermission?.requestID == "current")
    #expect(live.lastSequence == 10)
}

@Test func agentHistoryRejectsPagesThatDoNotAdvance() throws {
    let event = JSONValue.object(["seq": .number(7), "kind": .string("session")])
    let page = AgentHistoryPage(events: [event], hasMore: true)
    let latest = try page.transcript(before: 0)
    #expect(latest.before == 7)
    #expect(throws: DaemonClientError.self) { try page.transcript(before: 7) }
    #expect(throws: DaemonClientError.self) {
        try AgentHistoryPage(events: [], hasMore: true).transcript(before: 10)
    }
    #expect(throws: DaemonClientError.self) {
        try AgentHistoryPage(events: [event, event], hasMore: true).transcript(before: 10)
    }
}
