import Foundation

/// Where a link of the page opens.
public enum PagePlace: Equatable, Sendable {
    /// The window with the list. The path keeps its fragment.
    case main(String)
    /// A tab of its own. `key` tells whether that tab is open already.
    case tab(key: String, path: String)
    /// Another program.
    case outside(URL)

    public init?(url: URL, origin: String) {
        guard ["http", "https"].contains(url.scheme) else { return nil }
        guard url.absoluteString == origin || url.absoluteString.hasPrefix(origin + "/") else {
            self = .outside(url)
            return
        }
        let path = String(url.absoluteString.dropFirst(origin.count))
        let isTab = url.path == "/lessons" || ["/projects/", "/documents/", "/pulls/"].contains(where: url.path.hasPrefix)
        self = isTab ? .tab(key: url.path, path: path) : .main(path.isEmpty ? "/" : path)
    }
}
