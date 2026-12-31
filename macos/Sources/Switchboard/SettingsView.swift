import SwiftUI
import SwitchboardKit

struct SettingsActions {
    var setBackground: (Bool) -> Void = { _ in }
    var setAtLogin: (Bool) -> Void = { _ in }
    var diskAccess: () -> Void = {}
    var loginItems: () -> Void = {}
    var openConfig: () -> Void = {}
    var showLogs: () -> Void = {}
    var setUp: () -> Void = {}
}

struct SettingsView: View {
    enum Tab: String, CaseIterable { case general = "General", machines = "Machines" }

    let background: Registration
    let atLogin: Registration
    let access: DiskAccess
    let agents: [SetupModel.AgentLine]
    let hasConfig: Bool
    let appVersion: String
    var engineVersion: String?
    var problem: String?
    var actions = SettingsActions()
    var machines: MachinesSettings?
    @State var tab = Tab.general

    var body: some View {
        VStack(spacing: 0) {
            if machines != nil {
                Picker("Section", selection: $tab) {
                    ForEach(Tab.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .fixedSize()
                .padding(.top, 12)
            }
            if tab == .machines, let machines {
                machines
            } else {
                general
            }
        }
        .frame(width: 460)
        .fixedSize(horizontal: false, vertical: true)
    }

    private var general: some View {
        Form {
            Section {
                Toggle(isOn: Binding(get: { background != .off }, set: { actions.setBackground($0) })) {
                    Text("Run in the background")
                    Text(background == .off
                        ? "Off. No sessions can start."
                        : "Turning this off stops the engine. Turns in progress get up to a minute to finish.")
                }
                .disabled(!hasConfig)
                Toggle("Open menu bar app at login", isOn: Binding(get: { atLogin != .off }, set: { actions.setAtLogin($0) }))
                if background == .needsApproval || atLogin == .needsApproval {
                    LabeledContent("Waiting for your approval") {
                        Button("Open Login Items…", action: actions.loginItems)
                    }
                }
                if !hasConfig {
                    LabeledContent("Not set up yet") {
                        Button("Set Up Switchboard…", action: actions.setUp)
                    }
                }
                if let problem {
                    Text(problem).foregroundStyle(Color.attention).textSelection(.enabled)
                }
            }
            Section {
                LabeledContent {
                    if access != .granted {
                        Button("Open System Settings", action: actions.diskAccess)
                    }
                } label: {
                    Text("Full Disk Access: \(accessText)")
                    Text("Only needed if agents should read Messages or Mail.")
                }
            }
            Section("Agents") {
                if agents.isEmpty {
                    Text("Shown while the engine is running.").foregroundStyle(.secondary)
                }
                ForEach(agents) { agent in
                    LabeledContent {
                        Text(agent.detail).foregroundStyle(agent.ok ? Color.secondary : Color.attention)
                    } label: {
                        Text(agent.name)
                        if let hint = agent.hint { Text(hint) }
                    }
                }
            }
            Section {
                HStack {
                    Button("Open Config File", action: actions.openConfig).disabled(!hasConfig)
                    Button("Show Logs", action: actions.showLogs)
                }
            } footer: {
                Text("Everything else is in config.toml.\nSwitchboard \(appVersion) · engine \(engineVersion ?? "not running")")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
            }
        }
        .formStyle(.grouped)
    }

    private var accessText: String {
        switch access {
        case .granted: "on"
        case .missing: "off"
        case .unknown: "not known"
        }
    }
}
