import AppKit
import HanabottiCore

@MainActor
final class StatusItem: NSObject {
    private let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
    private let onClick: () -> Void

    init(onClick: @escaping () -> Void) {
        self.onClick = onClick
        super.init()
        item.button?.image = NSImage(systemSymbolName: ServiceClient.place.kind == .beside(.trial) ? "testtube.2" : "tray", accessibilityDescription: "hanabotti")
        item.button?.imagePosition = .imageLeading
        item.button?.target = self
        item.button?.action = #selector(click)
    }

    func show(_ status: AppStatus) {
        item.button?.title = menuBarTitle(status)
        let text =
            switch status {
            case .unreachable: "hanabotti に接続できていない"
            case .slackDisconnected(let counts): "Slack に接続できていない。回答待ち \(counts.questions) 件"
            case .ready(let counts): "回答待ち \(counts.questions) 件、要対応の連絡 \(counts.attention) 件"
            }
        item.button?.toolTip = ServiceClient.place.label.map { "\($0)。\(text)" } ?? text
    }

    @objc private func click() { onClick() }
}
