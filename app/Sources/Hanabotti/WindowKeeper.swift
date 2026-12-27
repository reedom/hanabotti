import AppKit
import HanabottiCore

/// Keeps where the windows are and what their tabs show. It writes with every change, because the app may be killed.
/// macOS itself puts a window back on the display that is in use, and notes nothing while another tab is in front.
@MainActor
final class WindowKeeper {
    struct Tab {
        let window: NSWindow
        let page: WindowLayout.Page
    }

    private static let key = "windowLayout"
    /// None for the apps that must not remember anything.
    private let store: UserDefaults?
    private let tabs: () -> [Tab]
    private var observers: [ObjectIdentifier: [Any]] = [:]
    /// Nothing is written before the windows are back.
    private var isReady = false
    private var isDue = false
    private var places: [ObjectIdentifier: WindowPlace] = [:]
    /// Windows that stand elsewhere because their display is gone. The user has not moved them since.
    private var strays: [ObjectIdentifier: Stray] = [:]
    /// The places right before the displays change. macOS moves the windows in steps, and maybe before it says why.
    private var homes: [ObjectIdentifier: WindowPlace]?
    private let areas: @MainActor () -> [ScreenArea]
    private var changing: Set<ObjectIdentifier> = []

    private struct Stray {
        let home: WindowPlace
        /// Where this app put it. None when macOS moved it, which may go on, so that only the hand of the user counts.
        let frame: CGRect?
    }

    init(
        store: UserDefaults?, areas: @escaping @MainActor () -> [ScreenArea] = WindowKeeper.connected, tabs: @escaping () -> [Tab]
    ) {
        self.store = store
        self.areas = areas
        self.tabs = tabs
        guard store != nil else { return }
        CGDisplayRegisterReconfigurationCallback(
            { _, flags, keeper in
                guard flags.contains(.beginConfigurationFlag), let keeper else { return }
                let kept = Unmanaged<WindowKeeper>.fromOpaque(keeper)
                MainActor.assumeIsolated { kept.takeUnretainedValue().displaysWillChange() }
            }, Unmanaged.passRetained(self).toOpaque())
        NotificationCenter.default.addObserver(
            forName: NSApplication.didChangeScreenParametersNotification, object: nil, queue: .main
        ) { [weak self] _ in MainActor.assumeIsolated { self?.displaysDidChange() } }
    }

    func displaysWillChange() {
        homes = homes ?? places
    }

    func displaysDidChange() {
        let present = Set(areas().map(\.id))
        for (id, home) in homes ?? places where !present.contains(home.screen) && strays[id] == nil {
            strays[id] = Stray(home: home, frame: nil)
        }
        // macOS brings its windows back itself.
        strays = strays.filter { $1.frame != nil || !present.contains($1.home.screen) }
        homes = nil
        note()
    }

    func saved() -> WindowLayout? {
        store?.data(forKey: Self.key).flatMap { try? JSONDecoder().decode(WindowLayout.self, from: $0) }
    }

    /// Puts the window where it was, or as near as the displays allow.
    func put(_ window: NSWindow, at place: WindowPlace) {
        guard let frame = place.frame(on: areas()) else { return }
        window.setFrame(frame, display: false)
        let id = ObjectIdentifier(window)
        places[id] = place
        if !areas().contains(where: { $0.id == place.screen }) { strays[id] = Stray(home: place, frame: window.frame) }
    }

    func start() {
        isReady = true
        note()
    }

