import Foundation
import Testing

@testable import HanabottiCore

private func notice(_ title: String, questions: [Int] = [], replies: [Int] = []) -> Notice {
    Notice(title: title, body: "", itemKey: nil, isUrgent: false, questions: questions, replies: replies)
}

/// What the user chose in System Settings, and what the desk did.
@MainActor
private final class Scene {
    var permission = NoticePermission.refused
    var changes: [NoticePermission] = []
    var shown: [String] = []
    lazy var desk = NoticeDesk(
        read: { self.permission }, show: { self.shown.append($0.title) }, onChange: { self.changes.append($0) })
}

@Test func permissionNamesWhatIsMissing() {
    func permission(_ isAuthorized: Bool, _ showsBanner: Bool, _ playsSound: Bool) -> NoticePermission {
        NoticePermission(isAuthorized: isAuthorized, showsBanner: showsBanner, playsSound: playsSound)
    }
    #expect(permission(true, true, true) == .allowed)
    #expect(permission(true, true, false) == .mute)
    #expect(permission(true, false, true) == .hidden)
    #expect(permission(true, false, false) == .unnoticeable)
    #expect(permission(false, true, true) == .refused)
}

@MainActor
@Test func permissionThatComesLaterShowsWhatWaited() async {
    let scene = Scene()
    await scene.desk.check()
    await scene.desk.post(notice("a"))
    #expect(scene.shown.isEmpty)
    scene.permission = .allowed
    await scene.desk.check()
    await scene.desk.check()
    #expect(scene.shown == ["a"])
    #expect(scene.changes == [.refused, .allowed])
}

@MainActor
@Test func permissionThatGoesAwayIsNoticedBeforeANoticeIsLost() async {
    let scene = Scene()
    scene.permission = .allowed
    await scene.desk.post(notice("a"))
    scene.permission = .refused
    await scene.desk.post(notice("b"))
    #expect(scene.shown == ["a"])
    #expect(scene.changes == [.allowed, .refused])
    scene.permission = .mute
    await scene.desk.check()
    #expect(scene.shown == ["a", "b"])
}

@MainActor
@Test func whatTheUserAnsweredOrSawIsNotShownLate() async {
    let scene = Scene()
    await scene.desk.post(notice("answered", questions: [1]))
    await scene.desk.post(notice("one is left", questions: [1, 2]))
    await scene.desk.post(notice("seen", replies: [1]))
    await scene.desk.post(notice("no question"))
    scene.desk.forget(allBut: Waiting(questions: [2, 3], replies: [2]))
    scene.permission = .allowed
    await scene.desk.check()
    #expect(scene.shown == ["one is left", "no question"])
}
