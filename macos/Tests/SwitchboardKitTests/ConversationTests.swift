import Foundation
import Testing
@testable import SwitchboardKit

private func events(_ bodies: [[String: Any]]) throws -> [SessionEvent] {
    let list = bodies.enumerated().map { ["seq": $0.offset + 1, "at": "2026-01-05T09:00:00.000Z", "event": $0.element] as [String: Any] }
    return try JSONDecoder().decode([SessionEvent].self, from: JSONSerialization.data(withJSONObject: list))
}

struct TranscriptTests {
    @Test func foldsToolUpdatesIntoOneLineEach() throws {
        let transcript = Transcript(try events([
            ["type": "prompt", "text": "Fix it"],
            ["type": "tool", "id": "1", "title": "Read a", "status": "running"],
            ["type": "tool", "id": "2", "title": "Run tests", "status": "running"],
            ["type": "tool", "id": "1", "title": "Read a", "status": "done"],
            ["type": "rate_limit", "window": "five_hour", "status": "allowed"],
            ["type": "something_new", "detail": 1],
            ["type": "turn_end", "stopReason": "end_turn", "result": "All fixed."],
        ]))
        #expect(transcript.items.map(\.kind) == [
            .prompt("Fix it"),
            .steps([.init(id: "1", title: "Read a", status: "done"), .init(id: "2", title: "Run tests", status: "running")]),
            .reply("All fixed."),
        ])
    }

    @Test func showsAnApprovalByTheNameOfTheChoiceAndTheResultOnlyOnce() throws {
        let transcript = Transcript(try events([
            ["type": "request", "request": ["kind": "approval", "id": "a", "tool": "Bash", "summary": "ls",
                                            "options": [["id": "opt-1", "label": "Allow", "kind": "allow_once"]]]],
            ["type": "answer", "requestId": "a", "text": "opt-1"],
            ["type": "text", "text": "Done."],
            ["type": "turn_end", "stopReason": "cancelled", "result": "Done."],
        ]))
        #expect(transcript.items.map(\.kind) == [.asked("Bash: ls"), .answered("Allow"), .reply("Done."), .note("Stopped")])
    }
}

struct ReplyTests {
    private func questions(_ json: String) throws -> [Question] {
        try JSONDecoder().decode([Question].self, from: Data(json.utf8))
    }

    @Test func sendsOneAnswerAsTextAndSeveralAsAnObject() throws {
        let one = try questions(#"[{"question":"Which?","options":[{"label":"A"},{"label":"B"}],"multiSelect":false}]"#)
        #expect(QuestionReply.compose(one, picks: [0: [1]], text: [:]) == "B")
        #expect(QuestionReply.compose(one, picks: [0: [1]], text: [0: " neither "]) == "neither")
        #expect(QuestionReply.compose(one, picks: [:], text: [:]) == nil)

        let two = try questions(#"[{"question":"Parts?","options":[{"label":"a/b"},{"label":"c"}],"multiSelect":true},{"question":"Name?","options":[]}]"#)
        #expect(QuestionReply.compose(two, picks: [0: [0, 1]], text: [:]) == nil)
        #expect(QuestionReply.compose(two, picks: [0: [1, 0]], text: [1: "x"]) == #"{"Name?":"x","Parts?":["a/b","c"]}"#)
    }

    @Test func namesChoicesByNumberWhenTheirLabelsWouldBeSplit() throws {
        let many = try questions(#"[{"question":"Parts?","options":[{"label":"Notes and captions"},{"label":"Photos"}],"multiSelect":true}]"#)
        #expect(QuestionReply.compose(many, picks: [0: [1]], text: [:]) == "Photos")
        #expect(QuestionReply.compose(many, picks: [0: [0, 1]], text: [:]) == "1, 2")
    }
}

struct MarkdownTests {
    @Test func splitsAReplyIntoBlocks() {
        let text = """
        ## Done
        Two lines of
        one paragraph.

        - first
          - [x] nested
        2) second

        ```sh
        echo "- not a list"
        ```
        | a | b |
        |---|:-:|
        | 1 |
        > quoted
        """
        #expect(MarkdownBlock.parse(text) == [
            .heading(level: 2, text: "Done"),
            .paragraph("Two lines of\none paragraph."),
            .list([.init(marker: "•", depth: 0, text: "first"), .init(marker: "☑", depth: 1, text: "nested"), .init(marker: "2.", depth: 0, text: "second")]),
            .code(language: "sh", text: "echo \"- not a list\""),
            .table(header: ["a", "b"], rows: [["1", ""]]),
            .quote("quoted"),
        ])
    }

    @Test func survivesWhatIsCutOff() {
        #expect(MarkdownBlock.parse("```\nnever closed") == [.code(language: "", text: "never closed")])
        #expect(MarkdownBlock.parse("") == [])
        #expect(MarkdownBlock.parse("#tag and 3.14") == [.paragraph("#tag and 3.14")])
    }
}
