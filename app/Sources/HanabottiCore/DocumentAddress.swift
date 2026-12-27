import Foundation

/// The page with nothing but one document. The only page of the service that the app opens in the browser.
public struct DocumentAddress: Equatable, Sendable {
    public let path: String
    public let url: URL

    /// None for the address of anything else.
    public init?(shown: String, origin: String) {
        guard shown.hasPrefix(origin + "/documents/"), shown.hasSuffix("/body") else { return nil }
        let digits = shown.dropFirst("\(origin)/documents/".count).dropLast("/body".count)
        guard !digits.isEmpty, digits.allSatisfy({ $0.isASCII && $0.isNumber }),
            let url = URL(string: "\(origin)/documents/\(digits)/body")
        else { return nil }
        path = "/documents/\(digits)/body"
        self.url = url
    }
}
