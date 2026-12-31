import Foundation

/// A conversation as it is shown: stored events, condensed.
public struct Transcript: Equatable, Sendable {
    public struct Step: Equatable, Sendable, Identifiable {
        public var id: String
        public var title: String
        public var status: String
    }

    public struct Item: Equatable, Sendable, Identifiable {
        public enum Kind: Equatable, Sendable {
            case prompt(String)
            case reply(String)
            case steps([Step])
            case plan([PlanEntry])
            case asked(String)
            case answered(String)
            case note(String)
            case failure(String)
        }

        /// The sequence number of the event that started it.
        public var id: Int
        public var kind: Kind
        public var at: Date?
    }

    public private(set) var items: [Item] = []

    public init(_ events: [SessionEvent]) {
        var steps: [String: (item: Int, step: Int)] = [:]
        var plan: Int?
        var requests: [String: PendingRequest] = [:]
        var replied = false

        for event in events {
            let body = event.event
            func add(_ kind: Item.Kind) { items.append(Item(id: event.seq, kind: kind, at: Timestamp.parse(event.at))) }
            switch body.type {
            case "prompt":
                add(.prompt(body.text ?? ""))
                replied = false
                plan = nil
            case "text":
                let text = (body.text ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                if !text.isEmpty {
                    add(.reply(text))
                    replied = true
                }
            case "tool":
                guard let id = body.id else { break }
                let step = Step(id: id, title: body.title ?? id, status: body.status ?? "done")
                if let place = steps[id], case .steps(var list) = items[place.item].kind {
                    list[place.step] = step
                    items[place.item].kind = .steps(list)
                } else if case .steps(var list) = items.last?.kind {
                    steps[id] = (items.count - 1, list.count)
                    list.append(step)
                    items[items.count - 1].kind = .steps(list)
                } else {
                    steps[id] = (items.count, 0)
                    add(.steps([step]))
                }
            case "plan":
                let entries = body.entries ?? []
                if let plan { items[plan].kind = .plan(entries) } else {
                    plan = items.count
                    add(.plan(entries))
                }
            case "request":
                if let request = body.request {
                    requests[request.id] = request
                    add(.asked(request.oneLine))
                }
            case "answer":
                let text = body.text ?? ""
                var shown = text
                if case .approval(_, _, _, let options) = body.requestId.flatMap({ requests[$0] }),
                   let option = options.first(where: { $0.id == text }) {
                    shown = option.label
                }
                add(.answered(shown))
            case "note":
                add(.note(body.text ?? ""))
            case "error":
                add(.failure(body.message ?? "Something went wrong."))
            case "turn_end":
                if !replied, let result = body.result, !result.isEmpty { add(.reply(result)) }
                switch body.stopReason {
                case "cancelled": add(.note("Stopped"))
                case "refusal": add(.note("The agent refused"))
                case "max_tokens": add(.note("Ran out of room"))
                default: break
                }
                replied = false
            default:
                break
            }
        }
    }
}

/// What to send as the answer to a question, in the form the engine's answer parser reads.
public enum QuestionReply {
    /// `nil` until every question has a choice or some text. Text wins over ticked options.
    public static func compose(_ questions: [Question], picks: [Int: Set<Int>], text: [Int: String]) -> String? {
        var values: [(String, Any)] = []
        for (index, question) in questions.enumerated() {
            let typed = (text[index] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            let chosen = (picks[index] ?? []).sorted().filter { question.options.indices.contains($0) }
            let labels = chosen.map { question.options[$0].label }
            if !typed.isEmpty {
                values.append((question.question, typed))
            } else if labels.isEmpty {
                return nil
            } else if question.multiSelect == true, questions.count > 1 {
                values.append((question.question, labels))
            } else if question.multiSelect == true {
                // The engine splits on commas and "and", so such labels are named by their number instead.
                let splits = labels.contains { $0.contains(",") || $0.lowercased().contains(" and ") }
                values.append((question.question, (splits ? chosen.map { "\($0 + 1)" } : labels).joined(separator: ", ")))
            } else {
                values.append((question.question, labels[0]))
            }
        }
        if values.count == 1 { return values[0].1 as? String }
        let object = Dictionary(values, uniquingKeysWith: { first, _ in first })
        guard let data = try? JSONSerialization.data(withJSONObject: object, options: [.sortedKeys, .withoutEscapingSlashes]) else { return nil }
        return String(decoding: data, as: UTF8.self)
    }
}
