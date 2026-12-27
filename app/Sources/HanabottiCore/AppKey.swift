import CryptoKit
import Foundation

/// Proves to the service that an answer comes from this app. The key itself stays in memory.
public struct AppKey: Sendable {
    public static let header = "X-Hanabotti-Key"
    public static let fileName = "app-key"
    public let value: String

    public init() {
        value = SymmetricKey(size: .bits256).withUnsafeBytes { Data($0).base64EncodedString() }
    }

    init(value: String) { self.value = value }

    /// Leaves the hash next to the database, where the service reads it.
    public func register(in directory: URL) throws {
        let hash = SHA256.hash(data: Data(value.utf8)).map { String(format: "%02x", $0) }.joined()
        let file = directory.appending(path: Self.fileName)
        try Data(hash.utf8).write(to: file, options: .atomic)
        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: file.path)
    }
}

/// A hanabotti beside the usual one, with an app of its own. The name is that of its command.
public enum Beside: String, Sendable {
    case stage
    case trial

    /// What the user calls it.
    public var label: String {
        switch self {
        case .stage: "撮影用"
        case .trial: "お試し用"
        }
    }

    /// Its command leaves the marker in the folder that it made, so nothing else is ever taken for one.
    fileprivate var markerName: String { "hanabotti-\(rawValue).json" }

    fileprivate var directory: URL {
        switch self {
        case .stage: .cachesDirectory.appending(path: "hanabotti-stage")
        case .trial: .homeDirectory.appending(path: ".local/share/hanabotti-trial/data")
        }
    }
}

/// Where the service runs. The variables are the ones of the service, for trial runs.
public struct ServicePlace: Sendable {
    public let origin: String
    public let directory: URL
    public let kind: Kind

    public enum Kind: Equatable, Sendable {
        case usual
        /// For a look at a change. Leaves the settings of the Mac alone, and shows no notices.
        case quiet
        /// Lasts as long as its service.
        case beside(Beside)
    }

    public enum Failure: Error {
        case usualPort
    }

    /// Tells the apps apart where they look the same. None for the usual one.
    public var label: String? {
        if case .beside(let beside) = kind { beside.label } else { nil }
    }

    private struct Marker: Decodable {
        let port: Int
    }

    private static let usualPort = "47822"

    /// The place that the command made. A click on an old notice opens the app without `arguments`.
    /// macOS reads "-folder PATH" as a setting. It might take another form for a file to open.
    public init(of beside: Beside, arguments: [String]) throws {
        let named = arguments.firstIndex(of: "-folder").map { arguments[($0 + 1)...] }?.first
        directory = named.map { URL(filePath: $0) } ?? beside.directory
        let marker = try JSONDecoder().decode(
            Marker.self, from: Data(contentsOf: directory.appending(path: beside.markerName)))
        guard "\(marker.port)" != Self.usualPort else { throw Failure.usualPort }
        origin = "http://127.0.0.1:\(marker.port)"
        kind = .beside(beside)
    }

    public init(environment: [String: String]) {
        kind = environment["HANABOTTI_DB"] == nil ? .usual : .quiet
        origin = "http://127.0.0.1:" + (environment["HANABOTTI_PORT"] ?? Self.usualPort)
        directory =
            environment["HANABOTTI_DB"].map { URL(filePath: $0).deletingLastPathComponent() }
            ?? URL.applicationSupportDirectory.appending(path: "hanabotti")
    }
}
