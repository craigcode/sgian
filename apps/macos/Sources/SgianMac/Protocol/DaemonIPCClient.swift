import Foundation

enum DaemonClientError: LocalizedError {
    case tokenUnavailable(URL)
    case authentication(String)
    case request(String)
    case invalidResponse
    case backendUnavailable
    case backendLaunch(String)

    var errorDescription: String? {
        switch self {
        case let .tokenUnavailable(url): "Daemon token is unavailable at \(url.path)"
        case let .authentication(message): "Daemon authentication failed: \(message)"
        case let .request(message): message
        case .invalidResponse: "The daemon returned an invalid response"
        case .backendUnavailable:
            "The Sgian backend could not be found. Set SGIAN_BACKEND_BINARY or build the native app bundle."
        case let .backendLaunch(message): "Could not start the Sgian backend: \(message)"
        }
    }
}

final class DaemonIPCClient: @unchecked Sendable {
    private let locator: WorkspaceLocator
    /// Terminal key sequences must reach the daemon in exactly the order the
    /// view produced them. A serial queue also orders resize/focus relative to
    /// input, mirroring the existing Tauri terminal controller.
    private let requestQueue = DispatchQueue(label: "dev.sgian.native.ipc.requests", qos: .userInitiated)
    /// A subscription blocks in readLine for the life of the app, so it cannot
    /// share the serial request queue.
    private let subscriptionQueue = DispatchQueue(label: "dev.sgian.native.ipc.subscription", qos: .userInitiated)
    /// Requests that can take a while (git work for the Review window) run
    /// here, each on its own connection, so they never hold up terminal input
    /// queued behind them on the serial request queue.
    private let slowRequestQueue = DispatchQueue(
        label: "dev.sgian.native.ipc.slow", qos: .userInitiated, attributes: .concurrent
    )
    private let fileManager: FileManager

    init(locator: WorkspaceLocator, fileManager: FileManager = .default) {
        self.locator = locator
        self.fileManager = fileManager
    }

    /// Return the holder from the authenticated hello, before the model
    /// exposes controls. A workspace token has no bound holder.
    @discardableResult
    func connectOrLaunch() async throws -> String? {
        let binding = try await pingOrLaunch()
        return try await binding.resolveHolder {
            try await self.request(["command": .string("whoami")], as: JSONValue.self)
        }
    }

    private func pingOrLaunch() async throws -> ConnectionIdentity {
        do { return try await ping() }
        catch let error as DaemonClientError {
            if case .authentication = error { throw error }
        } catch {
            // Transport failure can mean the local helper needs to start.
        }
        try await launchBackend()
        var lastError: Error = DaemonClientError.invalidResponse
        for attempt in 0..<50 {
            do {
                return try await ping()
            } catch {
                lastError = error
            }
            try await Task.sleep(for: .milliseconds(attempt < 10 ? 50 : 100))
        }
        throw lastError
    }

    private func ping() async throws -> ConnectionIdentity {
        let (response, binding) = try await requestWithIdentity(
            ["command": .string("ping")], as: CommandOK.self, backgroundProbe: false
        )
        guard response.ok else { throw DaemonClientError.invalidResponse }
        return binding
    }

    func request<T: Decodable & Sendable>(
        _ fields: [String: JSONValue], as type: T.Type, backgroundProbe: Bool = false
    ) async throws -> T {
        try await requestWithIdentity(fields, as: type, backgroundProbe: backgroundProbe).0
    }

    private func requestWithIdentity<T: Decodable & Sendable>(
        _ fields: [String: JSONValue], as type: T.Type, backgroundProbe: Bool
    ) async throws -> (T, ConnectionIdentity) {
        try await withCheckedThrowingContinuation { continuation in
            requestQueue.async { [locator] in
                do {
                    let result = try Self.performRequest(
                        locator: locator, fields: fields, as: type, backgroundProbe: backgroundProbe
                    )
                    continuation.resume(returning: result)
                } catch {
                    continuation.resume(throwing: error)
                }
            }
        }
    }

    /// A request off the serial queue, waiting up to `timeout` seconds for
    /// its answer instead of the usual 20.
    func slowRequest<T: Decodable & Sendable>(
        _ fields: [String: JSONValue],
        as type: T.Type,
        timeout: Int
    ) async throws -> T {
        try await withCheckedThrowingContinuation { continuation in
            slowRequestQueue.async { [locator] in
                do {
                    let result = try Self.performRequest(locator: locator, fields: fields, as: type, readTimeout: timeout)
                    continuation.resume(returning: result.0)
                } catch {
                    continuation.resume(throwing: error)
                }
            }
        }
    }

