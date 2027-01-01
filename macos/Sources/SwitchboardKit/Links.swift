import Foundation

/// One switchboard controlling another, as `crates/engine/src/link/mod.rs` sends it.
public struct Machine: Decodable, Equatable, Sendable, Identifiable {
    public var name: String
    public var address: String
    public var reachable: Bool
    public var reason: String?
    public var version: String?
    public var agents: [String]?
    public var id: String { name }
}

public enum Added: Decodable, Equatable, Sendable {
    case waitingForApproval(id: String, name: String)
    case connected(Machine)
    case refused(reason: String)

    private enum CodingKeys: String, CodingKey { case state, id, name, machine, reason }

    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        switch try values.decode(String.self, forKey: .state) {
        case "waiting_for_approval":
            self = .waitingForApproval(id: try values.decode(String.self, forKey: .id), name: try values.decode(String.self, forKey: .name))
        case "connected":
            self = .connected(try values.decode(Machine.self, forKey: .machine))
        case "refused":
            self = .refused(reason: try values.decode(String.self, forKey: .reason))
        case let other:
            throw DecodingError.dataCorruptedError(forKey: .state, in: values, debugDescription: "unknown state \(other)")
        }
    }
}

public struct Invitation: Decodable, Equatable, Sendable {
    public var address: String
    public var code: String
    public var expiresAt: String
    public var expires: Date? { Timestamp.parse(expiresAt) }
}

public struct ControlRequest: Decodable, Equatable, Sendable, Identifiable {
    public var id: String
    public var name: String
    public var owner: String?
    public var account: String
    public var from: String
}

/// Another machine under the same main switchboard: its name and whether it is online are all that is known here.
public struct Sibling: Decodable, Equatable, Sendable, Identifiable {
    public var name: String
    public var online: Bool
    public var id: String { name }
    public init(name: String, online: Bool) { (self.name, self.online) = (name, online) }
}

public struct Upstream: Decodable, Equatable, Sendable {
    public var name: String
    public var owner: String?
    public var account: String
    public var since: String
    public var connected: Bool
    /// Absent while it is not known: the main switchboard is not connected or has not said.
    public var others: [Sibling]?
}

public struct UpstreamState: Decodable, Equatable, Sendable {
    public var upstream: Upstream?
    public var invitation: Invitation?
    public var request: ControlRequest?
    public init() {}
}
