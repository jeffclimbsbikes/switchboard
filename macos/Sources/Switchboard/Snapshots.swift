#if DEBUG
import SwiftUI
import SwitchboardKit

/// `Switchboard --snapshot <folder>` draws every screen in every state to PNG and quits. It shows nothing: it runs
/// in place of the app, with no menu bar item or Dock icon, and draws in windows that are never ordered in.
@MainActor
enum Snapshots {
    static func runIfAsked() {
        let arguments = CommandLine.arguments
        guard let index = arguments.firstIndex(of: "--snapshot"), arguments.count > index + 1 else { return }
        NSApplication.shared.setActivationPolicy(.prohibited)
        let folder = URL(filePath: arguments[index + 1])
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        for (suffix, appearance) in [("light", NSAppearance.Name.aqua), ("dark", .darkAqua)] {
            for (name, view) in screens() {
                draw(view, appearance, to: folder.appending(path: "\(name)-\(suffix).png"))
            }
            for (name, size, view) in dashboards(splits: false) {
                draw(view, size: size, appearance, to: folder.appending(path: "\(name)-\(suffix).png"))
            }
        }
        icons(to: folder)
        exit(0)
    }

    /// `Switchboard --windows` opens every window for real, off screen, and fails when one never stops laying itself out.
    static func openWindowsIfAsked() -> Bool {
        guard CommandLine.arguments.contains("--windows") else { return false }
        var busy: [String] = []
        let all = (setups() + settings() + pairings()).map { ($0.0, NSWindow.fitting(title: $0.0, content: $0.1)) }
            + dashboards(splits: true).map { ($0.0, NSWindow.resizable(title: $0.0, content: $0.2, size: $0.1)) }
        for (name, window) in all {
            window.setFrameOrigin(NSPoint(x: -20_000, y: -20_000))
            window.orderFrontRegardless()
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
            // The first window also pays for starting the app, so a busy one gets time to come to rest.
            var used = 1.0
            for _ in 0..<6 where used > 0.25 {
                let before = clock()
                RunLoop.current.run(until: Date().addingTimeInterval(0.5))
                used = Double(clock() - before) / Double(CLOCKS_PER_SEC)
            }
            print(name, window.frame.size, String(format: "%.2f", used))
            if used > 0.25 { busy.append(name) }
            window.orderOut(nil)
        }
        let resizes = followsItsContent()
        let shortcuts = hasShortcuts()
        let closes = menuCloses()
        print(busy.isEmpty ? "all settle" : "never settles: \(busy.joined(separator: ", "))")
        print(resizes ? "the window follows its content" : "the window does not follow its content")
        exit(busy.isEmpty && resizes && shortcuts && closes ? 0 : 1)
    }

    private static func hasShortcuts() -> Bool {
        func keys(_ menu: NSMenu) -> [String] {
            menu.items.flatMap { item in
                (item.keyEquivalentModifierMask == .command ? [item.keyEquivalent] : []) + (item.submenu.map(keys) ?? [])
            }
        }
        let found = Set(NSApp.mainMenu.map(keys) ?? [])
        let missing = [",", "q", "w", "c", "v"].filter { !found.contains($0) }
        print(missing.isEmpty ? "shortcuts are there" : "missing shortcuts: \(missing)")
        return missing.isEmpty
    }

    private static func menuCloses() -> Bool {
        func settle() { RunLoop.current.run(until: Date().addingTimeInterval(0.6)) }
        guard let button = MenuBar.button else {
            print("menu: no status item here, not checked")
            return true
        }
        button.performClick(nil)
        settle()
        guard MenuBar.panel != nil else {
            print("menu: did not open here, not checked")
            return true
        }
        MenuBar.close()
        settle()
        let closed = MenuBar.panel == nil
        button.performClick(nil)
        settle()
        let opensAgain = MenuBar.panel != nil
        MenuBar.close()
        print("menu closes: \(closed), opens again with one click: \(opensAgain)")
        return closed && opensAgain
    }

    @Observable
    final class Agents { var lines: [SetupModel.AgentLine] = [] }

    private struct Growing: View {
        let agents: Agents
        var body: some View {
            SettingsView(background: .on, atLogin: .on, access: .granted, agents: agents.lines, hasConfig: true, appVersion: "1.0.0")
        }
    }

