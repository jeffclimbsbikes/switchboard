import Foundation

/// launchd does not have the engine, though the person wants it on.
public struct StartRefusal: Equatable, Sendable {
    /// What macOS said, if it said anything.
    public var reason: String?
    public init(reason: String? = nil) { self.reason = reason }

    public var text: String {
        "macOS has not started the engine. Switchboard keeps trying." + (reason.map { "\nmacOS says: \($0)" } ?? "")
    }
}

public enum EnginePhase: Equatable, Sendable {
    case notSetUp
    case needsApproval
    case off
    case starting
    case notResponding
    case refused(StartRefusal)
    /// The engine does not take its config file, and says why.
    case badConfig(String)
    case unavailable(String)
    case running(EngineStatus)

    public struct Facts: Sendable {
        public var configExists: Bool
        public var registration: Registration
        public var status: EngineStatus?
        public var overdue: Bool
        public var refusal: StartRefusal?
        public var configProblem: String?
        public var failure: String?
        public init(configExists: Bool, registration: Registration, status: EngineStatus? = nil, overdue: Bool = false, refusal: StartRefusal? = nil, configProblem: String? = nil, failure: String? = nil) {
            (self.configExists, self.registration, self.status, self.overdue, self.refusal, self.configProblem, self.failure) = (configExists, registration, status, overdue, refusal, configProblem, failure)
        }
    }

    public var isRunning: Bool {
        if case .running = self { true } else { false }
    }

    /// An engine nobody's service manager started is holding the data this app's engine wants.
    public var isAnotherEngine: Bool {
        if case .running(let status) = self { !status.service } else { false }
    }

    public static func resolve(_ facts: Facts) -> EnginePhase {
        if let status = facts.status {
            return status.api == 1 ? .running(status) : .unavailable("The engine is newer or older than this app. Update Switchboard.")
        }
        if let failure = facts.failure { return .unavailable(failure) }
        if !facts.configExists { return .notSetUp }
        if let refusal = facts.refusal { return facts.overdue ? .refused(refusal) : .starting }
        switch facts.registration {
        case .needsApproval: return .needsApproval
        case .off: return .off
        case .on:
            if !facts.overdue { return .starting }
            return facts.configProblem.map(EnginePhase.badConfig) ?? .notResponding
        }
    }
}

public struct MenuModel: Equatable, Sendable {
    public enum Tone: Equatable, Sendable { case good, busy, attention, off }
    public enum Primary: Equatable, Sendable { case setUp, turnOn, loginItems, tryAgain, openConfig, showLogs }

    public struct Row: Equatable, Identifiable, Sendable {
        public var id: String
        public var name: String
        public var title: String
        public var host: String?
        public var needsYou: Bool
        public var stateText: String
        public var question: String?
        public var spoken: String
    }

    public var headline: String
    public var tone: Tone
    public var summary: String?
    public var notice: String?
    public var rows: [Row] = []
    public var machines: [String] = []
    /// What does not work although the engine runs.
    public var problems: [String] = []
    /// Who controls this Mac, when another switchboard does.
    public var controlledBy: String?
    /// Who is above that one, nearest first, and why nothing is passed on when there is a loop.
    public var higher: [String] = []
    public var loop: String?
    /// Who asks to control it and waits for an answer.
    public var request: ControlRequest?
    public var primary: Primary?
    public var canRestart = false

    public static let conflictNotice =
        "Another Switchboard engine, not started by this app, is already using your data. Stop it, and this one takes over."

    public static let updatingNotice = "Updating, turns in progress finish first."

