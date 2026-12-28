import AppKit
import HanabottiCore
import ServiceManagement

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    private static let retryDelay: Duration = .seconds(5)
    private static let checkDelay: Duration = .milliseconds(200)
    private static let didRegisterLoginItem = "didRegisterLoginItem"

    private let client = ServiceClient()
    private lazy var window = PageWindows(
        client: client, store: ServiceClient.place.kind == .usual ? .standard : nil)
    private lazy var statusItem = StatusItem { [weak self] in self?.window.show() }
    private lazy var notifications = Notifications(
        onClick: { [weak self] target in self?.open(target) },
        onPermission: { [weak self] permission in self?.follow(permission) })
    private var listening: (task: Task<Void, Never>, receivesNotices: Bool)?

    func applicationDidFinishLaunching(_ notification: Notification) {
        let kind = ServiceClient.place.kind
        NSApp.mainMenu = Self.makeMenu(label: ServiceClient.place.label)
        show(.unreachable)
        if kind == .quiet {
            window.show()
            connect(receivesNotices: false)
            return
        }
        if kind == .usual { registerLoginItem() }
        if ServiceClient.place.label != nil { notifications.clearAll() }
        if !wasLaunchedAtLogin() { window.show() }
        // Created before the first event, because a click on a notification can launch the app.
        let notifications = notifications
        window.onNoticeSettings = { notifications.openSettings() }
        connect(receivesNotices: false)
        Task { await notifications.watchPermission() }
    }

    /// The user may come back from System Settings.
    func applicationDidBecomeActive(_ notification: Notification) {
        guard ServiceClient.place.kind != .quiet else { return }
        Task { await notifications.check() }
    }

    private func follow(_ permission: NoticePermission) {
        window.show(permission)
        // Otherwise the service would mark notices as sent that nobody sees.
        connect(receivesNotices: permission != .refused)
    }

    private func connect(receivesNotices: Bool) {
        guard listening?.receivesNotices != receivesNotices else { return }
        listening?.task.cancel()
        listening = (Task { await listen(receivesNotices: receivesNotices) }, receivesNotices)
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        window.show()
        return false
    }

    /// The page may come from an older version of the service, so it loads again after the connection was lost.
    private var needsPage = true

    private func listen(receivesNotices: Bool) async {
        while !Task.isCancelled {
            var hasEnded = false
            do {
                try await client.listen(receivesNotices: receivesNotices) {
                    // Without a reload, a change could have come between two connections.
                    if needsPage { window.load() } else { window.report(.changed) }
                    needsPage = false
                    await refresh()
                } onEvent: { event in
                    await handle(event)
                }
            } catch {
                if Task.isCancelled { return }
                NSLog("the connection to the service ended: \(error)")
                hasEnded = hasServiceEnded(error)
            }
            // Another stream has taken over.
            if Task.isCancelled { return }
            // Its command opens the app again.
            switch ServiceClient.place.kind {
            case .beside(.stage): return NSApp.terminate(nil)
            case .beside(.trial) where hasEnded: return NSApp.terminate(nil)
            case .beside(.trial), .usual, .quiet: break
            }
            let wasConnected = !needsPage
            needsPage = true
            window.report(.lost)
            show(.unreachable)
            // The one for trying things out lasts for days, so it outlives a sleep of the Mac. A quick second try tells
            // that from the end of its service.
            let isTrial = ServiceClient.place.kind == .beside(.trial)
            try? await Task.sleep(for: isTrial && wasConnected ? Self.checkDelay : Self.retryDelay)
        }
    }

    private func handle(_ event: ServerEvent) async {
        switch event.name {
        case "changed":
            window.report(.changed)
            await refresh()
        case "document":
            if let document = Int(event.data) { await window.open(document: document) }
        case "notice":
            do {
                await notifications.post(try JSONDecoder().decode(Notice.self, from: Data(event.data.utf8)))
            } catch {
                NSLog("could not read a notice: \(error)")
            }
        default:
            break
        }
    }

    private func refresh() async {
        do {
            let state = try await client.status()
            show(state.status)
            if ServiceClient.place.kind != .quiet { await notifications.clear(allBut: state.waiting) }
        } catch {
            // The next connection reads it again.
            if Task.isCancelled { return }
            NSLog("could not read the state: \(error)")
            show(.unreachable)
        }
    }

    private func show(_ status: AppStatus) {
        statusItem.show(status)
        let title = menuBarTitle(status)
        NSApp.dockTile.badgeLabel = title.isEmpty ? nil : title
    }

    private func open(_ target: NoticeTarget) {
        let key: String
        switch target {
        case .window:
            window.show()
            return
        case .question(let question): return window.show(question: question)
        case .page(let place): return window.show(place)
        case .item(let item): key = item
        }
        Task {
            do {
                window.tell(try await client.open(itemKey: key))
            } catch {
                NSLog("could not open an item: \(error)")
                window.show()
            }
        }
    }

    /// Registers once, so that turning it off in System Settings lasts.
    private func registerLoginItem() {
        guard !UserDefaults.standard.bool(forKey: Self.didRegisterLoginItem) else { return }
        do {
            try SMAppService.mainApp.register()
            UserDefaults.standard.set(true, forKey: Self.didRegisterLoginItem)
        } catch {
            NSLog("could not register as a login item: \(error)")
        }
    }

    private func wasLaunchedAtLogin() -> Bool {
        let event = NSAppleEventManager.shared().currentAppleEvent
        return event?.paramDescriptor(forKeyword: keyAEPropData)?.enumCodeValue == keyAELaunchedAsLogInItem
    }

    static func makeMenu(label: String? = nil) -> NSMenu {
        let app = NSMenu()
        let services = NSMenu(title: "サービス")
        app.addItem(withTitle: services.title, action: nil, keyEquivalent: "").submenu = services
        // The Mac fills it. Without it, the keys that the user gave to services and shortcuts do nothing here.
        NSApplication.shared.servicesMenu = services
        app.addItem(.separator())
        let name = label.map { "\($0)の hanabotti" } ?? "hanabotti"
        app.addItem(withTitle: "\(name) を終了", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        let edit = NSMenu(title: "編集")
        edit.addItem(withTitle: "取り消す", action: Selector(("undo:")), keyEquivalent: "z")
        edit.addItem(withTitle: "やり直す", action: Selector(("redo:")), keyEquivalent: "Z")
        edit.addItem(.separator())
        edit.addItem(withTitle: "カット", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        edit.addItem(withTitle: "ペースト", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        edit.addItem(withTitle: "コピー", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        edit.addItem(withTitle: "すべてを選択", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        let window = NSMenu(title: "ウィンドウ")
        window.addItem(withTitle: "閉じる", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        // Adds the commands for tabs.
        NSApplication.shared.windowsMenu = window
        let main = NSMenu()
        for menu in [app, edit, window] {
            let item = NSMenuItem()
            item.submenu = menu
            main.addItem(item)
        }
        return main
    }
}