    private static func followsItsContent() -> Bool {
        let agents = Agents()
        let window = NSWindow.fitting(title: "growing", content: Growing(agents: agents))
        window.setFrameOrigin(NSPoint(x: -20_000, y: -20_000))
        window.orderFrontRegardless()
        func height(with lines: [SetupModel.AgentLine]) -> CGFloat {
            agents.lines = lines
            RunLoop.current.run(until: Date().addingTimeInterval(0.4))
            return window.frame.height
        }
        let short = height(with: [])
        let tall = height(with: SetupModel(.init(configExists: true, registration: .on, phase: .running(.init()), checks: checks(access: "granted", signedIn: false))).agentLines)
        let again = height(with: [])
        print("heights", short, tall, again)
        return tall > short && again == short
    }

    private static func screens() -> [(String, AnyView)] {
        menus() + setups() + settings() + pairings()
    }

    private static func dashboards(splits: Bool) -> [(String, NSSize, AnyView)] {
        let size = NSSize(width: 1120, height: 720)
        let running = MenuModel(phase: .running(.init()), registration: .on)
        func view(_ model: DashboardModel, engine: MenuModel = running, at: NSSize? = nil, name: String) -> (String, NSSize, AnyView) {
            (name, at ?? size, AnyView(DashboardView(model: model, engine: engine, now: Samples.now, splits: splits)))
        }
        let approval = Samples.session("heron", "Release build", "waiting", 3, pending: Samples.approval)
        let several = Samples.session("heron", "Export the photo library", "waiting", 3, pending: Samples.several)
        let loading = DashboardModel { nil }
        let off = DashboardModel { nil }
        off.wentDown()
        let agents = Samples.dashboard(select: nil)
        agents.place = .agents
        let usage = Samples.dashboard(select: nil)
        usage.place = .usage
        let away = Samples.dashboard(select: "ibis")
        away.place = .machine("old-laptop")
        let search = Samples.dashboard(select: nil)
        search.search = "giraffe"
        let typed = Samples.dashboard(select: "otter")
        typed.setDraft("And run the whole suite once more when you are done.", for: "otter")
        return [
            view(Samples.dashboard(), name: "dashboard-question"),
            view(Samples.dashboard(first: approval), name: "dashboard-approval"),
            view(Samples.dashboard(first: several), name: "dashboard-questions"),
            view(typed, name: "dashboard-working"),
            view(Samples.dashboard(), at: NSSize(width: 940, height: 580), name: "dashboard-small"),
            view(Samples.dashboard(select: nil), name: "dashboard-no-selection"),
            view(Samples.dashboard(select: "lynx", detail: false), name: "dashboard-conversation-loading"),
            view(away, name: "dashboard-unreachable"),
            view(search, name: "dashboard-no-matches"),
            view(Samples.dashboard(select: nil, machines: [], upstream: nil, sessions: []), name: "dashboard-empty"),
            view(Samples.dashboard(upstream: .init(name: "homeserver", others: Samples.siblings)), name: "dashboard-siblings"),
            view(Samples.dashboard(upstream: .init(name: "homeserver", connected: false)), name: "dashboard-siblings-unknown"),
            view(Samples.dashboard(upstream: .init(name: "homeserver", owner: "alex@example.com", others: [], above: Samples.higher)), name: "dashboard-chain"),
            view(loading, name: "dashboard-loading"),
            view(off, engine: MenuModel(phase: .off, registration: .off), name: "dashboard-engine-off"),
            view(off, engine: MenuModel(phase: .notResponding, registration: .on), name: "dashboard-engine-silent"),
            view(agents, name: "dashboard-agents"),
            view(usage, name: "dashboard-usage"),
        ]
    }

