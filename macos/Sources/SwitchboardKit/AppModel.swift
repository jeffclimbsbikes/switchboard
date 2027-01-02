import Foundation
import Observation

@MainActor
@Observable
public final class AppModel {
    public struct Environment {
        public var cli: EngineCLI
        public var engine: any BackgroundItem
        public var menuBarApp: any BackgroundItem
        public var defaults: UserDefaults
        public var appVersion: String?
        public var backoff = Backoff()
        public var overdueAfter: Duration = .seconds(30)
        public var registerBackoff = Backoff(first: .seconds(1), longest: .seconds(30))
        public init(cli: EngineCLI, engine: any BackgroundItem, menuBarApp: any BackgroundItem, defaults: UserDefaults, appVersion: String?) {
            (self.cli, self.engine, self.menuBarApp, self.defaults, self.appVersion) = (cli, engine, menuBarApp, defaults, appVersion)
        }
    }

    public private(set) var menu: MenuModel
    public private(set) var needsYou = 0
    public private(set) var request: ControlRequest?
    public private(set) var upstream: EngineStatus.Controller?
    public private(set) var paths: EnginePaths?
    public private(set) var registration: Registration = .off
    public private(set) var menuBarAppRegistration: Registration = .off
    public private(set) var phase: EnginePhase = .starting
    public private(set) var updating = false
    public private(set) var found: InitResult?
    public private(set) var checks: EngineChecks?
    public private(set) var problem: String?
    public private(set) var busy = false
    public private(set) var engineVersion: String?
    public var folders: [String] = []

    @ObservationIgnored private let environment: Environment
    @ObservationIgnored private var status: EngineStatus?
    @ObservationIgnored private var cliFailure: String?
    @ObservationIgnored private var overdue = false
    @ObservationIgnored private var overdueTimer: Task<Void, Never>?
    @ObservationIgnored private var registering: Task<Void, Never>?
    @ObservationIgnored private var refusal: StartRefusal?
    @ObservationIgnored private var configProblem: String?
    @ObservationIgnored private var menuClock: Task<Void, Never>?
    @ObservationIgnored private var monitor: EventMonitor?
    @ObservationIgnored private var restartedFor: Set<String> = []

    private static let wantsEngine = "runInBackground"

    public init(_ environment: Environment) {
        self.environment = environment
        menu = MenuModel(phase: .starting, registration: .off)
    }

    public var setup: SetupModel {
        SetupModel(.init(configExists: paths?.configExists ?? false, registration: registration, phase: phase, checks: checks, found: found))
    }

    public var needsSetup: Bool {
        guard let paths else { return false }
        if status != nil { return false }
        if !paths.configExists { return true }
        return registration == .off && environment.defaults.object(forKey: Self.wantsEngine) == nil
    }

    public func start() async {
        await loadPaths()
        refreshRegistration()
        // An upgrade removes the background item; put it back if the person had it on.
        if paths?.configExists == true, await isMissing() {
            if registration == .on { try? await environment.engine.unregister() }
            register()
        }
        if let paths, let status = try? await ControlClient(socket: paths.socket).status() {
            apply(status)
        } else {
            update()
        }
        let monitor = EventMonitor(backoff: environment.backoff, client: { [weak self] in
            guard let self else { return nil }
            if self.paths == nil { await self.loadPaths() }
            return self.paths.map { ControlClient(socket: $0.socket) }
        }, onUpdate: { [weak self] update in
            guard let self else { return }
            switch update {
            case .status(let status): self.apply(status)
            case .down: self.wentDown()
            case .session: break
            }
        })
        self.monitor = monitor
        monitor.start()
    }

    public func stop() {
        monitor?.stop()
        registering?.cancel()
        overdueTimer?.cancel()
        menuClock?.cancel()
    }

    public func refresh() async {
        await loadPaths()
        refreshRegistration()
        if status == nil { monitor?.nudge() }
        update()
        if overdue { await findOutWhy() }
        await loadChecks()
    }

    public func loadChecks() async {
        guard status != nil, let paths else { return }
        if let fresh = try? await ControlClient(socket: paths.socket).checks() { checks = fresh }
    }

