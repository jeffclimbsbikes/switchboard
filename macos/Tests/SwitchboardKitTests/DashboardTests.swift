import Foundation
import Testing
@testable import SwitchboardKit

private func json(_ object: Any) -> Data { try! JSONSerialization.data(withJSONObject: object) }

private func session(_ name: String, _ state: String, agent: String = "claude", pending: [String: Any]? = nil) -> [String: Any] {
    var object: [String: Any] = [
        "name": name, "agent": agent, "workspace": "code", "title": "Task \(name)", "state": state,
        "createdAt": "2026-01-05T09:00:00.000Z", "updatedAt": "2026-01-05T09:00:00.000Z", "addedLater": true,
    ]
    if let pending { object["pending"] = pending }
    return object
}

private var asking: [String: Any] { [
    "kind": "question", "id": "q1", "questions": [["question": "Which?", "options": [["label": "A"]], "multiSelect": false]],
] }

/// The dashboard's and the machines' routes, as `docs/control-socket.md` lists them.
private final class FakeEngine: @unchecked Sendable {
    private let lock = NSLock()
    private var more = false
    private var allowed = false

    /// From now on a detail read finds one more event.
    func say() { lock.withLock { more = true } }
    func allow() { lock.withLock { allowed = true } }

    private func event(_ seq: Int, _ text: String) -> [String: Any] {
        ["seq": seq, "at": "2026-01-05T09:00:00.000Z", "event": ["type": "text", "text": text]]
    }

    func handle(_ request: String, _ connection: TestServer.Connection) {
        let parts = request.split(separator: " ")
        let (method, path) = (String(parts[0]), String(parts[1]))
        let (more, allowed) = lock.withLock { (self.more, self.allowed) }
        func reply(_ object: Any, _ status: String = "200 OK") { connection.write(Fixture.response(json(object), status: status)) }
        let machine: [String: Any] = ["name": "mini", "address": "mini.local", "reachable": true, "agents": ["mini/claude"]]

        switch (method, path) {
        case ("GET", "/v1/events"):
            let status = Fixture.event(Fixture.line("status"))
            connection.write(Fixture.streamHead + Fixture.chunk(status))
            while !lock.withLock({ self.more }) { usleep(5_000) }
            connection.write(Fixture.chunk("event: session\ndata: {\"name\":\"mini/heron\",\"state\":\"waiting\",\"updatedAt\":\"x\"}\n\n"))
            connection.waitForClose()
        case ("GET", "/v1/dashboard"):
            reply(["agents": [], "workspaces": [], "usage": ["agents": [], "sessions": []], "sessions": [
                session("mini/heron", "waiting", agent: "mini/claude", pending: asking),
                session("otter", "working"), session("lynx", "parked"), session("wren", "closed"),
                ["name": "from a newer engine"],
            ]])
        case ("GET", "/v1/sessions/mini%2Fheron"), ("GET", "/v1/sessions/mini%2Fheron?since=1"):
            let events = path.hasSuffix("since=1") ? (more ? [event(2, "two")] : []) : [event(1, "one")]
            reply(["session": session("mini/heron", "waiting", agent: "mini/claude", pending: asking),
                   "subagents": [], "queue": [], "events": events, "lastSeq": more ? 2 : 1, "hasMore": false, "truncated": false])
        case ("POST", "/v1/sessions/mini%2Fheron/send"):
            reply(["session": "mini/heron", "delivery": "queued", "position": 1])
        case ("POST", "/v1/sessions/mini%2Fheron/respond"):
            reply(["error": "no_pending_request", "message": "It is not asking any more."], "409 Conflict")
        case ("POST", "/v1/sessions/mini%2Fheron/stop"):
            reply(session("mini/heron", "idle"))
        case ("GET", "/v1/machines"):
            reply(allowed ? [machine] : [[String: Any]]())
        case ("POST", "/v1/machines"):
            reply(["state": "waiting_for_approval", "id": "p1", "name": "mini"])
        case ("GET", "/v1/machines/added/p1"):
            let waiting: [String: Any] = ["state": "waiting_for_approval", "id": "p1", "name": "mini"]
            reply(allowed ? ["state": "connected", "machine": machine] : waiting)
        case ("GET", "/v1/upstream"):
            reply(["request": ["id": "r1", "name": "homeserver", "account": "alex", "from": "192.0.2.1"],
                   "invitation": ["address": "mini.local", "code": "AAAA-BBBB-CCCC", "expiresAt": "2026-01-05T09:10:00.000Z"]])
        case ("POST", "/v1/upstream/answer"):
            reply([String: String]())
        case ("POST", "/v1/upstream/invitation"):
            reply(["address": "mini.local", "code": "AAAA-BBBB-CCCC", "expiresAt": "2026-01-05T09:10:00.000Z"])
        case ("DELETE", _):
            connection.write("HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
        default:
            reply(["error": "not_found", "message": "No such thing."], "404 Not Found")
        }
    }
}

@MainActor
private struct Harness {
    let engine = FakeEngine()
    let server: TestServer