    private static func pairings() -> [(String, AnyView)] {
        func add(_ adding: MachinesModel.Adding, address: String = "", code: String = "") -> AnyView {
            AnyView(AddMachineView(model: Samples.machinesModel(adding: adding), address: address, code: code))
        }
        func control(_ state: UpstreamState) -> AnyView {
            AnyView(ControlMeView(model: Samples.machinesModel(state), now: Samples.now))
        }
        func left() -> MachinesModel {
            let model = Samples.machinesModel(machines: Samples.machineList)
            model.apply(left: true)
            return model
        }
        return [
            ("add-1-form", add(.idle)),
            ("add-2-connecting", add(.connecting, address: "mini.local", code: "7F3K-92QM-XD4T")),
            ("add-3-waiting", add(.waiting("mini"), address: "mini.local")),
            ("add-3-waiting-trouble", add(.waiting("mini", reason: "connection refused"), address: "mini.local")),
            ("add-4-connected", add(.connected(Samples.machineList[0]))),
            ("add-5-failed", add(.failed("The code was not right. Check it, or show a new one on that machine."), address: "mini.local", code: "7F3K-92QM-XD4U")),
            ("add-6-code-needed", add(.codeNeeded, address: "192.0.2.7")),
            ("add-7-name-taken", add(.nameTaken, address: "192.0.2.7", code: "7F3K-92QM-XD4T")),
            ("add-8-known", add(.connected(Samples.machineList[0], known: true), address: "mini.local")),
            ("control-1-ask", control(UpstreamState())),
            ("control-2-code", control(Samples.pairing(invitation: 581))),
            ("control-3-expired", control(Samples.pairing(invitation: -5))),
            ("control-4-request", control(Samples.pairing(request: true))),
            ("control-5-controlled", control(Samples.pairing(upstream: true))),
            ("control-6-request-chain", control(Samples.pairing(request: true, above: Samples.higher))),
            ("control-7-chain", AnyView(ControlMeView(model: Samples.machinesModel(Samples.pairing(upstream: true, above: Samples.higher), machines: Samples.machineList), now: Samples.now))),
            ("control-8-loop-unknown", control(Samples.pairing(upstream: true, above: nil, reason: Samples.loop))),
            ("control-10-problem", control(Samples.pairing(upstream: true, problem: Samples.portTaken))),
            ("control-9-left", AnyView(ControlMeView(model: left(), now: Samples.now))),
        ]
    }

    private static let now = Date(timeIntervalSince1970: 1_767_604_500)

    private static func ago(_ minutes: Int) -> String {
        now.addingTimeInterval(Double(-minutes * 60)).formatted(.iso8601)
    }

    private static func session(_ name: String, _ title: String, _ state: String, _ minutes: Int, host: String? = nil, question: String? = nil) -> EngineStatus.Session {
        .init(name: name, title: title, agent: "claude", state: state, since: ago(minutes), host: host, question: question)
    }

    private static func menus() -> [(String, AnyView)] {
        let few = [
            session("heron", "Packing list app", "waiting", 12, question: "Which database should it use?"),
            session("otter", "Fix login redirect", "working", 4),
            session("finch", "Update docs", "working", 1, host: "build-box"),
        ]
        var many = [
            session("heron", "Packing list app with a very long title that goes on and on about every single detail", "waiting", 134, question: "Should I delete the old migration files, or keep them around for people upgrading from the first release?"),
            session("wren", "Release notes", "waiting", 0, host: "build-box", question: "Allow running npm publish?"),
        ]
        for index in 1...28 {
            many.append(session("lynx-\(index)", "Refactor module number \(index)", index == 28 ? "starting" : "working", 60 - index * 2))
        }
        let machines = [EngineStatus.MachineState(name: "attic", reachable: false, reason: "connection refused")]
        let asking = Samples.pairing(request: true, above: Samples.higher).request
        let phases: [(String, EnginePhase, Bool)] = [
            ("running", .running(.init(counts: .init(working: 2, needsYou: 1), sessions: few, machines: machines)), false),
            ("controlled", .running(.init(counts: .init(working: 1), sessions: [few[1]], upstream: .init(name: "homeserver", others: []))), false),
            ("chain", .running(.init(counts: .init(idle: 1), upstream: .init(name: "homeserver", owner: "alex@example.com", above: Samples.higher))), false),
            ("loop", .running(.init(counts: .init(idle: 1), upstream: .init(name: "homeserver", reason: Samples.loop))), false),
            ("problems", .running(.init(counts: .init(working: 1), sessions: [few[1]], problems: [
                "The link to other machines does not work: \(Samples.portTaken).",
            ])), false),
            ("request", .running(.init(counts: .init(idle: 2), request: asking)), false),
            ("thirty", .running(.init(counts: .init(working: 28, needsYou: 2, idle: 4), sessions: many)), false),
            ("idle", .running(.init(counts: .init(idle: 1))), false),
            ("finishing", .running(.init(state: .finishing, counts: .init(working: 1), sessions: [few[1]])), false),
            ("starting", .starting, false),
            ("off", .off, false),
            ("approval", .needsApproval, false),
            ("not-set-up", .notSetUp, false),
            ("not-responding", .notResponding, false),
            ("refused", .refused(StartRefusal(reason: "The operation couldn’t be completed. Operation not permitted")), false),
            ("bad-config", .badConfig("invalid switchboard config:\n  peers: [[peers]] is gone: remove it and add each machine with `switchboard add <address>`"), false),
            ("updating", .running(.init(state: .finishing, counts: .init(working: 1), sessions: [few[1]])), true),
            ("conflict", .running(.init(counts: .init(working: 1), sessions: [few[1]], service: false)), false),
        ]
        return phases.map { name, phase, updating in
            ("menu-\(name)", AnyView(MenuView(model: MenuModel(phase: phase, registration: .on, updating: updating, now: now))))
        }
    }

