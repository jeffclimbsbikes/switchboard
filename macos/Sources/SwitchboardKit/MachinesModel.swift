import Foundation
import Observation

/// Who controls whom: the machines this Mac controls, and the switchboard that controls it.
@MainActor
@Observable
public final class MachinesModel {
    public enum Adding: Equatable, Sendable {
        case idle
        case connecting
        /// It is not known here by its key, so it has to show a code.
        case codeNeeded
        /// The code was right; someone has to allow it on that machine. `reason`: why that cannot be told at the moment.
        case waiting(String, reason: String? = nil)
        /// One of the same name is here and does not answer. Only `replace()` goes on.
        case nameTaken
        /// `known`: it was here already and only has a new address.
        case connected(Machine, known: Bool = false)
        case failed(String)
    }

    public private(set) var machines: [Machine] = []
    public private(set) var upstream = UpstreamState()
    public private(set) var adding: Adding = .idle
    public private(set) var problem: String?
    public private(set) var loaded = false
    public private(set) var busy = false
    /// This Mac stopped being controlled while the app ran.
    public private(set) var left = false

    @ObservationIgnored private let client: @MainActor () async -> ControlClient?
    @ObservationIgnored private let pause: Duration
    @ObservationIgnored private var attempt: Task<Void, Never>?
    @ObservationIgnored private var asked: (address: String, code: String)?

    public init(pause: Duration = .seconds(1), client: @escaping @MainActor () async -> ControlClient?) {
        (self.pause, self.client) = (pause, client)
    }

    public func apply(machines: [Machine], upstream: UpstreamState) {
        (self.machines, self.upstream, loaded) = (machines, upstream, true)
        if upstream.upstream != nil { left = false }
    }

    public func apply(adding: Adding) { self.adding = adding }

    public func load() async {
        guard let client = await client() else { return fail(ControlError.unreachable("")) }
        do {
            let (machines, upstream) = (try await client.machines(), try await client.upstream())
            apply(machines: machines, upstream: upstream)
            problem = nil
        } catch {
            fail(error)
        }
    }

    /// What does not work about the link itself, unless `problem` says it already.
    public var linkProblem: String? {
        upstream.problem.flatMap { problem?.contains($0) == true ? nil : "The link to other machines does not work: \($0)." }
    }

    /// A machine that is here already and has a new address needs no code.
    public func add(address: String, code: String = "") {
        let address = address.trimmingCharacters(in: .whitespacesAndNewlines)
        let code = code.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !address.isEmpty else { return }
        begin(address: address, code: code, replace: false)
    }

    /// The person said that it is the same machine, set up again.
    public func replace() {
        guard adding == .nameTaken, let asked else { return }
        begin(address: asked.address, code: asked.code, replace: true)
    }

    private func begin(address: String, code: String, replace: Bool) {
        asked = (address, code)
        attempt?.cancel()
        adding = .connecting
        attempt = Task {
            guard let client = await client() else {
                adding = .failed(ControlError.unreachable("").localizedDescription)
                return
            }
            do {
                var answer = try await client.addMachine(address: address, code: code.isEmpty ? nil : code, replace: replace)
                while !Task.isCancelled {
                    switch answer {
                    case .codeNeeded:
                        adding = .codeNeeded
                        return
                    case .connected(let machine, let known):
                        await load()
                        adding = .connected(machine, known: known)
                        return
                    case .refused(let reason):
                        adding = .failed(reason)
                        return
                    case .waitingForApproval(let id, let name, let reason):
                        adding = .waiting(name, reason: reason)
                        try await Task.sleep(for: pause)
                        answer = try await client.added(id)
                    }
                }
            } catch ControlError.refused(_, "name_taken", _) where !code.isEmpty && !replace {
                if !Task.isCancelled { adding = .nameTaken }
            } catch {
                if !Task.isCancelled { adding = .failed(error.localizedDescription) }
            }
        }
    }

    public func stopAdding() {
        attempt?.cancel()
        attempt = nil
        asked = nil
        adding = .idle
    }

    public func remove(_ name: String) async {
        await act { try await $0.removeMachine(name) }
    }

    public func invite() async {
        await act { _ = try await $0.invite() }
    }

    /// Closing the window ends the code, unless someone already used it and waits for an answer.
    public func withdraw() async {
        guard upstream.invitation != nil, upstream.request == nil else { return }
        await act { try await $0.uninvite() }
    }

    public func answer(allow: Bool) async {
        guard let request = upstream.request else { return }
        await act { _ = try await $0.answerControl(request.id, allow: allow) }
    }

    public func leave() async {
        await act {
            try await $0.leaveUpstream()
            self.left = true
        }
    }

    public func apply(left: Bool) { self.left = left }

    /// Shown with what leaving does not undo, when this Mac controls machines itself.
    public var keyWarning: String? { machines.isEmpty ? nil : keyStays }

    /// Follows what happens on the other side while a window shows it.
    public func watch() async {
        while !Task.isCancelled {
            await load()
            try? await Task.sleep(for: pause)
        }
    }

    private func act(_ work: (ControlClient) async throws -> Void) async {
        guard !busy, let client = await client() else { return }
        busy = true
        defer { busy = false }
        do {
            try await work(client)
            await load()
        } catch {
            await load()
            fail(error)
        }
    }

    private func fail(_ error: Error) { problem = error.localizedDescription }
}
