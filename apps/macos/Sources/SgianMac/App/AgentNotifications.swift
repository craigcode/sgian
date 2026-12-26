import AppKit
import Foundation
import UserNotifications

/// What a change in an agent pane's attention is worth telling the person.
/// Pure, so the rules are tested without the notification centre
/// (docs/design/native-notifications.md).
enum AgentNotificationPolicy {
    enum Kind: String, Equatable {
        /// The agent is waiting on the person: a permission, a question.
        case needsInput = "needs_input"
        /// A turn ended: the agent is idle after working.
        case finished
    }

    struct Message: Equatable {
        var kind: Kind
        var title: String
        var body: String
    }

    /// The settings and the person's view, at the moment of the change.
    struct Context: Equatable {
        var notifyNeedsInput = true
        var notifyFinished = true
        /// The app is frontmost and this pane is the one selected in it.
        var looking = false
        /// The pane's process has exited: its last turn ending is not news.
        var exited = false
    }

    static func message(
        from old: AgentAttention?,
        to new: AgentAttention?,
        pane: String,
        agent: String?,
        tool: String?,
        status: AgentStatusNote? = nil,
        context: Context
    ) -> Message? {
        guard old != new, !context.looking else { return nil }
        let who = agent.map { "\(pane) (\($0))" } ?? pane
        switch new {
        case .needsInput where context.notifyNeedsInput:
            // A program's own words (OSC 7501) say more than a tool name.
            let body = status?.line
                ?? tool.map { "Wants to use \($0). Approve or deny it in the pane." }
                ?? "Waiting for your input."
            let title = switch status?.kind {
            case "permission": "\(who) asks permission"
            case "question": "\(who) has a question"
            case "auth": "\(who) needs you to sign in"
            default: "\(who) needs you"
            }
            return Message(kind: .needsInput, title: title, body: body)
        case .idle where old == .working && context.notifyFinished && !context.exited:
            if status?.isError == true {
                return Message(kind: .finished, title: "\(who) failed",
                               body: status?.line ?? "The program reported an error.")
            }
            return Message(kind: .finished, title: "\(who) finished",
                           body: status?.line ?? "The agent's turn is done.")
        default:
            return nil
        }
    }

    /// A notification's identifier: one per pane and kind, so a newer one
    /// replaces the last instead of piling up.
    static func identifier(workspace: String, paneID: String, kind: Kind) -> String {
        "sgian:\(kind.rawValue):\(workspace):\(paneID)"
    }
}

/// Posts agent notifications and routes a click back to the pane. Each
/// workspace window registers its model; a click finds the window that has
/// the pane.
@MainActor
final class AgentNotifier: NSObject, UNUserNotificationCenterDelegate {
    static let shared = AgentNotifier()

    static let needsInputKey = "notifyNeedsInput"
    static let finishedKey = "notifyFinished"

    private var models: [ObjectIdentifier: WeakModel] = [:]
    private var authorization: Task<Bool, Never>?

    /// The notification centre needs a real app bundle; a bare executable
    /// (swift run, swift test) has none, and asking for it would crash.
    private var center: UNUserNotificationCenter? {
        guard Bundle.main.bundleIdentifier != nil, Bundle.main.bundleURL.pathExtension == "app" else { return nil }
        return UNUserNotificationCenter.current()
    }

    func install() {
        center?.delegate = self
    }

    func register(_ model: WorkspaceModel) {
        models[ObjectIdentifier(model)] = WeakModel(model: model)
        models = models.filter { $0.value.model != nil }
    }

    func unregister(_ model: WorkspaceModel) {
        models.removeValue(forKey: ObjectIdentifier(model))
        updateBadge()
    }

    var settings: (needsInput: Bool, finished: Bool) {
        let defaults = UserDefaults.standard
        return (defaults.object(forKey: Self.needsInputKey) as? Bool ?? true,
                defaults.object(forKey: Self.finishedKey) as? Bool ?? true)
    }

    func post(_ message: AgentNotificationPolicy.Message, workspace: String, paneID: String) {
        guard let center else { return }
        let content = UNMutableNotificationContent()
        content.title = message.title
        content.body = message.body
        content.sound = message.kind == .needsInput ? .default : nil
        content.threadIdentifier = workspace
        content.userInfo = ["workspace": workspace, "pane_id": paneID]
        let identifier = AgentNotificationPolicy.identifier(workspace: workspace, paneID: paneID, kind: message.kind)
        Task {
            guard await authorized(center) else { return }
            try? await center.add(UNNotificationRequest(identifier: identifier, content: content, trigger: nil))
        }
    }

