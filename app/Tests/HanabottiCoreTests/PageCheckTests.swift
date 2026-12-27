import Foundation
import Testing

@testable import HanabottiCore

private func isGone(_ path: String, _ status: Int, _ answer: String) throws -> Bool {
    try #require(PageCheck(path: path)).isGone(status: status, answer: Data(answer.utf8))
}

@Test func pageIsGoneOnlyOnAClearAnswer() throws {
    let board = #"{"works": [{"id": 3}], "closed": [{"id": 4}]}"#
    #expect(try !isGone("/projects/3", 200, board))
    #expect(try !isGone("/projects/4", 200, board))
    #expect(try isGone("/projects/5", 200, board))
    #expect(try !isGone("/projects/5", 500, ""))
    #expect(try !isGone("/projects/5", 200, "{}"))

    #expect(try isGone("/documents/7", 404, ""))
    #expect(try !isGone("/documents/7", 200, #"{"messages": [{"documents": [{"id": 7, "is_purged": false}]}]}"#))
    #expect(try isGone("/documents/7", 200, #"{"messages": [{"documents": [{"id": 7, "is_purged": true}]}]}"#))
    #expect(try !isGone("/documents/7", 200, #"{"documents": [{"id": 8, "is_purged": true}]}"#))

    #expect(PageCheck(path: "/pulls/acme/app/9")?.question == "/api/changes?repo=acme/app&number=9")
    #expect(try isGone("/pulls/acme/app/9", 404, ""))
    #expect(try !isGone("/pulls/acme/app/9", 502, ""))
    #expect(PageCheck(path: "/lessons") == nil)
}
