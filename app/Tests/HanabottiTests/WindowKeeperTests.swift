import AppKit
import HanabottiCore
import Testing

@testable import Hanabotti

/// The windows of the app, transparent and behind all others, so that whoever uses the Mac notices nothing.
@MainActor
private func start(_ store: UserDefaults) -> PageWindows {
    let pages = PageWindows(client: ServiceClient(), store: store)
    pages.bringBack { window in
        for one in window.tabbedWindows ?? [window] {
            one.alphaValue = 0
            one.ignoresMouseEvents = true
        }
        window.orderBack(nil)
    }
    return pages
}

/// Each state is written one turn after the change.
@MainActor
private func settle() async throws {
    try await Task.sleep(for: .milliseconds(300))
}

@MainActor
private func withStore(_ body: @MainActor (UserDefaults) async throws -> Void) async throws {
    let name = "hanabotti-test-\(UUID().uuidString)"
    let store = try #require(UserDefaults(suiteName: name))
    defer { store.removePersistentDomain(forName: name) }
    try await body(store)
}

private func layout(_ store: UserDefaults) throws -> WindowLayout {
    try JSONDecoder().decode(WindowLayout.self, from: try #require(store.data(forKey: "windowLayout")))
}

@MainActor
private func end(_ pages: PageWindows) {
    for window in pages.windows { window.orderOut(nil) }
}

@MainActor
private final class Displays {
    var areas: [ScreenArea]
    init(areas: [ScreenArea]) { self.areas = areas }
}

@MainActor
@Suite(.serialized) struct WindowKeeperTests {
    @Test(.timeLimit(.minutes(1))) func windowsAndTabsComeBack() async throws {
        try await withStore { store in
            let screen = try #require(NSScreen.screens.last).visibleFrame
            let place = CGRect(x: screen.minX + 40, y: screen.minY + 30, width: 700, height: 500)
            let apart = place.offsetBy(dx: 60, dy: 50)
            let known = try #require(WindowPlace(frame: place, on: WindowKeeper.connected()))
            let other = try #require(WindowPlace(frame: apart, on: WindowKeeper.connected()))
            let before = WindowLayout(windows: [
                .init(
                    place: known,
                    pages: [.init(path: "/projects/3?page=pulls"), .init(path: "/usage", isMain: true), .init(path: "/lessons")],
                    selected: 2),
                .init(place: other, pages: [.init(path: "/projects/4"), .init(path: "/projects/5")], selected: 0),
            ])
            store.set(try JSONEncoder().encode(before), forKey: "windowLayout")
            let pages = start(store)
            defer { end(pages) }
            try await settle()
            #expect(try layout(store) == before)
            #expect(pages.windows.count == 5)
            let fronts = pages.windows.filter(\.isVisible).map(\.frame)
            #expect(Set(fronts.map(\.origin.x)) == [place.minX, apart.minX])
        }
    }

    @Test(.timeLimit(.minutes(1)), arguments: [
        (#"{"kind":"front"}"#, false), (#"{"kind":"select","group":"shop"}"#, true), (#"{"kind":"behind"}"#, true),
        (#"{"kind":"attach","command":"tmux attach"}"#, true),
    ])
    func windowComesToTheFrontOnlyWhenSomethingIsLeftToDo(answer: String, comes: Bool) async throws {
        try await withStore { store in
            let screen = try #require(NSScreen.screens.first).visibleFrame
            let place = try #require(
                WindowPlace(
                    frame: CGRect(x: screen.minX + 10, y: screen.minY + 10, width: 700, height: 500),
                    on: WindowKeeper.connected()))
            let pages = [WindowLayout.Page(path: "/", isMain: true), .init(path: "/projects/3")]
            store.set(
                try JSONEncoder().encode(WindowLayout(windows: [.init(place: place, pages: pages, selected: 1)])),
                forKey: "windowLayout")
            let app = start(store)
            defer { end(app) }
            let tab = try #require(app.windows.first { $0.isVisible })
            let shown = try Shown(answer: Data(answer.utf8))
            @MainActor func brought() -> [NSWindow?] {
                var brought: [NSWindow?] = []
                app.tell(shown) { window in
                    brought.append(window)
                    return window ?? tab
                }
                return brought
            }
            // The tab that the user had open, not the list.
            #expect(brought() == (comes ? [tab] : []))

            // The same when the app is hidden.
            NotificationCenter.default.post(name: NSWindow.didBecomeKeyNotification, object: tab)
            end(app)
            #expect(brought() == (comes ? [tab] : []))

            // The user has closed all of them.
            for window in app.windows { window.close() }
            #expect(brought() == (comes ? [nil] : []))
        }
    }

    @Test func noWindowIsInUseBeforeTheFirstOneShows() async throws {
        try await withStore { store in
            let app = PageWindows(client: ServiceClient(), store: store)
            var count = 0
            app.tell(try Shown(answer: Data(#"{"kind":"behind"}"#.utf8))) { window in
                count += window == nil ? 1 : 0
                return NSWindow()
            }
            #expect(count == 1)
        }
    }

    /// macOS itself notes nothing then.
    @Test(.timeLimit(.minutes(1))) func moveCountsWhileAnotherTabIsInFront() async throws {
        try await withStore { store in
            let screen = try #require(NSScreen.screens.first).visibleFrame
            let place = try #require(
                WindowPlace(
                    frame: CGRect(x: screen.minX + 10, y: screen.minY + 10, width: 700, height: 500),
                    on: WindowKeeper.connected()))
            let pages = [WindowLayout.Page(path: "/", isMain: true), .init(path: "/projects/3")]
            let before = WindowLayout(windows: [.init(place: place, pages: pages, selected: 1)])
            store.set(try JSONEncoder().encode(before), forKey: "windowLayout")
            let app = start(store)
            defer { end(app) }
            let tab = try #require(app.windows.first { $0.isVisible })
            let moved = CGRect(x: screen.minX + 90, y: screen.minY + 70, width: 800, height: 520)
            tab.setFrame(moved, display: true)
            try await settle()
            #expect(try layout(store).windows[0].place.frame == moved)

            // A closed tab stays closed.
            tab.close()
            try await settle()
            #expect(try layout(store).windows.map(\.pages) == [[.init(path: "/", isMain: true)]])
            #expect(try layout(store).windows[0].place.frame == moved)
        }
    }

    @Test(.timeLimit(.minutes(1))) func placeOnAMissingDisplayLastsUntilTheUserMovesTheWindow() async throws {
        try await withStore { store in
            let away = ScreenArea(
                id: "away", frame: CGRect(x: 9000, y: 0, width: 3000, height: 2000),
                visible: CGRect(x: 9000, y: 0, width: 3000, height: 1970))
            let place = try #require(WindowPlace(frame: CGRect(x: 9100, y: 100, width: 700, height: 500), on: [away]))
            let page = WindowLayout.Page(path: "/", isMain: true)
            let before = WindowLayout(windows: [.init(place: place, pages: [page], selected: 0)])
            store.set(try JSONEncoder().encode(before), forKey: "windowLayout")
            let app = start(store)
            defer { end(app) }
            app.show(.allowed)
            try await settle()
            let window = try #require(app.windows.first)
            #expect(NSScreen.screens[0].visibleFrame.contains(window.frame))
            #expect(try layout(store) == before)
            window.setFrameOrigin(NSPoint(x: window.frame.minX - 30, y: window.frame.minY + 20))
            try await settle()
            #expect(try layout(store).windows[0].place.frame == window.frame)
        }
    }

    /// The list does not cover what the user had left open.
    @Test(.timeLimit(.minutes(1))) func closedListJoinsTheTabsThatWereLeft() async throws {
        try await withStore { store in
            let screen = try #require(NSScreen.screens.first).visibleFrame
            let frame = CGRect(x: screen.minX + 10, y: screen.minY + 10, width: 700, height: 500)
            let place = try #require(WindowPlace(frame: frame, on: WindowKeeper.connected()))
            let pages = [WindowLayout.Page(path: "/", isMain: true), .init(path: "/projects/3"), .init(path: "/projects/4")]
            let before = WindowLayout(windows: [.init(place: place, pages: pages, selected: 0)])
            store.set(try JSONEncoder().encode(before), forKey: "windowLayout")
            let first = start(store)
            try await settle()
            first.windows[0].close()
            try await settle()
            let left = try layout(store)
            #expect(left.windows.map(\.pages) == [Array(pages.dropFirst())])
            end(first)

            try await withStore { store in
                store.set(try JSONEncoder().encode(left), forKey: "windowLayout")
                let second = start(store)
                defer { end(second) }
                try await settle()
                let now = try layout(store).windows
                #expect(now.map(\.pages) == [pages])
                #expect(now[0].selected == left.windows[0].selected + 1)
            }
        }
    }

    /// macOS moves the window in steps, and may do so before the app hears of the display.
    @Test(.timeLimit(.minutes(1)), arguments: [false, true])
    func placeLastsWhenItsDisplayGoesAway(isMoveFirst: Bool) async throws {
        try await withStore { store in
            let real = WindowKeeper.connected()
            let away = ScreenArea(id: "away", frame: real[0].frame, visible: real[0].visible)
            let rest = ScreenArea(
                id: "rest", frame: real[0].frame.offsetBy(dx: 0, dy: -5000),
                visible: real[0].visible.offsetBy(dx: 0, dy: -5000))
            let displays = Displays(areas: [rest, away])
            let window = NSWindow(
                contentRect: .zero, styleMask: [.titled, .resizable], backing: .buffered, defer: true)
            window.isReleasedWhenClosed = false
            let page = WindowLayout.Page(path: "/", isMain: true)
            let keeper = WindowKeeper(store: store, areas: { displays.areas }) { [.init(window: window, page: page)] }
            keeper.watch(window)
            let home = away.frame.insetBy(dx: 100, dy: 100)
            window.setFrame(home, display: false)
            keeper.start()
            try await settle()
            #expect(try layout(store).windows[0].place.screen == "away")

            keeper.displaysWillChange()
            if !isMoveFirst { displays.areas = [rest] }
            window.setFrameOrigin(NSPoint(x: rest.frame.minX, y: rest.frame.minY))
            try await settle()
            displays.areas = [rest]
            keeper.displaysDidChange()
            try await settle()
            window.setContentSize(NSSize(width: 300, height: 200))
            try await settle()
            #expect(try layout(store).windows[0].place.frame == home)
            #expect(try layout(store).windows[0].place.screen == "away")

            NotificationCenter.default.post(name: NSWindow.willMoveNotification, object: window)
            window.setFrameOrigin(NSPoint(x: rest.frame.minX + 20, y: rest.frame.minY + 20))
            try await settle()
            #expect(try layout(store).windows[0].place.screen == "rest")
        }
    }

    @Test func appForFilmingKeepsNothing() throws {
        let pages = PageWindows(client: ServiceClient(), store: nil)
        pages.bringBack { _ in }
        #expect(pages.windows.count == 1)
    }
}
