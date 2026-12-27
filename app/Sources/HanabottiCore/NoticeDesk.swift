/// What macOS lets the app do with its notices. The page has the words for it.
public enum NoticePermission: String, Sendable {
    case allowed, refused, mute, hidden, unnoticeable

    public init(isAuthorized: Bool, showsBanner: Bool, playsSound: Bool) {
        self =
            switch (isAuthorized, showsBanner, playsSound) {
            case (false, _, _): .refused
            case (true, true, true): .allowed
            case (true, true, false): .mute
            case (true, false, true): .hidden
            case (true, false, false): .unnoticeable
            }
    }
}

/// Shows notices as long as macOS allows it. macOS does not tell when the user changes that, so it looks before each
/// notice and whenever somebody calls `check`.
@MainActor
public final class NoticeDesk {
    private let read: @MainActor () async -> NoticePermission
    private let show: @MainActor (Notice) async -> Void
    private let onChange: @MainActor (NoticePermission) -> Void
    private var last: NoticePermission?
    /// The service counts them as sent, so nobody else would show them later.
    private var held: [Notice] = []

    public init(
        read: @escaping @MainActor () async -> NoticePermission,
        show: @escaping @MainActor (Notice) async -> Void,
        onChange: @escaping @MainActor (NoticePermission) -> Void
    ) {
        self.read = read
        self.show = show
        self.onChange = onChange
    }

    public func check() async {
        let permission = await read()
        if permission != last {
            last = permission
            onChange(permission)
        }
        guard permission != .refused else { return }
        let notices = held
        held = []
        for notice in notices { await show(notice) }
    }

    public func post(_ notice: Notice) async {
        held.append(notice)
        await check()
    }

    public func forget(allBut waiting: Waiting) {
        held.removeAll { waiting.hasSettled(questions: $0.questions, replies: $0.replies) }
    }
}