    public init(phase: EnginePhase, registration: Registration, updating: Bool = false, now: Date = Date()) {
        var conflict = false
        switch phase {
        case .notSetUp:
            (headline, tone, summary, primary) = ("not set up", .off, "Choose your folders to get started.", .setUp)
        case .needsApproval:
            (headline, tone, summary, primary) = ("needs approval", .attention, "Allow Switchboard in Login Items.", .loginItems)
        case .off:
            (headline, tone, summary, primary) = ("off", .off, "No sessions can start while it is off.", .turnOn)
        case .starting:
            (headline, tone) = ("starting", .busy)
        case .notResponding:
            (headline, tone, summary, primary) = ("not responding", .attention, "The engine has not come up. The log may say why.", .showLogs)
        case .refused(let refusal):
            (headline, tone, summary, primary) = ("not started", .attention, refusal.text, .tryAgain)
        case .badConfig(let problem):
            (headline, tone, summary, primary) = ("can’t start", .attention, Self.configText(problem), .openConfig)
        case .unavailable(let reason):
            (headline, tone, summary, primary) = ("can’t connect", .attention, reason, .showLogs)
        case .running(let status):
            conflict = !status.service
            let finishing = status.state == .finishing
            headline = finishing ? "finishing up" : "running"
            tone = finishing ? .busy : status.problems.isEmpty ? .good : .attention
            problems = status.problems
            summary = Self.summary(status.counts)
            if finishing { notice = "Turns in progress finish first. New messages wait." }
            rows = (status.sessions.filter(\.needsYou) + status.sessions.filter { !$0.needsYou }).map { Self.row($0, now: now) }
            // What is beyond one that is away is away too, which needs no line of its own.
            let away = status.machines.filter { !$0.reachable }
            machines = away.filter { machine in !away.contains { $0.name != machine.name && MachinePath.contains($0.name, machine.name) } }.map { machine in
                "\(machine.name) is unreachable" + (machine.reason.map { ": \($0)" } ?? "")
            }
            controlledBy = status.upstream.map { "\($0.name) controls this Mac" + ($0.connected ? "" : " · not connected") }
            if let upstream = status.upstream {
                let links = Chain.links(name: upstream.name, owner: upstream.owner, above: upstream.above)
                higher = links.dropLast(2).reversed().map { link in
                    "\(link.name)\(link.owner.map { " (\($0))" } ?? "") controls \(link.controls ?? "")"
                }
                if let unknown = Chain.unknown(above: upstream.name, upstream.above) { higher = [unknown] }
                loop = upstream.reason
            }
            request = status.request
            canRestart = registration == .on && !finishing && !conflict
        }
        if conflict {
            notice = Self.conflictNotice
            tone = .attention
        }
        if updating, phase == .starting || phase.isRunning {
            (headline, tone, notice, canRestart) = ("updating", .busy, Self.updatingNotice, false)
        }
    }

    static func configText(_ problem: String) -> String {
        "The engine can’t read its config file. Once you correct it, the engine starts by itself.\n\(problem)"
    }

    static func summary(_ counts: EngineStatus.Counts) -> String {
        var parts: [String] = []
        if counts.working > 0 { parts.append("\(counts.working) working") }
        if counts.needsYou > 0 { parts.append(Format.needsYou(counts.needsYou)) }
        if counts.idle > 0 { parts.append("\(counts.idle) idle") }
        return parts.isEmpty ? "No sessions right now" : parts.joined(separator: " · ")
    }

    static func row(_ session: EngineStatus.Session, now: Date) -> Row {
        let word = session.needsYou ? "needs you" : session.state == "starting" ? "starting" : "working"
        let age = session.startedAt.map { now.timeIntervalSince($0) }
        let title = session.title.isEmpty ? "Untitled" : session.title
        var spoken = "\(session.name), \(title), \(word)"
        if let age { spoken += " for \(Format.spokenElapsed(age))" }
        if let host = session.host { spoken += ", on \(host)" }
        if let question = session.question { spoken += ". It asks: \(question)" }
        return Row(
            id: "\(session.host ?? "")/\(session.name)",
            name: session.name,
            title: title,
            host: session.host,
            needsYou: session.needsYou,
            stateText: age.map { "\(word) \(Format.elapsed($0))" } ?? word,
            question: session.needsYou ? session.question : nil,
            spoken: spoken
        )
    }
}
