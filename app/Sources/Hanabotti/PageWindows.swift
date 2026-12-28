import AppKit
import HanabottiCore

/// The window with the list, and the tabs beside it.
@MainActor
final class PageWindows {
    private let client: ServiceClient
    var onNoticeSettings: () -> Void = {}
    private var permission: NoticePermission?
    private lazy var main = PageWindow(
        client: client, onLink: { [weak self] in self?.follow($0) },
        onBrowser: { [weak self] in self?.openInBrowser($0) },
        onNoticeSettings: { [weak self] in self?.onNoticeSettings() },
        onClose: { [weak self] in
            self?.isListClosed = true
            self?.keeper.note()
        })
    private var isListClosed = false
    private weak var lastKey: NSWindow?
    private var tabs: [String: (page: PageWindow, path: String)] = [:]
    private var firstPath: String?
    /// Documents that came while no window was in sight.
    private var waiting: [(document: Int, since: Date)] = []
    private static let waitingLimit: TimeInterval = 5 * 60
    /// A tab that is added while the window is still coming to the front ends up in a window of its own.
    private static let timeToFront: TimeInterval = 0.4

    /// Tabs from before the app started. What they show may be gone by now.
    private var unchecked: Set<String> = []
    private var isBack = false
    private var isConnected = false
    private lazy var keeper = WindowKeeper(store: store) { [weak self] in self?.kept() ?? [] }
    private let store: UserDefaults?

