#if DEBUG
import SwiftUI
import SwitchboardKit

/// `Switchboard --snapshot <folder>` draws every screen in every state to PNG and quits.
@MainActor
enum Snapshots {
    static func runIfAsked() -> Bool {
        let arguments = CommandLine.arguments
        guard let index = arguments.firstIndex(of: "--snapshot"), arguments.count > index + 1 else { return false }
        let folder = URL(filePath: arguments[index + 1])
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        for (suffix, appearance) in [("light", NSAppearance.Name.aqua), ("dark", .darkAqua)] {
            for (name, view) in screens() {
                draw(view, appearance, to: folder.appending(path: "\(name)-\(suffix).png"))
            }
        }
        icons(to: folder)
        NSApp.terminate(nil)
        return true
    }

    /// `Switchboard --windows` opens every window for real, off screen, and fails when one never stops laying itself out.
    static func openWindowsIfAsked() -> Bool {
        guard CommandLine.arguments.contains("--windows") else { return false }
        var busy: [String] = []
        for (name, view) in setups() + settings() {
            let window = NSWindow.fitting(title: name, content: view)
            window.setFrameOrigin(NSPoint(x: -20_000, y: -20_000))
            window.orderFrontRegardless()
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
            let before = clock()
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
            let used = Double(clock() - before) / Double(CLOCKS_PER_SEC)
            print(name, window.frame.size, String(format: "%.2f", used))
            if used > 0.25 { busy.append(name) }
            window.orderOut(nil)
        }
        let resizes = followsItsContent()
        print(busy.isEmpty ? "all settle" : "never settles: \(busy.joined(separator: ", "))")
        print(resizes ? "the window follows its content" : "the window does not follow its content")
        exit(busy.isEmpty && resizes ? 0 : 1)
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
        menus() + setups() + settings()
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
        let url = "http://127.0.0.1:8787/dashboard"
        let peers = [EngineStatus.Peer(id: "attic", reachable: false, reason: "connection refused")]
        let phases: [(String, EnginePhase, Bool)] = [
            ("running", .running(.init(dashboardUrl: url, counts: .init(working: 2, needsYou: 1), sessions: few, peers: peers)), false),
            ("thirty", .running(.init(dashboardUrl: url, counts: .init(working: 28, needsYou: 2, idle: 4), sessions: many)), false),
            ("idle", .running(.init(counts: .init(idle: 1))), false),
            ("finishing", .running(.init(state: .finishing, dashboardUrl: url, counts: .init(working: 1), sessions: [few[1]])), false),
            ("starting", .starting, false),
            ("off", .off, false),
            ("approval", .needsApproval, false),
            ("not-set-up", .notSetUp, false),
            ("not-responding", .notResponding, false),
            ("updating", .running(.init(state: .finishing, counts: .init(working: 1), sessions: [few[1]])), true),
            ("conflict", .running(.init(dashboardUrl: url, counts: .init(working: 1), sessions: [few[1]], service: false)), false),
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
        return [
            ("settings-on", AnyView(SettingsView(background: .on, atLogin: .on, access: .granted, agents: lines, hasConfig: true, appVersion: "1.0.0", engineVersion: "1.0.0"))),
            ("settings-off", AnyView(SettingsView(background: .off, atLogin: .off, access: .unknown, agents: [], hasConfig: true, appVersion: "1.0.0"))),
            ("settings-approval", AnyView(SettingsView(background: .needsApproval, atLogin: .off, access: .missing, agents: [], hasConfig: false, appVersion: "1.0.0"))),
        ]
    }

    private static func draw(_ view: AnyView, _ appearance: NSAppearance.Name, to file: URL) {
        let root = view
            .background(Color(nsColor: .windowBackgroundColor))
            .environment(\.controlActiveState, .key)
        let host = NSHostingView(rootView: root)
        let window = NSWindow(contentRect: NSRect(x: -20_000, y: -20_000, width: 100, height: 100), styleMask: .borderless, backing: .buffered, defer: false)
        window.appearance = NSAppearance(named: appearance)
        window.contentView = host
        window.setContentSize(host.fittingSize)
        window.orderFrontRegardless()
        RunLoop.current.run(until: Date().addingTimeInterval(0.25))
        window.setContentSize(host.fittingSize)
        host.layoutSubtreeIfNeeded()
        if let bitmap = host.bitmapImageRepForCachingDisplay(in: host.bounds) {
            host.cacheDisplay(in: host.bounds, to: bitmap)
            try? bitmap.representation(using: .png, properties: [:])?.write(to: file)
        }
        window.orderOut(nil)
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
