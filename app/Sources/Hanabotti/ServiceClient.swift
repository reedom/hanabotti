import Foundation
import HanabottiCore

/// Talks to the resident service.
struct ServiceClient {
    static let place = findPlace()
    static let origin = place.origin
    private let key = AppKey()

    /// Those beside the usual one are other apps, so that nothing that opens it can lead to the usual service.
    private static func findPlace() -> ServicePlace {
        guard let name = Bundle.main.object(forInfoDictionaryKey: "HanabottiBeside") else {
            return ServicePlace(environment: ProcessInfo.processInfo.environment)
        }
        guard let beside = (name as? String).flatMap(Beside.init) else {
            FileHandle.standardError.write(Data("no hanabotti has the name \(name)\n".utf8))
            exit(1)
        }
        do {
            return try ServicePlace(of: beside, arguments: CommandLine.arguments)
        } catch {
            FileHandle.standardError.write(
                Data("start it with \"hanabotti \(beside.rawValue) start\": \(error)\n".utf8))
            exit(1)
        }
    }

    enum Failure: Error {
        case status(Int)
    }

    private func request(_ path: String) -> URLRequest {
        var request = URLRequest(url: URL(string: Self.origin + path)!)
        request.setValue("1", forHTTPHeaderField: "X-Hanabotti")
        request.setValue(Self.origin, forHTTPHeaderField: "Origin")
        return request
    }

    private func check(_ response: URLResponse) throws {
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(status) else { throw Failure.status(status) }
    }

    func status() async throws -> (status: AppStatus, waiting: Waiting) {
        let (data, response) = try await URLSession.shared.data(for: request("/api/state"))
        try check(response)
        return (try AppStatus(stateJSON: data), try Waiting(stateJSON: data))
    }

    func open(itemKey: String) async throws -> Shown {
        var request = request("/api/open")
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONEncoder().encode(["key": itemKey])
        let (data, response) = try await URLSession.shared.data(for: request)
        try check(response)
        return try Shown(answer: data)
    }

    /// Without an answer, the page may still be of use.
    func isGone(_ check: PageCheck) async -> Bool {
        guard let (data, response) = try? await URLSession.shared.data(for: request(check.question)),
            let status = (response as? HTTPURLResponse)?.statusCode
        else { return false }
        return check.isGone(status: status, answer: data)
    }

    /// Why the browser could not show the document. A purged one says so itself.
    func reasonAgainst(_ document: DocumentAddress) async -> String? {
        guard let (_, response) = try? await URLSession.shared.data(for: request(document.path)) else {
            return "hanabotti に接続できないので、ブラウザで開けません"
        }
        return (try? check(response)) == nil ? "図解が見つからないので、ブラウザで開けません" : nil
    }

    /// Returns the reason when the service refuses.
    func send(_ action: PageAction, body: Data) async throws -> String? {
        var request = request(action.path)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue(key.value, forHTTPHeaderField: AppKey.header)
        request.httpBody = body
        let (data, response) = try await URLSession.shared.data(for: request)
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        return (200..<300).contains(status) ? nil : String(decoding: data, as: UTF8.self)
    }

    /// Runs until the connection ends. The service sends a comment every 15 seconds, so silence times out.
    @MainActor
    func listen(
        receivesNotices: Bool, onConnect: () async -> Void, onEvent: (ServerEvent) async -> Void
    ) async throws {
        let client = receivesNotices ? "app" : "quiet-app"
        let (bytes, response) = try await URLSession.shared.bytes(for: request("/api/events?client=\(client)"))
        try check(response)
        try key.register(in: Self.place.directory)
        await onConnect()
        var parser = EventStreamParser()
        for try await byte in bytes {
            if let event = parser.feed(byte) { await onEvent(event) }
        }
    }
}
