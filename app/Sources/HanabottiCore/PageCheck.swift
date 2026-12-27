import Foundation

/// Whether the service still has what a page is about. The page itself always loads, and would only say that it is gone.
public struct PageCheck: Equatable, Sendable {
    private enum Subject: Equatable {
        case work(Int)
        case document(Int)
        case pull
    }

    private let subject: Subject
    /// What to ask the service.
    public let question: String

    /// None for a page that never goes away. `path` has no query.
    public init?(path: String) {
        let parts = path.split(separator: "/").map(String.init)
        switch (parts.first, parts.count) {
        case ("projects", 2):
            guard let work = Int(parts[1]) else { return nil }
            (subject, question) = (.work(work), "/api/board")
        case ("documents", 2):
            guard let document = Int(parts[1]) else { return nil }
            (subject, question) = (.document(document), "/api/documents/\(document)")
        case ("pulls", 4):
            (subject, question) = (.pull, "/api/changes?repo=\(parts[1])/\(parts[2])&number=\(parts[3])")
        default: return nil
        }
    }

    /// Only a clear answer counts.
    public func isGone(status: Int, answer: Data) -> Bool {
        switch subject {
        case .pull: return status == 404
        case .document(let id):
            if status == 404 { return true }
            guard status == 200, let answer = try? JSONSerialization.jsonObject(with: answer) else { return false }
            return Self.isPurged(id, in: answer)
        case .work(let id):
            guard status == 200, let board = try? JSONSerialization.jsonObject(with: answer) as? [String: Any],
                let works = board["works"] as? [[String: Any]], let closed = board["closed"] as? [[String: Any]]
            else { return false }
            return !(works + closed).contains { $0["id"] as? Int == id }
        }
    }

    /// A document can belong to a question, a message in it, or a reply.
    private static func isPurged(_ id: Int, in value: Any) -> Bool {
        if let list = value as? [Any] { return list.contains { isPurged(id, in: $0) } }
        guard let fields = value as? [String: Any] else { return false }
        if fields["id"] as? Int == id, fields["is_purged"] as? Bool == true { return true }
        return fields.values.contains { isPurged(id, in: $0) }
    }
}
