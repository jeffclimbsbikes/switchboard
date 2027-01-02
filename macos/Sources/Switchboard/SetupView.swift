import SwiftUI
import SwitchboardKit

struct SetupActions {
    var addFolders: () -> Void = {}
    var removeFolder: (String) -> Void = { _ in }
    var createConfig: () -> Void = {}
    var turnOn: () -> Void = {}
    var loginItems: () -> Void = {}
    var diskAccess: () -> Void = {}
    var restart: () -> Void = {}
    var checkAgain: () -> Void = {}
    var showLogs: () -> Void = {}
    var openConfig: () -> Void = {}
    var controlAnother: () -> Void = {}
    var beControlled: () -> Void = {}
    var done: () -> Void = {}
}

struct SetupView: View {
    let model: SetupModel
    var folders: [String] = []
    var home = NSHomeDirectory()
    var problem: String?
    var busy = false
    var askedForDiskAccess = false
    var actions = SetupActions()

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            step(1, "Choose folders", model.folders) { foldersStep }
            step(2, "Find your agents", model.agents) { agentsStep }
            step(3, "Run in the background", model.background) { backgroundStep }
            step(4, "Full Disk Access", model.diskAccess, optional: true) { diskStep }
            step(5, "Other machines", model.complete ? .current : .pending, optional: true) { machinesStep }
            if let problem {
                Label(problem, systemImage: "exclamationmark.triangle.fill")
                    .foregroundStyle(Color.attention)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.horizontal, 12)
                    .padding(.top, 6)
            }
            HStack {
                Spacer()
                Button("Done", action: actions.done)
                    .keyboardShortcut(model.complete ? .defaultAction : nil)
                    .disabled(!model.complete)
            }
            .padding(.top, 10)
            .padding(.horizontal, 12)
        }
        .padding(16)
        .frame(width: 480)
    }

    private func step(_ number: Int, _ title: String, _ mark: SetupModel.Mark, optional: Bool = false, @ViewBuilder content: () -> some View) -> some View {
        HStack(alignment: .top, spacing: 12) {
            badge(number, mark)
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 6) {
                    Text(title).font(.headline)
                    if optional { Text("Optional").font(.caption).foregroundStyle(.secondary) }
                }
                .accessibilityElement(children: .combine)
                .accessibilityLabel("Step \(number), \(title)\(optional ? ", optional" : ""), \(spoken(mark))")
                .accessibilityAddTraits(.isHeader)
                content()
            }
            Spacer(minLength: 0)
        }
        .padding(12)
        .background(mark == .current || mark == .attention ? Color.primary.opacity(0.05) : .clear, in: RoundedRectangle(cornerRadius: 10))
    }

    private func spoken(_ mark: SetupModel.Mark) -> String {
        switch mark {
        case .done: "done"
        case .current: "next"
        case .pending: "not started"
        case .attention: "needs attention"
        }
    }

    private func badge(_ number: Int, _ mark: SetupModel.Mark) -> some View {
        Group {
            switch mark {
            case .done: Image(systemName: "checkmark.circle.fill").resizable().foregroundStyle(Color.accentColor)
            case .attention: Image(systemName: "exclamationmark.circle.fill").resizable().foregroundStyle(Color.attention)
            case .current: Image(systemName: "\(number).circle").resizable().foregroundStyle(Color.accentColor)
            case .pending: Image(systemName: "\(number).circle").resizable().foregroundStyle(.tertiary)
            }
        }
        .frame(width: 22, height: 22)
        .accessibilityHidden(true)
    }

    private func note(_ text: String) -> some View {
        Text(text).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
    }

    private func folderRow(_ path: String, missing: Bool = false, remove: (() -> Void)? = nil) -> some View {
        HStack(spacing: 6) {
            Image(systemName: "folder").foregroundStyle(.secondary).accessibilityHidden(true)
            Text(Format.tilde(path, home: home)).font(.system(.body, design: .monospaced)).lineLimit(1).truncationMode(.middle).help(path)
            if missing { Text("missing").foregroundStyle(Color.attention) }
            Spacer(minLength: 0)
            if let remove {
                Button(action: remove) { Image(systemName: "minus.circle") }
                    .buttonStyle(.borderless)
                    .accessibilityLabel("Remove \(Format.tilde(path, home: home))")
            }
        }
    }

    @ViewBuilder private var foldersStep: some View {
        if model.folders == .done {
            if model.workspaces.isEmpty { note("Saved in your config file.") }
            ForEach(model.workspaces.prefix(5), id: \.id) { folderRow($0.path, missing: $0.state == "missing") }
            if model.workspaces.count > 5 { note("and \(model.workspaces.count - 5) more") }
        } else {
            note("Agents work in the folders you pick here, such as your projects.")
            ForEach(folders, id: \.self) { path in folderRow(path) { actions.removeFolder(path) } }
            HStack {
                Button("Add Folder…", action: actions.addFolders)
                Button("Continue", action: actions.createConfig)
                    .buttonStyle(.borderedProminent)
                    .disabled(folders.isEmpty || busy)
                if busy { ProgressView().controlSize(.small).accessibilityLabel("Working") }
            }
        }
        ForEach(model.warnings, id: \.self) { note($0) }
    }

    @ViewBuilder private var agentsStep: some View {
        if model.agents == .pending {
            note("Claude Code and OpenCode, as installed on this Mac.")
        } else if model.agentLines.isEmpty {
            note("Found. Sign-in is checked once the engine is running.")
        } else {
            ForEach(model.agentLines) { agent in
                VStack(alignment: .leading, spacing: 1) {
                    Text("\(agent.name), \(agent.detail)").foregroundStyle(agent.ok ? Color.secondary : Color.attention)
                    if let hint = agent.hint { note(hint).font(.callout) }
                }
            }
            if model.signInUnchecked { note("Sign-in is checked once the engine is running.").font(.callout) }
            if model.agentLines.contains(where: { !$0.ok }) {
                Button("Check Again", action: actions.checkAgain)
            }
        }
    }

    @ViewBuilder private var backgroundStep: some View {
        if model.background == .done {
            note("Starts when you log in, and keeps going if you quit this app.")
        } else if let text = model.backgroundNote {
            note(text)
        } else {
            note("Starts when you log in, and keeps going if you quit this app.")
        }
        if model.background == .current && model.backgroundNote == nil {
            Button("Turn On", action: actions.turnOn).buttonStyle(.borderedProminent)
        } else if model.background == .current && model.backgroundNote == "Starting…" {
            ProgressView().controlSize(.small).accessibilityLabel("Starting")
        } else if model.background == .current {
            Button("Show Logs", action: actions.showLogs)
        } else if model.background == .attention {
            if model.canTryAgain {
                Button("Try Again", action: actions.turnOn)
            } else if model.canOpenConfig {
                Button("Open Config File", action: actions.openConfig)
            } else if model.backgroundNote == MenuModel.conflictNotice {
                Button("Show Logs", action: actions.showLogs)
            } else if model.backgroundNote?.contains("Login Items") == true {
                Button("Open Login Items…", action: actions.loginItems)
            }
        }
    }

    @ViewBuilder private var machinesStep: some View {
        note("Run agents on other computers from here, or let another one run agents on this Mac.")
        VStack(alignment: .leading, spacing: 6) {
            Button("Control Another Machine…", action: actions.controlAnother)
            Button("Let Another Switchboard Control This Mac…", action: actions.beControlled)
        }
        .disabled(!model.complete)
    }

    @ViewBuilder private var diskStep: some View {
        if model.access == .granted {
            note("On. Agents can read Messages and Mail.")
        } else {
            note("Only if agents should read Messages or Mail.")
            if askedForDiskAccess && model.access == .missing {
                note("Turn on Switchboard in the list, or add it with +. Still not showing as on? Restart the engine.")
                    .font(.callout)
            }
            HStack {
                Button("Open System Settings", action: actions.diskAccess)
                if askedForDiskAccess && model.access == .missing && model.complete {
                    Button("Restart Engine", action: actions.restart)
                }
            }
            .disabled(model.diskAccess == .pending)
        }
    }
}
