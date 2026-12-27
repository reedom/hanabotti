import CoreGraphics
import Foundation

/// A display. `id` stays the same when it is connected again.
public struct ScreenArea: Equatable, Sendable {
    public let id: String
    public let frame: CGRect
    /// Without the menu bar and the Dock.
    public let visible: CGRect

    public init(id: String, frame: CGRect, visible: CGRect) {
        self.id = id
        self.frame = frame
        self.visible = visible
    }
}

/// Where a window was, and on which display.
public struct WindowPlace: Codable, Equatable, Sendable {
    /// Without the full screen.
    public var frame: CGRect
    public var screen: String
    public var screenFrame: CGRect
    public var isFullScreen: Bool

    /// The display that shows the largest part of the window. None when no display shows any of it.
    public init?(frame: CGRect, isFullScreen: Bool = false, on screens: [ScreenArea]) {
        func shown(_ screen: ScreenArea) -> CGFloat {
            let part = screen.frame.intersection(frame)
            return part.isNull ? 0 : part.width * part.height
        }
        guard let screen = screens.max(by: { shown($0) < shown($1) }), shown(screen) > 0 else { return nil }
        self.frame = frame
        self.screen = screen.id
        self.screenFrame = screen.frame
        self.isFullScreen = isFullScreen
    }

    /// Where the window goes now. The first of the displays takes the windows of those that are gone.
    public func frame(on screens: [ScreenArea]) -> CGRect? {
        guard let same = screens.first(where: { $0.id == screen }) else {
            return screens.first.map { Self.fit(frame, into: $0.visible) }
        }
        // The user may have arranged the displays anew.
        let moved = frame.offsetBy(dx: same.frame.minX - screenFrame.minX, dy: same.frame.minY - screenFrame.minY)
        return same.frame.size == screenFrame.size ? moved : Self.fit(moved, into: same.visible)
    }

    private static func fit(_ frame: CGRect, into area: CGRect) -> CGRect {
        let size = CGSize(width: min(frame.width, area.width), height: min(frame.height, area.height))
        return CGRect(
            x: min(max(frame.minX, area.minX), area.maxX - size.width),
            y: min(max(frame.minY, area.minY), area.maxY - size.height), width: size.width, height: size.height)
    }
}

/// What the app shows after it starts again.
public struct WindowLayout: Codable, Equatable, Sendable {
    public struct Page: Codable, Equatable, Sendable {
        public var path: String
        /// The one with the list, which the user cannot do without.
        public var isMain: Bool

        public init(path: String, isMain: Bool = false) {
            self.path = path
            self.isMain = isMain
        }
    }

    public struct Window: Codable, Equatable, Sendable {
        public var place: WindowPlace
        /// In the order of the tabs.
        public var pages: [Page]
        public var selected: Int
        public var hasMain: Bool { pages.contains(where: \.isMain) }

        public init(place: WindowPlace, pages: [Page], selected: Int) {
            self.place = place
            self.pages = pages
            self.selected = selected
        }
    }

    public var windows: [Window]

    public init(windows: [Window]) {
        self.windows = windows
    }
}
