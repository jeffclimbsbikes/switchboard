import Foundation
import Observation

/// Who controls whom: the machines this Mac controls, and the switchboard that controls it.
@MainActor
@Observable
public final class MachinesModel {
    public enum Adding: Equatable, Sendable {
        case idle
        case connecting
        /// The code was right; someone has to allow it on that machine.
        case waiting(String)
        case connected(Machine)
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

    public func add(address: String, code: String) {
        let address = address.trimmingCharacters(in: .whitespacesAndNewlines)
        let code = code.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !address.isEmpty, !code.isEmpty else { return }
        attempt?.cancel()
        adding = .connecting
        attempt = Task {
            guard let client = await client() else {
                adding = .failed(ControlError.unreachable("").localizedDescription)
                return
            }
            do {
                var answer = try await client.addMachine(address: address, code: code)
                while !Task.isCancelled {
                    switch answer {
                    case .connected(let machine):
                        await load()
                        adding = .connected(machine)
                        return
                    case .refused(let reason):
                        adding = .failed(reason)
                        return
                    case .waitingForApproval(let id, let name):
                        adding = .waiting(name)
                        try await Task.sleep(for: pause)
                        answer = try await client.added(id)
                    }
                }
            } catch {
                if !Task.isCancelled { adding = .failed(error.localizedDescription) }
            }
        }
    }

    public func stopAdding() {
        attempt?.cancel()
        attempt = nil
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
