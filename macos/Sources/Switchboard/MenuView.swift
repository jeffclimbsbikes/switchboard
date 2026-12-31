import SwiftUI
import SwitchboardKit

struct MenuActions {
    var primary: (MenuModel.Primary) -> Void = { _ in }
    var openDashboard: () -> Void = {}
    var restart: () -> Void = {}
    var settings: () -> Void = {}
    var quit: () -> Void = {}
}

struct MenuView: View {
    let model: MenuModel
    var problem: String?
    var actions = MenuActions()

    private static let listLimit: CGFloat = 360

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            header
            if let notice = model.notice { banner(notice) }
            if let problem { banner(problem) }
            if !model.rows.isEmpty {
                separator
                list
            }
            if !model.peers.isEmpty {
                separator
                ForEach(model.peers, id: \.self) { peer in
                    Label(peer, systemImage: "exclamationmark.triangle")
                        .font(.callout)
                        .foregroundStyle(.secondary)
                        .lineLimit(2)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 2)
                }
            }
            separator
            commands
        }
        .padding(6)
        .frame(width: 360)
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 7) {
                Image(systemName: toneSymbol)
                    .font(.system(size: 10))
                    .foregroundStyle(toneColor)
                    .frame(width: 12)
                    .accessibilityHidden(true)
                Text("Switchboard · \(model.headline)").font(.headline)
            }
            if let summary = model.summary {
                Text(summary)
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.leading, 19)
            }
        }
        .padding(.horizontal, 10)
        .padding(.top, 6)
        .padding(.bottom, 2)
        .accessibilityElement(children: .combine)
    }

    private var toneSymbol: String {
        switch model.tone {
        case .good: "circle.fill"
        case .busy: "circle.dotted"
        case .attention: "exclamationmark.circle.fill"
        case .off: "circle"
        }
    }

    private var toneColor: Color {
        switch model.tone {
        case .good: .green
        case .busy, .off: .secondary
        case .attention: .attention
        }
    }

    private func banner(_ text: String) -> some View {
        Text(text)
            .font(.callout)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(8)
            .background(Color.primary.opacity(0.06), in: RoundedRectangle(cornerRadius: 6))
            .padding(.horizontal, 4)
            .padding(.top, 4)
    }

    private var separator: some View {
        Divider().padding(.horizontal, 10).padding(.vertical, 5)
    }

    @ViewBuilder private var list: some View {
        let height = model.rows.reduce(CGFloat(0)) { total, row in
            total + 26 + (row.question == nil ? 0 : 32) + (row.host == nil ? 0 : 14)
        }
        let rows = VStack(spacing: 0) {
            ForEach(model.rows) { SessionRow(row: $0) }
        }
        if height > Self.listLimit {
            ScrollView { rows }.frame(height: Self.listLimit)
        } else {
            rows
        }
    }

    @ViewBuilder private var commands: some View {
        if let primary = model.primary {
            MenuItem(title: title(of: primary)) { actions.primary(primary) }
        }
        if model.primary == nil {
            MenuItem(title: "Open Dashboard", action: actions.openDashboard)
                .disabled(model.dashboard == nil)
            MenuItem(title: "Restart Engine", action: actions.restart)
                .disabled(!model.canRestart)
        }
        MenuItem(title: "Settings…", keys: "⌘,", action: actions.settings)
            .keyboardShortcut(",", modifiers: .command)
        separator
        MenuItem(title: "Quit Menu Bar App", keys: "⌘Q", caption: "sessions keep running", action: actions.quit)
            .keyboardShortcut("q", modifiers: .command)
    }

    private func title(of primary: MenuModel.Primary) -> String {
        switch primary {
        case .setUp: "Set Up Switchboard…"
        case .turnOn: "Turn On"
        case .loginItems: "Open Login Items…"
        case .showLogs: "Show Logs"
        }
    }
}

private struct SessionRow: View {
    let row: MenuModel.Row

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(row.name)
                .fontWeight(.semibold)
                .lineLimit(1)
                .frame(width: 64, alignment: .leading)
            VStack(alignment: .leading, spacing: 1) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(row.title).lineLimit(1).truncationMode(.tail)
                    Spacer(minLength: 4)
                    state
                }
                if let question = row.question {
                    Text(question).font(.callout).foregroundStyle(.secondary).lineLimit(2)
                        .fixedSize(horizontal: false, vertical: true)
                }
                if let host = row.host {
                    Text("on \(host)").font(.caption).foregroundStyle(.secondary).lineLimit(1)
                }
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 4)
        .help(row.title)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(row.spoken)
    }

    @ViewBuilder private var state: some View {
        let text = Text(row.stateText).font(.callout).monospacedDigit().lineLimit(1)
        if row.needsYou {
            text.fontWeight(.semibold)
                .foregroundStyle(Color.attention)
                .padding(.horizontal, 7)
                .background(Color.orange.opacity(0.18), in: Capsule())
                .fixedSize()
        } else {
            text.foregroundStyle(.secondary).fixedSize()
        }
    }
}

private struct MenuItem: View {
    let title: String
    var keys: String?
    var caption: String?
    let action: () -> Void

    @Environment(\.isEnabled) private var enabled
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            HStack(alignment: .firstTextBaseline) {
                VStack(alignment: .leading, spacing: 1) {
                    Text(title)
                    if let caption {
                        Text(caption).font(.caption).opacity(0.7)
                    }
                }
                Spacer()
                if let keys {
                    Text(keys).opacity(0.55).accessibilityHidden(true)
                }
            }
            .foregroundStyle(highlighted ? AnyShapeStyle(.white) : AnyShapeStyle(enabled ? .primary : .tertiary))
            .padding(.horizontal, 10)
            .padding(.vertical, 4)
            .contentShape(Rectangle())
            .background(highlighted ? Color.accentColor : .clear, in: RoundedRectangle(cornerRadius: 5))
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
    }

    private var highlighted: Bool { hovering && enabled }
}
