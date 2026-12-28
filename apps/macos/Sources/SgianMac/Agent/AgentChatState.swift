import Foundation

struct ChatMessage: Identifiable, Equatable {
    enum Kind: Equatable {
        case user
        case assistant
        case tool
        case toolResult
        case error
        case historyElided
        /// A line about the conversation itself, such as an interrupted turn.
        case note
    }

    let id: UUID
    var kind: Kind
    var text: String
    var title: String?
    var detail: String?
    var toolUseID: String?
    var isError: Bool
    var isOpen: Bool
    var clientMessageID: String?
    var isPending = false

    init(
        id: UUID = UUID(),
        kind: Kind,
        text: String = "",
        title: String? = nil,
        detail: String? = nil,
        toolUseID: String? = nil,
        isError: Bool = false,
        isOpen: Bool = false
    ) {
        self.id = id
        self.kind = kind
        self.text = text
        self.title = title
        self.detail = detail
        self.toolUseID = toolUseID
        self.isError = isError
        self.isOpen = isOpen
    }
}

struct PendingPermission: Equatable {
    let requestID: String
    let toolName: String
    let input: JSONValue?
}

struct AgentTurnSummary: Equatable {
    let subtype: String?
    let costUSD: Double?
    let durationMS: Double?

    var label: String {
        var parts: [String] = []
        if let subtype, !subtype.isEmpty { parts.append(subtype.replacingOccurrences(of: "_", with: " ")) }
        if let costUSD { parts.append(String(format: "$%.4f", costUSD)) }
        if let durationMS { parts.append(String(format: "%.1fs", durationMS / 1000)) }
        return parts.joined(separator: " · ")
    }
}

struct AgentChatState: Equatable {
    private static let maximumMessages = 500

    var sessionID: String?
    var model: String?
    var messages: [ChatMessage] = []
    var busy = false
    var pendingPermission: PendingPermission?
    var lastTurn: AgentTurnSummary?
    var exited = false
    var exitCode: Int?
    var lastSequence: Double = 0

    mutating func replay(_ events: [JSONValue]) {
        events.forEach { apply($0) }
    }

    mutating func apply(_ event: JSONValue) {
        guard let object = event.objectValue,
              let kind = object["kind"]?.stringValue
        else { return }

        if let sequence = object["seq"]?.numberValue {
            guard sequence > lastSequence else { return }
            lastSequence = sequence
        }

        switch kind {
        case "user_message":
            guard let text = object["text"]?.stringValue else { break }
            let messageID = object["message_id"]?.stringValue
            if let messageID, let index = messages.firstIndex(where: { $0.kind == .user && $0.clientMessageID == messageID }) {
                messages[index].isPending = false
            } else {
                var message = ChatMessage(kind: .user, text: text)
                message.clientMessageID = messageID
                messages.append(message)
            }
            busy = true

        case "session":
            sessionID = object["session_id"]?.stringValue ?? sessionID
            model = object["model"]?.stringValue ?? model
            exited = false
            exitCode = nil

        case "message_start":
            closeOpenAssistant()
            messages.append(ChatMessage(kind: .assistant, isOpen: true))
            busy = true

        case "text_delta":
            guard let text = object["text"]?.stringValue, !text.isEmpty else { break }
            if let index = messages.lastIndex(where: { $0.kind == .assistant && $0.isOpen }) {
                messages[index].text += text
            } else {
                messages.append(ChatMessage(kind: .assistant, text: text, isOpen: true))
            }
            busy = true

        case "message_complete":
            closeOpenAssistant()

        case "tool_use":
            closeOpenAssistant()
            messages.append(ChatMessage(
                kind: .tool,
                title: object["name"]?.stringValue ?? "Tool",
                detail: object["input"]?.prettyPrinted,
                toolUseID: object["id"]?.stringValue
            ))

        case "tool_result":
            let toolID = object["tool_use_id"]?.stringValue
            let content = Self.normalizedToolContent(object["content"])
            let isError = object["is_error"]?.boolValue == true
            if let index = messages.lastIndex(where: { $0.kind == .tool && $0.toolUseID == toolID && $0.text.isEmpty }) {
                messages[index].text = content
                messages[index].isError = isError
            } else {
                messages.append(ChatMessage(kind: .toolResult, text: content, toolUseID: toolID, isError: isError))
            }

        case "permission_request":
            guard let requestID = object["request_id"]?.stringValue else { break }
            pendingPermission = PendingPermission(
                requestID: requestID,
                toolName: object["tool_name"]?.stringValue ?? "Tool",
                input: object["input"]
            )

        case "permission_resolved":
            if object["request_id"]?.stringValue == pendingPermission?.requestID {
                pendingPermission = nil
                if ["closed", "process_exit"].contains(object["reason"]?.stringValue) { busy = false }
            }

        case "turn_complete":
            closeOpenAssistant()
            busy = false
            pendingPermission = nil
            // The footer shows the last turn only, so an interrupt is also
            // written into the conversation where it happened.
            if object["subtype"]?.stringValue == "interrupted" {
                messages.append(ChatMessage(kind: .note, text: "Interrupted"))
            }
            lastTurn = AgentTurnSummary(
                subtype: object["subtype"]?.stringValue,
                costUSD: object["cost_usd"]?.numberValue,
                durationMS: object["duration_ms"]?.numberValue
            )

        case "error":
            messages.append(ChatMessage(
                kind: .error,
                text: object["message"]?.stringValue ?? "Agent error",
                isError: true
            ))

        case "process_exit":
            closeOpenAssistant()
            busy = false
            pendingPermission = nil
            exited = true
            exitCode = object["exit_code"]?.numberValue.map(Int.init)

        default:
            break
        }
        capMessages()
    }