    /// Without a `store`, the windows start anew each time.
    init(client: ServiceClient, store: UserDefaults?) {
        self.client = client
        self.store = store
        let window = main.window
        // Otherwise it opens on the desktop it was last on.
        window.collectionBehavior = [.moveToActiveSpace, .fullScreenPrimary]
        window.center()
        follow(main)
        NotificationCenter.default.addObserver(
            forName: NSWindow.didBecomeKeyNotification, object: window, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.isListClosed = false
                self?.keeper.note()
            }
        }
        NotificationCenter.default.addObserver(
            forName: NSWindow.didEnterFullScreenNotification, object: nil, queue: .main
        ) { [weak self] _ in MainActor.assumeIsolated { self?.fillScreens() } }
        NotificationCenter.default.addObserver(
            forName: NSWindow.didBecomeKeyNotification, object: nil, queue: .main
        ) { [weak self] notification in
            let window = notification.object as? NSWindow
            MainActor.assumeIsolated { self?.lastKey = window }
        }
        for name in [NSWindow.didBecomeKeyNotification, NSWindow.didDeminiaturizeNotification] {
            NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.addWaiting() }
            }
        }
    }

    @discardableResult
    func show() -> NSWindow {
        let isFirst = !isBack
        bringBack { $0.orderFront(nil) }
        // The first time, the tab that was in front is in front again.
        let front = isFirst ? main.window.tabGroup?.selectedWindow ?? main.window : main.window
        front.makeKeyAndOrderFront(nil)
        if isFirst { fillScreens() }
        NSApp.activate()
        addWaiting()
        return front
    }

    /// Tells the user what is left to do before they see what they opened. The page they had open stays.
    func tell(_ shown: Shown) {
        tell(shown) { [self] window in
            guard let window else { return show() }
            if window.isMiniaturized { window.deminiaturize(nil) }
            window.makeKeyAndOrderFront(nil)
            // The terminal may just have come to the front, and macOS may then keep this app from becoming active.
            window.orderFrontRegardless()
            NSApp.activate()
            return window
        }
    }

    /// `bringToFront` gets the window that the user had open, if there is one, and returns the one that is in front then.
    func tell(_ shown: Shown, by bringToFront: (NSWindow?) -> NSWindow) {
        guard !shown.isInFront else { return }
        let front = bringToFront(windowInUse)
        (tabs.values.map(\.page).first { $0.window === front } ?? main).tell(shown)
    }

    private var windowInUse: NSWindow? {
        guard isBack, !isListClosed || !tabs.isEmpty else { return nil }
        let open = windows
        let front = NSApplication.shared.orderedWindows.first { $0.isVisible && open.contains($0) }
        if let front { return front.tabGroup?.selectedWindow ?? front }
        // They are in the Dock, or the app is hidden.
        return open.first { $0 === lastKey } ?? open.first.map { $0.tabGroup?.selectedWindow ?? $0 }
    }

    /// Builds the windows as they were, before any of them shows. A tab that joins later may end up in its own window.
    func bringBack(by show: (NSWindow) -> Void) {
        guard !isBack else { return }
        isBack = true
        // The one with the list comes last, in front of the others.
        var layout = (keeper.saved()?.windows ?? []).sorted { !$0.hasMain && $1.hasMain }
        // The user had closed the list. It is in reach again, and does not cover the rest.
        if let last = layout.indices.last, !layout[last].hasMain {
            layout[last].pages.insert(.init(path: "/", isMain: true), at: 0)
            layout[last].selected += 1
        }
        for saved in layout {
            let pages = saved.pages.map(window(for:))
            let windows = pages.compactMap { $0 }
            guard let first = windows.first else { continue }
            for window in windows { keeper.put(window, at: saved.place) }
            for (left, right) in zip(windows, windows.dropFirst()) { left.addTabbedWindow(right, ordered: .above) }
            let front = (pages.indices.contains(saved.selected) ? pages[saved.selected] : nil) ?? first
            first.tabGroup?.selectedWindow = front
            if saved.place.isFullScreen { filling.append(front) }
            showAlone(windows, front, by: show)
        }
        if layout.isEmpty { showAlone([main.window], main.window, by: show) }
        keeper.start()
        if isConnected { closeGone() }
    }

    /// Otherwise macOS adds them to the tabs of a window that shows already.
    private func showAlone(_ windows: [NSWindow], _ front: NSWindow, by show: (NSWindow) -> Void) {
        for window in windows { window.tabbingMode = .disallowed }
        show(front)
        for window in windows { window.tabbingMode = .preferred }
    }

    /// None for a page that this version does not know as a tab.
    private func window(for page: WindowLayout.Page) -> NSWindow? {
        if page.isMain {
            if isConnected, page.path != "/" { main.load(page.path) }
            if !isConnected { firstPath = firstPath ?? page.path }
            return main.window
        }
        guard let url = URL(string: ServiceClient.origin + page.path),
            case .tab(let key, let path)? = PagePlace(url: url, origin: ServiceClient.origin), tabs[key] == nil
        else { return nil }
        unchecked.insert(key)
        let tab = makeTab(path, key: key)
        // Otherwise the connection loads it.
        if isConnected { tab.load(path) }
        return tab.window
    }

    /// The windows that filled a screen. macOS changes only one at a time.
    private var filling: [NSWindow] = []

    private func fillScreens() {
        guard !filling.isEmpty else { return }
        filling.removeFirst().toggleFullScreen(nil)
    }

    private func kept() -> [WindowKeeper.Tab] {
        let list = WindowKeeper.Tab(
            window: main.window, page: .init(path: main.shown ?? firstPath ?? "/", isMain: true))
        return (isListClosed && !tabs.isEmpty ? [] : [list])
            + tabs.sorted { $0.key < $1.key }.map { _, tab in
                .init(window: tab.page.window, page: .init(path: tab.page.shown ?? tab.path))
            }
    }

    /// All of them, also those behind another tab.
    var windows: [NSWindow] { kept().map(\.window) }

    private func addWaiting() {
        guard !waiting.isEmpty else { return }
        let documents = waiting.filter { -$0.since.timeIntervalSinceNow < Self.waitingLimit }.map(\.document)
        waiting = []
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.timeToFront) { [self] in
            for document in documents { addTab(Self.path(of: document)) }
        }
    }

    func show(question: Int) {
        show(inMain: "/#question-\(question)")
    }

    /// Shows what a notice is about.
    func show(_ place: PagePlace) {
        switch place {
        case .outside: show()
        case .main(let path): show(inMain: path)
        case .tab:
            let isInSight = main.window.isVisible && main.path != nil || tabs.values.contains { $0.page.window.isVisible }
            guard !isInSight else {
                NSApp.activate()
                return follow(place)
            }
            show()
            DispatchQueue.main.asyncAfter(deadline: .now() + Self.timeToFront) { [self] in follow(place) }
        }
    }

    private func show(inMain path: String) {
        // A click can launch the app. The page then loads once the service is connected.
        if main.path == nil { firstPath = path }
        let isLoaded = main.path != nil
        show()
        if isLoaded, path != "/" || main.path != "/" { main.load(path) }
        main.window.makeKeyAndOrderFront(nil)
    }

    /// Loads every page again, after a new connection to the service.
    func load() {
        isConnected = true
        main.load(firstPath ?? main.shown ?? "/")
        firstPath = nil
        for (page, path) in tabs.values {
            // The user may have gone to another part of the page since it opened.
            if case .tab(_, let shown)? = page.place { page.load(shown) } else { page.load(path) }
        }
        closeGone()
    }

    private func closeGone() {
        for key in unchecked {
            guard let check = PageCheck(path: key) else { continue }
            Task {
                if await client.isGone(check) { tabs[key]?.page.window.close() }
            }
        }
        unchecked = []
    }

    func report(_ news: PageNews) {
        main.report(news)
        for (page, _) in tabs.values { page.report(news) }
    }

    func show(_ permission: NoticePermission) {
        self.permission = permission
        main.show(permission)
        for (page, _) in tabs.values { page.show(permission) }
    }

    /// Shows a document that an agent wants to show. Switches to it only when that interrupts nothing.
    func open(document: Int) async {
        let isShowingList = main.window.isVisible && main.window.tabGroup?.selectedWindow ?? main.window == main.window
        guard main.window.isVisible || tabs.values.contains(where: { $0.page.window.isVisible }) else {
            waiting.removeAll { $0.document == document }
            waiting.append((document, Date()))
            return
        }
        let isFree = isShowingList ? !(await main.isWriting()) : false
        let page = addTab(Self.path(of: document))
        if isFree { page.window.tabGroup?.selectedWindow = page.window }
    }

    private static func path(of document: Int) -> String { "/documents/\(document)" }

    private func follow(_ place: PagePlace) {
        switch place {
        case .outside where ServiceClient.place.kind == .beside(.stage):
            tellThatNothingOpens()
        case .outside(let url):
            NSWorkspace.shared.open(url)
        case .main(let path):
            // The list keeps what the user was writing and where they were.
            if path != "/" || main.path != "/" { main.load(path) }
            main.window.makeKeyAndOrderFront(nil)
        case .tab(let key, let path):
            let isOpen = tabs[key] != nil
            let page = addTab(path, key: key)
            if isOpen, path != key { page.load(path) }
            page.window.makeKeyAndOrderFront(nil)
        }
    }

    /// Only after a press in the menu.
    private func openInBrowser(_ document: DocumentAddress) {
        guard ServiceClient.place.kind != .beside(.stage) else { return tellThatNothingOpens() }
        Task {
            guard let reason = await client.reasonAgainst(document) else {
                NSWorkspace.shared.open(document.url)
                return
            }
            tell(reason)
        }
    }

    private func tellThatNothingOpens() {
        tell("撮影用の hanabotti では、外のリンクを開きません")
    }

    private func tell(_ text: String) {
        guard let window = NSApp.keyWindow, window.attachedSheet == nil else { return }
        let alert = NSAlert()
        alert.messageText = text
        alert.beginSheetModal(for: window)
    }

    @discardableResult
    private func addTab(_ path: String, key: String? = nil) -> PageWindow {
        let key = key ?? path
        if let open = tabs[key] { return open.page }
        let page = makeTab(path, key: key)
        page.load(path)
        // Next to the last tab, which may stand in a window of its own.
        let host = main.window.isVisible ? main.window : tabs.values.map(\.page.window).first { $0.isVisible } ?? main.window
        (host.tabGroup?.windows.last ?? host).addTabbedWindow(page.window, ordered: .above)
        return page
    }

    private func follow(_ page: PageWindow) {
        page.onMove = { [weak self] in self?.keeper.note() }
        page.onNoFullScreen = { [weak self, weak page] in
            guard let self, let page else { return }
            keeper.stay(page.window)
            fillScreens()
        }
        keeper.watch(page.window)
    }

    private func makeTab(_ path: String, key: String) -> PageWindow {
        let page = PageWindow(
            client: client, onLink: { [weak self] in self?.follow($0) },
            onBrowser: { [weak self] in self?.openInBrowser($0) },
            onNoticeSettings: { [weak self] in self?.onNoticeSettings() },
            onClose: { [weak self] in
                guard let self, let page = tabs.removeValue(forKey: key)?.page else { return }
                page.discard()
                keeper.forget(page.window)
            })
        tabs[key] = (page, path)
        if let permission { page.show(permission) }
        follow(page)
        return page
    }
}
