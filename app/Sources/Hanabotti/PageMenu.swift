import AppKit
import HanabottiCore
import WebKit

/// The menu of a right click. Opens the document below it in the browser, and leaves out what does nothing in the app.
///
/// WebKit has an item that opens a frame, but not on words, and it would share its way with the scripts of the document.
/// The item here has a way of its own, which no page reaches.
@MainActor
final class PageMenu: NSObject, WKScriptMessageHandler {
    static let title = "ブラウザで開く"
    private static let handler = "hanabottiMenu"
    /// The scripts of the pages see nothing of it.
    private static let world = WKContentWorld.world(name: "menu")
    /// WebKit does not document these names. If one changes, its item only shows again.
    private static let withoutEffect: Set<String> = [
        "WKMenuItemIdentifierOpenFrameInNewWindow", "WKMenuItemIdentifierOpenImageInNewWindow",
        "WKMenuItemIdentifierOpenMediaInNewWindow", "WKMenuItemIdentifierDownloadImage",
        "WKMenuItemIdentifierDownloadMedia", "WKMenuItemIdentifierDownloadLinkedFile",
        // Links to other places do nothing here. The one for a new window works for all of them.
        "WKMenuItemIdentifierOpenLink",
    ]
    /// A document must not open anything.
    private static let withoutEffectInDocuments: Set<String> = ["WKMenuItemIdentifierOpenLinkInNewWindow"]

    private let origin: String
    private let onOpen: (DocumentAddress) -> Void
    private var isInFrame = false
    private var document: DocumentAddress?

    init(origin: String, onOpen: @escaping (DocumentAddress) -> Void) {
        self.origin = origin
        self.onOpen = onOpen
    }

    /// WebKit tells what is below the mouse only through the page. The message comes before the menu.
    func listen(in controller: WKUserContentController) {
        controller.add(self, contentWorld: Self.world, name: Self.handler)
        controller.addUserScript(
            WKUserScript(
                source: """
                    addEventListener('contextmenu', ({ isTrusted, target }) => {
                        if (!isTrusted) return;
                        const image = target instanceof HTMLImageElement ? target.src : '';
                        webkit.messageHandlers.\(Self.handler).postMessage(image);
                    }, true);
                    """, injectionTime: .atDocumentStart, forMainFrameOnly: false, in: Self.world))
    }

    func forget(in controller: WKUserContentController) {
        controller.removeScriptMessageHandler(forName: Self.handler, contentWorld: Self.world)
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        isInFrame = !message.frameInfo.isMainFrame
        // Nothing that a document says decides which one it is.
        let shown = isInFrame ? message.frameInfo.request.url?.absoluteString : message.body as? String
        // After a link to a part of the document, its address names the part, too.
        let whole = shown.map { String($0.prefix { $0 != "#" }) }
        document = whole.flatMap { DocumentAddress(shown: $0, origin: origin) }
    }

    func edit(_ menu: NSMenu) {
        // A menu without a message of its own must not get the document of the last one.
        defer { (isInFrame, document) = (false, nil) }
        let left = isInFrame ? Self.withoutEffect.union(Self.withoutEffectInDocuments) : Self.withoutEffect
        for item in menu.items where left.contains(item.identifier?.rawValue ?? "") { menu.removeItem(item) }
        while menu.items.first?.isSeparatorItem == true { menu.removeItem(at: 0) }
        guard let document else { return }
        let item = NSMenuItem(title: Self.title, action: #selector(open(_:)), keyEquivalent: "")
        item.target = self
        item.representedObject = document
        if !menu.items.isEmpty { menu.insertItem(.separator(), at: 0) }
        menu.insertItem(item, at: 0)
    }

    @objc private func open(_ item: NSMenuItem) {
        guard let document = item.representedObject as? DocumentAddress else { return }
        onOpen(document)
    }
}
