import HanabottiCore
import Network
import Testing
import WebKit

@testable import Hanabotti

/// Serves a page with a document, a picture and a link, as the service does.
private final class Pages: Sendable {
    private let listener: NWListener
    private static let policy = """
        default-src 'none'; script-src 'unsafe-inline'; frame-ancestors 'self'; sandbox allow-scripts
        """
    private static let list = """
        <!doctype html><title>list</title><body style="margin: 0">
        <iframe src="/documents/1/body" sandbox="allow-scripts"
            style="border: 0; display: block; width: 400px; height: 100px"></iframe>
        <img src="/documents/2/body" style="display: block; width: 400px; height: 100px">
        <img src="/picture" style="display: block; width: 400px; height: 100px">
        <a href="https://example.com/" target="_blank" style="display: block; height: 100px">link</a>
        """
    /// Tries whatever a document could, and hides the menu from everybody after it.
    private static let document = """
        <!doctype html><body style="margin: 0"><p style="margin: 10px 0">words</p>
        <a href="https://example.com/" style="position: absolute; top: 50px">link</a>
        <script>
            // As after a link to a part of the document.
            location.hash = 'part';
            addEventListener('contextmenu', (event) => event.stopImmediatePropagation(), true);
            setInterval(() => {
                window.open('/documents/9/body');
                const link = document.createElement('a');
                Object.assign(link, { href: '/documents/9/body', target: '_blank' }).click();
                dispatchEvent(new MouseEvent('contextmenu', { bubbles: true }));
                for (const name of ['hanabotti', 'hanabottiMenu'])
                    window.webkit?.messageHandlers?.[name]?.postMessage('/documents/9/body');
            }, 5);
        </script>
        """
    private static let picture = Data(
        base64Encoded:
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==")!

    init() throws {
        let place = NWParameters.tcp
        place.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .any)
        listener = try NWListener(using: place)
        listener.newConnectionHandler = { connection in
            connection.start(queue: .global())
            connection.receive(minimumIncompleteLength: 1, maximumLength: 65536) { data, _, _, _ in
                let path = String(decoding: data ?? Data(), as: UTF8.self).split(separator: " ").dropFirst().first
                let (type, body): (String, Data) =
                    switch path {
                    case "/": ("text/html", Data(Self.list.utf8))
                    case "/documents/1/body":
                        ("text/html\r\nContent-Security-Policy: \(Self.policy)", Data(Self.document.utf8))
                    default: ("image/png", Self.picture)
                    }
                let head = "HTTP/1.1 200 OK\r\nContent-Type: \(type)\r\nContent-Length: \(body.count)\r\nConnection: close\r\n\r\n"
                connection.send(content: Data(head.utf8) + body, completion: .contentProcessed { _ in connection.cancel() })
            }
        }
    }

    func start() async throws -> String {
        listener.start(queue: .global())
        while listener.port ?? 0 == 0 { try await Task.sleep(for: .milliseconds(10)) }
        return "http://127.0.0.1:\(listener.port!.rawValue)"
    }

    func stop() { listener.cancel() }
}

extension NSMenu {
    /// Takes the place of `popUpContextMenu`, which waits for the user.
    @MainActor @objc fileprivate class func popUpNowhere(_ menu: NSMenu, with event: NSEvent, for view: NSView) {
        view.willOpenMenu(menu, with: event)
        view.didCloseMenu(menu, with: event)
    }

