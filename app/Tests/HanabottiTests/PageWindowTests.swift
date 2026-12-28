import HanabottiCore
import Testing
import WebKit

@testable import Hanabotti

/// Otherwise the Tab key stops only at text fields, unless the settings of the Mac say more.
@MainActor
@Test func tabKeyReachesButtonsAndLinks() throws {
    let page = PageWindow(client: ServiceClient(), onLink: { _ in }, onBrowser: { _ in }, onNoticeSettings: {}, onClose: {})
    let webView = try #require(page.window.contentView as? WKWebView)
    #expect(webView.configuration.preferences.tabFocusesLinks)
}

/// With a stream for each page, WebKit has no connection left for anything else from the sixth page on.
@MainActor
@Test(.timeLimit(.minutes(1))) func pageHearsWhatTheAppHears() async throws {
    let page = PageWindow(client: ServiceClient(), onLink: { _ in }, onBrowser: { _ in }, onNoticeSettings: {}, onClose: {})
    let webView = try #require(page.window.contentView as? WKWebView)
    webView.loadHTMLString(
        """
        <script>
            window.heard = [];
            for (const name of ['changed', 'lost'])
                window.hanabottiEvents.addEventListener(name, () => window.heard.push(name));
        </script>
        """, baseURL: URL(string: ServiceClient.origin))
    while try await webView.evaluateJavaScript("window.heard !== undefined") as? Bool != true {
        try await Task.sleep(for: .milliseconds(20))
    }
    page.report(.lost)
    page.report(.changed)
    #expect(try await webView.evaluateJavaScript("window.heard.join()") as? String == "lost,changed")
}

@MainActor
@Test(.timeLimit(.minutes(1))) func pageThatLoadsLaterKnowsThePermission() async throws {
    let page = PageWindow(client: ServiceClient(), onLink: { _ in }, onBrowser: { _ in }, onNoticeSettings: {}, onClose: {})
    let webView = try #require(page.window.contentView as? WKWebView)
    page.show(.refused)
    webView.loadHTMLString(
        """
        <script>
            window.heard = [];
            window.hanabottiEvents.addEventListener('permission', () => window.heard.push(window.hanabottiPermission));
        </script>
        """, baseURL: URL(string: ServiceClient.origin))
    while try await webView.evaluateJavaScript("window.heard?.length === 1") as? Bool != true {
        try await Task.sleep(for: .milliseconds(20))
    }
    page.show(.allowed)
    #expect(try await webView.evaluateJavaScript("window.heard.join()") as? String == "refused,allowed")
}

private let listeningPage = """
    <script>
        window.heard = [];
        const take = () => {
            if (!window.hanabottiShown) return;
            window.heard.push(window.hanabottiShown);
            window.hanabottiShown = undefined;
        };
        window.hanabottiEvents.addEventListener('shown', take);
        // As late as React, which first draws the page.
        setTimeout(take, 50);
    </script>
    """

@MainActor
private func heard(_ webView: WKWebView, _ count: Int) async throws -> String? {
    while try await webView.evaluateJavaScript("window.heard?.length >= \(count)") as? Bool != true {
        try await Task.sleep(for: .milliseconds(20))
    }
    return try await webView.evaluateJavaScript("window.heard.map((one) => one.command ?? one.kind).join()") as? String
}

