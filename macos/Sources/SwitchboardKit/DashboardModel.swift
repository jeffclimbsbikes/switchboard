import Foundation
import Observation

/// Runs one job at a time and once more when asked again meanwhile.
@MainActor
final class Coalescer {
    private var running: Task<Void, Never>?
    private var again = false

    func request(_ job: @escaping @MainActor () async -> Void) {
        again = true
        guard running == nil else { return }
        running = Task {
            while again, !Task.isCancelled {
                again = false
                await job()
                try? await Task.sleep(for: .milliseconds(150))
            }
            running = nil
        }
    }

    func cancel() {
        running?.cancel()
        running = nil
        again = false
    }
}

/// What the dashboard window shows and does.
@MainActor
@Observable
public final class DashboardModel {
    public enum Link: Equatable, Sendable { case connecting, up, down }

    public enum Place: Hashable, Sendable {
        case all
        /// One machine's sessions; `nil` is this Mac.
        case machine(String?)
        case agents
        case usage
    }

    public enum Group: String, CaseIterable, Sendable {
        case needsYou = "Needs you"
        case working = "Working"
        case idle = "Idle"
        case earlier = "Earlier"

        static func of(_ state: String) -> Group {
            switch state {
            case "waiting": .needsYou
            case "working", "starting": .working
            case "idle", "parked": .idle
            default: .earlier
            }
        }
    }

    public struct Section: Equatable, Identifiable, Sendable {
        public var group: Group
        public var sessions: [DashboardSession]
        public var id: Group { group }
    }

    public struct Node: Equatable, Identifiable, Sendable {
        public var place: Place
        public var name: String
        public var caption: String
        public var depth: Int
        public var online: Bool
        /// Higher up than this Mac: its sessions are only visible there.
        public var above = false
        /// Another machine under it, of which this Mac only knows the name.
        public var beside = false
        public var shortName: String { MachinePath.last(name) }
        public var id: String { "\(depth) \(beside) \(name)" }
    }

    public private(set) var link: Link = .connecting
    public private(set) var status: EngineStatus?
    public private(set) var snapshot: DashboardSnapshot?
    public private(set) var detail: SessionDetail?
    public private(set) var transcript = Transcript([])
    public private(set) var missing: String?
    public private(set) var problem: String?
    public private(set) var sending = false
    public private(set) var answering = false
    public private(set) var selected: String?
    public var place: Place = .all
    public var search = ""
    public private(set) var drafts: [String: String] = [:]

    @ObservationIgnored private let client: @MainActor () async -> ControlClient?
    @ObservationIgnored private let backoff: Backoff
    @ObservationIgnored private let poll: Duration
    @ObservationIgnored private var monitor: EventMonitor?
    @ObservationIgnored private var ticker: Task<Void, Never>?
    @ObservationIgnored private let snapshots = Coalescer()
    @ObservationIgnored private let details = Coalescer()
    @ObservationIgnored private var events: [SessionEvent] = []
    @ObservationIgnored private var lastSeq = 0

    private static let kept = 1500

    public init(backoff: Backoff = Backoff(), poll: Duration = .seconds(3), client: @escaping @MainActor () async -> ControlClient?) {
        (self.backoff, self.poll, self.client) = (backoff, poll, client)
    }

    public func start() {
        guard monitor == nil else { return }
        let monitor = EventMonitor(backoff: backoff, client: client, onUpdate: { [weak self] update in
            guard let self else { return }
            switch update {
            case .status(let status):
                let was = self.link
                self.apply(status: status)
                self.readSnapshot()
                if was != .up { self.readDetail() }
            case .session(let change):
                self.readSnapshot()
                if change.name == self.selected { self.readDetail() }
            case .down:
                self.wentDown()
            }
        })
        self.monitor = monitor
        monitor.start()
        // Not every change of a running turn is announced.
        ticker = Task { [weak self, poll] in
            while !Task.isCancelled {
                try? await Task.sleep(for: poll)
                guard let self, self.link == .up, let session = self.selectedSession, session.isBusy else { continue }
                self.readDetail()
            }
        }
    }

