import SwiftUI

struct AgentChatView: View {
    @ObservedObject var model: WorkspaceModel
    let pane: Pane
    @State private var history: AgentHistoryTarget?

    /// Kept in the model, so review comments can wait here while a turn runs.
    private var draft: Binding<String> {
        Binding(get: { model.chatDrafts[pane.id] ?? "" }, set: { model.chatDrafts[pane.id] = $0 })
    }

    private var chat: AgentChatState { model.chats[pane.id] ?? AgentChatState() }

    private var queue: [QueuedPrompt] { model.queuedPrompts(for: pane.id) }

    private var draftIsEmpty: Bool {
        draft.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    /// While a turn runs the button stops it, unless there is text to send:
    /// then it adds the text to the turn or the queue.
    private var buttonInterrupts: Bool { chat.busy && draftIsEmpty }

    var body: some View {
        if let history, history == model.historyTargets[pane.id] {
            AgentHistoryView(model: model, target: history) {
                self.history = nil
            }
            .id(history)
        } else {
            liveChat
        }
    }

    private var liveChat: some View {
        VStack(spacing: 0) {
            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 16) {
                        if let target = model.historyTargets[pane.id] {
                            Button("Load earlier messages") { history = target }
                                .frame(maxWidth: .infinity)
                                .accessibilityIdentifier("open-agent-history")
                        } else if chat.messages.isEmpty && !chat.exited {
                            EmptyChatView()
                        }
                        ForEach(chat.messages) { message in
                            ChatMessageView(message: message).id(message.id)
                        }
                        if let permission = chat.pendingPermission {
                            PermissionCard(model: model, paneID: pane.id, permission: permission)
                                .id("permission")
                        }
                        if let footer = chat.lastTurn?.label, !footer.isEmpty, !chat.busy {
                            Text(footer)
                                .font(.caption.monospacedDigit())
                                .foregroundStyle(.secondary)
                                .frame(maxWidth: .infinity, alignment: .center)
                        }
                        if chat.exited {
                            Label("Agent exited — send a message to restart it", systemImage: "arrow.clockwise")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                .frame(maxWidth: .infinity, alignment: .center)
                        }
                        Color.clear.frame(height: 1).id("bottom")
                    }
                    .padding(.horizontal, 28)
                    .padding(.vertical, 24)
                    .frame(maxWidth: 850)
                    .frame(maxWidth: .infinity)
                }
                .onChange(of: scrollToken) { _ in
                    withAnimation(.easeOut(duration: 0.15)) { proxy.scrollTo("bottom", anchor: .bottom) }
                }
            }

            Divider()
            if !queue.isEmpty { queueList }
            composer
        }
        .background(Color(nsColor: .textBackgroundColor).opacity(0.35))
    }

    private var queueList: some View {
        VStack(alignment: .leading, spacing: 4) {
            ForEach(Array(queue.enumerated()), id: \.element.id) { index, prompt in
                HStack(spacing: 8) {
                    Text(index == 0 ? "Next" : "+\(index)")
                        .font(.caption.weight(.semibold).monospacedDigit())
                        .foregroundStyle(.secondary)
                        .frame(width: 34, alignment: .leading)
                    Text(prompt.text)
                        .font(.callout)
                        .lineLimit(1)
                        .truncationMode(.tail)
                        .help(prompt.text)
                    Spacer(minLength: 8)
                    Button {
                        model.removeQueuedPrompt(paneID: pane.id, id: prompt.id)
                    } label: {
                        Image(systemName: "xmark.circle.fill")
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(.secondary)
                    .help("Remove this queued prompt")
                    .accessibilityLabel("Remove queued prompt: \(prompt.text.prefix(80))")
                }
                .accessibilityElement(children: .contain)
            }
        }
        .padding(.horizontal, 16)
        .padding(.top, 10)
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Queued prompts")
    }

    private var composer: some View {
        HStack(alignment: .bottom, spacing: 10) {
            TextField(chat.busy ? "Message the agent while it works…" : "Message the agent…", text: draft, axis: .vertical)
                .textFieldStyle(.plain)
                .lineLimit(1...6)
                .padding(.horizontal, 12)
                .padding(.vertical, 9)
                .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay {
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .stroke(.separator.opacity(0.55), lineWidth: 1)
                }
                .accessibilityLabel("Message the agent")
                .onSubmit(send)

            Button {
                if buttonInterrupts { interrupt() } else { send() }
            } label: {
                Image(systemName: buttonInterrupts ? "stop.fill" : "arrow.up")
                    .font(.system(size: 13, weight: .bold))
                    .frame(width: 28, height: 28)
            }
            .buttonStyle(.borderedProminent)
            .tint(buttonInterrupts ? .red : .accentColor)
            .disabled(!chat.busy && draftIsEmpty)
            .help(buttonLabel)
            .accessibilityLabel(buttonLabel)
        }
        .padding(14)
    }

    private var scrollToken: String {
        "\(chat.messages.count):\(chat.messages.last?.text.count ?? 0):\(chat.pendingPermission?.requestID ?? "")"
    }

    private func send() {
        let text = draft.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }
        draft.wrappedValue = ""
        model.sendAgentMessage(paneID: pane.id, text: text)
    }

    private func interrupt() { model.interruptAgent(pane.id) }

    private var buttonLabel: String {
        if buttonInterrupts { return "Interrupt agent" }
        return chat.busy ? "Queue message" : "Send message"
    }
}

/// Show one page at a time. The normal subscription continues updating the
/// live chat, but archived permissions and messages never enter that chat.
private struct AgentHistoryView: View {
    @ObservedObject var model: WorkspaceModel
    let target: AgentHistoryTarget
    let close: () -> Void
    @State private var page: AgentTranscript?
    @State private var loading = true
    @State private var failed = false
    @State private var requestID = UUID()