    init() {
        server = TestServer { [engine] in engine.handle($0, $1) }
    }

    var client: ControlClient { ControlClient(socket: server.path) }

    func dashboard() -> DashboardModel {
        DashboardModel(backoff: Backoff(first: .milliseconds(20), longest: .milliseconds(50))) { [client] in client }
    }

    func machines() -> MachinesModel {
        MachinesModel(pause: .milliseconds(10)) { [client] in client }
    }

    func sent(_ line: String) throws -> [String: Any]? {
        guard let body = server.body(of: "\(line) HTTP/1.1") else { return nil }
        return try JSONSerialization.jsonObject(with: Data(body.utf8)) as? [String: Any]
    }
}

@MainActor
struct DashboardTests {
    @Test func groupsFiltersAndSearches() async throws {
        let harness = Harness()
        defer { harness.server.stop() }
        let model = harness.dashboard()
        model.apply(snapshot: try await harness.client.dashboard())
        #expect(model.sections.map(\.group) == [.needsYou, .working, .idle, .earlier])
        #expect(model.needsYouCount == 1)
        model.place = .machine("mini")
        #expect(model.sections.flatMap(\.sessions).map(\.name) == ["mini/heron"])
        model.place = .machine(nil)
        model.search = "task LYNX"
        #expect(model.sections.flatMap(\.sessions).map(\.name) == ["lynx"])
    }

    @Test func drawsWhoControlsWhom() throws {
        let model = DashboardModel { nil }
        model.apply(status: EngineStatus(
            machines: [.init(name: "attic", reachable: false, reason: "connection refused")],
            upstream: .init(name: "homeserver")))
        #expect(model.tree.map(\.name) == ["homeserver", "This Mac", "attic"])
        #expect(model.tree.map(\.depth) == [0, 1, 2])
        #expect(model.tree.map(\.above) == [true, false, false])
        #expect(!model.reachable("attic"))
        model.wentDown()
        #expect(model.tree.map(\.online) == [false])
    }

    @Test func showsTheOtherMachinesBesideThisMac() {
        let model = DashboardModel { nil }
        let machines = [EngineStatus.MachineState(name: "attic", reachable: true)]
        model.apply(status: EngineStatus(machines: machines, upstream: .init(name: "homeserver", others: [
            .init(name: "attic", online: false), .init(name: "office", online: true),
        ])))
        #expect(model.tree.map(\.name) == ["homeserver", "This Mac", "attic", "attic", "office"])
        #expect(model.tree.map(\.depth) == [0, 1, 2, 1, 1])
        #expect(model.tree.map(\.beside) == [false, false, false, true, true])
        #expect(model.tree.map(\.online) == [true, true, true, false, true])
        #expect(Set(model.tree.map(\.id)).count == 5)
        #expect(model.othersUnknown == nil)

        model.apply(status: EngineStatus(upstream: .init(name: "homeserver", connected: false)))
        #expect(model.tree.map(\.name) == ["homeserver", "This Mac"])
        #expect(model.othersUnknown == "Other machines of homeserver: not known")
        model.apply(status: EngineStatus())
        #expect(model.othersUnknown == nil)
    }