    public func stop() {
        monitor?.stop()
        monitor = nil
        ticker?.cancel()
        snapshots.cancel()
        details.cancel()
    }

    public func retry() { monitor?.nudge() }

    public func apply(status fresh: EngineStatus) {
        status = fresh
        link = .up
    }

    public func wentDown() {
        link = .down
        status = nil
    }

    public func apply(snapshot fresh: DashboardSnapshot) {
        if fresh != snapshot { snapshot = fresh }
        if let selected, !fresh.sessions.contains(where: { $0.name == selected }) { select(nil) }
    }

    public func apply(detail fresh: SessionDetail) {
        guard fresh.session.name == selected else { return }
        let new = fresh.events.filter { $0.seq > lastSeq }
        if detail == nil || !new.isEmpty {
            events.append(contentsOf: new)
            if events.count > Self.kept { events.removeFirst(events.count - Self.kept) }
            lastSeq = events.last?.seq ?? 0
            transcript = Transcript(events)
        }
        if fresh.truncated == true { earlierNotShown = true }
        missing = nil
        detail = fresh
    }

    /// Whether the conversation starts somewhere in the middle.
    public private(set) var earlierNotShown = false

    public func select(_ name: String?) {
        guard name != selected else { return }
        selected = name
        detail = nil
        events = []
        lastSeq = 0
        transcript = Transcript([])
        missing = nil
        problem = nil
        earlierNotShown = false
        if name != nil { readDetail() }
    }

    public var selectedSession: DashboardSession? {
        guard let selected else { return nil }
        if let detail, detail.session.name == selected { return detail.session }
        return snapshot?.sessions.first { $0.name == selected }
    }

    public func draft(for session: String) -> String { drafts[session] ?? "" }

    public func setDraft(_ text: String, for session: String) { drafts[session] = text }

    public var sections: [Section] {
        let words = search.lowercased().split(separator: " ")
        let sessions = (snapshot?.sessions ?? []).filter { session in
            if case .machine(let machine) = place, session.machine != machine { return false }
            if words.isEmpty { return true }
            let text = "\(session.name) \(session.title) \(session.agent) \(session.workspace)".lowercased()
            return words.allSatisfy { text.contains($0) }
        }
        let grouped = Dictionary(grouping: sessions) { Group.of($0.state) }
        return Group.allCases.compactMap { group in
            grouped[group].map { Section(group: group, sessions: $0.sorted { ($0.updatedAt, $0.name) > ($1.updatedAt, $1.name) }) }
        }
    }

    public var needsYouCount: Int {
        snapshot?.sessions.filter { $0.state == "waiting" }.count ?? 0
    }

    public func reachable(_ machine: String?) -> Bool {
        guard let machine else { return true }
        let direct = status?.machines.first { MachinePath.contains($0.name, machine) }
        if direct?.reachable == false { return false }
        return !(snapshot?.agents.contains { $0.host == machine && $0.unreachable == true } ?? false)
    }

    /// Everyone above, this Mac, the machines below it at any depth, and the others the one above controls.
    public var tree: [Node] {
        var nodes: [Node] = []
        var depth = 0
        if let upstream = status?.upstream {
            let links = Chain.links(name: upstream.name, owner: upstream.owner, above: upstream.above).dropLast()
            depth = links.count
            for link in links {
                var caption = "controls \(link.controls ?? "")"
                if link.depth == links.count - 1 {
                    if !upstream.connected { caption += " · not connected" }
                    if let reason = upstream.reason { caption += " · \(reason)" }
                    if let unknown = Chain.unknown(above: upstream.name, upstream.above) { caption += " · \(unknown.lowercased(with: nil))" }
                }
                nodes.append(Node(place: .all, name: link.name, caption: caption, depth: link.depth,
                                  online: upstream.connected, above: true))
            }
        }
        let here = switch link {
        case .up: caption(nil)
        case .connecting: "looking…"
        case .down: "engine not running"
        }
        nodes.append(Node(place: .machine(nil), name: "This Mac", caption: here, depth: depth, online: link == .up))
        let deeper = deeperMachines
        for machine in status?.machines ?? [] {
            nodes.append(Node(place: .machine(machine.name), name: machine.name,
                              caption: machine.reachable ? caption(machine.name) : machine.reason ?? "not reachable",
                              depth: depth + 1, online: machine.reachable))
            for path in deeper where MachinePath.contains(machine.name, path) {
                let online = reachable(path)
                nodes.append(Node(place: .machine(path), name: path, caption: online ? caption(path) : "not reachable",
                                  depth: depth + path.split(separator: "/").count, online: online))
            }
        }
        if let upstream = status?.upstream {
            for other in upstream.others ?? [] {
                nodes.append(Node(place: .all, name: other.name, caption: "also under \(upstream.name)", depth: depth, online: other.online, beside: true))
            }
        }
        return nodes
    }

