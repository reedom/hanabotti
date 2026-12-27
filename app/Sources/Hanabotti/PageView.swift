import AppKit
import WebKit

/// Lets the user mark something in a window that is behind others, with Option held, without a press to bring it to the
/// front before.
@MainActor
final class PageView: WKWebView {
    var onMenu: (NSMenu) -> Void = { _ in }
    /// The press that also brings the window to the front. It may still turn out to be no more than that.
    private var first: NSEvent?

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool {
        if super.acceptsFirstMouse(for: event) { return true }
        guard let event, event.type == .leftMouseDown, event.modifierFlags.contains(.option) else { return false }
        first = event
        return true
    }

    override func willOpenMenu(_ menu: NSMenu, with event: NSEvent) {
        super.willOpenMenu(menu, with: event)
        onMenu(menu)
    }

    override func mouseDown(with event: NSEvent) {
        // The page would press the button below it, which the user may not even have seen.
        if let first, first.eventNumber == event.eventNumber, first.timestamp == event.timestamp { return }
        first = nil
        super.mouseDown(with: event)
    }

    override func mouseDragged(with event: NSEvent) {
        if let first {
            self.first = nil
            super.mouseDown(with: first)
        }
        super.mouseDragged(with: event)
    }

    override func mouseUp(with event: NSEvent) {
        guard first == nil else {
            first = nil
            return
        }
        super.mouseUp(with: event)
    }
}
