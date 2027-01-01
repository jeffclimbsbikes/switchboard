import Foundation

/// The dashboard's JSON, as `crates/engine/src/types.rs` sends it. Only what the app shows is declared.

/// An array that leaves out the entries it cannot read, so one unknown shape does not blank a screen.
@propertyWrapper
public struct Lossy<Element: Decodable & Sendable & Equatable>: Decodable, Equatable, Sendable {
    public var wrappedValue: [Element]
    public init(wrappedValue: [Element] = []) { self.wrappedValue = wrappedValue }

    private struct Slot: Decodable {
        var value: Element?
        init(from decoder: Decoder) throws { value = try? Element(from: decoder) }
    }

    public init(from decoder: Decoder) throws {
        wrappedValue = try [Slot](from: decoder).compactMap(\.value)
    }
}

extension KeyedDecodingContainer {
    public func decode<Element>(_ type: Lossy<Element>.Type, forKey key: Key) throws -> Lossy<Element> {
        try decodeIfPresent(type, forKey: key) ?? Lossy()
    }
}

public struct Question: Decodable, Equatable, Sendable {
    public struct Option: Decodable, Equatable, Sendable {
        public var label: String
        public var description: String?
    }

    public var question: String
    public var header: String?
    public var options: [Option]
    public var multiSelect: Bool?
}

public struct ApprovalOption: Decodable, Equatable, Sendable, Identifiable {
    public var id: String
    public var label: String
    /// `allow_once`, `allow_always`, `reject_once` or `reject_always`.
    public var kind: String
}

public enum PendingRequest: Decodable, Equatable, Sendable {
    case question(id: String, questions: [Question])
    case approval(id: String, tool: String, summary: String, options: [ApprovalOption])

    private enum CodingKeys: String, CodingKey { case kind, id, questions, tool, summary, options }

    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        let id = try values.decode(String.self, forKey: .id)
        switch try values.decode(String.self, forKey: .kind) {
        case "question":
            self = .question(id: id, questions: try values.decode([Question].self, forKey: .questions))
        case "approval":
            self = .approval(
                id: id, tool: try values.decode(String.self, forKey: .tool),
                summary: try values.decode(String.self, forKey: .summary),
                options: try values.decode([ApprovalOption].self, forKey: .options))
        case let other:
            throw DecodingError.dataCorruptedError(forKey: .kind, in: values, debugDescription: "unknown request \(other)")
        }
    }

    public var id: String {
        switch self {
        case .question(let id, _), .approval(let id, _, _, _): id
        }
    }

    public var oneLine: String {
        switch self {
        case .question(_, let questions): questions.first?.question ?? "A question"
        case .approval(_, let tool, let summary, _): "\(tool): \(summary)"
        }
    }
}

public struct DashboardSession: Decodable, Equatable, Sendable, Identifiable {
    public var name: String
    public var agent: String
    public var workspace: String
    public var title: String
    public var state: String
    public var createdAt: String
    public var updatedAt: String
    public var queued: Int?
    public var unreachable: Bool?
    public var cwd: String?
    public var model: String?
    public var live: Bool?
    public var stateSince: String?
    public var activity: [String]?
    public var pending: PendingRequest?

    public var id: String { name }
    /// The machine it runs on, `nil` for this one: agents elsewhere are called `machine/agent`.
    public var machine: String? {
        let parts = agent.split(separator: "/", maxSplits: 1)
        return parts.count == 2 ? String(parts[0]) : nil
    }
    public var shortAgent: String { agent.split(separator: "/", maxSplits: 1).last.map(String.init) ?? agent }
    public var since: Date? { Timestamp.parse(stateSince ?? updatedAt) }
    public var isBusy: Bool { state == "working" || state == "starting" }

    private enum CodingKeys: String, CodingKey {
        case name, agent, workspace, title, state, createdAt, updatedAt, queued, unreachable, cwd, model, live, stateSince, activity, pending
    }

    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        name = try values.decode(String.self, forKey: .name)
        agent = try values.decode(String.self, forKey: .agent)
        workspace = try values.decodeIfPresent(String.self, forKey: .workspace) ?? ""
        title = try values.decodeIfPresent(String.self, forKey: .title) ?? ""
        state = try values.decode(String.self, forKey: .state)
        createdAt = try values.decodeIfPresent(String.self, forKey: .createdAt) ?? ""
        updatedAt = try values.decodeIfPresent(String.self, forKey: .updatedAt) ?? ""
        queued = try values.decodeIfPresent(Int.self, forKey: .queued)
        unreachable = try values.decodeIfPresent(Bool.self, forKey: .unreachable)
        cwd = try values.decodeIfPresent(String.self, forKey: .cwd)
        model = try values.decodeIfPresent(String.self, forKey: .model)
        live = try values.decodeIfPresent(Bool.self, forKey: .live)
        stateSince = try values.decodeIfPresent(String.self, forKey: .stateSince)
        activity = try values.decodeIfPresent([String].self, forKey: .activity)
        // A kind of request this app does not know still leaves the session listed as waiting.
        pending = try? values.decodeIfPresent(PendingRequest.self, forKey: .pending)
    }
}

