import ServiceManagement
import SwiftUI
import SwitchboardKit

@MainActor
@Observable
final class WindowState {
    var askedForDiskAccess = false
}

extension NSWindow {
    /// A window the person sizes, with the sidebar reaching to the top.
    static func resizable(title: String, content: some View, size: NSSize) -> NSWindow {
        let host = NSHostingController(rootView: content)
        host.sizingOptions = []
        host.sceneBridgingOptions = [.toolbars]
        let window = NSWindow(contentViewController: host)
        window.title = title
        window.styleMask = [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView]
        window.toolbarStyle = .unified
        window.titleVisibility = .hidden
        window.isReleasedWhenClosed = false
        window.setContentSize(size)
        window.contentMinSize = NSSize(width: 940, height: 580)
        return window
    }

    /// A window that takes the size of its content.
    static func fitting(title: String, content: some View) -> NSWindow {
        let host = NSHostingController(rootView: content)
        // With .preferredContentSize a grouped Form and its window resize each other until AppKit ends the app.
        host.sizingOptions = .intrinsicContentSize
        let window = NSWindow(contentViewController: host)
        window.title = title
        window.styleMask = [.titled, .closable, .miniaturizable]
        window.isReleasedWhenClosed = false
        return window
    }
}

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    let model: AppModel
    private let windowState = WindowState()
    private let log: URL
    private let started = ContinuousClock.now
    private var setupWindow: NSWindow?
    private var settingsWindow: NSWindow?
    private var dashboardWindow: NSWindow?
    private var addWindow: NSWindow?
    private var controlWindow: NSWindow?
    private var dashboard: DashboardModel?
    private(set) var machines: MachinesModel!
    private var accessWatch: Task<Void, Never>?

    override init() {
        let home = ProcessInfo.processInfo.environment["HOME"] ?? NSHomeDirectory()
        log = URL(filePath: home).appending(path: "Library/Logs/Switchboard/engine.log")
        let engine = Bundle.main.bundleURL.appending(path: "Contents/Helpers/switchboard")
        model = AppModel(.init(
            cli: EngineCLI(executable: engine),
            engine: ServiceItem.engine(),
            menuBarApp: ServiceItem.menuBarApp(),
            defaults: .standard,
            appVersion: Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String
        ))
        super.init()
        machines = MachinesModel { [model] in model.paths.map { ControlClient(socket: $0.socket) } }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        #if DEBUG
        if Snapshots.openWindowsIfAsked() { return }
        #endif
        if isOnReadOnlyVolume { return askToMove() }
        Task {
            await model.start()
            if model.needsSetup { showSetup() }
        }
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        if model.needsSetup { showSetup() } else if !isFreshFromHomebrew { showDashboard() }
        return false
    }

    /// The cask opens the app, and after an upgrade Homebrew does it once more: not a person asking for a window.
    private var isFreshFromHomebrew: Bool {
        CommandLine.arguments.contains("--installed") && started.duration(to: .now) < .seconds(5)
    }

    /// The disk image, or the read-only copy macOS runs a downloaded app from. An engine registered from there is
    /// gone once the image is ejected.
    private var isOnReadOnlyVolume: Bool {
        (try? Bundle.main.bundleURL.resourceValues(forKeys: [.volumeIsReadOnlyKey]))?.volumeIsReadOnly == true
    }

    private func askToMove() {
        let alert = NSAlert()
        alert.messageText = "Move Switchboard to your Applications folder"
        alert.informativeText = "Drag it there from the disk image, then open it from Applications. Run from here, it would stop working once the image is ejected."
        alert.addButton(withTitle: "Quit")
        NSApp.activate()
        alert.runModal()
        NSApp.terminate(nil)
    }

    func showSetup() {
        if setupWindow == nil {
            setupWindow = window(title: "Set up Switchboard", content: SetupRoot(controller: self, state: windowState))
        }
        present(setupWindow)
    }

    func showSettings() {
        if settingsWindow == nil {
            settingsWindow = window(title: "Switchboard Settings", content: SettingsRoot(controller: self))
        }
        present(settingsWindow)
    }

    func perform(_ primary: MenuModel.Primary) {
        switch primary {
        case .setUp: showSetup()
        case .turnOn, .tryAgain: model.turnOn()
        case .loginItems: SMAppService.openSystemSettingsLoginItems()
        case .openConfig: openConfig()
        case .showLogs: showLogs()
        }
    }

    func showDashboard() {
        if dashboardWindow == nil {
            let dashboard = DashboardModel { [model] in model.paths.map { ControlClient(socket: $0.socket) } }
            let window = NSWindow.resizable(title: "Switchboard", content: DashboardRoot(controller: self, dashboard: dashboard), size: NSSize(width: 1120, height: 720))
            window.delegate = self
            window.center()
            window.setFrameAutosaveName("Dashboard")
            (self.dashboard, dashboardWindow) = (dashboard, window)
            dashboard.start()
        }
        present(dashboardWindow)
    }

    func showAddMachine() {
        if addWindow == nil {
            machines.stopAdding()
            addWindow = window(title: "Control Another Machine", content: AddMachineView(model: machines) { [weak self] in self?.addWindow?.close() })
        }
        present(addWindow)
    }

    /// `invite` shows a code at once, for someone who asked for exactly that.
    func showControlMe(invite: Bool) {
        if controlWindow == nil {
            controlWindow = window(title: "Who Controls This Mac", content: ControlMeRoot(controller: self, invite: invite))
        }
        present(controlWindow)
    }

    func closeControlMe() { controlWindow?.close() }

    private func window(title: String, content: some View) -> NSWindow {
        let window = NSWindow.fitting(title: title, content: content)
        window.delegate = self
        window.center()
        return window
    }

    private func present(_ window: NSWindow?) {
        // A menu bar app is not brought forward when it is opened, and plain activate() is only a request: without
        // this the window opens behind whatever is in front, as if nothing had happened.
        NSApp.activate(ignoringOtherApps: true)
        window?.makeKeyAndOrderFront(nil)
        window?.orderFrontRegardless()
    }

    func windowDidBecomeKey(_ notification: Notification) {
        Task { await model.refresh() }
    }

    func windowWillClose(_ notification: Notification) {
        let closing = notification.object as? NSWindow
        closing?.contentViewController = nil
        if closing === setupWindow { setupWindow = nil }
        if closing === settingsWindow { settingsWindow = nil }
        if closing === addWindow {
            addWindow = nil
            machines.stopAdding()
        }
        if closing === controlWindow {
            controlWindow = nil
            Task { await machines.withdraw() }
        }
        if closing === dashboardWindow {
            dashboard?.stop()
            (dashboard, dashboardWindow) = (nil, nil)
        }
        if setupWindow == nil && settingsWindow == nil { accessWatch?.cancel() }
    }

    func closeSetup() { setupWindow?.close() }

    /// macOS sends nothing when access is granted, so ask the engine while the person is off granting it.
    func openDiskAccess() {
        windowState.askedForDiskAccess = true
        if let url = URL(string: "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_AllFiles") {
            NSWorkspace.shared.open(url)
        }
        accessWatch?.cancel()
        accessWatch = Task {
            for _ in 0..<150 where !Task.isCancelled && model.checks?.diskAccess != .granted {
                try? await Task.sleep(for: .seconds(2))
                await model.loadChecks()
            }
        }
    }

    func chooseFolders() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = true
        panel.canCreateDirectories = true
        panel.prompt = "Add"
        panel.message = "Choose the folders agents may work in."
        guard panel.runModal() == .OK else { return }
        for url in panel.urls where !model.folders.contains(url.path(percentEncoded: false)) {
            model.folders.append(url.path(percentEncoded: false))
        }
    }

    func openConfig() {
        guard let path = model.paths?.config else { return }
        let file = URL(filePath: path)
        if NSWorkspace.shared.urlForApplication(toOpen: file) != nil, NSWorkspace.shared.open(file) { return }
        if let editor = NSWorkspace.shared.urlForApplication(withBundleIdentifier: "com.apple.TextEdit") {
            NSWorkspace.shared.open([file], withApplicationAt: editor, configuration: NSWorkspace.OpenConfiguration())
        }
    }

    func showLogs() {
        if FileManager.default.fileExists(atPath: log.path) {
            NSWorkspace.shared.activateFileViewerSelecting([log])
        } else {
            let folder = log.deletingLastPathComponent()
            try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            NSWorkspace.shared.open(folder)
        }
    }
}