    mutating func appendUserMessage(_ text: String, messageID: String? = nil) {
        var message = ChatMessage(kind: .user, text: text)
        message.clientMessageID = messageID
        message.isPending = messageID != nil
        messages.append(message)
        busy = true
        capMessages()
    }

    mutating func removeLastUserMessage(matching text: String, messageID: String? = nil) {
        guard let index = messages.lastIndex(where: {
            $0.kind == .user && (messageID == nil ? $0.text == text : $0.clientMessageID == messageID && $0.isPending)
        }) else { return }
        messages.remove(at: index)
        busy = false
    }

    /// Drop the local bubbles of prompts the daemon queued. A prompt sent
    /// while this client thought the pane idle gets a bubble at once; if the
    /// daemon queued it, it belongs in the queue list until it is sent, when
    /// its `user_message` event puts it in the conversation in order.
    mutating func dropQueuedBubbles(_ queue: [QueuedPrompt]) {
        let queued = Set(queue.compactMap(\.messageID))
        guard !queued.isEmpty else { return }
        messages.removeAll { message in
            message.kind == .user && message.isPending
                && message.clientMessageID.map(queued.contains) == true
        }
    }

    mutating func markPaneEnded(exitCode: Int? = nil) {
        closeOpenAssistant()
        busy = false
        pendingPermission = nil
        exited = true
        self.exitCode = exitCode
    }

    private mutating func closeOpenAssistant() {
        guard let index = messages.lastIndex(where: { $0.kind == .assistant && $0.isOpen }) else { return }
        messages[index].isOpen = false
    }

    private mutating func capMessages() {
        guard messages.count > Self.maximumMessages else { return }
        let removed = messages.count - Self.maximumMessages + 1
        let priorElided: Int
        if messages.first?.kind == .historyElided,
           let firstToken = messages.first?.text.split(separator: " ").first,
           let parsed = Int(firstToken) {
            priorElided = parsed
        } else {
            priorElided = 0
        }
        let newlyElided = messages.first?.kind == .historyElided ? max(0, removed - 1) : removed
        let totalElided = priorElided + newlyElided
        messages.removeFirst(removed)
        messages.insert(
            ChatMessage(kind: .historyElided, text: "\(totalElided) earlier messages are not shown"),
            at: 0
        )
    }

    private static func normalizedToolContent(_ value: JSONValue?) -> String {
        guard let value else { return "" }
        switch value {
        case let .string(text): return text
        case let .array(blocks):
            return blocks.compactMap { block in
                block.stringValue ?? block["text"]?.stringValue ?? block.prettyPrinted
            }.joined(separator: "\n")
        case .null: return ""
        default: return value.prettyPrinted
        }
    }
}

/// Agent text as inline Markdown: emphasis, code spans and links, with line
/// breaks kept as written. Block syntax (lists, headings, fences) is left as
/// the agent typed it.
enum AgentMarkdown {
    static func inline(_ text: String) -> AttributedString {
        let options = AttributedString.MarkdownParsingOptions(
            interpretedSyntax: .inlineOnlyPreservingWhitespace,
            failurePolicy: .returnPartiallyParsedIfPossible
        )
        guard var parsed = try? AttributedString(markdown: text, options: options) else {
            return AttributedString(text)
        }
        // The text comes from a model. Only a plain web link may open; any
        // other target (a file, a custom URL handler) stays as its label.
        for run in parsed.runs {
            guard let url = run.link else { continue }
            if TerminalLinkPolicy.externalURL(url.absoluteString) == nil {
                parsed[run.range].link = nil
            }
        }
        return parsed
    }
}
