import Foundation

/// Bind the history reader to the same workspace and snapshot as its pane.
/// A new workspace can reuse both the pane ID and the sequence number.
struct AgentHistoryTarget: Hashable {
    let generation: UUID
    let paneID: String
    let before: UInt64

    func request(before cursor: UInt64) throws -> [String: JSONValue] {
        var fields: [String: JSONValue] = [
            "command": .string("agent_history"),
            "pane_id": .string(paneID),
        ]
        if cursor > 0 {
            guard let value = Double(exactly: cursor) else { throw DaemonClientError.invalidResponse }
            fields["before_seq"] = .number(value)
        }
        return fields
    }
}

struct AgentHistoryPage: Decodable, Sendable {
    let events: [JSONValue]
    let hasMore: Bool

    enum CodingKeys: String, CodingKey {
        case events
        case hasMore = "has_more"
    }

    /// Use an independent reducer. Historical permissions, queue state and
    /// completion events cannot change the active chat or expose actions.
    func transcript(before cursor: UInt64) throws -> AgentTranscript {
        var chat = AgentChatState()
        var first: UInt64?
        for event in events {
            guard let sequence = event["seq"]?.numberValue,
                  let number = UInt64(exactly: sequence),
                  sequence > chat.lastSequence, cursor == 0 || number < cursor,
                  event["kind"]?.stringValue != nil
            else { throw DaemonClientError.invalidResponse }
            if first == nil { first = number }
            chat.apply(event)
        }
        if first == nil && hasMore { throw DaemonClientError.invalidResponse }
        return AgentTranscript(messages: chat.messages, before: hasMore ? first : nil)
    }
}

struct AgentTranscript {
    let messages: [ChatMessage]
    let before: UInt64?
}
