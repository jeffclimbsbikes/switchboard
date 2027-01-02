import SwiftUI
import SwitchboardKit

/// What the dashboard asks the app to do.
struct DashboardActions {
    var controlAnother: () -> Void = {}
    var primary: (MenuModel.Primary) -> Void = { _ in }
}

struct DashboardView: View {
    @Bindable var model: DashboardModel
    /// Why there is no engine, when there is none.
    var engine: MenuModel
    var now: Date?
    var actions = DashboardActions()
    /// Off for snapshots: the split view's sidebar material is only drawn for a window on screen.
    var splits = true

    var body: some View {
        if splits {
            NavigationSplitView {
                sidebar.navigationSplitViewColumnWidth(min: 232, ideal: 232, max: 300)
            } detail: {
                detail.frame(minWidth: 600, minHeight: 460)
            }
        } else {
            HStack(spacing: 0) {
                sidebar.scrollContentBackground(.hidden).frame(width: 232).background(Color.primary.opacity(0.035))
                Divider()
                detail.frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
    }

    private var sidebar: some View {
        List(selection: Binding<DashboardModel.Place?>(get: { model.place }, set: { if let place = $0 { model.place = place } })) {
            Label("Sessions", systemImage: "bubble.left.and.text.bubble.right")
                .badge(model.needsYouCount)
                .tag(DashboardModel.Place.all)
            Label("Agents & Models", systemImage: "cpu").tag(DashboardModel.Place.agents)
            Label("Usage", systemImage: "gauge.with.dots.needle.50percent").tag(DashboardModel.Place.usage)
            SwiftUI.Section("Machines") {
                ForEach(model.tree) { node in
                    if node.above || node.beside {
                        machine(node).selectionDisabled()
                    } else {
                        machine(node).tag(node.place)
                    }
                }
                if let unknown = model.othersUnknown {
                    Text(unknown).font(.caption).foregroundStyle(.secondary).lineLimit(2).padding(.leading, 12).selectionDisabled()
                }
            }
        }
        .listStyle(.sidebar)
        .safeAreaInset(edge: .bottom, spacing: 0) {
            Button(action: actions.controlAnother) {
                Label("Control Another Machine…", systemImage: "plus")
                    .lineLimit(1)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .foregroundStyle(.secondary)
            .padding(.horizontal, 16)
            .padding(.vertical, 10)
            .disabled(model.link != .up)
        }
    }

    private func machine(_ node: DashboardModel.Node) -> some View {
        HStack(spacing: 7) {
            Image(systemName: symbol(node))
                .foregroundStyle(node.online ? .secondary : .tertiary)
                .frame(width: 18)
            VStack(alignment: .leading, spacing: 0) {
                Text(node.shortName).lineLimit(1).truncationMode(.middle).help(node.name).foregroundStyle(node.online ? .primary : .secondary)
                Text(node.caption).font(.caption).foregroundStyle(.secondary).lineLimit(1).help(node.caption)
            }
            Spacer(minLength: 0)
            Circle()
                .fill(node.online ? Color.green : .clear)
                .overlay(Circle().strokeBorder(node.online ? Color.green : Color.secondary, lineWidth: 1))
                .frame(width: 7, height: 7)
                .accessibilityLabel(node.online ? "online" : "offline")
        }
        .padding(.leading, CGFloat(min(node.depth, 6)) * 12)
        .padding(.vertical, 2)
        .accessibilityElement(children: .combine)
        .accessibilityLabel("\(node.name), \(node.caption), \(node.online ? "online" : "offline")")
    }

    private func symbol(_ node: DashboardModel.Node) -> String {
        if node.above { return "arrow.down.circle" }
        return node.place == .machine(nil) ? "laptopcomputer" : "desktopcomputer"
    }

    @ViewBuilder private var detail: some View {
        if model.link == .down {
            engineOff
        } else if model.snapshot == nil {
            Placeholder(symbol: nil, title: "Loading sessions…")
        } else {
            switch model.place {
            case .agents: AgentsView(snapshot: model.snapshot!)
            case .usage: UsageView(usage: model.snapshot?.usage, now: now)
            case .all, .machine: sessions
            }
        }
    }

    private var engineOff: some View {
        let title = switch engine.primary {
        case .setUp: "Switchboard is not set up"
        case .turnOn: "Switchboard is off"
        case .loginItems: "Switchboard needs your approval"
        case .tryAgain: "The engine has not started"
        case .openConfig: "The engine can’t start"
        case .showLogs: "The engine is not answering"
        case nil: "Waiting for the engine…"
        }
        return Placeholder(symbol: engine.primary == nil ? nil : "powerplug", title: title, message: engine.summary) {
            if let primary = engine.primary {
                Button(primary.title) { actions.primary(primary) }.buttonStyle(.borderedProminent)
            }
        }
    }

    private var sessions: some View {
        HStack(spacing: 0) {
            SessionList(model: model, now: now).frame(width: 276)
            Divider()
            ConversationView(model: model, now: now).frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }
}

extension MenuModel.Primary {
    var title: String {
        switch self {
        case .setUp: "Set Up Switchboard…"
        case .turnOn: "Turn On"
        case .loginItems: "Open Login Items…"
        case .tryAgain: "Try Again"
        case .openConfig: "Open Config File"
        case .showLogs: "Show Logs"
        }
    }
}

struct SessionList: View {
    @Bindable var model: DashboardModel
    var now: Date?
    @FocusState private var searching: Bool

    var body: some View {
        VStack(spacing: 0) {
            search
            if case .machine(let name?) = model.place, !model.reachable(name) {
                Label("\(name) is not answering. What you see is the last it said.", systemImage: "wifi.slash")
                    .font(.callout)
                    .foregroundStyle(Color.attention)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 14)
                    .padding(.bottom, 8)
            }
            if model.sections.isEmpty {
                empty
            } else {
                List(selection: Binding(get: { model.selected }, set: { model.select($0) })) {
                    ForEach(model.sections) { section in
                        SwiftUI.Section(section.group.rawValue) {
                            ForEach(section.sessions) { row($0).tag($0.name).listRowSeparator(.hidden) }
                        }
                    }
                }
                .listStyle(.inset)
                .scrollContentBackground(.hidden)
            }
        }
    }

    private var search: some View {
        HStack(spacing: 6) {
            Image(systemName: "magnifyingglass").foregroundStyle(.secondary).accessibilityHidden(true)
            TextField("Search sessions", text: $model.search)
                .textFieldStyle(.plain)
                .focused($searching)
                .onExitCommand { model.search = "" }
            if !model.search.isEmpty {
                Button { model.search = "" } label: { Image(systemName: "xmark.circle.fill") }
                    .buttonStyle(.plain).foregroundStyle(.secondary).accessibilityLabel("Clear search")
            }
        }
        .padding(.horizontal, 9)
        .padding(.vertical, 6)
        .background(Color.primary.opacity(0.06), in: RoundedRectangle(cornerRadius: 8))
        .padding(10)
        .background(Button("Find") { searching = true }.keyboardShortcut("f").opacity(0).accessibilityHidden(true))
    }

    @ViewBuilder private var empty: some View {
        if !model.search.isEmpty {
            Placeholder(symbol: "magnifyingglass", title: "No matches", message: "Nothing here matches “\(model.search)”.")
        } else {
            Placeholder(symbol: "tray", title: "No sessions", message: "Ask Claude to start a task here, and it shows up in this list.")
        }
    }

    private func row(_ session: DashboardSession) -> some View {
        let age = session.since.map { Format.elapsed((now ?? Date()).timeIntervalSince($0)) }
        var about = [session.name, session.shortAgent]
        if let machine = session.machine { about.append("on \(machine)") }
        return HStack(alignment: .top, spacing: 8) {
            StateMark(state: session.state).padding(.top, 2.5)
            VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .firstTextBaseline) {
                    Text(session.title.isEmpty ? "Untitled" : session.title).fontWeight(.medium).lineLimit(1)
                    Spacer(minLength: 6)
                    if let age { Text(age).font(.caption).monospacedDigit().foregroundStyle(.secondary) }
                }
                Text(about.joined(separator: " · ")).font(.callout).foregroundStyle(.secondary).lineLimit(1)
                if let pending = session.pending {
                    Text(pending.oneLine).font(.callout).foregroundStyle(Color.attention).lineLimit(2)
                }
            }
        }
        .padding(.vertical, 5)
        .opacity(session.unreachable == true ? 0.55 : 1)
        .help(session.title)
        .accessibilityElement(children: .combine)
    }
}