public struct ModelInfo: Decodable, Equatable, Sendable, Identifiable {
    public struct Ranks: Decodable, Equatable, Sendable {
        public var coding: Int?
        public var reasoning: Int?
        public var speed: Int?
        public var value: Int?
    }

    public var id: String
    public var label: String?
    public var description: String?
    public var inputPrice: Double?
    public var outputPrice: Double?
    public var notes: String?
    public var ranks: Ranks?
    public var `default`: Bool?
}

public struct DashboardAgent: Decodable, Equatable, Sendable, Identifiable {
    public var id: String
    public var driver: String
    public var model: String?
    public var description: String?
    public var host: String?
    public var unreachable: Bool?
    public var `default`: Bool?
    public var configDefault: String?
    public var live: Int?
}

public struct UsageTotals: Decodable, Equatable, Sendable {
    public var input: Int
    public var output: Int
    public var cacheRead: Int?
    public var cacheWrite: Int?
    public var costUsd: Double
    public var turns: Int
}

public struct Usage: Decodable, Equatable, Sendable {
    public struct Window: Decodable, Equatable, Sendable {
        public var window: String
        public var label: String
        /// 0 to 1.
        public var utilization: Double?
        public var resetsAt: String?
        public var status: String?
    }

    public struct Claude: Decodable, Equatable, Sendable {
        public var subscriptionType: String?
        public var windows: [Window]?
        public var unavailable: Bool?
    }

    public struct Day: Decodable, Equatable, Sendable {
        public var date: String
        public var requests: Int
    }

    public struct Ollama: Decodable, Equatable, Sendable {
        public var plan: String?
        public var days: [Day]?
        public var error: String?
    }

    public struct Agent: Decodable, Equatable, Sendable {
        public var agent: String
        public var today: UsageTotals
        public var week: UsageTotals
        public var total: UsageTotals
    }

    public struct Session: Decodable, Equatable, Sendable {
        public var name: String
        public var agent: String
        public var title: String
        public var week: UsageTotals
    }

    public var claude: Claude?
    public var ollama: Ollama?
    @Lossy public var agents: [Agent]
    @Lossy public var sessions: [Session]
}

public struct DashboardSnapshot: Decodable, Equatable, Sendable {
    @Lossy public var agents: [DashboardAgent]
    public var catalog: [String: [ModelInfo]]?
    public var usage: Usage?
    @Lossy public var sessions: [DashboardSession]
}

public struct SubagentInfo: Decodable, Equatable, Sendable, Identifiable {
    public var id: String
    public var description: String
    public var agentType: String?
    public var model: String?
    public var status: String
    public var startedAt: String
    public var endedAt: String?
}

public struct QueuedMessage: Decodable, Equatable, Sendable, Identifiable {
    public var id: Int
    public var at: String
    public var text: String
}

public struct PlanEntry: Decodable, Equatable, Sendable {
    public var content: String
    public var status: String
}

/// One stored event. The fields that are set depend on `type`.
public struct SessionEvent: Decodable, Equatable, Sendable {
    public struct Body: Decodable, Equatable, Sendable {
        public var type: String
        public var text: String?
        public var id: String?
        public var title: String?
        public var status: String?
        public var message: String?
        public var requestId: String?
        public var request: PendingRequest?
        public var entries: [PlanEntry]?
        public var stopReason: String?
        public var result: String?

        private enum CodingKeys: String, CodingKey {
            case type, text, id, title, status, message, requestId, request, entries, stopReason, result
        }

        public init(from decoder: Decoder) throws {
            let values = try decoder.container(keyedBy: CodingKeys.self)
            type = try values.decode(String.self, forKey: .type)
            func string(_ key: CodingKeys) -> String? { (try? values.decodeIfPresent(String.self, forKey: key)) ?? nil }
            (text, id, title, status) = (string(.text), string(.id), string(.title), string(.status))
            (message, requestId, stopReason, result) = (string(.message), string(.requestId), string(.stopReason), string(.result))
            request = try? values.decodeIfPresent(PendingRequest.self, forKey: .request)
            entries = try? values.decodeIfPresent([PlanEntry].self, forKey: .entries)
        }
    }

    public var seq: Int
    public var at: String
    public var event: Body
}

public struct SessionDetail: Decodable, Equatable, Sendable {
    public var session: DashboardSession
    @Lossy public var subagents: [SubagentInfo]
    @Lossy public var queue: [QueuedMessage]
    @Lossy public var events: [SessionEvent]
    public var lastSeq: Int
    public var hasMore: Bool?
    public var truncated: Bool?
}

public struct SessionChange: Decodable, Equatable, Sendable {
    public var name: String
    public var state: String
}

public struct SendResult: Decodable, Equatable, Sendable {
    public var delivery: String?
    public var position: Int?
}
