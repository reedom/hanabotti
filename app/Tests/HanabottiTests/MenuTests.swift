import AppKit
import Testing

@testable import Hanabotti

/// `#selector(NSText.copy)` is the `copy` of NSObject, which crashes a web view. An action takes its sender.
@MainActor
@Test func menuActionsTakeTheirSender() {
    let actions = AppDelegate.makeMenu().items
        .flatMap { $0.submenu?.items ?? [] }
        .filter { !$0.isSeparatorItem }
        .map { $0.action.map(NSStringFromSelector) ?? "" }
    #expect(actions.contains("copy:"))
    #expect(actions.filter { !$0.hasSuffix(":") } == [])
}

@MainActor
@Test func menuTellsTheAppsApart() {
    func last(_ label: String?) -> String? { AppDelegate.makeMenu(label: label).items.first?.submenu?.items.last?.title }
    #expect(last("お試し用") == "お試し用の hanabotti を終了")
    #expect(last(nil) == "hanabotti を終了")
}

/// The keys of services, like those of the Shortcuts app, work only through this menu of the app in front.
@MainActor
@Test func menuHasTheServicesOfTheMac() throws {
    let app = try #require(AppDelegate.makeMenu().items.first?.submenu)
    let services = try #require(app.items.first?.submenu)
    #expect(NSApplication.shared.servicesMenu === services)
    #expect(app.items.map(\.isSeparatorItem) == [false, true, false])
}