    public func setMenuVisible(_ visible: Bool) {
        menuClock?.cancel()
        menuClock = nil
        guard visible else { return }
        if status == nil {
            Task { await refresh() }
        } else {
            refreshRegistration()
            update()
        }
        rebuildMenu()
        menuClock = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(20))
                if !Task.isCancelled { self?.rebuildMenu() }
            }
        }
    }

    public func createConfig() async {
        guard !busy, !folders.isEmpty else { return }
        busy = true
        defer { busy = false }
        problem = nil
        do {
            found = try await environment.cli.initialise(workspaces: folders)
        } catch {
            await loadPaths()
            if paths?.configExists != true { problem = error.localizedDescription }
        }
        await loadPaths()
        update()
    }

    public func turnOn() {
        problem = nil
        register()
        forgetOverdue()
        if status == nil { wentDown() } else { update() }
        monitor?.nudge()
    }

    /// Setup also brings the menu bar app back after a restart; Settings keeps the two apart.
    public func turnOnFromSetup() async {
        turnOn()
        await setMenuBarAppAtLogin(true, keeping: problem)
    }

    public func turnOff() async {
        problem = nil
        registering?.cancel()
        refusal = nil
        environment.defaults.set(false, forKey: Self.wantsEngine)
        do { try await environment.engine.unregister() } catch {
            problem = "Couldn’t turn it off: \(error.localizedDescription)"
        }
        refreshRegistration()
        update()
    }

    public func setMenuBarAppAtLogin(_ on: Bool) async {
        await setMenuBarAppAtLogin(on, keeping: nil)
    }

    private func setMenuBarAppAtLogin(_ on: Bool, keeping earlier: String?) async {
        problem = earlier
        do {
            if on { try environment.menuBarApp.register() } else { try await environment.menuBarApp.unregister() }
        } catch {
            if environment.menuBarApp.registration != .needsApproval {
                problem = "Couldn’t change the login item: \(error.localizedDescription)"
            }
        }
        refreshRegistration()
    }

    public func restart() async {
        problem = nil
        guard let paths else { return }
        do { try await ControlClient(socket: paths.socket).restart() } catch {
            problem = "Couldn’t restart the engine."
        }
    }

    /// Asks until launchd has the engine. Right after the app was replaced macOS can refuse ("Operation not
    /// permitted"), and takes the same request a little later.
    private func register() {
        environment.defaults.set(true, forKey: Self.wantsEngine)
        registerOnce()
        registering?.cancel()
        registering = Task { [weak self, backoff = environment.registerBackoff] in
            var backoff = backoff
            while await self?.isMissing() == true {
                try? await Task.sleep(for: backoff.take())
                guard !Task.isCancelled, await self?.isMissing() == true else { return }
                try? await self?.environment.engine.unregister()
                guard !Task.isCancelled else { return }
                self?.registerOnce()
            }
        }
    }

    private func registerOnce() {
        do {
            try environment.engine.register()
        } catch {
            refusal = StartRefusal(reason: error.localizedDescription)
        }
        refreshRegistration()
        if registration == .needsApproval { refusal = nil }
    }

    /// Whether launchd lacks an engine the person wants on, for another reason than waiting for their approval.
    private func isMissing() async -> Bool {
        let loaded = await environment.engine.isLoaded
        guard !Task.isCancelled else { return false }
        refreshRegistration()
        // Looked up last: the person may have turned it off while launchd answered.
        let wanted = environment.defaults.bool(forKey: Self.wantsEngine)
        let missing = wanted && registration != .needsApproval && !(registration == .on && loaded)
        if !missing, refusal != nil {
            forgetOverdue()
            monitor?.nudge()
        }
        refusal = missing ? refusal ?? StartRefusal() : nil
        if status == nil { wentDown() }
        return missing
    }

    private func refreshRegistration() {
        let engine = environment.engine.registration
        if engine != registration { registration = engine }
        let app = environment.menuBarApp.registration
        if app != menuBarAppRegistration { menuBarAppRegistration = app }
    }

    private func loadPaths() async {
        do {
            let fresh = try await environment.cli.paths()
            if fresh != paths { paths = fresh }
            cliFailure = nil
        } catch {
            cliFailure = "The engine in this app can’t be run. Reinstall Switchboard."
        }
    }

    private func apply(_ fresh: EngineStatus) {
        let reconnected = status == nil
        status = fresh
        // Back after the restart: whatever answers now is the new engine, or the old one gave all it can.
        if updating, fresh.version == environment.appVersion || (reconnected && fresh.state == .running) {
            updating = false
        }
        forgetOverdue()
        if reconnected {
            refreshRegistration()
            Task { await loadChecks() }
        }
        restartIfOutdated(fresh)
        update()
    }

    /// Once per launch and engine version, so an engine that stays old is left alone. A newer one is too: someone
    /// else updated Switchboard, its engine has restarted by itself, and this app is the old one.
    private func restartIfOutdated(_ status: EngineStatus) {
        guard let wanted = environment.appVersion,
              status.version.compare(wanted, options: .numeric) == .orderedAscending,
              status.service, registration == .on, status.state == .running,
              restartedFor.insert(status.version).inserted
        else { return }
        updating = true
        Task {
            await restart()
            if problem != nil {
                updating = false
                update()
            }
        }
    }

    private func forgetOverdue() {
        overdue = false
        overdueTimer?.cancel()
        overdueTimer = nil
        configProblem = nil
    }

    /// The engine should have answered by now: launchd may have lost it while this app was open, or the engine may
    /// not take its config file.
    private func findOutWhy() async {
        guard status == nil, refusal == nil, registration == .on else { return }
        if await isMissing() { return register() }
        let problem = await environment.cli.configProblem()
        guard status == nil, overdue else { return }
        configProblem = problem
        update()
    }

    private func wentDown() {
        status = nil
        checks = nil
        refreshRegistration()
        if registration == .on || refusal != nil, overdueTimer == nil {
            overdueTimer = Task { [weak self, after = environment.overdueAfter] in
                try? await Task.sleep(for: after)
                guard !Task.isCancelled else { return }
                self?.overdue = true
                self?.updating = false
                self?.update()
                await self?.findOutWhy()
            }
        }
        update()
    }

    private func update() {
        let next = EnginePhase.resolve(.init(
            configExists: paths?.configExists ?? false,
            registration: registration,
            status: status,
            overdue: overdue,
            refusal: refusal,
            configProblem: configProblem,
            failure: paths == nil ? cliFailure : nil
        ))
        if next != phase { phase = next }
        let count = status?.counts.needsYou ?? 0
        if count != needsYou { needsYou = count }
        if status?.request != request { request = status?.request }
        if status?.upstream != upstream { upstream = status?.upstream }
        if let version = status?.version, version != engineVersion { engineVersion = version }
        if status == nil, engineVersion != nil { engineVersion = nil }
        if menuClock != nil { rebuildMenu() }
    }

    private func rebuildMenu() {
        let next = MenuModel(phase: phase, registration: registration, updating: updating)
        if next != menu { menu = next }
    }
}
