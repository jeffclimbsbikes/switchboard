import Foundation
import Testing
@testable import SwitchboardKit

/// An engine that answers each request to add a machine with the next line of a script, and keeps what was sent.
private final class Script: @unchecked Sendable {
    private let lock = NSLock()
    private var adds: [String]
    private var later: [String]

    init(adds: [String], later: [String] = []) { (self.adds, self.later) = (adds, later) }

    private func next(_ path: String) -> String {
        lock.withLock {
            switch path {
            case "POST /v1/machines": adds.isEmpty ? "" : adds.removeFirst()
            case "GET /v1/machines": "[\(mini)]"
            case "GET /v1/upstream": #"{"problem":"another program uses port 8788"}"#
            // The last answer stays.
            default: later.count > 1 ? later.removeFirst() : later.first ?? ""
            }
        }
    }

    func handle(_ line: String, _ connection: TestServer.Connection) {
        let body = next(line.replacingOccurrences(of: " HTTP/1.1", with: ""))
        let taken = body.contains(#""error""#)
        connection.write(Fixture.response(Data(body.utf8), status: taken ? "409 Conflict" : "200 OK"))
    }
}

private let mini = #"{"name":"mini","address":"192.0.2.7","reachable":true,"agents":["claude"]}"#
private let codeNeeded = #"{"state":"code_needed"}"#
private let waiting = #"{"state":"waiting_for_approval","id":"p1","name":"mini"}"#
private let connected = #"{"state":"connected","machine":\#(mini)}"#
private let known = #"{"state":"connected","machine":\#(mini),"known":true}"#
private let nameTaken = #"{"error":"name_taken","message":"There already is a machine called mini."}"#

@MainActor
private struct Window {
    let server: TestServer
    let model: MachinesModel

    init(adds: [String], later: [String] = []) {
        let script = Script(adds: adds, later: later)
        let server = TestServer { script.handle($0, $1) }
        self.server = server
        model = MachinesModel(pause: .milliseconds(10)) { ControlClient(socket: server.path) }
    }

    var adds: Int { server.requests.filter { $0.hasPrefix("POST /v1/machines ") }.count }

    func sent() throws -> [String: Any] {
        let body = try #require(server.body(of: "POST /v1/machines HTTP/1.1"))
        return try #require(JSONSerialization.jsonObject(with: Data(body.utf8)) as? [String: Any])
    }

    func connected() -> (name: String, known: Bool)? {
        if case .connected(let machine, let known) = model.adding { (machine.name, known) } else { nil }
    }
}

@MainActor
struct AddMachineTests {
    @Test func readsEveryAnswer() throws {
        func read(_ text: String) throws -> Added { try JSONDecoder().decode(Added.self, from: Data(text.utf8)) }
        let machine = try JSONDecoder().decode(Machine.self, from: Data(mini.utf8))
        #expect(try read(codeNeeded) == .codeNeeded)
        #expect(try read(waiting) == .waitingForApproval(id: "p1", name: "mini", reason: nil))
        #expect(try read(#"{"state":"waiting_for_approval","id":"p1","name":"mini","reason":"no answer"}"#)
            == .waitingForApproval(id: "p1", name: "mini", reason: "no answer"))
        #expect(try read(connected) == .connected(machine, known: false))
        #expect(try read(known) == .connected(machine, known: true))
        #expect(throws: DecodingError.self) { try read(#"{"state":"something else"}"#) }
    }

    @Test func aMachineWithANewAddressNeedsNoCode() async throws {
        let window = Window(adds: [known])
        defer { window.server.stop() }
        window.model.add(address: " 192.0.2.7 ")
        try await until { window.connected()?.known == true }
        let sent = try window.sent()
        #expect(sent["address"] as? String == "192.0.2.7")
        #expect(sent["code"] == nil)
        #expect(sent["replace"] as? Bool == false)
    }

    @Test func asksForTheCodeOnlyWhenItIsNeeded() async throws {
        let window = Window(adds: [codeNeeded, waiting], later: [connected])
        defer { window.server.stop() }
        window.model.add(address: "192.0.2.7", code: "  ")
        try await until { window.model.adding == .codeNeeded }
        window.model.add(address: "192.0.2.7", code: "aaaa-bbbb-cccc")
        try await until { window.connected()?.known == false }
        #expect(try window.sent()["code"] as? String == "aaaa-bbbb-cccc")
    }

    @Test func saysWhyItHearsNothingWhileItWaits() async throws {
        let silent = #"{"state":"waiting_for_approval","id":"p1","name":"mini","reason":"connection refused"}"#
        let window = Window(adds: [waiting], later: [silent])
        defer { window.server.stop() }
        window.model.add(address: "192.0.2.7", code: "aaaa-bbbb-cccc")
        try await until { window.model.adding == .waiting("mini", reason: "connection refused") }
        window.model.stopAdding()
        #expect(window.model.adding == .idle)
    }

    @Test func replacesAnOldEntryOnlyAfterThatClick() async throws {
        let window = Window(adds: [nameTaken, waiting], later: [connected])
        defer { window.server.stop() }
        window.model.replace()
        #expect(window.model.adding == .idle)
        window.model.add(address: "192.0.2.7", code: "aaaa-bbbb-cccc")
        try await until { window.model.adding == .nameTaken }
        try await Task.sleep(for: .milliseconds(60))
        #expect(window.adds == 1)
        #expect(try window.sent()["replace"] as? Bool == false)
        window.model.replace()
        try await until { window.connected() != nil }
        #expect(window.adds == 2)
        let sent = try window.sent()
        #expect(sent["replace"] as? Bool == true)
        #expect(sent["address"] as? String == "192.0.2.7")
        #expect(sent["code"] as? String == "aaaa-bbbb-cccc")
    }

    @Test func aNoReplacesNothingAlsoLater() async throws {
        let window = Window(adds: [nameTaken])
        defer { window.server.stop() }
        window.model.add(address: "192.0.2.7", code: "aaaa-bbbb-cccc")
        try await until { window.model.adding == .nameTaken }
        window.model.stopAdding()
        window.model.replace()
        try await Task.sleep(for: .milliseconds(60))
        #expect(window.model.adding == .idle)
        #expect(window.adds == 1)
    }

    @Test func asksOnlyOnceWhetherToReplace() async throws {
        let window = Window(adds: [nameTaken, nameTaken])
        defer { window.server.stop() }
        window.model.add(address: "192.0.2.7", code: "aaaa-bbbb-cccc")
        try await until { window.model.adding == .nameTaken }
        window.model.replace()
        try await until { window.model.adding == .failed("There already is a machine called mini.") }
    }

    @Test func saysWhatDoesNotWork() async throws {
        let window = Window(adds: [])
        defer { window.server.stop() }
        await window.model.load()
        #expect(window.model.linkProblem == "The link to other machines does not work: another program uses port 8788.")

        func menu(_ status: EngineStatus) -> MenuModel { MenuModel(phase: .running(status), registration: .on) }
        let status = try JSONDecoder().decode(EngineStatus.self, from: Fixture.data("status"))
        #expect(menu(status).problems == ["The link to other machines does not work: another program uses port 8788."])
        #expect(menu(status).tone == .attention)
        #expect(menu(EngineStatus()).problems.isEmpty)
        #expect(menu(EngineStatus()).tone == .good)
        #expect(menu(EngineStatus(state: .finishing, problems: ["x"])).tone == .busy)
    }
}
