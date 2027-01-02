import Foundation
import Testing
@testable import SwitchboardKit

struct ClientTests {
    @Test func readsTheContractFixtures() async throws {
        let server = TestServer(handler: Fixture.engine)
        defer { server.stop() }
        let client = ControlClient(socket: server.path)

        let status = try await client.status()
        #expect(status.counts == .init(working: 2, needsYou: 1, idle: 3))
        #expect(status.sessions.map(\.name) == ["heron", "otter", "finch"])
        #expect(status.sessions[0].question == "Which database should it use?")
        #expect(status.sessions[2].host == "mini")
        #expect(status.sessions[0].startedAt != nil)
        #expect(status.machines.map(\.reason) == [nil, nil, "connection refused"])
        #expect(status.upstream?.name == "laptop")
        #expect(status.upstream?.others == [.init(name: "office", online: true), .init(name: "studio", online: false)])
        #expect(status.request?.account == "sam")
        #expect(status.upstream?.above?.map(\.name) == ["desk"])
        #expect(status.request?.above?.map(\.name) == ["desk"])

        let checks = try await client.checks()
        #expect(checks.agents[1].executable == nil)
        #expect(checks.agents[1].signedIn == nil)
        #expect(checks.diskAccess == .missing)

        let paths = try JSONDecoder().decode(EnginePaths.self, from: Fixture.data("paths"))
        #expect(paths.configExists)

        try await client.restart()
        #expect(server.requests.last == "POST /v1/restart HTTP/1.1")
    }

    @Test func readsTheDashboardAndMachinesFixtures() throws {
        func read<T: Decodable>(_ type: T.Type, _ name: String) throws -> T {
            try JSONDecoder().decode(T.self, from: Fixture.data(name))
        }
        let dashboard = try read(DashboardSnapshot.self, "dashboard")
        #expect(dashboard.agents.map(\.id) == ["claude", "mini/opencode"])
        #expect(dashboard.catalog?["claude"]?.first?.inputPrice == 5.5)
        #expect(dashboard.usage?.claude?.windows?.first?.utilization == 0.42)
        #expect(dashboard.sessions.map(\.name) == ["heron"])
        #expect(dashboard.sessions.first?.pending?.oneLine == "Which database should it use?")

        let detail = try read(SessionDetail.self, "session")
        #expect(detail.session.machine == "mini")
        #expect(detail.subagents.map(\.model) == ["haiku"])
        #expect(detail.queue.map(\.id) == [7])
        #expect(Transcript(detail.events).items.count == 2)

        let machines = try read([Machine].self, "machines")
        #expect(machines.map(\.reachable) == [true, false])
        #expect(machines.rows.map(\.machine.name) == ["mini", "mini/studio", "attic"])
        #expect(machines.rows.map(\.depth) == [0, 1, 0])
        #expect(machines.rows.map(\.controller) == [nil, "mini", nil])
        #expect(machines.rows[1].machine.address == nil)
        #expect(machines.rows[1].machine.agents == ["mini/studio/claude"])
        let upstream = try read(UpstreamState.self, "upstream")
        #expect(upstream.upstream?.connected == true)
        #expect(upstream.upstream?.others?.map(\.name) == ["office", "studio"])
        #expect(upstream.invitation?.code == "ABCD-EFGH-JKMN")
        #expect(upstream.request?.name == "office")
        #expect(upstream.problem == "another program uses port 8788")
        #expect(upstream.upstream?.above == [.init(name: "desk", owner: "alex@example.com", account: "alex")])
        #expect(upstream.request?.consent == "office will control this machine, and so will whoever controls office: desk (alex@example.com).")
    }

