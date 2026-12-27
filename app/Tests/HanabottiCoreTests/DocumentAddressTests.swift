import Foundation
import Testing

@testable import HanabottiCore

@Test func onlyThePageOfADocumentHasAnAddressForTheBrowser() {
    let origin = "http://127.0.0.1:47822"
    func path(_ url: String) -> String? { DocumentAddress(shown: url, origin: origin)?.path }
    #expect(path(origin + "/documents/7/body") == "/documents/7/body")
    #expect(DocumentAddress(shown: origin + "/documents/7/body", origin: origin)?.url.absoluteString == origin + "/documents/7/body")
    for other in [
        origin + "/documents/7", origin + "/documents/7/body/", origin + "/documents/7/body?a=1",
        origin + "/documents/7/body#a", origin + "/documents/-7/body", origin + "/documents/+7/body",
        origin + "/documents/7/../8/body", origin + "/documents//body", origin + "/api/open", origin,
        "http://127.0.0.1:47823/documents/7/body", "http://127.0.0.1:478221/documents/7/body",
        "http://localhost:47822/documents/7/body", "https://127.0.0.1:47822/documents/7/body",
        "https://example.com/documents/7/body", "file:///documents/7/body", "about:srcdoc", "blob:\(origin)/7", "",
    ] {
        #expect(path(other) == nil, "\(other)")
    }
}
