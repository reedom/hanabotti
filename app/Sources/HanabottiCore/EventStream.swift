import Foundation

/// Whether nothing listens at the port any more. A connection that only broke, as in a sleep of the Mac, is not that.
public func hasServiceEnded(_ error: any Error) -> Bool {
    (error as? URLError)?.code == .cannotConnectToHost
}

public struct ServerEvent: Equatable, Sendable {
    public let name: String
    public let data: String

    public init(name: String, data: String) {
        self.name = name
        self.data = data
    }
}

public struct Notice: Decodable, Equatable, Sendable {
    public let title: String
    public let body: String
    public let itemKey: String?
    /// The app chooses the sound for it.
    public let isUrgent: Bool
    /// The questions that it is about. When none of them waits any more, it goes away.
    public let questions: [Int]
    /// The same for replies that the user has not seen.
    public let replies: [Int]
    /// The page that a click shows, as a path. Nil when the key says enough, and from an older service.
    public let page: String?

    private enum CodingKeys: String, CodingKey {
        case title, body, questions, replies, page
        case itemKey = "item_key"
        case isUrgent = "is_urgent"
    }

    init(
        title: String, body: String, itemKey: String?, isUrgent: Bool, questions: [Int], replies: [Int] = [],
        page: String? = nil
    ) {
        self.title = title
        self.body = body
        self.itemKey = itemKey
        self.isUrgent = isUrgent
        self.questions = questions
        self.replies = replies
        self.page = page
    }

    public init(from decoder: any Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        title = try values.decode(String.self, forKey: .title)
        body = try values.decode(String.self, forKey: .body)
        itemKey = try values.decodeIfPresent(String.self, forKey: .itemKey)
        // An older service sends none of these.
        isUrgent = try values.decodeIfPresent(Bool.self, forKey: .isUrgent) ?? false
        questions = try values.decodeIfPresent([Int].self, forKey: .questions) ?? []
        replies = try values.decodeIfPresent([Int].self, forKey: .replies) ?? []
        page = try values.decodeIfPresent(String.self, forKey: .page)
    }
}

/// Parses Server-Sent Events byte by byte. `URLSession.AsyncBytes.lines` drops the blank lines that end events.
public struct EventStreamParser {
    private var line: [UInt8] = []
    private var name = ""
    private var data: [String] = []

    public init() {}

    public mutating func feed(_ byte: UInt8) -> ServerEvent? {
        guard byte == UInt8(ascii: "\n") else {
            line.append(byte)
            return nil
        }
        if line.last == UInt8(ascii: "\r") { line.removeLast() }
        defer { line.removeAll(keepingCapacity: true) }
        return finishLine(String(decoding: line, as: UTF8.self))
    }

    private mutating func finishLine(_ text: String) -> ServerEvent? {
        if text.isEmpty {
            defer {
                name = ""
                data = []
            }
            return name.isEmpty ? nil : ServerEvent(name: name, data: data.joined(separator: "\n"))
        }
        let parts = text.split(separator: ":", maxSplits: 1, omittingEmptySubsequences: false)
        var value = parts.count > 1 ? parts[1] : ""
        if value.first == " " { value.removeFirst() }
        switch parts[0] {
        case "event": name = String(value)
        case "data": data.append(String(value))
        default: break
        }
        return nil
    }
}

/// What a click on a notification shows.
public enum NoticeTarget: Equatable, Sendable {
    case window
    case question(Int)
    /// A page of the service, never one outside of it.
    case page(PagePlace)
    /// Opened by the service, in the program that the item came from.
    case item(String)

    public init(key: String?, page: String?, origin: String) {
        if let page, page.hasPrefix("/"), let url = URL(string: origin + page),
            let place = PagePlace(url: url, origin: origin)
        {
            self = .page(place)
            return
        }
        guard let key else {
            self = .window
            return
        }
        let parts = key.split(separator: ":", maxSplits: 1)
        switch parts.first {
        case "question": self = Int(parts.last ?? "").map(NoticeTarget.question) ?? .window
        case "work", "service": self = .window
        default: self = .item(key)
        }
    }
}
