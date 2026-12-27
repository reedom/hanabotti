import AppKit
import HanabottiCore
import UserNotifications

@MainActor
final class Notifications: NSObject, UNUserNotificationCenterDelegate {
    private nonisolated static let itemKey = "item_key"
    private static let permissionCheckInterval: Duration = .seconds(10)
    private nonisolated static let questions = "questions"
    private nonisolated static let replies = "replies"
    private nonisolated static let page = "page"
    /// `build-app.sh` copies it from the sounds of macOS, because macOS looks for a named sound in the app.
    private static let urgentSound = "Urgent.aiff"
    private let onClick: (NoticeTarget) -> Void
    private let desk: NoticeDesk

    init(onClick: @escaping (NoticeTarget) -> Void, onPermission: @escaping @MainActor (NoticePermission) -> Void) {
        self.onClick = onClick
        desk = NoticeDesk(read: Self.permission, show: Self.show, onChange: onPermission)
        super.init()
        UNUserNotificationCenter.current().delegate = self
    }

    func watchPermission() async {
        // It does not return until the user answers, and the user may never see the question.
        Task { await requestPermission() }
        while !Task.isCancelled {
            await desk.check()
            try? await Task.sleep(for: Self.permissionCheckInterval)
        }
    }

    func check() async { await desk.check() }

    func post(_ notice: Notice) async { await desk.post(notice) }

    /// Takes away what the user has answered or seen.
    func clear(allBut waiting: Waiting) async {
        desk.forget(allBut: waiting)
        let center = UNUserNotificationCenter.current()
        let settled = await center.deliveredNotifications().map(\.request).filter {
            let about = $0.content.userInfo
            return waiting.hasSettled(
                questions: about[Self.questions] as? [Int] ?? [], replies: about[Self.replies] as? [Int] ?? [])
        }
        if !settled.isEmpty { center.removeDeliveredNotifications(withIdentifiers: settled.map(\.identifier)) }
    }

    /// Those of an earlier time would stand beside the new ones.
    func clearAll() {
        UNUserNotificationCenter.current().removeAllDeliveredNotifications()
    }

    func openSettings() {
        // Without an answer to the first question, the app may not be in the list of System Settings.
        Task { await requestPermission() }
        let app = Bundle.main.bundleIdentifier ?? ""
        let settings = "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=\(app)"
        if let url = URL(string: settings) { NSWorkspace.shared.open(url) }
    }

    private func requestPermission() async {
        do {
            _ = try await UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound])
        } catch {
            NSLog("notifications are not allowed: \(error)")
        }
        await desk.check()
    }

    private static func permission() async -> NoticePermission {
        let settings = await UNUserNotificationCenter.current().notificationSettings()
        return NoticePermission(
            isAuthorized: settings.authorizationStatus == .authorized,
            showsBanner: settings.alertSetting == .enabled && settings.alertStyle != .none,
            playsSound: settings.soundSetting == .enabled)
    }

    private static func sound(isUrgent: Bool) -> UNNotificationSound {
        guard isUrgent, Bundle.main.url(forResource: urgentSound, withExtension: nil) != nil else { return .default }
        return UNNotificationSound(named: UNNotificationSoundName(urgentSound))
    }

    private static func show(_ notice: Notice) async {
        let content = UNMutableNotificationContent()
        content.title = notice.title
        // Nothing that a video shows tells the two apart.
        if ServiceClient.place.kind == .beside(.trial) { content.subtitle = Beside.trial.label }
        content.body = notice.body
        content.sound = sound(isUrgent: notice.isUrgent)
        content.userInfo = [Self.questions: notice.questions, Self.replies: notice.replies]
        if let key = notice.itemKey { content.userInfo[Self.itemKey] = key }
        if let page = notice.page { content.userInfo[Self.page] = page }
        // One item keeps one notification, so a newer one replaces the older.
        let request = UNNotificationRequest(identifier: notice.itemKey ?? "digest", content: content, trigger: nil)
        do {
            try await UNUserNotificationCenter.current().add(request)
        } catch {
            NSLog("could not post a notification: \(error)")
        }
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        [.banner, .list, .sound]
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse
    ) async {
        let about = response.notification.request.content.userInfo
        let target = NoticeTarget(
            key: about[Self.itemKey] as? String, page: about[Self.page] as? String, origin: ServiceClient.origin)
        await MainActor.run { onClick(target) }
    }
}