    func subscribe(
        onReady: @escaping @Sendable () -> Void,
        onEvent: @escaping @Sendable (DaemonEvent) -> Void,
        onDisconnect: @escaping @Sendable (Error) -> Void
    ) -> Subscription {
        let subscription = Subscription()
        subscriptionQueue.async { [locator] in
            do {
                let authenticated = try Self.authenticatedSocket(locator: locator)
                let socket = authenticated.socket
                subscription.install(socket: socket)
                let request = JSONValue.object(["command": .string("subscribe")])
                try socket.writeLine(JSONEncoder.ipc.encode(request))
                if authenticated.supportsSubscribeAck {
                    let firstEvent = try JSONDecoder.ipc.decode(DaemonEvent.self, from: socket.readLine())
                    guard firstEvent.kind == "subscribe_ack" else {
                        throw DaemonClientError.request(
                            "Expected subscription acknowledgement, received \(firstEvent.kind)"
                        )
                    }
                }
                try socket.setReadTimeout(seconds: nil)
                onReady()
                while !subscription.isCancelled {
                    let line = try socket.readLine()
                    let event = try JSONDecoder.ipc.decode(DaemonEvent.self, from: line)
                    onEvent(event)
                }
            } catch {
                if !subscription.isCancelled { onDisconnect(error) }
            }
        }
        return subscription
    }

    private static func performRequest<T: Decodable & Sendable>(
        locator: WorkspaceLocator,
        fields: [String: JSONValue],
        as type: T.Type,
        readTimeout: Int? = nil,
        backgroundProbe: Bool = false
    ) throws -> (T, ConnectionIdentity) {
        let authenticated = try authenticatedSocket(locator: locator, backgroundProbe: backgroundProbe)
        let socket = authenticated.socket
        defer { socket.close() }
        if let readTimeout { try socket.setReadTimeout(seconds: readTimeout) }
        try socket.writeLine(JSONEncoder.ipc.encode(JSONValue.object(fields)))
        let response = try JSONDecoder.ipc.decode(IPCResponse.self, from: socket.readLine())
        guard response.ok else {
            throw DaemonClientError.request(response.error ?? "Daemon request failed")
        }
        let resultData = try JSONEncoder.ipc.encode(response.result)
        return (try JSONDecoder.ipc.decode(type, from: resultData), authenticated.identity)
    }

    /// Never present the interactive credential to other destinations while
    /// polling the sidebar. Explicit but unusable overrides must fail closed.
    static func clientToken(
        for locator: WorkspaceLocator,
        backgroundProbe: Bool = false,
        environment: [String: String] = ProcessInfo.processInfo.environment,
        workspaceCredential: (URL) throws -> String? = CredentialStore.load,
        machineCredential: (SavedMachine, URL) throws -> String? = CredentialStore.loadMachine
    ) throws -> String? {
        if !backgroundProbe {
            if let raw = environment["SGIAN_CLIENT_TOKEN"] {
                let token = raw.trimmingCharacters(in: .whitespacesAndNewlines)
                guard !token.isEmpty, token.utf8.count <= 4096,
                      token.rangeOfCharacter(from: .controlCharacters) == nil
                else { throw DaemonClientError.authentication("Invalid SGIAN_CLIENT_TOKEN") }
                return token
            }
            if let path = environment["SGIAN_CLIENT_TOKEN_FILE"] {
                let url = URL(fileURLWithPath: path)
                guard let token = try CredentialStore.readToken(at: url)
                else { throw DaemonClientError.tokenUnavailable(url) }
                return token
            }
        }
        if let machine = locator.machine {
            return try machineCredential(machine, locator.tokenURL)
        }
        return backgroundProbe ? nil : try workspaceCredential(locator.workspaceURL)
    }

    private static func authenticatedSocket(
        locator: WorkspaceLocator, backgroundProbe: Bool = false
    ) throws -> AuthenticatedSocket {
        let clientToken = try clientToken(for: locator, backgroundProbe: backgroundProbe)
        // Never send the root token beside a scoped credential.
        let fileToken = clientToken == nil && locator.machine == nil
            ? try CredentialStore.readToken(at: locator.tokenURL) ?? "" : ""
        guard !fileToken.isEmpty || clientToken != nil
        else { throw DaemonClientError.tokenUnavailable(locator.tokenURL) }

        let socket = try UnixSocket(path: locator.socketURL.path)
        var fields: [String: JSONValue] = [
            "type": .string("hello"),
            "version": .number(1),
            "token": .string(fileToken),
            "capabilities": .array([.string("subscribe-ack")]),
        ]
        if let clientToken { fields["client_token"] = .string(clientToken) }
        let hello = JSONValue.object(fields)
        try socket.writeLine(JSONEncoder.ipc.encode(hello))
        let response = try JSONDecoder.ipc.decode(IPCResponse.self, from: socket.readLine())
        guard response.ok else {
            socket.close()
            throw DaemonClientError.authentication(response.error ?? "rejected")
        }
        let capabilities = response.result["capabilities"]?.arrayValue?.compactMap(\.stringValue) ?? []
        return AuthenticatedSocket(
            socket: socket,
            identity: ConnectionIdentity(credentialed: clientToken != nil, identity: response.result["identity"]),
            supportsSubscribeAck: capabilities.contains("subscribe-ack")
        )
    }