    var body: some View {
        VStack(spacing: 0) {
            VStack(spacing: 6) {
                Button("Back to live chat", action: close)
                    .accessibilityIdentifier("close-agent-history")
                Text(model.chats[target.paneID]?.pendingPermission == nil
                     ? "Read-only history" : "Approval requested in live chat")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            .padding(10)
            Divider()
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 16) {
                    VStack(spacing: 8) {
                        if loading {
                            ProgressView("Loading earlier messages…")
                        } else if failed {
                            Text("Couldn’t load earlier messages.")
                            Button("Try again") { requestID = UUID() }
                        } else if page?.before != nil {
                            Button("Load earlier messages") { requestID = UUID() }
                        } else {
                            Text("Start of saved history").foregroundStyle(.secondary)
                        }
                    }
                    .frame(maxWidth: .infinity)
                    if let page {
                        if page.messages.isEmpty {
                            Text("No messages on this page.").foregroundStyle(.secondary)
                        }
                        ForEach(page.messages) { message in
                            ChatMessageView(message: message)
                        }
                    }
                }
                .padding(.horizontal, 28)
                .padding(.vertical, 24)
                .frame(maxWidth: 850)
                .frame(maxWidth: .infinity)
            }
            .id(requestID)
        }
        .background(Color(nsColor: .textBackgroundColor).opacity(0.35))
        .onExitCommand(perform: close)
        .task(id: requestID) {
            loading = true
            failed = false
            defer { loading = false }
            do {
                let cursor = page?.before ?? target.before
                page = try await model.earlierMessages(for: target, before: cursor)
            } catch is CancellationError {
                return
            } catch {
                failed = true
            }
        }
    }
}

private struct EmptyChatView: View {
    var body: some View {
        VStack(spacing: 12) {
            Image(systemName: "sparkles")
                .font(.system(size: 28, weight: .light))
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            Text("Start a conversation")
                .font(.title3.weight(.medium))
            Text("This agent runs in the Sgian daemon and will keep its session when this window closes.")
                .font(.callout)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
        }
        .frame(maxWidth: 420)
        .frame(maxWidth: .infinity, minHeight: 260)
    }
}

private struct ChatMessageView: View {
    let message: ChatMessage

    var body: some View {
        switch message.kind {
        case .user:
            HStack {
                // A fixed 100-point gutter can leave no text width in a
                // narrow split. Let the spacer expand only when room permits.
                Spacer(minLength: 12)
                Text(message.text)
                    .textSelection(.enabled)
                    .padding(.horizontal, 13)
                    .padding(.vertical, 9)
                    .background(Color.accentColor.opacity(0.16), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            }
        case .assistant:
            HStack(alignment: .top, spacing: 10) {
                DaggerMark(size: 17).foregroundStyle(Color.accentColor)
                Text(message.text.isEmpty ? AttributedString("…") : AgentMarkdown.inline(message.text))
                    .textSelection(.enabled)
                    .lineSpacing(3)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        case .tool:
            DisclosureGroup {
                VStack(alignment: .leading, spacing: 10) {
                    if let detail = message.detail, !detail.isEmpty {
                        Text(detail).font(.caption.monospaced()).textSelection(.enabled)
                    }
                    if !message.text.isEmpty {
                        Divider()
                        Text(message.text)
                            .font(.caption.monospaced())
                            .foregroundStyle(message.isError ? Color.red : Color.secondary)
                            .textSelection(.enabled)
                    }
                }
                .padding(.top, 8)
            } label: {
                Label(message.title ?? "Tool", systemImage: "wrench.and.screwdriver")
                    .font(.callout.weight(.medium))
            }
            .padding(11)
            .background(.quaternary.opacity(0.35), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        case .toolResult:
            Label {
                Text(message.text).font(.caption.monospaced()).textSelection(.enabled)
            } icon: {
                Image(systemName: message.isError ? "exclamationmark.triangle" : "checkmark.circle")
            }
            .foregroundStyle(message.isError ? Color.red : Color.secondary)
            .accessibilityElement(children: .combine)
            .accessibilityLabel("\(message.isError ? "Tool error" : "Tool result"): \(message.text)")
        case .error:
            Label(message.text, systemImage: "exclamationmark.triangle.fill")
                .foregroundStyle(.red)
                .padding(10)
                .background(Color.red.opacity(0.08), in: RoundedRectangle(cornerRadius: 8))
                .accessibilityLabel("Agent error: \(message.text)")
        case .historyElided, .note:
            Text(message.text)
                .font(.caption)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: .center)
        }
    }
}

private struct PermissionCard: View {
    @ObservedObject var model: WorkspaceModel
    let paneID: String
    let permission: PendingPermission

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Label("Permission requested", systemImage: "lock.shield")
                .font(.headline)
            Text(permission.toolName).font(.callout.weight(.semibold))
            if let input = permission.input, input != .null {
                Text(input.prettyPrinted)
                    .font(.caption.monospaced())
                    .textSelection(.enabled)
                    .padding(9)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(.black.opacity(0.08), in: RoundedRectangle(cornerRadius: 7))
            }
            HStack {
                Button("Deny", role: .destructive) {
                    model.answerPermission(
                        paneID: paneID,
                        requestID: permission.requestID,
                        allow: false,
                        message: "Denied by user"
                    )
                }
                Spacer()
                Button("Allow") {
                    model.answerPermission(paneID: paneID, requestID: permission.requestID, allow: true)
                }
                .buttonStyle(.borderedProminent)
            }
        }
        .padding(14)
        .background(Color.orange.opacity(0.1), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .stroke(Color.orange.opacity(0.35))
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Permission requested: \(permission.toolName)")
    }
}