private struct SetupRoot: View {
    let controller: AppDelegate
    let state: WindowState

    var body: some View {
        let model = controller.model
        SetupView(
            model: model.setup,
            folders: model.folders,
            problem: model.problem,
            busy: model.busy,
            askedForDiskAccess: state.askedForDiskAccess,
            actions: SetupActions(
                addFolders: controller.chooseFolders,
                removeFolder: { path in model.folders.removeAll { $0 == path } },
                createConfig: { Task { await model.createConfig() } },
                turnOn: { Task { await model.turnOnFromSetup() } },
                loginItems: { SMAppService.openSystemSettingsLoginItems() },
                diskAccess: controller.openDiskAccess,
                restart: { Task { await model.restart() } },
                checkAgain: { Task { await model.refresh() } },
                showLogs: controller.showLogs,
                openConfig: controller.openConfig,
                controlAnother: controller.showAddMachine,
                beControlled: { controller.showControlMe(invite: true) },
                done: controller.closeSetup
            )
        )
    }
}

private struct SettingsRoot: View {
    let controller: AppDelegate

    var body: some View {
        let model = controller.model
        let setup = model.setup
        SettingsView(
            background: model.registration,
            atLogin: model.menuBarAppRegistration,
            access: setup.access,
            agents: setup.agentLines,
            hasConfig: model.paths?.configExists == true,
            appVersion: Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "dev",
            engineVersion: model.engineVersion,
            problem: model.problem ?? setup.startProblem,
            actions: SettingsActions(
                setBackground: { on in
                    if on { model.turnOn() } else { Task { await model.turnOff() } }
                },
                setAtLogin: { on in Task { await model.setMenuBarAppAtLogin(on) } },
                diskAccess: controller.openDiskAccess,
                loginItems: { SMAppService.openSystemSettingsLoginItems() },
                openConfig: controller.openConfig,
                showLogs: controller.showLogs,
                setUp: controller.showSetup
            ),
            machines: MachinesSettings(model: controller.machines, controlAnother: controller.showAddMachine,
                                       beControlled: { controller.showControlMe(invite: controller.machines.upstream.upstream == nil && controller.machines.upstream.request == nil) })
        )
        .task { await controller.machines.watch() }
    }
}

private struct DashboardRoot: View {
    let controller: AppDelegate
    let dashboard: DashboardModel

    var body: some View {
        let model = controller.model
        DashboardView(
            model: dashboard,
            engine: MenuModel(phase: model.phase, registration: model.registration),
            actions: DashboardActions(controlAnother: controller.showAddMachine, primary: controller.perform)
        )
    }
}

private struct ControlMeRoot: View {
    let controller: AppDelegate
    let invite: Bool

    var body: some View {
        ControlMeView(model: controller.machines, done: controller.closeControlMe)
            .task {
                await controller.machines.load()
                let state = controller.machines.upstream
                if invite && state.upstream == nil && state.request == nil { await controller.machines.invite() }
                await controller.machines.watch()
            }
    }
}