    private static func checks(access: String, signedIn: Bool = true, found: Bool = true) -> EngineChecks {
        EngineChecks(
            config: .init(path: "/Users/alice/.config/switchboard/config.toml"),
            agents: [
                .init(id: "claude", driver: "claude", executable: found ? "/usr/local/bin/claude" : nil, signedIn: signedIn),
                .init(id: "opencode", driver: "acp", executable: found ? "/usr/local/bin/opencode" : nil, signedIn: nil),
            ],
            workspaces: [.init(id: "site", path: "/Users/alice/src/site"), .init(id: "old", path: "/Users/alice/src/old", state: "missing")],
            fullDiskAccess: access
        )
    }

    private static func setups() -> [(String, AnyView)] {
        let running = EnginePhase.running(.init())
        let found = InitResult(
            config: "/Users/alice/.config/switchboard/config.toml",
            agents: [.init(id: "claude", driver: "claude", executable: "/usr/local/bin/claude"), .init(id: "opencode", driver: "acp", executable: "/usr/local/bin/opencode")],
            workspaces: [.init(id: "site", path: "/Users/alice/src/site", state: nil)]
        )
        func view(_ facts: SetupModel.Facts, folders: [String] = [], problem: String? = nil, asked: Bool = false) -> AnyView {
            AnyView(SetupView(model: SetupModel(facts), folders: folders, home: "/Users/alice", problem: problem, askedForDiskAccess: asked))
        }
        return [
            ("setup-1-fresh", view(.init(configExists: false, registration: .off, phase: .notSetUp))),
            ("setup-2-folders", view(.init(configExists: false, registration: .off, phase: .notSetUp), folders: ["/Users/alice/src/site", "/Users/alice/Documents/a-rather-long-folder-name/with/several/levels/inside/project"])),
            ("setup-3-no-agent", view(.init(configExists: false, registration: .off, phase: .notSetUp), folders: ["/Users/alice/src/site"], problem: "No agent was found. Install Claude Code or OpenCode, then try again.")),
            ("setup-4-turn-on", view(.init(configExists: true, registration: .off, phase: .off, found: found))),
            ("setup-5-approval", view(.init(configExists: true, registration: .needsApproval, phase: .needsApproval))),
            ("setup-6-starting", view(.init(configExists: true, registration: .on, phase: .starting))),
            ("setup-7-sign-in", view(.init(configExists: true, registration: .on, phase: running, checks: checks(access: "missing", signedIn: false)))),
            ("setup-8-ready", view(.init(configExists: true, registration: .on, phase: running, checks: checks(access: "missing")), asked: true)),
            ("setup-9-all-done", view(.init(configExists: true, registration: .on, phase: running, checks: checks(access: "granted")))),
            ("setup-10-other-engine", view(.init(configExists: true, registration: .off, phase: running, checks: checks(access: "missing")))),
            ("setup-11-conflict", view(.init(configExists: true, registration: .on, phase: .running(.init(service: false))))),
        ]
    }

