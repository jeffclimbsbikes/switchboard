import ServiceManagement
import SwiftUI
import SwitchboardKit

@MainActor
@Observable
final class WindowState {
    var askedForDiskAccess = false
}

extension NSWindow {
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
    private var setupWindow: NSWindow?
    private var settingsWindow: NSWindow?
    private var accessWatch: Task<Void, Never>?

    override init() {
        let home = ProcessInfo.processInfo.environment["HOME"] ?? NSHomeDirectory()
        log = URL(filePath: home).appending(path: "Library/Logs/Switchboard/engine.log")
        let launcher = Bundle.main.bundleURL.appending(path: "Contents/MacOS/switchboard-engine")
        model = AppModel(.init(
            cli: EngineCLI(executable: launcher),
            engine: ServiceItem.engine(),
            menuBarApp: ServiceItem.menuBarApp(),
            defaults: .standard,
            appVersion: Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String
        ))
        super.init()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        #if DEBUG
        if Snapshots.runIfAsked() || Snapshots.openWindowsIfAsked() { return }
        #endif
        Task {
            await model.start()
            if model.needsSetup { showSetup() }
        }
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        if model.needsSetup { showSetup() } else { showSettings() }
        return false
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
            problem: model.problem,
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
            )
        )
    }
}
