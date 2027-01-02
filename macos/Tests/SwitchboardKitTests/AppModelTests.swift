import Foundation
import Testing
@testable import SwitchboardKit

@MainActor
private final class FakeItem: BackgroundItem {
    var registration: Registration = .off
    var grants: Registration = .on
    var registered = 0
    var loaded = true
    /// Runs while the app waits for launchd's answer.
    var onLook: () async -> Void = {}
    var isLoaded: Bool {
        get async {
            await onLook()
            return loaded
        }
    }
    var onRegister: () -> Void = {}
    /// How many more requests macOS turns down, as it does right after the app was replaced.
    var refuses = 0

    func register() throws {
        registered += 1
        if refuses > 0 {
            refuses -= 1
            throw CocoaError(.fileWriteNoPermission)
        }
        registration = grants
        loaded = true
        onRegister()
        if grants == .needsApproval { throw CocoaError(.featureUnsupported) }
    }

    var refusesUnregister = false

    func unregister() async throws {
        if refusesUnregister { throw CocoaError(.fileWriteNoPermission) }
        registration = .off
    }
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

    let menuBarApp = FakeItem()

    func model(appVersion: String? = nil) throws -> AppModel {
        var environment = AppModel.Environment(
            cli: try scratch.command(socket: socket), engine: engine, menuBarApp: menuBarApp,
            defaults: defaults, appVersion: appVersion)
        environment.backoff = Backoff(first: .milliseconds(20), longest: .milliseconds(50))
        environment.overdueAfter = .milliseconds(150)
        environment.registerBackoff = Backoff(first: .milliseconds(20), longest: .milliseconds(40))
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
        #expect(model.setup.agentLines.map(\.name) == ["Claude Code"])
        #expect(harness.engine.registered == 0)

        var server: TestServer?
        defer { server?.stop() }
        harness.engine.onRegister = { [socket = harness.socket] in server = TestServer(path: socket, handler: Fixture.engine) }
        await model.turnOnFromSetup()
        #expect(harness.menuBarApp.registration == .on)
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
        #expect(harness.menuBarApp.registered == 0)
        await upgraded.setMenuBarAppAtLogin(true)
        await upgraded.turnOff()
        #expect(harness.menuBarApp.registration == .on)
        upgraded.stop()

        let later = try harness.model()
        defer { later.stop() }
        await later.start()
        #expect(harness.engine.registered == 2)
        #expect(later.phase == .off)
        #expect(!later.needsSetup)
    }

    @Test func reloadsAnEngineThatAnUpgradeTookOutOfLaunchd() async throws {
        let harness = try Harness()
        try harness.writeConfig()
        let first = try harness.model()
        await first.start()
        first.turnOn()
        first.stop()

        let relaunched = try harness.model()
        await relaunched.start()
        relaunched.stop()
        #expect(harness.engine.registered == 1)

        harness.engine.loaded = false
        let upgraded = try harness.model()
        defer { upgraded.stop() }
        await upgraded.start()
        #expect(harness.engine.registered == 2)
        #expect(harness.engine.registration == .on)
    }

    /// The state Homebrew leaves: macOS counts the engine as on, launchd does not have it.
    private func replaced(_ harness: Harness, refuses: Int) throws -> AppModel {
        try harness.writeConfig()
        harness.defaults.set(true, forKey: "runInBackground")
        harness.engine.registration = .on
        harness.engine.loaded = false
        harness.engine.refuses = refuses
        return try harness.model()
    }

    @Test func asksAgainWhenMacOSRefusesTheEngineAfterAnUpgrade() async throws {
        let harness = try Harness()
        let model = try replaced(harness, refuses: 2)
        defer { model.stop() }
        await model.start()
        #expect(model.phase == .starting)
        try await until { harness.engine.loaded && harness.engine.registration == .on }
        #expect(harness.engine.registered == 3)
        try await Task.sleep(for: .milliseconds(120))
        #expect(harness.engine.registered == 3)
    }

    @Test func asksAgainAlsoWhenMacOSWillNotLetGoOfTheOldOne() async throws {
        let harness = try Harness()
        let model = try replaced(harness, refuses: 2)
        defer { model.stop() }
        harness.engine.refusesUnregister = true
        await model.start()
        try await until { harness.engine.loaded }
        #expect(harness.engine.registered == 3)
    }

    @Test func putsBackAnEngineThatLaunchdLosesWhileTheAppIsOpen() async throws {
        let harness = try Harness()
        try harness.writeConfig()
        harness.defaults.set(true, forKey: "runInBackground")
        harness.engine.registration = .on
        let server = TestServer(path: harness.socket, handler: Fixture.engine)
        let model = try harness.model()
        defer { model.stop() }
        await model.start()
        try await until { model.phase.isRunning }
        #expect(harness.engine.registered == 0)
        harness.engine.loaded = false
        server.stop()
        try await until { harness.engine.loaded }
        #expect(harness.engine.registered == 1)
    }

    @Test func staysOffWhenTurnedOffWhileLookingForTheEngine() async throws {
        let harness = try Harness()
        try harness.writeConfig()
        harness.defaults.set(true, forKey: "runInBackground")
        harness.engine.registration = .on
        let model = try harness.model()
        defer { model.stop() }
        await model.start()
        harness.engine.loaded = false
        var looked = false
        harness.engine.onLook = { [engine = harness.engine] in
            engine.onLook = {}
            await model.turnOff()
            looked = true
        }
        try await until { looked }
        try await Task.sleep(for: .milliseconds(120))
        #expect(harness.engine.registered == 0)
        #expect(model.phase == .off)
    }

