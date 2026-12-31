import Foundation

public struct EngineStatus: Decodable, Equatable, Sendable {
    public enum State: String, Sendable { case running, finishing }

    public struct Counts: Decodable, Equatable, Sendable {
        public var working: Int
        public var needsYou: Int
        public var idle: Int
        public init(working: Int = 0, needsYou: Int = 0, idle: Int = 0) {
            (self.working, self.needsYou, self.idle) = (working, needsYou, idle)
        }
    }

    public struct Session: Decodable, Equatable, Sendable {
        public var name: String
        public var title: String
        public var agent: String
        public var state: String
        public var since: String
        public var host: String?
        public var question: String?
        public var needsYou: Bool { state == "waiting" }
        public var startedAt: Date? { Timestamp.parse(since) }
        public init(name: String, title: String, agent: String, state: String, since: String, host: String? = nil, question: String? = nil) {
            (self.name, self.title, self.agent, self.state, self.since, self.host, self.question) = (name, title, agent, state, since, host, question)
        }
    }

    public struct Peer: Decodable, Equatable, Sendable {
        public var id: String
        public var reachable: Bool
        public var reason: String?
        public init(id: String, reachable: Bool, reason: String? = nil) {
            (self.id, self.reachable, self.reason) = (id, reachable, reason)
        }
    }

    public var api: Int
    public var version: String
    public var pid: Int
    public var startedAt: String
    private var rawState: String
    public var dashboardUrl: String?
    public var counts: Counts
    public var sessions: [Session]
    public var peers: [Peer]
    private var managed: Bool?

    /// Whether launchd or systemd started the engine. One that nobody manages is not this app's.
    public var service: Bool { managed ?? false }
    public var state: State { State(rawValue: rawState) ?? .running }

    enum CodingKeys: String, CodingKey {
        case api, version, pid, startedAt, rawState = "state", dashboardUrl, counts, sessions, peers, managed = "service"
    }

    public init(version: String = "1.0.0", state: State = .running, dashboardUrl: String? = nil, counts: Counts = Counts(), sessions: [Session] = [], peers: [Peer] = [], service: Bool = true) {
        managed = service
        (api, self.version, pid, startedAt, rawState) = (1, version, 0, "", state.rawValue)
        (self.dashboardUrl, self.counts, self.sessions, self.peers) = (dashboardUrl, counts, sessions, peers)
    }

    public var dashboard: URL? {
        guard let text = dashboardUrl, let url = URL(string: text), ["http", "https"].contains(url.scheme?.lowercased()) else { return nil }
        return url
    }
}

public struct EngineChecks: Decodable, Equatable, Sendable {
    public struct Config: Decodable, Equatable, Sendable {
        public var path: String
        public var warnings: [String]
        public init(path: String, warnings: [String] = []) { (self.path, self.warnings) = (path, warnings) }
    }

    public struct Agent: Decodable, Equatable, Sendable {
        public var id: String
        public var driver: String
        public var executable: String?
        public var signedIn: Bool?
        public init(id: String, driver: String, executable: String?, signedIn: Bool?) {
            (self.id, self.driver, self.executable, self.signedIn) = (id, driver, executable, signedIn)
        }
    }

    public struct Workspace: Decodable, Equatable, Sendable {
        public var id: String
        public var path: String
        public var state: String?
        public init(id: String, path: String, state: String? = "ok") { (self.id, self.path, self.state) = (id, path, state) }
    }

    public var config: Config
    public var agents: [Agent]
    public var workspaces: [Workspace]
    public var fullDiskAccess: String?

    public init(config: Config, agents: [Agent], workspaces: [Workspace], fullDiskAccess: String?) {
        (self.config, self.agents, self.workspaces, self.fullDiskAccess) = (config, agents, workspaces, fullDiskAccess)
    }

    public var diskAccess: DiskAccess {
        switch fullDiskAccess {
        case "granted": .granted
        case "missing": .missing
        default: .unknown
        }
    }
}

public enum DiskAccess: Equatable, Sendable { case granted, missing, unknown }

public struct InitResult: Decodable, Equatable, Sendable {
    public struct Agent: Decodable, Equatable, Sendable {
        public var id: String
        public var driver: String
        public var executable: String?
        public init(id: String, driver: String, executable: String?) {
            (self.id, self.driver, self.executable) = (id, driver, executable)
        }
    }

    public var config: String
    public var agents: [Agent]
    public var workspaces: [EngineChecks.Workspace]
    public init(config: String, agents: [Agent], workspaces: [EngineChecks.Workspace]) {
        (self.config, self.agents, self.workspaces) = (config, agents, workspaces)
    }
}

public struct EnginePaths: Decodable, Equatable, Sendable {
    public var config: String
    public var configExists: Bool
    public var stateDir: String
    public var socket: String
    public init(config: String, configExists: Bool, stateDir: String, socket: String) {
        (self.config, self.configExists, self.stateDir, self.socket) = (config, configExists, stateDir, socket)
    }
}

public enum Timestamp {
    public static func parse(_ text: String) -> Date? {
        (try? Date(text, strategy: Date.ISO8601FormatStyle(includingFractionalSeconds: true)))
            ?? (try? Date(text, strategy: Date.ISO8601FormatStyle()))
    }
}