@MainActor
@Test(.timeLimit(.minutes(1))) func pageHearsWhatIsLeftToDoOnceItHasLoaded() async throws {
    let page = PageWindow(client: ServiceClient(), onLink: { _ in }, onBrowser: { _ in }, onNoticeSettings: {}, onClose: {})
    let webView = try #require(page.window.contentView as? WKWebView)
    let attach = try Shown(answer: Data(#"{"kind":"attach","command":"tmux attach -t '$3'"}"#.utf8))
    let behind = try Shown(answer: Data(#"{"kind":"behind"}"#.utf8))
    // No page yet.
    page.tell(attach)
    webView.loadHTMLString(listeningPage, baseURL: URL(string: ServiceClient.origin))
    #expect(try await heard(webView, 1) == "tmux attach -t '$3'")
    page.tell(behind)
    #expect(try await heard(webView, 2) == "tmux attach -t '$3',behind")

    // Another page is on its way.
    webView.loadHTMLString(listeningPage, baseURL: URL(string: ServiceClient.origin))
    page.tell(behind)
    try await Task.sleep(for: .milliseconds(300))
    #expect(try await heard(webView, 1) == "behind")

    // The page loads again once the service is back.
    page.report(.lost)
    page.tell(attach)
    try await Task.sleep(for: .milliseconds(300))
    #expect(try await heard(webView, 1) == "behind")
    webView.loadHTMLString(listeningPage, baseURL: URL(string: ServiceClient.origin))
    try await Task.sleep(for: .milliseconds(300))
    #expect(try await heard(webView, 1) == "tmux attach -t '$3'")
}

/// The user follows a link, but the page they were on stays.
@MainActor
@Test(.timeLimit(.minutes(1))) func pageThatStaysHearsItAsWell() async throws {
    let page = PageWindow(client: ServiceClient(), onLink: { _ in }, onBrowser: { _ in }, onNoticeSettings: {}, onClose: {})
    let webView = try #require(page.window.contentView as? WKWebView)
    webView.loadHTMLString(listeningPage, baseURL: URL(string: ServiceClient.origin))
    #expect(try await heard(webView, 0) == "")
    // Nothing listens there.
    webView.load(URLRequest(url: URL(string: "http://127.0.0.1:9/")!))
    page.tell(try Shown(answer: Data(#"{"kind":"behind"}"#.utf8)))
    #expect(try await heard(webView, 1) == "behind")
}

/// Far off the screen. It never comes to the front, so each press is the first one in a window behind others.
@MainActor
private func pageBehindOthers() async throws -> (NSWindow, WKWebView) {
    let page = PageWindow(client: ServiceClient(), onLink: { _ in }, onBrowser: { _ in }, onNoticeSettings: {}, onClose: {})
    let webView = try #require(page.window.contentView as? WKWebView)
    page.window.setFrame(NSRect(x: -20000, y: -20000, width: 400, height: 300), display: true)
    page.window.orderBack(nil)
    webView.loadHTMLString(
        """
        <body style="margin: 0"><button style="width: 400px; height: 300px">Send</button>
        <script>
            window.heard = [];
            for (const name of ['pointerdown', 'pointerup', 'click']) addEventListener(name, () => window.heard.push(name));
        </script>
        """, baseURL: URL(string: ServiceClient.origin))
    while try await webView.evaluateJavaScript("window.heard !== undefined") as? Bool != true {
        try await Task.sleep(for: .milliseconds(20))
    }
    return (page.window, webView)
}

@MainActor
private func press(_ window: NSWindow, _ types: [NSEvent.EventType], with keys: NSEvent.ModifierFlags) async throws {
    for (step, type) in types.enumerated() {
        let event = try #require(
            NSEvent.mouseEvent(
                with: type, location: NSPoint(x: 100 + 20 * step, y: 150), modifierFlags: keys,
                timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber, context: nil,
                eventNumber: 0, clickCount: 1, pressure: 1))
        window.sendEvent(event)
        try await Task.sleep(for: .milliseconds(30))
    }
}

/// The user comes from another app and marks something at once.
@MainActor
@Test(.timeLimit(.minutes(1)), arguments: [NSEvent.ModifierFlags.option, [.option, .command]])
func dragWithOptionReachesAPageBehindOthers(keys: NSEvent.ModifierFlags) async throws {
    let (window, webView) = try await pageBehindOthers()
    try await press(window, [.leftMouseDown, .leftMouseDragged, .leftMouseDragged, .leftMouseUp], with: keys)
    while try await webView.evaluateJavaScript("window.heard.includes('pointerup')") as? Bool != true {
        try await Task.sleep(for: .milliseconds(20))
    }
    #expect(try await webView.evaluateJavaScript("window.heard[0]") as? String == "pointerdown")
}

/// Such a press only brings the window to the front, as everywhere on the Mac.
@MainActor
@Test(.timeLimit(.minutes(1))) func otherPressesInAPageBehindOthersDoNothingThere() async throws {
    let (window, webView) = try await pageBehindOthers()
    try await press(window, [.leftMouseDown, .leftMouseUp], with: .option)
    try await press(window, [.leftMouseDown, .leftMouseDragged, .leftMouseUp], with: [])
    try await Task.sleep(for: .milliseconds(300))
    #expect(try await webView.evaluateJavaScript("window.heard.join()") as? String == "")
}
