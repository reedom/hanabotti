import AppKit
import HanabottiCore
import WebKit

/// One page of the service.
@MainActor
final class PageWindow: NSObject, WKNavigationDelegate, WKUIDelegate, WKScriptMessageHandlerWithReply, NSWindowDelegate {
    private static let handler = "hanabotti"
    /// Beside the usual one, everything may start anew, and what the page kept would belong to earlier questions with
    /// the same numbers. All pages share it.
    private static let passingStore: WKWebsiteDataStore? =
        ServiceClient.place.label == nil ? nil : .nonPersistent()

    let window: NSWindow
    private let webView: WKWebView
    private let menu: PageMenu
    private let client: ServiceClient
    private let onLink: (PagePlace) -> Void
    private let onClose: () -> Void
    private let onNoticeSettings: () -> Void
    private var permission: NoticePermission?
    /// What no page has heard yet.
    private var untold: Shown?
    /// The connection was lost, and the page loads again once it is back.
    private var isOutdated = false
    private var title: NSKeyValueObservation?
    private var address: NSKeyValueObservation?
    private var loading: NSKeyValueObservation?
    /// Another part of the page shows, or another page.
    var onMove: () -> Void = {}
    var onNoFullScreen: () -> Void = {}

    init(
        client: ServiceClient, onLink: @escaping (PagePlace) -> Void,
        onBrowser: @escaping (DocumentAddress) -> Void, onNoticeSettings: @escaping () -> Void,
        onClose: @escaping () -> Void
    ) {
        self.client = client
        self.onLink = onLink
        self.onNoticeSettings = onNoticeSettings
        self.onClose = onClose
        let configuration = WKWebViewConfiguration()
        if let store = Self.passingStore { configuration.websiteDataStore = store }
        configuration.preferences.tabFocusesLinks = true
        // The policy of a document stops every other way to send data out.
        configuration.userContentController.addUserScript(
            WKUserScript(
                source: """
                    for (const name of ['RTCPeerConnection', 'webkitRTCPeerConnection'])
                        Object.defineProperty(window, name, { value: undefined, writable: false, configurable: false });
                    """, injectionTime: .atDocumentStart, forMainFrameOnly: false))
        // The page listens to it instead of opening a stream of its own.
        configuration.userContentController.addUserScript(
            WKUserScript(
                source: "window.hanabottiEvents = new EventTarget();", injectionTime: .atDocumentStart,
                forMainFrameOnly: true))
        let menu = PageMenu(origin: ServiceClient.origin, onOpen: onBrowser)
        menu.listen(in: configuration.userContentController)
        self.menu = menu
        let view = PageView(frame: .zero, configuration: configuration)
        view.onMenu = { menu.edit($0) }
        webView = view
        window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 820, height: 720),
            styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: true)
        super.init()
        window.isReleasedWhenClosed = false
        window.tabbingMode = .preferred
        window.tabbingIdentifier = "pages"
        window.contentView = webView
        window.delegate = self
        webView.navigationDelegate = self
        webView.uiDelegate = self
        webView.configuration.userContentController.addScriptMessageHandler(
            self, contentWorld: .page, name: Self.handler)
        title = webView.observe(\.title, options: [.initial, .new]) { [weak self] _, _ in
            MainActor.assumeIsolated { self?.showTitle() }
        }
        address = webView.observe(\.url) { [weak self] _, _ in
            MainActor.assumeIsolated { self?.onMove() }
        }
        // Also ends when another page could not load, and the one from before stays.
        loading = webView.observe(\.isLoading) { [weak self] _, _ in
            MainActor.assumeIsolated { self?.tellPage() }
        }
    }

    private func showTitle() {
        let title = webView.title.flatMap { $0.isEmpty ? nil : $0 } ?? "hanabotti"
        window.title = ServiceClient.place.kind == .quiet ? "\(title)（試運転）" : title
    }

    var path: String? { webView.url?.path }
    /// Without the fragment, which would open a question or a talk again.
    var shown: String? {
        guard case .main(let path)? = place else {
            guard case .tab(_, let path)? = place else { return nil }
            return Self.withoutFragment(path)
        }
        return Self.withoutFragment(path)
    }
    private static func withoutFragment(_ path: String) -> String { String(path.prefix { $0 != "#" }) }
    var place: PagePlace? { webView.url.flatMap { PagePlace(url: $0, origin: ServiceClient.origin) } }

    func load(_ path: String) {
        webView.load(URLRequest(url: URL(string: ServiceClient.origin + path)!))
    }

    /// Tells the page what the stream of the app said.
    func report(_ news: PageNews) {
        if news == .lost { isOutdated = true }
        webView.evaluateJavaScript("window.hanabottiEvents?.dispatchEvent(new Event('\(news.rawValue)'));")
    }

    /// Tells the page whether the user will hear of its questions.
    func show(_ permission: NoticePermission) {
        self.permission = permission
        webView.evaluateJavaScript(
            """
            window.hanabottiPermission = '\(permission.rawValue)';
            window.hanabottiEvents?.dispatchEvent(new Event('permission'));
            """)
    }

    /// Tells the page what is left for the user to do before they see what they opened.
    func tell(_ shown: Shown) {
        untold = shown
        tellPage()
    }

    /// Waits while another page is on its way. The page takes it away, because nothing there listens until it is drawn.
    private func tellPage() {
        guard let shown = untold, webView.url != nil, !webView.isLoading, !isOutdated else { return }
        untold = nil
        webView.callAsyncJavaScript(
            """
            window.hanabottiShown = JSON.parse(answer);
            window.hanabottiEvents?.dispatchEvent(new Event('shown'));
            """, arguments: ["answer": shown.answer], in: nil, in: .page)
    }

    /// A page that has just loaded knows nothing yet.
    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        isOutdated = false
        if let permission { show(permission) }
        tellPage()
    }

    /// Whether the user is writing, so that nothing may take the keyboard away.
    func isWriting() async -> Bool {
        let script = "['TEXTAREA', 'INPUT', 'SELECT'].includes(document.activeElement?.tagName)"
        return (try? await webView.evaluateJavaScript(script)) as? Bool ?? false
    }

    func windowWillClose(_ notification: Notification) {
        onClose()
    }

    func windowDidFailToEnterFullScreen(_ window: NSWindow) {
        onNoFullScreen()
    }

    /// The web view keeps the handler, and the handler keeps the web view.
    func discard() {
        webView.configuration.userContentController.removeScriptMessageHandler(
            forName: Self.handler, contentWorld: .page)
        menu.forget(in: webView.configuration.userContentController)
        title = nil
        address = nil
        loading = nil
    }

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction) async -> WKNavigationActionPolicy {
        guard let url = action.request.url else { return .cancel }
        // A link that opens a new window has no target frame, and is handled below.
        guard let target = action.targetFrame else { return .allow }
        let place = PagePlace(url: url, origin: ServiceClient.origin)
        guard target.isMainFrame, action.navigationType == .linkActivated, let place else {
            if case .outside? = place { return .cancel }
            return place == nil ? .cancel : .allow
        }
        // Links to a place on the same page.
        if url.fragment != nil, url.path == webView.url?.path { return .allow }
        if case .outside = place { return .cancel }
        onLink(place)
        return .cancel
    }

    func webView(
        _ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration, for action: WKNavigationAction,
        windowFeatures: WKWindowFeatures
    ) -> WKWebView? {
        // The document of an agent must not open anything.
        guard action.sourceFrame.isMainFrame, let url = action.request.url,
            let place = PagePlace(url: url, origin: ServiceClient.origin)
        else { return nil }
        onLink(place)
        return nil
    }

    /// The page asks for an answer to be sent, because only the app has the key. Replies with the reason of a failure.
    func userContentController(
        _ controller: WKUserContentController, didReceive message: WKScriptMessage
    ) async -> (Any?, String?) {
        let source = message.frameInfo.securityOrigin
        let isOwnPage =
            message.frameInfo.isMainFrame
            && "\(source.`protocol`)://\(source.host):\(source.port)" == ServiceClient.origin
        guard isOwnPage, let request = message.body as? [String: Any] else { return (nil, "unexpected message") }
        if request["action"] as? String == "notice_settings" {
            onNoticeSettings()
            return (NSNull(), nil)
        }
        guard let action = (request["action"] as? String).flatMap(PageAction.init(rawValue:)),
            let body = request["body"], JSONSerialization.isValidJSONObject(body),
            let data = try? JSONSerialization.data(withJSONObject: body)
        else { return (nil, "unexpected message") }
        do {
            return (try await client.send(action, body: data) ?? NSNull(), nil)
        } catch {
            return ("hanabotti に接続できていない", nil)
        }
    }
}
