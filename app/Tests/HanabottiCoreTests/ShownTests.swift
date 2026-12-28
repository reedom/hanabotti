import Foundation
import Testing

@testable import HanabottiCore

@Test(arguments: [
    (#"{"kind":"front"}"#, true),
    (#"{"kind":"select","group":"shop"}"#, false),
    (#"{"kind":"behind"}"#, false),
    (#"{"kind":"attach","command":"tmux attach -t '$3'"}"#, false),
    // From a newer service.
    (#"{"kind":"other"}"#, false),
])
func answerTellsWhetherTheUserSeesTheItem(answer: String, isInFront: Bool) throws {
    let shown = try Shown(answer: Data(answer.utf8))
    #expect(shown.isInFront == isInFront)
    #expect(shown.answer == answer)
}

@Test func otherAnswersCount() {
    #expect(throws: DecodingError.self) { try Shown(answer: Data("{}".utf8)) }
}
