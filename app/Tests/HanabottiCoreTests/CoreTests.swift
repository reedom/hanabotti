import Foundation
import Testing

@testable import HanabottiCore

private func events(_ text: String) -> [ServerEvent] {
    var parser = EventStreamParser()
    return text.utf8.compactMap { parser.feed($0) }
}

@Test func parsesEventWithMultipleDataLines() {
    let parsed = events("event: notice\ndata: 一行目\ndata: 二行目\n\nevent: changed\ndata\n\n")
    #expect(parsed == [ServerEvent(name: "notice", data: "一行目\n二行目"), ServerEvent(name: "changed", data: "")])
}

@Test func acceptsCarriageReturns() {
    #expect(events("event: changed\r\ndata: a\r\n\r\n") == [ServerEvent(name: "changed", data: "a")])
}

@Test func ignoresCommentLines() {
    #expect(events(":\n\n: keep-alive\n\n").isEmpty)
}

@Test func decodesNotice() throws {
    let json = Data(#"{"title":"t","body":"b","item_key":"linear:DEMO-1"}"#.utf8)
    #expect(try JSONDecoder().decode(Notice.self, from: json).itemKey == "linear:DEMO-1")
    let digest = Data(#"{"title":"t","body":"b","item_key":null}"#.utf8)
    #expect(try JSONDecoder().decode(Notice.self, from: digest).itemKey == nil)
}

@Test func noticeSaysWhetherItIsUrgent() throws {
    func decode(_ rest: String) throws -> Notice {
        try JSONDecoder().decode(Notice.self, from: Data(#"{"title":"t","body":"b","item_key":"question:5"\#(rest)}"#.utf8))
    }
    let urgent = try decode(#","is_urgent":true,"questions":[5],"later":1"#)
    #expect(urgent.isUrgent && urgent.questions == [5])
    let old = try decode("")
    #expect(!old.isUrgent && old.questions.isEmpty)
}

@Test func olderServiceSettlesNothing() throws {
    func waiting(_ json: String) throws -> Waiting { try Waiting(stateJSON: Data(json.utf8)) }
    let older = try waiting(#"{"questions":2}"#)
    #expect(older == Waiting(questions: nil, replies: nil))
    #expect(!older.hasSettled(questions: [4], replies: [4]))
    let questionsOnly = try waiting(#"{"open_questions":[]}"#)
    #expect(questionsOnly.hasSettled(questions: [4], replies: []))
    #expect(!questionsOnly.hasSettled(questions: [], replies: [4]))
    let both = try waiting(#"{"open_questions":[4,7],"unseen_replies":[5]}"#)
    #expect(both.hasSettled(questions: [], replies: [4]))
    #expect(!both.hasSettled(questions: [], replies: [4, 5]))
    #expect(!both.hasSettled(questions: [4], replies: []))
    #expect(!both.hasSettled(questions: [], replies: []))
}

@Test func statusFollowsTheSlackConnection() throws {
    func status(_ slack: String) throws -> AppStatus {
        try AppStatus(stateJSON: Data(#"{"slack":"\#(slack)","attention":3,"questions":2,"items":[]}"#.utf8))
    }
    let counts = Counts(questions: 2, attention: 3)
    #expect(try status("connected") == .ready(counts))
    #expect(try status("connecting") == .slackDisconnected(counts))
    #expect(try status("auth_failed") == .slackDisconnected(counts))
    // A machine that does not use Slack has nothing to warn about.
    #expect(try status("off") == .ready(counts))
}

@Test func menuBarTitles() {
    let none = Counts(questions: 0, attention: 0)
    let messages = Counts(questions: 0, attention: 32)
    #expect(menuBarTitle(.unreachable) == "!")
    #expect(menuBarTitle(.slackDisconnected(messages)) == "32 !")
    #expect(menuBarTitle(.slackDisconnected(none)) == "!")
    #expect(menuBarTitle(.ready(messages)) == "32")
    #expect(menuBarTitle(.ready(none)) == "")
}

@Test func questionsComeBeforeTheInbox() {
    #expect(menuBarTitle(.ready(Counts(questions: 2, attention: 32))) == "2")
}

@Test func keyFileHoldsOnlyTheHash() throws {
    let directory = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: directory) }
    let file = directory.appending(path: AppKey.fileName)
    try AppKey(value: "abc").register(in: directory)
    #expect(
        try String(contentsOf: file, encoding: .utf8)
            == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
    #expect(try FileManager.default.attributesOfItem(atPath: file.path)[.posixPermissions] as? Int == 0o600)
    #expect(AppKey().value != AppKey().value)
}

@Test func trialRunsUseTheirOwnPlace() {
    let usual = ServicePlace(environment: [:])
    #expect(usual.origin == "http://127.0.0.1:47822")
    #expect(usual.directory.path.hasSuffix("/Library/Application Support/hanabotti"))
    let trial = ServicePlace(environment: ["HANABOTTI_PORT": "5000", "HANABOTTI_DB": "/tmp/x/test.db"])
    #expect(trial.origin == "http://127.0.0.1:5000")
    #expect(trial.directory.path == "/tmp/x")
    #expect(usual.label == nil && trial.label == nil)
    #expect(trial.kind == .quiet && usual.kind == .usual)
}

@Test(arguments: [(Beside.stage, 47823, "撮影用"), (.trial, 47824, "お試し用")])
func otherAppsReachOnlyWhatWasStartedForThem(beside: Beside, port: Int, label: String) throws {
    let folder = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
    try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: folder) }
    let arguments = ["Hanabotti", "-folder", folder.path]
    func mark(port: Int, name: String) throws {
        let marker = folder.appending(path: "hanabotti-\(name).json")
        try Data(#"{"port":\#(port),"token":"abc"}"#.utf8).write(to: marker)
    }
    try mark(port: port, name: beside == .stage ? "trial" : "stage")
    #expect(throws: (any Error).self) { try ServicePlace(of: beside, arguments: arguments) }
    try mark(port: port, name: beside.rawValue)
    let place = try ServicePlace(of: beside, arguments: arguments)
    #expect(place.origin == "http://127.0.0.1:\(port)")
    #expect(place.directory.path == folder.path)
    #expect(place.kind == .beside(beside) && place.label == label)
    try mark(port: 47822, name: beside.rawValue)
    #expect(throws: ServicePlace.Failure.usualPort) { try ServicePlace(of: beside, arguments: arguments) }
}

@Test func portWithoutAServiceTellsThatItHasEnded() async throws {
    let listener = socket(AF_INET, SOCK_STREAM, 0)
    var address = sockaddr_in()
    address.sin_family = sa_family_t(AF_INET)
    address.sin_addr.s_addr = inet_addr("127.0.0.1")
    var length = socklen_t(MemoryLayout<sockaddr_in>.size)
    withUnsafeMutablePointer(to: &address) {
        $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
            _ = bind(listener, $0, length)
            _ = getsockname(listener, $0, &length)
        }
    }
    close(listener)
    let port = UInt16(bigEndian: address.sin_port)
    #expect(port != 0)
    let url = try #require(URL(string: "http://127.0.0.1:\(port)/"))
    let error = await #expect(throws: URLError.self) { _ = try await URLSession.shared.bytes(for: URLRequest(url: url)) }
    #expect(hasServiceEnded(try #require(error)))
    #expect(!hasServiceEnded(URLError(.timedOut)) && !hasServiceEnded(URLError(.networkConnectionLost)))
}

@Test func noticesLeadToTheirPlace() {
    func target(_ key: String?, _ page: String? = nil) -> NoticeTarget {
        NoticeTarget(key: key, page: page, origin: "http://127.0.0.1:47822")
    }
    #expect(target("question:5") == .question(5))
    #expect(target("question:x") == .window)
    #expect(target("work:1") == .window)
    #expect(target("service:slack") == .window)
    #expect(target("linear:DEMO-1") == .item("linear:DEMO-1"))
    #expect(target(nil) == .window)
    #expect(target("work:3:replies", "/projects/3#talk") == .page(.tab(key: "/projects/3", path: "/projects/3#talk")))
    #expect(target("work:9:replies", "/#talk") == .page(.main("/#talk")))
    #expect(target("work:3:replies", "https://example.com/") == .window)
}

@Test func noticeOfAnOlderServiceHasNoPage() throws {
    func notice(_ json: String) throws -> Notice { try JSONDecoder().decode(Notice.self, from: Data(json.utf8)) }
    let older = try notice(#"{"title":"a","body":"b","item_key":"work:1"}"#)
    #expect(older == Notice(title: "a", body: "b", itemKey: "work:1", isUrgent: false, questions: []))
    let reply = try notice(
        #"{"title":"a","body":"b","item_key":"work:1:replies","is_urgent":false,"questions":[],"replies":[4],"page":"/projects/1#talk"}"#)
    #expect(reply.replies == [4] && reply.page == "/projects/1#talk")
}

@Test func messageOfThePageGoesToItsPath() {
    #expect(PageAction(rawValue: "reach")?.path == "/api/reach")
    #expect(PageAction(rawValue: "instruct")?.path == "/api/instructions")
    #expect(PageAction(rawValue: "answer")?.path == "/api/questions/answer")
    #expect(PageAction(rawValue: "close")?.path == "/api/close")
    #expect(PageAction(rawValue: "reopen")?.path == "/api/reopen")
    #expect(PageAction(rawValue: "stop")?.path == "/api/stop")
    #expect(PageAction(rawValue: "resume")?.path == "/api/resume")
    #expect(PageAction(rawValue: "production")?.path == "/api/production")
    #expect(PageAction(rawValue: "../state") == nil)
}

@Test func linksOpenWhereTheyBelong() {
    let origin = "http://127.0.0.1:47822"
    func place(_ url: String) -> PagePlace? { PagePlace(url: URL(string: url)!, origin: origin) }
    #expect(place(origin + "/") == .main("/"))
    #expect(place(origin + "/inbox") == .main("/inbox"))
    #expect(place(origin + "/#question-3") == .main("/#question-3"))
    #expect(place(origin + "/projects/3") == .tab(key: "/projects/3", path: "/projects/3"))
    // The parts of a project share its tab.
    #expect(place(origin + "/projects/3?page=talks") == .tab(key: "/projects/3", path: "/projects/3?page=talks"))
    #expect(place(origin + "/lessons#work-1") == .tab(key: "/lessons", path: "/lessons#work-1"))
    #expect(place(origin + "/documents/7") == .tab(key: "/documents/7", path: "/documents/7"))
    #expect(place(origin + "/pulls/acme/app/7") == .tab(key: "/pulls/acme/app/7", path: "/pulls/acme/app/7"))
    // The port is not a prefix of another port.
    #expect(place("http://127.0.0.1:478221/projects/3") == .outside(URL(string: "http://127.0.0.1:478221/projects/3")!))
    #expect(place("https://example.com/") == .outside(URL(string: "https://example.com/")!))
    #expect(place("http://localhost:3000/a?b=1") == .outside(URL(string: "http://localhost:3000/a?b=1")!))
    #expect(place("file:///etc/hosts") == nil)
}
