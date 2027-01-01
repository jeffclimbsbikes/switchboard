import Foundation
import Testing
@testable import SwitchboardKit

private let running = EnginePhase.running(EngineStatus(counts: .init()))

private func checks(access: String = "missing", signedIn: Bool? = true, executable: String? = "/bin/claude") -> EngineChecks {
    EngineChecks(config: .init(path: "/c"), agents: [.init(id: "claude", driver: "claude", executable: executable, signedIn: signedIn)], workspaces: [], fullDiskAccess: access)
}

struct PhaseTests {
    @Test(arguments: [
        (false, Registration.off, false, EnginePhase.notSetUp),
        (true, .off, false, .off),
        (true, .needsApproval, false, .needsApproval),
        (true, .on, false, .starting),
        (true, .on, true, .notResponding),
    ])
    func withoutAnEngineAnswering(config: Bool, registration: Registration, overdue: Bool, expected: EnginePhase) {
        #expect(EnginePhase.resolve(.init(configExists: config, registration: registration, overdue: overdue)) == expected)
    }

    @Test func anAnsweringEngineWinsOverEverythingElse() {
        let status = EngineStatus()
        #expect(EnginePhase.resolve(.init(configExists: false, registration: .off, status: status)) == .running(status))
    }
}

struct SetupTests {
    private func marks(_ facts: SetupModel.Facts) -> [SetupModel.Mark] {
        let model = SetupModel(facts)
        return [model.folders, model.agents, model.background, model.diskAccess]
    }

    @Test func freshStartsAtTheFolders() {
        #expect(marks(.init(configExists: false, registration: .off, phase: .notSetUp)) == [.current, .pending, .pending, .pending])
    }

    @Test func anExistingConfigSkipsToTheBackgroundStep() {
        #expect(marks(.init(configExists: true, registration: .off, phase: .off)) == [.done, .done, .current, .pending])
    }

    @Test func waitsForApprovalInLoginItems() {
        let model = SetupModel(.init(configExists: true, registration: .needsApproval, phase: .needsApproval))
        #expect(model.background == .attention)
        #expect(model.backgroundNote?.contains("Login Items") == true)
        #expect(!model.complete)
    }

    @Test func isCompleteWithoutFullDiskAccess() {
        let model = SetupModel(.init(configExists: true, registration: .on, phase: running, checks: checks()))
        #expect(model.complete)
        #expect(model.diskAccess == .current)
        #expect(SetupModel(.init(configExists: true, registration: .on, phase: running, checks: checks(access: "granted"))).diskAccess == .done)
    }

    @Test func saysHowToSignIn() {
        let model = SetupModel(.init(configExists: true, registration: .on, phase: running, checks: checks(signedIn: false)))
        #expect(model.agents == .attention)
        #expect(model.agentLines.first?.hint?.contains("/login") == true)
    }

    @Test func showsWhatInitFoundBeforeTheEngineRuns() throws {
        let found = try JSONDecoder().decode(InitResult.self, from: Data(#"{"config":"/c","agents":[{"id":"opencode","driver":"acp","executable":"/bin/opencode"}],"workspaces":[{"id":"site","path":"/site"}]}"#.utf8))
        let model = SetupModel(.init(configExists: true, registration: .off, phase: .off, found: found))
        #expect(model.agentLines.map(\.name) == ["OpenCode"])
        #expect(model.agentLines.map(\.detail) == ["found"])
        #expect(model.workspaces.map(\.path) == ["/site"])
        #expect(model.signInUnchecked)
    }

    @Test func flagsAnAgentThatCannotBeFound() {
        let model = SetupModel(.init(configExists: true, registration: .on, phase: running, checks: checks(executable: nil)))
        #expect(model.agents == .attention)
        #expect(model.agentLines.first?.detail == "not found")
    }

    @Test func doesNotFightAnEngineItDidNotStart() {
        let outside = SetupModel(.init(configExists: true, registration: .off, phase: running))
        #expect(outside.background == .attention)
        let clash = SetupModel(.init(configExists: true, registration: .on, phase: .running(EngineStatus(service: false))))
        #expect(clash.backgroundNote == MenuModel.conflictNotice)
        #expect(!clash.complete)
    }
}

struct MenuTests {
    @Test func countsReadNaturally() {
        #expect(MenuModel.summary(.init(working: 2, needsYou: 1)) == "2 working · 1 needs you")
        #expect(MenuModel.summary(.init(needsYou: 2, idle: 3)) == "2 need you · 3 idle")
        #expect(MenuModel.summary(.init()) == "No sessions right now")
    }

    @Test func putsTheSessionsThatNeedYouFirst() throws {
        let status = try JSONDecoder().decode(EngineStatus.self, from: Data(Fixture.line("status").utf8))
        var shuffled = status
        shuffled.sessions.reverse()
        let now = try #require(Timestamp.parse("2026-01-05T09:12:00.000Z"))
        let menu = MenuModel(phase: .running(shuffled), registration: .on, now: now)
        #expect(menu.rows.map(\.name) == ["heron", "finch", "otter"])
        #expect(menu.rows[0].stateText == "needs you 2m")
        #expect(menu.rows[0].question == "Which database should it use?")
        #expect(menu.canRestart)
    }

    @Test func doesNotRestartAnEngineThatNothingWouldStartAgain() {
        #expect(!MenuModel(phase: running, registration: .off).canRestart)
        let other = MenuModel(phase: .running(EngineStatus(service: false)), registration: .on)
        #expect(!other.canRestart)
        #expect(other.notice == MenuModel.conflictNotice)
    }

    @Test func saysWhoControlsWhom() throws {
        var body = try #require(JSONSerialization.jsonObject(with: Data(Fixture.line("status").utf8)) as? [String: Any])
        body["machines"] = [["name": "mini", "reachable": true], ["name": "attic", "reachable": false, "reason": "connection refused"],
                            ["name": "attic/shed", "reachable": false, "reason": "attic is not answering"]]
        body["upstream"] = ["name": "homeserver", "connected": false]
        body["request"] = ["id": "r1", "name": "homeserver", "owner": "alex@example.com", "account": "alex", "from": "192.0.2.1"]
        let status = try JSONDecoder().decode(EngineStatus.self, from: JSONSerialization.data(withJSONObject: body))
        let menu = MenuModel(phase: .running(status), registration: .on)
        #expect(menu.machines == ["attic is unreachable: connection refused"])
        #expect(menu.controlledBy == "homeserver controls this Mac · not connected")
        #expect(menu.request?.name == "homeserver")
    }

    @Test(arguments: [(30.0, "<1m"), (240, "4m"), (3600, "1h"), (8040, "2h 14m"), (200_000, "2d")])
    func elapsedTime(seconds: Double, text: String) {
        #expect(Format.elapsed(seconds) == text)
    }
}
