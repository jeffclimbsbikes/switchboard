import Foundation

/// One switchboard controlling another, as `crates/engine/src/link/mod.rs` sends it.
public struct Machine: Decodable, Equatable, Sendable, Identifiable {
    /// As it is called here: a path such as `mini/studio` for one below `mini`.
    public var name: String
    /// Only of a machine controlled directly.
    public var address: String?
    public var reachable: Bool
    public var reason: String?
    public var version: String?
    /// Its own agents, not those of the machines below it.
    public var agents: [String]
    public var below: [Machine]
    public var id: String { name }

    private enum CodingKeys: String, CodingKey { case name, address, reachable, reason, version, agents, below }

    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        name = try values.decode(String.self, forKey: .name)
        address = try values.decodeIfPresent(String.self, forKey: .address)
        reachable = try values.decode(Bool.self, forKey: .reachable)
        reason = try values.decodeIfPresent(String.self, forKey: .reason)
        version = try values.decodeIfPresent(String.self, forKey: .version)
        agents = try values.decodeIfPresent([String].self, forKey: .agents) ?? []
        below = try values.decodeIfPresent([Machine].self, forKey: .below) ?? []
    }
}

/// A machine in the tree of those this Mac controls.
public struct MachineRow: Equatable, Sendable, Identifiable {
    public var machine: Machine
    public var depth: Int
    /// The machine that controls it; `nil` when this Mac does.
    public var controller: String?
    public var id: String { machine.name }
}

extension [Machine] {
    /// Every machine at any depth, each directly after the one that controls it.
    public var rows: [MachineRow] {
        func rows(_ machines: [Machine], _ depth: Int, _ controller: String?) -> [MachineRow] {
            machines.flatMap { [MachineRow(machine: $0, depth: depth, controller: controller)] + rows($0.below, depth + 1, $0.name) }
        }
        return rows(self, 0, nil)
    }
}

/// Names of machines and of what is on them are paths, such as `mini/studio/claude`.
public enum MachinePath {
    public static func last(_ path: String) -> String {
        path.lastIndex(of: "/").map { String(path[path.index(after: $0)...]) } ?? path
    }

    public static func parent(_ path: String) -> String? {
        path.lastIndex(of: "/").map { String(path[..<$0]) }
    }

    public static func contains(_ machine: String, _ path: String) -> Bool {
        path == machine || path.hasPrefix(machine + "/")
    }
}

/// A switchboard higher up than the one directly above.
public struct Above: Decodable, Equatable, Sendable {
    public var name: String
    public var owner: String?
    public var account: String
    public init(name: String, owner: String? = nil, account: String) {
        (self.name, self.owner, self.account) = (name, owner, account)
    }

    public var person: String { owner.map { "\(name) (\($0))" } ?? name }
}

/// One switchboard in the line from the top down to this Mac.
public struct ChainLink: Equatable, Sendable, Identifiable {
    public var depth: Int
    public var name: String
    public var owner: String?
    /// The one directly below it, which it controls; `nil` for this Mac.
    public var controls: String?
    public var id: Int { depth }
}

public enum Chain {
    public static let thisMac = "This Mac"

    /// From the top down, ending with this Mac. `above` is nearest first, as the engine sends it.
    public static func links(name: String, owner: String?, above: [Above]?) -> [ChainLink] {
        var line: [(String, String?)] = (above ?? []).reversed().map { ($0.name, $0.owner) }
        line += [(name, owner), (thisMac, nil)]
        return line.enumerated().map { index, link in
            let next = index + 1 < line.count ? line[index + 1].0 : nil
            return ChainLink(depth: index, name: link.0, owner: link.1, controls: next == thisMac ? "this Mac" : next)
        }
    }

    /// Says so when it is not known who is above `name`.
    public static func unknown(above name: String, _ above: [Above]?) -> String? {
        above == nil ? "Who controls \(name) is not known" : nil
    }
}

/// What leaving a main switchboard does not undo when this Mac controls machines itself, as the command line says it.
public let keyStays = "The machines this one controls know it by a key that could have been copied too. If you no longer trust the other switchboard, remove them all here and add them again: that makes a new key."

public enum Added: Decodable, Equatable, Sendable {
    /// Only when none was given: that machine has to show one first.
    case codeNeeded
    /// `reason`: why it cannot be told at the moment whether someone said yes.
    case waitingForApproval(id: String, name: String, reason: String?)
    /// `known`: it was here already and has this address from now on.
    case connected(Machine, known: Bool)
    case refused(reason: String)

    private enum CodingKeys: String, CodingKey { case state, id, name, machine, reason, known }

    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        switch try values.decode(String.self, forKey: .state) {
        case "code_needed":
            self = .codeNeeded
        case "waiting_for_approval":
            self = .waitingForApproval(id: try values.decode(String.self, forKey: .id), name: try values.decode(String.self, forKey: .name),
                                       reason: try values.decodeIfPresent(String.self, forKey: .reason))
        case "connected":
            self = .connected(try values.decode(Machine.self, forKey: .machine), known: try values.decodeIfPresent(Bool.self, forKey: .known) ?? false)
        case "refused":
            self = .refused(reason: try values.decode(String.self, forKey: .reason))
        case let other:
            throw DecodingError.dataCorruptedError(forKey: .state, in: values, debugDescription: "unknown state \(other)")
        }
    }
}

public struct Invitation: Decodable, Equatable, Sendable {
    public var address: String
    /// Other addresses that lead to this Mac.
    public var also: [String]?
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
    /// Who controls the one asking, nearest first.
    public var above: [Above]?
    /// A link up there is down, so there may be more.
    public var partial: Bool?

    /// Who a yes lets in, in the engine's words.
    public var consent: String {
        guard let above, !above.isEmpty else {
            return "\(name) will control this machine, and so can whoever controls \(name), now or later."
        }
        return "\(name) will control this machine, and so will whoever controls \(name): \(above.map(\.person).joined(separator: ", "))."
            + (partial == true ? " There may be others further up: a link there is down." : "")
    }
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
    /// Why nothing is passed on, when there is a loop.
    public var reason: String?
    /// Who is above it, nearest first; empty when nobody is, absent when not known.
    public var above: [Above]?
    /// Absent while it is not known: the main switchboard is not connected or has not said.
    public var others: [Sibling]?
}

public struct UpstreamState: Decodable, Equatable, Sendable {
    public var upstream: Upstream?
    public var invitation: Invitation?
    public var request: ControlRequest?
    /// Why no other switchboard can reach this Mac, and what to do about it.
    public var problem: String?
    public init() {}
}
