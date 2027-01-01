import Foundation

public struct Backoff: Sendable {
    public var first: Duration
    public var longest: Duration
    private var next: Duration?

    public init(first: Duration = .milliseconds(250), longest: Duration = .seconds(15)) {
        (self.first, self.longest) = (first, longest)
    }

    public mutating func take() -> Duration {
        let delay = next ?? first
        next = min(delay * 2, longest)
        return delay
    }

    public mutating func reset() { next = nil }
}

@MainActor
public final class EventMonitor {
    public enum Update: Sendable { case status(EngineStatus), session(SessionChange), down }

    private let client: @MainActor () async -> ControlClient?
    private let onUpdate: @MainActor (Update) async -> Void
    private var backoff: Backoff
    private var loop: Task<Void, Never>?
    private var pause: Task<Void, Never>?
    private var nudged = false

    public init(
        backoff: Backoff = Backoff(),
        client: @escaping @MainActor () async -> ControlClient?,
        onUpdate: @escaping @MainActor (Update) async -> Void
    ) {
        (self.backoff, self.client, self.onUpdate) = (backoff, client, onUpdate)
    }

    public func start() {
        guard loop == nil else { return }
        loop = Task { [weak self] in
            while !Task.isCancelled {
                guard let self else { return }
                await self.follow()
                await self.wait()
            }
        }
    }

    public func stop() {
        loop?.cancel()
        pause?.cancel()
        loop = nil
    }

    public func nudge() {
        nudged = true
        backoff.reset()
        pause?.cancel()
    }

    private func follow() async {
        if let client = await client() {
            do {
                for try await event in client.events() {
                    backoff.reset()
                    switch event {
                    case .status(let status): await onUpdate(.status(status))
                    case .session(let change): await onUpdate(.session(change))
                    }
                }
            } catch {}
        }
        if !Task.isCancelled { await onUpdate(.down) }
    }

    private func wait() async {
        if nudged {
            nudged = false
            return
        }
        let delay = backoff.take()
        let pause = Task { _ = try? await Task.sleep(for: delay) }
        self.pause = pause
        await pause.value
        nudged = false
    }
}