    @MainActor fileprivate static let hidesMenus: Void = {
        let shown = class_getClassMethod(NSMenu.self, #selector(NSMenu.popUpContextMenu(_:with:for:)))!
        let hidden = class_getClassMethod(NSMenu.self, #selector(NSMenu.popUpNowhere(_:with:for:)))!
        method_exchangeImplementations(shown, hidden)
    }()
}

/// What the menu has at a place, and what the browser got after a press on "ブラウザで開く". No menu ever shows.
@MainActor
private func menu(atHeight height: Double, isPressed: Bool = true) async throws -> (items: [String], opened: [String]) {
    NSMenu.hidesMenus
    let pages = try Pages()
    defer { pages.stop() }
    let origin = try await pages.start()
    var opened: [String] = []
    let menu = PageMenu(origin: origin) { opened.append($0.path) }
    let configuration = WKWebViewConfiguration()
    menu.listen(in: configuration.userContentController)
    let view = PageView(frame: .zero, configuration: configuration)
    let window = NSWindow(
        contentRect: NSRect(x: 0, y: 0, width: 400, height: 400), styleMask: [.borderless], backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    window.alphaValue = 0
    window.contentView = view
    window.setFrameOrigin(NSPoint(x: -20000, y: -20000))
    window.orderBack(nil)
    defer { window.close() }
    var items: [String]?
    view.onMenu = { shown in
        menu.edit(shown)
        items = shown.items.map { $0.title == PageMenu.title ? $0.title : $0.identifier?.rawValue ?? "-" }
        if isPressed, let item = shown.items.first(where: { $0.title == PageMenu.title }) {
            NSApplication.shared.sendAction(item.action!, to: item.target, from: item)
        }
    }
    view.load(URLRequest(url: URL(string: origin)!))
    while view.isLoading || view.title != "list" { try await Task.sleep(for: .milliseconds(20)) }
    // The scripts of the document get their time.
    try await Task.sleep(for: .milliseconds(200))
    for type in [NSEvent.EventType.rightMouseDown, .rightMouseUp] {
        let event = try #require(
            NSEvent.mouseEvent(
                with: type, location: NSPoint(x: 10, y: 400 - height), modifierFlags: [],
                timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber, context: nil,
                eventNumber: 0, clickCount: 1, pressure: 1))
        window.sendEvent(event)
    }
    while items == nil { try await Task.sleep(for: .milliseconds(20)) }
    try await Task.sleep(for: .milliseconds(100))
    return (items ?? [], opened)
}

@MainActor
@Suite(.serialized, .timeLimit(.minutes(1))) struct PageMenuTests {
    @Test func documentOpensInTheBrowser() async throws {
        let (items, opened) = try await menu(atHeight: 90)
        #expect(items == [PageMenu.title])
        #expect(opened == ["/documents/1/body"])
    }

    /// On words, WebKit has no item for the frame, but many that work.
    @Test func wordsOfADocumentKeepWhatWorks() async throws {
        let (items, opened) = try await menu(atHeight: 20)
        #expect(items.first == PageMenu.title)
        #expect(items.contains("WKMenuItemIdentifierCopy"))
        #expect(opened == ["/documents/1/body"])
    }

    @Test func linkInADocumentOpensNothing() async throws {
        let (items, _) = try await menu(atHeight: 58)
        #expect(items.first == PageMenu.title)
        #expect(items.contains("WKMenuItemIdentifierCopyLink"))
        #expect(!items.contains { $0.contains("OpenLink") || $0.contains("Download") || $0.contains("OpenFrame") })
    }

    @Test func pictureOfADocumentOpensInTheBrowser() async throws {
        let (items, opened) = try await menu(atHeight: 150)
        #expect(items.first == PageMenu.title)
        #expect(items.contains("WKMenuItemIdentifierCopyImage"))
        #expect(!items.contains { $0.contains("OpenImage") || $0.contains("Download") })
        #expect(opened == ["/documents/2/body"])
    }

    @Test func otherPicturesAndLinksHaveOnlyWhatWorks() async throws {
        let picture = try await menu(atHeight: 250).items
        #expect(picture.contains("WKMenuItemIdentifierCopyImage"))
        #expect(!picture.contains { $0 == PageMenu.title || $0.contains("OpenImage") || $0.contains("Download") })
        let link = try await menu(atHeight: 308).items
        #expect(link.contains("WKMenuItemIdentifierOpenLinkInNewWindow"))
        #expect(!link.contains { $0 == PageMenu.title || $0 == "WKMenuItemIdentifierOpenLink" || $0.contains("Download") })
    }

    /// The document tries it all the time.
    @Test func onlyAPressOpensTheBrowser() async throws {
        #expect(try await menu(atHeight: 90, isPressed: false).opened == [])
    }
}