    @Test func saysWhatIsWrongWithTheConfig() async throws {
        let harness = try Harness()
        try harness.writeConfig()
        try harness.scratch.write("bad-config", "")
        harness.engine.registration = .on
        let model = try harness.model()
        defer { model.stop() }
        await model.start()
        try await until { model.phase == .badConfig("invalid switchboard config:\n  listne: not known") }
        #expect(MenuModel(phase: model.phase, registration: .on).primary == .openConfig)
        #expect(model.setup.canOpenConfig)
        #expect(harness.engine.registered == 0)
    }

    @Test func saysWhatMacOSSaidAndKeepsTrying() async throws {
        let harness = try Harness()
        let model = try replaced(harness, refuses: .max)
        defer { model.stop() }
        await model.start()
        try await until { if case .refused = model.phase { true } else { false } }
        #expect(model.setup.canTryAgain)
        #expect(model.setup.backgroundNote?.contains(CocoaError(.fileWriteNoPermission).localizedDescription) == true)
        #expect(MenuModel(phase: model.phase, registration: model.registration).primary == .tryAgain)

        harness.engine.refuses = 0
        try await until { harness.engine.loaded }
        try await until { !model.setup.canTryAgain }
    }

    @Test func setupBringsTheAppBackAtLoginAlsoWhenMacOSRefusesTheEngineAtFirst() async throws {
        let harness = try Harness()
        try harness.writeConfig()
        harness.engine.refuses = 1
        let model = try harness.model()
        defer { model.stop() }
        await model.start()
        await model.turnOnFromSetup()
        #expect(harness.menuBarApp.registration == .on)
        try await until { harness.engine.registration == .on }
    }

    @Test func stopsAskingOnceTurnedOff() async throws {
        let harness = try Harness()
        let model = try replaced(harness, refuses: .max)
        defer { model.stop() }
        await model.start()
        await model.turnOff()
        let asked = harness.engine.registered
        harness.engine.refuses = 0
        try await Task.sleep(for: .milliseconds(150))
        #expect(harness.engine.registered == asked)
        #expect(harness.engine.registration == .off)
        #expect(model.phase == .off)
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

    /// An engine that says it is `version`, started by a service manager or not.
    private func engine(at path: String, version: String, service: Bool = true) -> TestServer {
        let body = Fixture.line("status")
            .replacingOccurrences(of: #""version":"1.0.0""#, with: "\"version\":\"\(version)\"")
            .replacingOccurrences(of: #""service":true"#, with: "\"service\":\(service)")
        return TestServer(path: path) { request, connection in
            if request.hasPrefix("GET /v1/events") {
                connection.write(Fixture.streamHead + Fixture.chunk(Fixture.event(body)))
                connection.waitForClose()
            } else if request.hasPrefix("GET /v1/status") {
                connection.write(Fixture.response(Data(body.utf8)))
            } else {
                Fixture.engine(request, connection)
            }
        }
    }

    private func restarts(_ server: TestServer) -> Int {
        server.requests.filter { $0.hasPrefix("POST /v1/restart") }.count
    }

    @Test func restartsAnOutdatedEngineOnlyOnce() async throws {
        let harness = try Harness()
        try harness.writeConfig()
        harness.engine.registration = .on
        let old = engine(at: harness.socket, version: "0.9.0")
        let model = try harness.model(appVersion: "1.0.0")
        defer { model.stop() }
        model.setMenuVisible(true)
        await model.start()
        try await until { restarts(old) == 1 }
        #expect(model.menu.notice == MenuModel.updatingNotice)

        old.stop()
        try await until { model.phase == .starting }
        let stillOld = engine(at: harness.socket, version: "0.9.0")
        defer { stillOld.stop() }
        try await until { model.phase.isRunning && !model.updating }
        try await Task.sleep(for: .milliseconds(100))
        #expect(restarts(stillOld) == 0)
    }

    @Test func isDoneUpdatingWhenTheNewEngineAnswers() async throws {
        let harness = try Harness()
        try harness.writeConfig()
        harness.engine.registration = .on
        let old = engine(at: harness.socket, version: "0.9.0")
        let model = try harness.model(appVersion: "1.0.0")
        defer { model.stop() }
        await model.start()
        try await until { restarts(old) == 1 }
        old.stop()
        let new = engine(at: harness.socket, version: "1.0.0")
        defer { new.stop() }
        try await until { model.engineVersion == "1.0.0" && !model.updating }
        #expect(restarts(new) == 0)
    }

    @Test func leavesAnEngineAloneThatIsNewerThanTheApp() async throws {
        let harness = try Harness()
        try harness.writeConfig()
        harness.engine.registration = .on
        let newer = engine(at: harness.socket, version: "1.10.0")
        defer { newer.stop() }
        let model = try harness.model(appVersion: "1.9.0")
        defer { model.stop() }
        await model.start()
        try await until { model.engineVersion == "1.10.0" }
        try await Task.sleep(for: .milliseconds(100))
        #expect(restarts(newer) == 0)
        #expect(!model.updating)
    }

    @Test func neverRestartsAnEngineItDoesNotOwn() async throws {
        let harness = try Harness()
        try harness.writeConfig()
        harness.engine.registration = .on
        let other = engine(at: harness.socket, version: "0.9.0", service: false)
        defer { other.stop() }
        let model = try harness.model(appVersion: "1.0.0")
        defer { model.stop() }
        await model.start()
        try await until { model.setup.backgroundNote == MenuModel.conflictNotice }
        try await Task.sleep(for: .milliseconds(100))
        #expect(restarts(other) == 0)
        #expect(!model.updating)
    }
}