    @Test func readsAControllerThatSaysNothingAboutOtherMachines() throws {
        let status = Data(#"{"name": "laptop", "connected": false}"#.utf8)
        #expect(try JSONDecoder().decode(EngineStatus.Controller.self, from: status).others == nil)
        let upstream = Data(#"{"upstream": {"name": "laptop", "account": "alex", "since": "", "connected": true}}"#.utf8)
        #expect(try JSONDecoder().decode(UpstreamState.self, from: upstream).upstream?.others == nil)
    }

    @Test func toleratesNewFieldsAndValues() throws {
        var body = try #require(JSONSerialization.jsonObject(with: Fixture.data("status")) as? [String: Any])
        body["addedLater"] = ["x": 1]
        body["state"] = "something-new"
        let status = try JSONDecoder().decode(EngineStatus.self, from: JSONSerialization.data(withJSONObject: body))
        #expect(status.state == .running)
    }

    @Test(arguments: [1, 7, 100])
    func putsPartialReadsTogether(size: Int) async throws {
        let server = TestServer { _, connection in connection.trickle(Fixture.response(Fixture.data("status")), by: size) }
        defer { server.stop() }
        #expect(try await ControlClient(socket: server.path).status().version == "1.0.0")
    }

    @Test func followsAChunkedStreamWithEventsSplitAnywhere() async throws {
        let first = Fixture.line("status")
        let second = first.replacingOccurrences(of: #""version":"1.0.0""#, with: #""version":"1.0.1""#)
        let text = Fixture.event(first) + ": keep-alive\n\n" + Fixture.event(second)
        let middle = text.index(text.startIndex, offsetBy: 40)
        let wire = Fixture.streamHead + Fixture.chunk(String(text[..<middle])) + Fixture.chunk(String(text[middle...])) + "0\r\n\r\n"
        let server = TestServer { _, connection in connection.trickle(Data(wire.utf8), by: 11) }
        defer { server.stop() }

        var versions: [String] = []
        for try await event in ControlClient(socket: server.path).events() {
            if case .status(let status) = event { versions.append(status.version) }
        }
        #expect(versions == ["1.0.0", "1.0.1"])
    }

    @Test func reportsARefusal() async {
        let server = TestServer { _, connection in
            connection.write(Fixture.response(Data(#"{"error":"busy","message":"Not now."}"#.utf8), status: "409 Conflict"))
        }
        defer { server.stop() }
        await #expect(throws: ControlError.refused(status: 409, code: "busy", message: "Not now.")) {
            try await ControlClient(socket: server.path).restart()
        }
    }

    @Test func reportsAMissingEngine() async {
        await #expect(throws: ControlError.unreachable("No such file or directory")) {
            try await ControlClient(socket: TestServer.freshPath()).status()
        }
    }

    @Test func rejectsACutOffAnswer() async {
        let server = TestServer { _, connection in connection.write("HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n{") }
        defer { server.stop() }
        await #expect(throws: ControlError.badResponse) { try await ControlClient(socket: server.path).status() }
    }

    @Test func givesUpOnASilentStream() async {
        let server = TestServer { _, connection in
            connection.write(Fixture.streamHead)
            connection.waitForClose()
        }
        defer { server.stop() }
        var client = ControlClient(socket: server.path)
        client.eventTimeout = 0.2
        await #expect(throws: ControlError.timeout) {
            for try await _ in client.events() {}
        }
    }

    @Test @MainActor func reconnectsAfterTheEngineGoesAwayAndComesBack() async throws {
        let path = TestServer.freshPath()
        var seen: [String] = []
        let monitor = EventMonitor(backoff: Backoff(first: .milliseconds(20), longest: .milliseconds(50)), client: {
            ControlClient(socket: path)
        }, onUpdate: { update in
            let word = switch update {
            case .status: "up"
            case .session: "session"
            case .down: "down"
            }
            if seen.last != word { seen.append(word) }
        })
        monitor.start()
        defer { monitor.stop() }

        try await until { seen == ["down"] }
        let first = TestServer(path: path, handler: Fixture.engine)
        try await until { seen.last == "up" }
        first.stop()
        try await until { seen.last == "down" }
        let second = TestServer(path: path, handler: Fixture.engine)
        defer { second.stop() }
        try await until { seen == ["down", "up", "down", "up"] }
    }

    @Test func backsOffAndStartsOver() {
        var backoff = Backoff(first: .seconds(1), longest: .seconds(5))
        #expect((0..<5).map { _ in backoff.take() } == [.seconds(1), .seconds(2), .seconds(4), .seconds(5), .seconds(5)])
        backoff.reset()
        #expect(backoff.take() == .seconds(1))
    }
}

@MainActor
func until(_ condition: () -> Bool, sourceLocation: SourceLocation = #_sourceLocation) async throws {
    for _ in 0..<500 {
        if condition() { return }
        try await Task.sleep(for: .milliseconds(10))
    }
    try #require(condition(), sourceLocation: sourceLocation)
}
