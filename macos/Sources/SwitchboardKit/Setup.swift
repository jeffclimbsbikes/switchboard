import Foundation

public struct SetupModel: Equatable, Sendable {
    public enum Mark: Equatable, Sendable { case done, current, pending, attention }

    public struct AgentLine: Equatable, Sendable, Identifiable {
        public var id: String
        public var name: String
        public var detail: String
        public var ok: Bool
        public var hint: String?
    }

    public struct Facts: Sendable {
        public var configExists: Bool
        public var registration: Registration
        public var phase: EnginePhase
        public var checks: EngineChecks?
        public var found: InitResult?
        public init(configExists: Bool, registration: Registration, phase: EnginePhase, checks: EngineChecks? = nil, found: InitResult? = nil) {
            (self.configExists, self.registration, self.phase, self.checks, self.found) = (configExists, registration, phase, checks, found)
        }
    }

    public var folders: Mark
    public var agents: Mark
    public var background: Mark
    public var diskAccess: Mark
    public var agentLines: [AgentLine]
    public var workspaces: [EngineChecks.Workspace]
    public var signInUnchecked: Bool
    public var warnings: [String]
    public var backgroundNote: String?
    public private(set) var canTryAgain = false
    public private(set) var canOpenConfig = false
    public var startProblem: String? { canTryAgain || canOpenConfig ? backgroundNote : nil }
    public var access: DiskAccess
    public var complete: Bool

    public init(_ facts: Facts) {
        let running = if case .running = facts.phase { true } else { false }
        let exists = facts.configExists || running
        let checks = running ? facts.checks : nil

        folders = exists ? .done : .current
        let agentsFound = facts.found?.agents.map {
            EngineChecks.Agent(id: $0.id, driver: $0.driver, executable: $0.executable, signedIn: nil)
        }
        agentLines = (checks?.agents ?? agentsFound ?? []).map(Self.line)
        workspaces = checks?.workspaces ?? facts.found?.workspaces ?? []
        signInUnchecked = checks == nil && agentsFound != nil
        warnings = checks?.config.warnings ?? []
        access = checks?.diskAccess ?? .unknown

        let noAgent = checks.map { $0.agents.allSatisfy { $0.executable == nil } } ?? false
        let signedOut = checks?.agents.contains { $0.signedIn == false } ?? false
        agents = !exists ? .pending : noAgent || signedOut ? .attention : .done

        if !exists {
            background = .pending
        } else if facts.phase.isAnotherEngine && facts.registration != .off {
            background = .attention
            backgroundNote = MenuModel.conflictNotice
        } else if case .refused(let refusal) = facts.phase {
            background = .attention
            backgroundNote = refusal.text
            canTryAgain = true
        } else if case .badConfig(let problem) = facts.phase {
            background = .attention
            backgroundNote = MenuModel.configText(problem)
            canOpenConfig = true
        } else if facts.phase == .starting {
            background = .current
            backgroundNote = "Starting…"
        } else {
            switch facts.registration {
            case .needsApproval:
                background = .attention
                backgroundNote = "Turn on Switchboard under Login Items, in “Allow in the Background”."
            case .off:
                background = running ? .attention : .current
                backgroundNote = running
                    ? "A Switchboard engine that this app didn’t start is already running. Stop it before turning this on."
                    : nil
            case .on:
                background = running ? .done : .current
                backgroundNote = switch facts.phase {
                case .notResponding: "The engine has not come up. The log may say why."
                case .unavailable(let reason): reason
                default: nil
                }
            }
        }

        complete = exists && background == .done
        diskAccess = access == .granted ? .done : complete ? .current : .pending
    }

    public static func agentName(id: String, driver: String) -> String {
        if driver == "claude" { return id == "claude" ? "Claude Code" : "Claude Code (\(id))" }
        return id.lowercased() == "opencode" ? "OpenCode" : id
    }

    static func line(_ agent: EngineChecks.Agent) -> AgentLine {
        let name = agentName(id: agent.id, driver: agent.driver)
        guard agent.executable != nil else {
            return AgentLine(id: agent.id, name: name, detail: "not found", ok: false, hint: nil)
        }
        if agent.signedIn == false {
            let hint = agent.driver == "claude"
                ? "Run claude in Terminal and type /login."
                : "Sign in from within \(name), then check again."
            return AgentLine(id: agent.id, name: name, detail: "not signed in", ok: false, hint: hint)
        }
        return AgentLine(id: agent.id, name: name, detail: agent.signedIn == true ? "signed in" : "found", ok: true, hint: nil)
    }
}
