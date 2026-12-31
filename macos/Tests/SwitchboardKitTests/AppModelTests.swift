import Foundation
import Testing
@testable import SwitchboardKit

@MainActor
private final class FakeItem: BackgroundItem {
    var registration: Registration = .off
    var grants: Registration = .on
    var registered = 0
    var onRegister: () -> Void = {}

    func register() throws {
        registered += 1
        registration = grants
        onRegister()
        if grants == .needsApproval { throw CocoaError(.featureUnsupported) }
    }

    func unregister() async throws { registration = .off }
}

@MainActor
private struct Harness {
    let scratch: Scratch
    let engine = FakeItem()
    let socket = TestServer.freshPath()
    let defaults: UserDefaults

    init() throws {
        scratch = try Scratch()
        // A path as the suite name keeps the test's preferences inside its own folder.
        defaults = UserDefaults(suiteName: scratch.folder.appending(path: "defaults").path)!
    }

    func model() throws -> AppModel {
        var environment = AppModel.Environment(
            cli: try scratch.command(socket: socket), engine: engine, menuBarApp: FakeItem(),
            log: EngineLog(home: scratch.folder.path), defaults: defaults)
        environment.backoff = Backoff(first: .milliseconds(20), longest: .milliseconds(50))
        environment.overdueAfter = .milliseconds(150)
        return AppModel(environment)
    }

    func writeConfig() throws { try scratch.write("config.toml", "") }
}

@MainActor
struct AppModelTests {
    @Test func firstRunGoesFromFoldersToRunning() async throws {
        let harness = try Harness()
        let model = try harness.model()
        defer { model.stop() }
        await model.start()
        #expect(model.phase == .notSetUp)
        #expect(model.needsSetup)

        model.folders = ["/Users/alice/src/site"]
        await model.createConfig()
        #expect(model.setup.folders == .done)
        #expect(model.setup.background == .current)
        #expect(harness.engine.registered == 0)

        var server: TestServer?
        defer { server?.stop() }
        harness.engine.onRegister = { [socket = harness.socket] in server = TestServer(path: socket, handler: Fixture.engine) }
        model.turnOn()
        try await until { model.setup.complete && model.checks != nil }
        #expect(model.needsYou == 1)
        #expect(!model.needsSetup)
    }

    @Test func saysWhyInitFailed() async throws {
        let harness = try Harness()
        try harness.scratch.write("no-agents", "")
        let model = try harness.model()
        defer { model.stop() }
        await model.start()
        model.folders = ["/x"]
        await model.createConfig()
        #expect(model.problem == "no agent found; nothing written")
        #expect(model.setup.folders == .current)
    }

    @Test func waitsForApprovalWithoutCallingItAnError() async throws {
        let harness = try Harness()
        try harness.writeConfig()
        harness.engine.grants = .needsApproval
        let model = try harness.model()
        defer { model.stop() }
        await model.start()
        model.turnOn()
        #expect(model.phase == .needsApproval)
        #expect(model.problem == nil)
    }

    @Test func goesFromStartingToNotResponding() async throws {
        let harness = try Harness()
        try harness.writeConfig()
        harness.engine.registration = .on
        let model = try harness.model()
        defer { model.stop() }
        await model.start()
        #expect(model.phase == .starting)
        try await until { model.phase == .notResponding }
    }

    @Test func putsTheBackgroundItemBackAfterAnUpgradeButNotAfterBeingTurnedOff() async throws {
        let harness = try Harness()
        try harness.writeConfig()
        let first = try harness.model()
        await first.start()
        first.turnOn()
        first.stop()

        harness.engine.registration = .off
        let upgraded = try harness.model()
        await upgraded.start()
        #expect(harness.engine.registered == 2)
        await upgraded.turnOff()
        upgraded.stop()

        let later = try harness.model()
        defer { later.stop() }
        await later.start()
        #expect(harness.engine.registered == 2)
        #expect(later.phase == .off)
        #expect(!later.needsSetup)
    }

    @Test func leavesAClosedMenuAloneButKeepsTheIconCurrent() async throws {
        let harness = try Harness()
        try harness.writeConfig()
        let server = TestServer(path: harness.socket, handler: Fixture.engine)
        defer { server.stop() }
        let model = try harness.model()
        defer { model.stop() }
        let closed = model.menu
        await model.start()
        try await until { model.needsYou == 1 }
        #expect(model.menu == closed)
        model.setMenuVisible(true)
        #expect(model.menu.rows.count == 3)
    }

    @Test func noticesThatAnotherEngineHoldsTheData() async throws {
        let harness = try Harness()
        try harness.writeConfig()
        harness.engine.registration = .on
        try harness.scratch.write("Library/Logs/Switchboard/engine.log",
            "=== switchboard-engine start now\n[switchboard] switchboard is already running on /s; stop it first\n")
        let model = try harness.model()
        defer { model.stop() }
        await model.start()
        #expect(model.conflict)
        #expect(model.setup.background == .attention)
    }
}