    func watch(_ window: NSWindow) {
        guard store != nil else { return }
        let id = ObjectIdentifier(window)
        let changes = [
            NSWindow.didMoveNotification, NSWindow.didResizeNotification, NSWindow.willEnterFullScreenNotification,
            NSWindow.willExitFullScreenNotification, NSWindow.didEnterFullScreenNotification,
            NSWindow.didExitFullScreenNotification, NSWindow.willMoveNotification,
            NSWindow.willStartLiveResizeNotification,
        ]
        let heard = changes.map { name in
            NotificationCenter.default.addObserver(forName: name, object: window, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.follow(name, of: id) }
            }
        }
        let grouped = window.observe(\.tabGroup?.windows) { [weak self] _, _ in
            MainActor.assumeIsolated { self?.note() }
        }
        let selected = window.observe(\.tabGroup?.selectedWindow) { [weak self] _, _ in
            MainActor.assumeIsolated { self?.note() }
        }
        observers[id] = heard + [grouped, selected]
    }

    func forget(_ window: NSWindow) {
        let id = ObjectIdentifier(window)
        for observer in observers.removeValue(forKey: id) ?? [] where !(observer is NSKeyValueObservation) {
            NotificationCenter.default.removeObserver(observer)
        }
        places[id] = nil
        strays[id] = nil
        changing.remove(id)
        note()
    }

    private func follow(_ name: Notification.Name, of id: ObjectIdentifier) {
        // On the way to the full screen and back, the window has sizes that nobody chose.
        switch name {
        case NSWindow.willEnterFullScreenNotification, NSWindow.willExitFullScreenNotification: changing.insert(id)
        case NSWindow.didEnterFullScreenNotification, NSWindow.didExitFullScreenNotification: changing.remove(id)
        // These two come only from the hand of the user.
        case NSWindow.willMoveNotification, NSWindow.willStartLiveResizeNotification: strays[id] = nil
        default: break
        }
        note()
    }

    /// It could not fill the screen.
    func stay(_ window: NSWindow) {
        changing.remove(ObjectIdentifier(window))
        note()
    }

    /// One change of the user comes as several, so it is written once they are all through.
    func note() {
        guard store != nil, isReady, !isDue else { return }
        isDue = true
        DispatchQueue.main.async { [self] in
            isDue = false
            save()
        }
    }

    private func save() {
        guard let store else { return }
        let areas = areas()
        let tabs = tabs()
        var windows: [WindowLayout.Window] = []
        var seen: Set<ObjectIdentifier> = []
        for tab in tabs where !seen.contains(ObjectIdentifier(tab.window)) {
            let group = tab.window.tabbedWindows ?? [tab.window]
            let members = group.compactMap { window in tabs.first { $0.window == window } }
            seen.formUnion(members.map { ObjectIdentifier($0.window) })
            // The windows of the other tabs still have the frame from when they were in front.
            let front = tab.window.tabGroup?.selectedWindow ?? tab.window
            guard let place = place(of: front, among: members.map(\.window), areas) else { continue }
            for member in members { places[ObjectIdentifier(member.window)] = place }
            let selected = members.firstIndex { $0.window == front } ?? 0
            windows.append(.init(place: place, pages: members.map(\.page), selected: selected))
        }
        let layout = WindowLayout(windows: windows)
        guard !windows.isEmpty, layout != saved(), let data = try? JSONEncoder().encode(layout) else { return }
        store.set(data, forKey: Self.key)
    }

    private func place(of window: NSWindow, among group: [NSWindow], _ areas: [ScreenArea]) -> WindowPlace? {
        let known = places[ObjectIdentifier(window)] ?? group.lazy.compactMap { self.places[ObjectIdentifier($0)] }.first
        if changing.contains(ObjectIdentifier(window)) { return known }
        if window.styleMask.contains(.fullScreen) {
            var place = known ?? WindowPlace(frame: window.frame, on: areas)
            place?.isFullScreen = true
            return place
        }
        let ids = group.map { ObjectIdentifier($0) }
        if let stray = strays[ObjectIdentifier(window)] {
            if stray.frame == nil || stray.frame == window.frame { return stray.home }
        }
        // The user has moved the window with all of its tabs.
        for id in ids { strays[id] = nil }
        return WindowPlace(frame: window.frame, on: areas) ?? known
    }

    static func connected() -> [ScreenArea] {
        NSScreen.screens.compactMap { screen in
            let number = screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? CGDirectDisplayID
            guard let number, let id = CGDisplayCreateUUIDFromDisplayID(number)?.takeRetainedValue() else { return nil }
            let name = CFUUIDCreateString(nil, id) as String
            return ScreenArea(id: name, frame: screen.frame, visible: screen.visibleFrame)
        }
    }
}