    /// Take back a "needs you" notification once the pane no longer does.
    func withdraw(workspace: String, paneID: String, kind: AgentNotificationPolicy.Kind) {
        let identifier = AgentNotificationPolicy.identifier(workspace: workspace, paneID: paneID, kind: kind)
        center?.removeDeliveredNotifications(withIdentifiers: [identifier])
    }

    /// The Dock badge counts panes waiting on the person, across windows.
    func updateBadge() {
        let waiting = models.values.compactMap(\.model).reduce(0) { $0 + $1.panesNeedingInput }
        NSApp?.dockTile.badgeLabel = waiting > 0 ? String(waiting) : nil
    }

    /// Whether notifications are allowed now. macOS asks the person once;
    /// after that the answer is read each time, so turning them on or off in
    /// System Settings takes effect without restarting the app.
    private func authorized(_ center: UNUserNotificationCenter) async -> Bool {
        let status = await center.notificationSettings().authorizationStatus
        switch status {
        case .authorized, .provisional:
            return true
        case .notDetermined:
            // One request at a time; a failed one is not remembered.
            if authorization == nil {
                authorization = Task {
                    (try? await center.requestAuthorization(options: [.alert, .sound])) ?? false
                }
            }
            let granted = await authorization?.value ?? false
            authorization = nil
            return granted
        default:
            return false
        }
    }

    // MARK: UNUserNotificationCenterDelegate

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        // Posted only when the person is not already looking at the pane, so
        // show it even while the app is frontmost.
        completionHandler([.banner, .sound, .list])
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        let info = response.notification.request.content.userInfo
        let workspace = info["workspace"] as? String
        let paneID = info["pane_id"] as? String
        Task { @MainActor in
            if let workspace, let paneID { self.reveal(workspace: workspace, paneID: paneID) }
            completionHandler()
        }
    }

    private func reveal(workspace: String, paneID: String) {
        guard let model = models.values.compactMap(\.model)
            .first(where: { $0.notificationWorkspace == workspace && $0.panes.contains { $0.id == paneID } })
        else { return }
        NSApp.activate(ignoringOtherApps: true)
        model.revealPane(paneID)
    }

    private struct WeakModel {
        weak var model: WorkspaceModel?
    }
}

extension WorkspaceModel {
    /// Events that can change an agent pane's attention.
    static let attentionEvents: Set<String> = ["agent_state", "agent_event", "pane_ended", "pane_created"]

    /// Names this workspace in a notification, so a click finds its window.
    var notificationWorkspace: String {
        (activeMachine.map { "\($0.name):" } ?? "") + workspaceURL.path
    }

    /// Agent panes waiting on the person.
    var panesNeedingInput: Int {
        seenAttention.values.filter { $0 == .needsInput }.count
    }

    /// Compare each agent pane's attention with what was last seen; post or
    /// withdraw notifications for the changes when `notify`, else only
    /// record them (state replayed on connect is not news).
    func noteAttentionChanges(notify: Bool) {
        var next: [String: AgentAttention] = [:]
        for pane in panes {
            if let attention = attention(for: pane.id) { next[pane.id] = attention }
        }
        let previous = seenAttention
        seenAttention = next
        let notifier = AgentNotifier.shared
        defer { notifier.updateBadge() }
        guard notify else { return }
        let settings = notifier.settings
        let workspace = notificationWorkspace
        for pane in panes {
            let old = previous[pane.id]
            let new = next[pane.id]
            guard old != new else { continue }
            if old == .needsInput {
                notifier.withdraw(workspace: workspace, paneID: pane.id, kind: .needsInput)
            }
            let context = AgentNotificationPolicy.Context(
                notifyNeedsInput: settings.needsInput,
                notifyFinished: settings.finished,
                looking: isLooking(at: pane.id),
                exited: paneStates[pane.id] == .ended
            )
            let agent = agentStates[pane.id]?.agent ?? agentSpecs[pane.id]?.backend.rawValue
            guard let message = AgentNotificationPolicy.message(
                from: old, to: new, pane: pane.title, agent: agent,
                tool: chats[pane.id]?.pendingPermission?.toolName,
                status: agentStates[pane.id]?.status, context: context
            ) else { continue }
            notifier.post(message, workspace: workspace, paneID: pane.id)
        }
    }

    /// The app is frontmost, this workspace's window is key, and the pane is
    /// the selected one.
    func isLooking(at paneID: String) -> Bool {
        NSApp?.isActive == true && hostWindow?.isKeyWindow == true && selectedPaneID == paneID
    }

    /// Bring this workspace's window forward on the pane, out of zoom onto
    /// another pane if needed.
    func revealPane(_ paneID: String) {
        hostWindow?.makeKeyAndOrderFront(nil)
        if zoomed, selectedPaneID != paneID { zoomed = false }
        select(paneID)
    }
}