    /// Machines below the direct ones, as the names of agents and sessions tell of them, each after its controller.
    private var deeperMachines: [String] {
        var paths: Set<String> = []
        for host in (snapshot?.agents.compactMap(\.host) ?? []) + (snapshot?.sessions.compactMap(\.machine) ?? []) {
            var path = host
            while let parent = MachinePath.parent(path) {
                paths.insert(path)
                path = parent
            }
        }
        return paths.sorted { $0.split(separator: "/").lexicographicallyPrecedes($1.split(separator: "/")) }
    }

    /// Why no other machine of the main switchboard is listed, when that is not because there is none.
    public var othersUnknown: String? {
        guard let upstream = status?.upstream, upstream.others == nil else { return nil }
        return "Other machines of \(upstream.name): not known"
    }

    private func caption(_ machine: String?) -> String {
        let sessions = (snapshot?.sessions ?? []).filter { $0.machine == machine }
        let working = sessions.filter(\.isBusy).count
        let waiting = sessions.filter { $0.state == "waiting" }.count
        var parts: [String] = []
        if working > 0 { parts.append("\(working) working") }
        if waiting > 0 { parts.append(Format.needsYou(waiting)) }
        return parts.isEmpty ? "online" : parts.joined(separator: " · ")
    }

    /// Queues the draft for the next turn, or with `now` interrupts the turn to deliver it.
    public func send(now: Bool = false) async {
        guard let session = selected else { return }
        let message = draft(for: session).trimmingCharacters(in: .whitespacesAndNewlines)
        guard !message.isEmpty, !sending else { return }
        sending = true
        defer { sending = false }
        let written = draft(for: session)
        if await act({ _ = try await $0.send(session, message: message, now: now) }), draft(for: session) == written {
            drafts[session] = nil
        }
    }

    @discardableResult
    public func respond(_ answer: String) async -> Bool {
        guard let session = selectedSession, let request = session.pending, !answering else { return false }
        answering = true
        defer { answering = false }
        return await act { try await $0.respond(session.name, requestId: request.id, answer: answer) }
    }

    public func stopSession(_ mode: StopMode) async {
        guard let session = selected else { return }
        await act { try await $0.stop(session, mode: mode) }
    }

    @discardableResult
    private func act(_ work: (ControlClient) async throws -> Void) async -> Bool {
        problem = nil
        guard let client = await client() else {
            problem = ControlError.unreachable("").localizedDescription
            return false
        }
        defer {
            readSnapshot()
            readDetail()
        }
        do {
            try await work(client)
            return true
        } catch {
            problem = error.localizedDescription
            return false
        }
    }

    private func readSnapshot() {
        snapshots.request { [weak self] in
            guard let self, let client = await self.client() else { return }
            if let fresh = try? await client.dashboard() { self.apply(snapshot: fresh) }
        }
    }

    private func readDetail() {
        details.request { [weak self] in
            while let self, let name = self.selected, let client = await self.client() {
                do {
                    let fresh = try await client.detail(name, since: self.lastSeq > 0 ? self.lastSeq : nil)
                    guard name == self.selected else { continue }
                    let before = self.lastSeq
                    self.apply(detail: fresh)
                    if fresh.hasMore != true || self.lastSeq == before { return }
                } catch {
                    if name != self.selected { continue }
                    if self.detail == nil { self.missing = error.localizedDescription }
                    return
                }
            }
        }
    }
}
