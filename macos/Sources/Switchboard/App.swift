import ServiceManagement
import SwiftUI
import SwitchboardKit

@main
enum Entry {
    static func main() {
        #if DEBUG
        // Before the app and its menu bar item exist, so that drawing the screens shows nothing.
        Snapshots.runIfAsked()
        #endif
        SwitchboardApp.main()
    }
}

struct SwitchboardApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate

    var body: some Scene {
        MenuBarExtra {
            MenuRoot(controller: delegate)
        } label: {
            MenuIcon(model: delegate.model)
        }
        .menuBarExtraStyle(.window)
        // The menu bar of an app without a Dock icon is not seen, but its shortcuts work in our windows.
        .commands {
            CommandGroup(replacing: .appSettings) {
                Button("Settings…") { delegate.showSettings() }.keyboardShortcut(",")
            }
            CommandGroup(replacing: .saveItem) {
                Button("Close Window") { NSApp.keyWindow?.performClose(nil) }.keyboardShortcut("w")
            }
        }
    }
}

private struct MenuIcon: View {
    let model: AppModel

    private var label: String {
        if let request = model.request { return "Switchboard, \(request.name) asks to control this Mac" }
        return model.needsYou > 0 ? "Switchboard, \(Format.needsYou(model.needsYou))" : "Switchboard"
    }

    var body: some View {
        Image(nsImage: Glyph.menuBar(badge: model.needsYou > 0 || model.request != nil))
            .accessibilityLabel(label)
    }
}

private struct MenuRoot: View {
    let controller: AppDelegate

    var body: some View {
        let model = controller.model
        MenuView(model: model.menu, problem: model.problem, actions: MenuActions(
            primary: { primary in closing { controller.perform(primary) } },
            openDashboard: { closing(controller.showDashboard) },
            restart: { Task { await model.restart() } },
            review: { closing { controller.showControlMe(invite: false) } },
            settings: { closing { controller.showSettings() } },
            quit: { NSApp.terminate(nil) }
        ))
        .background(VisibilityReader { model.setMenuVisible($0) })
    }

    private func closing(_ then: () -> Void) {
        MenuBar.close()
        then()
    }
}

@MainActor
enum MenuBar {
    /// The status item's button. SwiftUI gives no way to close a window style menu, so it is clicked again:
    /// ordering the panel out instead would leave the item highlighted and needing two clicks.
    static var button: NSStatusBarButton? {
        func find(_ view: NSView) -> NSStatusBarButton? {
            (view as? NSStatusBarButton) ?? view.subviews.lazy.compactMap(find).first
        }
        return NSApp.windows.lazy.compactMap { $0.contentView.flatMap(find) }.first
    }

    static var panel: NSWindow? {
        NSApp.windows.first { $0.isVisible && $0.className.contains("MenuBarExtraWindow") }
    }

    static func close() {
        if panel != nil { button?.performClick(nil) }
        panel?.orderOut(nil)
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