    private static func settings() -> [(String, AnyView)] {
        let lines = SetupModel(.init(configExists: true, registration: .on, phase: .running(.init()), checks: checks(access: "granted", signedIn: false))).agentLines
        func machines(_ state: UpstreamState, _ list: [Machine]) -> AnyView {
            AnyView(SettingsView(background: .on, atLogin: .on, access: .granted, agents: lines, hasConfig: true, appVersion: "1.0.0",
                                 machines: MachinesSettings(model: Samples.machinesModel(state, machines: list)), tab: .machines))
        }
        return [
            ("settings-machines", machines(Samples.pairing(upstream: true), Samples.machineList)),
            ("settings-machines-chain", machines(Samples.pairing(upstream: true, above: Samples.higher), Samples.machineList)),
            ("settings-machines-siblings", machines(Samples.pairing(upstream: true, others: Samples.siblings.map { ["name": $0.name, "online": $0.online] }), [])),
            ("settings-machines-siblings-unknown", machines(Samples.pairing(upstream: true, others: nil), [])),
            ("settings-machines-problem", machines(Samples.pairing(problem: Samples.portTaken), [])),
            ("settings-machines-none", machines(UpstreamState(), [])),
            ("settings-machines-request", machines(Samples.pairing(request: true), [])),
            ("settings-on", AnyView(SettingsView(background: .on, atLogin: .on, access: .granted, agents: lines, hasConfig: true, appVersion: "1.0.0", engineVersion: "1.0.0",
                                             machines: MachinesSettings(model: Samples.machinesModel())))),
            ("settings-off", AnyView(SettingsView(background: .off, atLogin: .off, access: .unknown, agents: [], hasConfig: true, appVersion: "1.0.0"))),
            ("settings-approval", AnyView(SettingsView(background: .needsApproval, atLogin: .off, access: .missing, agents: [], hasConfig: false, appVersion: "1.0.0"))),
        ]
    }

    /// Draws in a window that is never ordered in. Without a size, the view takes the size of its content.
    private static func draw(_ view: AnyView, size: NSSize? = nil, _ appearance: NSAppearance.Name, to file: URL) {
        let root = view
            .background(Color(nsColor: .windowBackgroundColor))
            .environment(\.controlActiveState, .key)
        let host = NSHostingView(rootView: root)
        if size != nil { host.sizingOptions = [] }
        let window = NSWindow(contentRect: NSRect(origin: .zero, size: size ?? NSSize(width: 100, height: 100)), styleMask: .borderless, backing: .buffered, defer: false)
        window.appearance = NSAppearance(named: appearance)
        window.contentView = host
        window.setContentSize(size ?? host.fittingSize)
        host.layoutSubtreeIfNeeded()
        RunLoop.current.run(until: Date().addingTimeInterval(0.25))
        window.setContentSize(size ?? host.fittingSize)
        host.layoutSubtreeIfNeeded()
        if let bitmap = host.bitmapImageRepForCachingDisplay(in: host.bounds) {
            host.cacheDisplay(in: host.bounds, to: bitmap)
            try? bitmap.representation(using: .png, properties: [:])?.write(to: file)
        }
        precondition(!window.isVisible, "a snapshot window reached the screen")
        window.contentView = nil
    }

    private static func icons(to folder: URL) {
        for badge in [false, true] {
            for (size, pixels) in [("18pt-2x", 36), ("large", 144)] {
                guard let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: pixels, pixelsHigh: pixels, bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0),
                      let context = NSGraphicsContext(bitmapImageRep: bitmap) else { continue }
                NSGraphicsContext.saveGraphicsState()
                NSGraphicsContext.current = context
                let rect = NSRect(x: 0, y: 0, width: pixels, height: pixels)
                Glyph.menuBar(badge: badge).draw(in: rect)
                NSColor.white.setFill()
                rect.fill(using: .destinationOver)
                NSGraphicsContext.restoreGraphicsState()
                let name = "icon\(badge ? "-needs-you" : "")-\(size).png"
                try? bitmap.representation(using: .png, properties: [:])?.write(to: folder.appending(path: name))
            }
        }
    }
}
#endif
