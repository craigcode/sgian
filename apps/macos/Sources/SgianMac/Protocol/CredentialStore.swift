import Darwin
import Foundation
import Security

/// Per-workspace client credentials (docs/design/client-identity.md) in the
/// login Keychain, indexed by local workspace path or saved destination.
/// Interactive connections prefer an explicit environment credential.
/// Background machine probes use only that destination's credential.
enum CredentialStore {
    private static let service = "dev.sgian.client-credential"

    private static func query(forAccount account: String) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
    }

    private static func query(for workspace: URL) -> [String: Any] {
        query(forAccount: workspace.standardizedFileURL.path)
    }

    private static func loadAccount(_ account: String) throws -> String? {
        var query = query(forAccount: account)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var item: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &item)
        return try decodedToken(status: status, data: item as? Data)
    }

    /// Only an absent entry permits lookup of a different credential.
    static func decodedToken(status: OSStatus, data: Data?) throws -> String? {
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data,
              let token = String(data: data, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines),
              !token.isEmpty, token.utf8.count <= 4096,
              token.rangeOfCharacter(from: .controlCharacters) == nil
        else { throw DaemonClientError.authentication("The saved credential could not be read. Check the login Keychain.") }
        return token
    }

    @discardableResult
    private static func saveAccount(_ token: String?, account: String) -> Bool {
        let base = query(forAccount: account)
        guard let token = token?.trimmingCharacters(in: .whitespacesAndNewlines), !token.isEmpty else {
            let status = SecItemDelete(base as CFDictionary)
            return status == errSecSuccess || status == errSecItemNotFound
        }
        let value = Data(token.utf8)
        guard (try? decodedToken(status: errSecSuccess, data: value)) != nil else { return false }
        // Replacing a credential must preserve the prior one on write failure.
        let status = SecItemUpdate(base as CFDictionary, [kSecValueData as String: value] as CFDictionary)
        if status != errSecItemNotFound { return status == errSecSuccess }
        var add = base
        add[kSecValueData as String] = value
        add[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        return SecItemAdd(add as CFDictionary, nil) == errSecSuccess
    }

    static func load(for workspace: URL) throws -> String? {
        try loadAccount(workspace.standardizedFileURL.path)
    }

    /// Store (replacing any previous item) or, with nil, remove.
    @discardableResult
    static func save(_ token: String?, for workspace: URL) -> Bool {
        saveAccount(token, account: workspace.standardizedFileURL.path)
    }

    /// Validate the opened descriptor, including when the path is supplied
    /// through the environment. A missing optional file is the only absence.
    static func readToken(at url: URL) throws -> String? {
        let fd = Darwin.open(url.path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK)
        guard fd >= 0 else {
            if errno == ENOENT { return nil }
            throw DaemonClientError.tokenUnavailable(url)
        }
        let file = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        defer { try? file.close() }
        var info = stat()
        let maxBytes = 4098 // 4096 token bytes and an optional CRLF
        guard fstat(fd, &info) == 0, (info.st_mode & S_IFMT) == S_IFREG,
              info.st_uid == geteuid(), info.st_mode & 0o077 == 0, info.st_size <= maxBytes
        else { throw DaemonClientError.tokenUnavailable(url) }
        let bytes = try file.read(upToCount: maxBytes + 1) ?? Data()
        guard bytes.count <= maxBytes, let contents = String(data: bytes, encoding: .utf8),
              let first = contents.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline).first
        else { throw DaemonClientError.tokenUnavailable(url) }
        let token = first.trimmingCharacters(in: .whitespaces)
        guard !token.isEmpty, token.utf8.count <= 4096,
              token.rangeOfCharacter(from: .controlCharacters) == nil
        else { throw DaemonClientError.tokenUnavailable(url) }
        return token
    }

    static func loadMachine(_ machine: SavedMachine, fallbackTokenURL: URL) throws -> String? {
        if let token = try loadAccount(machine.credentialAccount) { return token }
        return try readToken(at: fallbackTokenURL)
    }

    @discardableResult
    static func saveMachine(_ token: String?, for machine: SavedMachine) -> Bool {
        saveAccount(token, account: machine.credentialAccount)
    }
}