    @Test func followsASessionAndReadsOnlyWhatIsNew() async throws {
        let harness = Harness()
        defer { harness.server.stop() }
        let model = harness.dashboard()
        defer { model.stop() }
        model.start()
        try await until { model.snapshot != nil && model.link == .up }
        model.select("mini/heron")
        try await until { model.transcript.items.count == 1 }
        harness.engine.say()
        try await until { model.transcript.items.map(\.kind) == [.reply("one"), .reply("two")] }
        #expect(harness.server.requests.contains("GET /v1/sessions/mini%2Fheron?since=1 HTTP/1.1"))
    }

    @Test func sendsStopsAndSaysWhyAnAnswerDidNotArrive() async throws {
        let harness = Harness()
        defer { harness.server.stop() }
        let model = harness.dashboard()
        model.select("mini/heron")
        try await until { model.detail != nil }

        model.setDraft("  also this  ", for: "mini/heron")
        await model.send(now: true)
        let sent = try harness.sent("POST /v1/sessions/mini%2Fheron/send")
        #expect(sent?["message"] as? String == "also this")
        #expect(sent?["now"] as? Bool == true)
        #expect(model.draft(for: "mini/heron").isEmpty)

        #expect(await model.respond("A") == false)
        #expect(model.problem == "It is not asking any more.")
        let answer = try harness.sent("POST /v1/sessions/mini%2Fheron/respond")
        #expect(answer?["requestId"] as? String == "q1")
        #expect(answer?["answer"] as? String == "A")

        await model.stopSession(.clearQueue)
        #expect(try harness.sent("POST /v1/sessions/mini%2Fheron/stop")?["mode"] as? String == "clear_queue")
        #expect(model.problem == nil)
    }

    @Test func keepsTheDraftWhenTheEngineIsGone() async {
        let model = DashboardModel { nil }
        model.select("otter")
        model.setDraft("hello", for: "otter")
        await model.send()
        #expect(model.draft(for: "otter") == "hello")
        #expect(model.problem == "The engine is not running.")
    }
}

@MainActor
struct MachinesTests {
    @Test func waitsForAYesOnTheOtherMachine() async throws {
        let harness = Harness()
        defer { harness.server.stop() }
        let model = harness.machines()
        model.add(address: " mini.local ", code: "aaaa-bbbb-cccc")
        try await until { model.adding == .waiting("mini") }
        #expect(try harness.sent("POST /v1/machines")?["address"] as? String == "mini.local")
        harness.engine.allow()
        try await until { if case .connected = model.adding { true } else { false } }
        #expect(model.machines.map(\.name) == ["mini"])
        await model.remove("mini")
        #expect(harness.server.requests.contains("DELETE /v1/machines/mini HTTP/1.1"))
    }

    @Test func saysWhoAsksAndKeepsTheirRequestWhenTheWindowCloses() async throws {
        let harness = Harness()
        defer { harness.server.stop() }
        let model = harness.machines()
        await model.load()
        #expect(model.upstream.request?.name == "homeserver")
        #expect(model.upstream.invitation?.expires != nil)
        await model.withdraw()
        #expect(!harness.server.requests.contains("DELETE /v1/upstream/invitation HTTP/1.1"))
        await model.answer(allow: true)
        let answer = try harness.sent("POST /v1/upstream/answer")
        #expect(answer?["id"] as? String == "r1")
        #expect(answer?["allow"] as? Bool == true)
        await model.invite()
        await model.leave()
        #expect(harness.server.requests.contains("POST /v1/upstream/invitation HTTP/1.1"))
        #expect(harness.server.requests.contains("DELETE /v1/upstream HTTP/1.1"))
    }
}