    private func launchBackend() async throws {
        let executable = try locateBackend()
        try await withCheckedThrowingContinuation { continuation in
            requestQueue.async { [locator] in
                let process = Process()
                process.executableURL = executable
                do {
                    if let machine = locator.machine {
                        process.arguments = ["ctl", "--machine", machine.name, "--json", "ipc-endpoint"]
                        guard let token = try Self.clientToken(for: locator) else {
                            throw DaemonClientError.tokenUnavailable(locator.tokenURL)
                        }
                        var environment = ProcessInfo.processInfo.environment
                        environment["SGIAN_MACHINE_DESTINATION"] = machine.destinationID
                        environment["SGIAN_CLIENT_TOKEN"] = token
                        process.environment = environment
                    } else {
                        process.arguments = ["ctl", "--workspace", locator.workspaceURL.path, "sync", "off"]
                    }
                    let diagnostics = Pipe()
                    process.standardOutput = diagnostics
                    process.standardError = diagnostics
                    try process.run()
                    process.waitUntilExit()
                    if process.terminationStatus == 0 {
                        continuation.resume()
                    } else {
                        let data = diagnostics.fileHandleForReading.readDataToEndOfFile()
                        let message = String(data: data, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines)
                        continuation.resume(throwing: DaemonClientError.backendLaunch(message ?? "exit \(process.terminationStatus)"))
                    }
                } catch {
                    continuation.resume(throwing: error)
                }
            }
        }
    }

    private func locateBackend() throws -> URL {
        let environment = ProcessInfo.processInfo.environment
        var candidates: [URL] = []
        if let configured = environment["SGIAN_BACKEND_BINARY"], !configured.isEmpty {
            candidates.append(URL(fileURLWithPath: configured))
        }
        candidates.append(Bundle.main.bundleURL.appendingPathComponent("Contents/Helpers/sgian"))

        #if DEBUG
        let cwd = URL(fileURLWithPath: fileManager.currentDirectoryPath, isDirectory: true)
        candidates.append(cwd.appendingPathComponent("src-tauri/target/debug/sgian"))
        candidates.append(cwd.appendingPathComponent("src-tauri/target/release/sgian"))
        candidates.append(cwd.appendingPathComponent("../../src-tauri/target/debug/sgian").standardizedFileURL)
        candidates.append(cwd.appendingPathComponent("../../src-tauri/target/release/sgian").standardizedFileURL)
        #endif

        for directory in (environment["PATH"] ?? "").split(separator: ":") {
            candidates.append(URL(fileURLWithPath: String(directory)).appendingPathComponent("sgian"))
        }
        guard let match = candidates.first(where: { fileManager.isExecutableFile(atPath: $0.path) }) else {
            throw DaemonClientError.backendUnavailable
        }
        return match
    }
}

struct ConnectionIdentity: Sendable {
    let credentialed: Bool
    let identity: JSONValue?

    /// Older daemons omit identity in hello. A failed lookup must never
    /// substitute a local label for an authenticated credential.
    func resolveHolder(whoami: () async throws -> JSONValue) async throws -> String? {
        guard credentialed else { return nil }
        let resolved: JSONValue
        if let identity {
            resolved = identity
        } else {
            resolved = try await whoami()
        }
        guard resolved["root"]?.boolValue != true,
              let holder = resolved["holder"]?.stringValue, LeaseText.isValidHolder(holder)
        else { throw DaemonClientError.authentication("The credential has no valid bound holder.") }
        return holder
    }
}

private struct AuthenticatedSocket {
    let socket: UnixSocket
    let identity: ConnectionIdentity
    let supportsSubscribeAck: Bool
}

final class Subscription: @unchecked Sendable {
    private let lock = NSLock()
    private var socket: UnixSocket?
    private var cancelled = false

    var isCancelled: Bool { lock.withLock { cancelled } }

    func install(socket: UnixSocket) {
        lock.withLock {
            if cancelled { socket.close() } else { self.socket = socket }
        }
    }

    func cancel() {
        lock.withLock {
            cancelled = true
            socket?.close()
            socket = nil
        }
    }

    deinit { cancel() }
}
