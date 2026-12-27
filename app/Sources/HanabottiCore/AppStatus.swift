import Foundation

public struct Counts: Equatable, Sendable {
    /// Questions that wait for an answer.
    public let questions: Int
    /// Messages that need attention.
    public let attention: Int

    public init(questions: Int, attention: Int) {
        self.questions = questions
        self.attention = attention
    }

    /// Work waits for the questions, and they would go unnoticed among the messages.
    public var badge: String {
        let count = questions > 0 ? questions : attention
        return count > 0 ? "\(count)" : ""
    }
}

public enum AppStatus: Equatable, Sendable {
    case unreachable
    case slackDisconnected(Counts)
    case ready(Counts)

    private struct State: Decodable {
        let slack: String
        let attention: Int
        let questions: Int
    }

    public init(stateJSON: Data) throws {
        let state = try JSONDecoder().decode(State.self, from: stateJSON)
        let counts = Counts(questions: state.questions, attention: state.attention)
        // "off" means that Slack is not configured, so nothing is missing.
        self = ["connected", "off"].contains(state.slack) ? .ready(counts) : .slackDisconnected(counts)
    }
}

/// What still waits for the user. Each is nil from an older service, which does not name them.
public struct Waiting: Decodable, Equatable, Sendable {
    /// They wait for an answer.
    public let questions: Set<Int>?
    /// The user has not seen them.
    public let replies: Set<Int>?

    private enum CodingKeys: String, CodingKey {
        case questions = "open_questions"
        case replies = "unseen_replies"
    }

    init(questions: Set<Int>?, replies: Set<Int>?) {
        self.questions = questions
        self.replies = replies
    }

    public init(stateJSON: Data) throws {
        self = try JSONDecoder().decode(Waiting.self, from: stateJSON)
    }

    /// Whether a notice was about some of these, and none of them waits any more.
    public func hasSettled(questions: [Int], replies: [Int]) -> Bool {
        func isOver(_ ids: [Int], _ waiting: Set<Int>?) -> Bool {
            guard let waiting else { return false }
            return !ids.isEmpty && waiting.isDisjoint(with: ids)
        }
        return isOver(questions, self.questions) || isOver(replies, self.replies)
    }
}

/// "!" says that something is wrong with receiving, so the count may be too low.
public func menuBarTitle(_ status: AppStatus) -> String {
    switch status {
    case .unreachable: "!"
    case .slackDisconnected(let counts): counts.badge.isEmpty ? "!" : "\(counts.badge) !"
    case .ready(let counts): counts.badge
    }
}
