/// What the app tells its pages about the service.
public enum PageNews: String {
    case changed, lost
}

/// What the page may send. It cannot name a path of its own.
public enum PageAction: String {
    case answer, comment, reach, instruct, close, reopen, stop, resume, production

    public var path: String {
        switch self {
        case .answer, .comment: "/api/questions/\(rawValue)"
        case .reach, .close, .reopen, .stop, .resume, .production: "/api/\(rawValue)"
        case .instruct: "/api/instructions"
        }
    }
}
