import Foundation

/// What the service answers when it has opened an item. The page puts it into words.
public struct Shown: Sendable {
    /// As the service wrote it.
    public let answer: String
    /// Nothing is left for the user to do.
    public let isInFront: Bool

    private struct Kind: Decodable {
        let kind: String
    }

    public init(answer: Data) throws {
        isInFront = try JSONDecoder().decode(Kind.self, from: answer).kind == "front"
        self.answer = String(decoding: answer, as: UTF8.self)
    }
}
