import ServiceManagement
import SwiftUI
import SwitchboardKit

@main
struct SwitchboardApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate

    var body: some Scene {
        MenuBarExtra {
            MenuRoot(controller: delegate)
        } label: {
            MenuIcon(model: delegate.model)
        }
        .menuBarExtraStyle(.window)
    }
}

private struct MenuIcon: View {
    let model: AppModel

    var body: some View {
        Image(nsImage: Glyph.menuBar(badge: model.needsYou > 0))
            .accessibilityLabel(model.needsYou > 0 ? "Switchboard, \(Format.needsYou(model.needsYou))" : "Switchboard")
    }
}

private struct MenuRoot: View {
    let controller: AppDelegate

    var body: some View {
        let model = controller.model
        MenuView(model: model.menu, problem: model.problem, actions: MenuActions(
            primary: { primary in
                switch primary {
                case .setUp: controller.showSetup()
                case .turnOn: model.turnOn()
                case .loginItems: SMAppService.openSystemSettingsLoginItems()
                case .showLogs: controller.showLogs()
                }
            },
            openDashboard: { if let url = model.menu.dashboard { NSWorkspace.shared.open(url) } },
            restart: { Task { await model.restart() } },
            settings: { controller.showSettings() },
            quit: { NSApp.terminate(nil) }
        ))
        .background(VisibilityReader { model.setMenuVisible($0) })
    }
}

/// Reports whether the window holding this view is on screen, so a closed menu is never redrawn.
private struct VisibilityReader: NSViewRepresentable {
    let onChange: (Bool) -> Void

    func makeNSView(context: Context) -> Probe { Probe(onChange) }

    func updateNSView(_ view: Probe, context: Context) {}

    final class Probe: NSView {
        private let onChange: (Bool) -> Void
        private var visible = false

        init(_ onChange: @escaping (Bool) -> Void) {
            self.onChange = onChange
            super.init(frame: .zero)
        }

        required init?(coder: NSCoder) { nil }

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            NotificationCenter.default.removeObserver(self)
            guard let window else { return report(false) }
            for name in [NSWindow.didChangeOcclusionStateNotification, NSWindow.didBecomeKeyNotification, NSWindow.didResignKeyNotification] {
                NotificationCenter.default.addObserver(self, selector: #selector(changed), name: name, object: window)
            }
            changed()
        }

        @objc private func changed() {
            report(window.map { $0.isKeyWindow || $0.occlusionState.contains(.visible) } ?? false)
        }

        private func report(_ now: Bool) {
            guard now != visible else { return }
            visible = now
            DispatchQueue.main.async { [onChange] in onChange(now) }
        }
    }
}
