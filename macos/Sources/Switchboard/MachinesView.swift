import SwiftUI
import SwitchboardKit

/// "Control another machine": this Mac asks to control it.
struct AddMachineView: View {
    let model: MachinesModel
    var done: () -> Void = {}
    @State var address = ""
    @State var code = ""
    @FocusState private var codeFocused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            switch model.adding {
            case .idle, .failed, .codeNeeded: form
            case .connecting: waiting("Reaching \(address.isEmpty ? "the machine" : address)…", nil)
            case .waiting(let name, let reason):
                waiting("Waiting for a yes on \(name)", "The code was right. Someone at \(name) now has to allow it.", trouble: reason)
            case .nameTaken: nameTaken
            case .connected(let machine, let known): connected(machine, known: known)
            }
        }
        .padding(20)
        .frame(width: 440, alignment: .leading)
    }

    @ViewBuilder private var form: some View {
        Text("Control another machine").font(.title3.bold())
        note("This Mac will be able to run agents on it. It will not be able to control this Mac.")
        note("On that machine, choose “Let another switchboard control this Mac” in the app, or run `switchboard control open`. Then enter what it shows.")
        note("A machine this Mac controls already, with a new address, needs no code.")
        Grid(alignment: .leadingFirstTextBaseline, horizontalSpacing: 10, verticalSpacing: 8) {
            GridRow {
                Text("Address").gridColumnAlignment(.trailing)
                TextField("", text: $address, prompt: Text("mini.local")).textFieldStyle(.roundedBorder).accessibilityLabel("Address")
            }
            GridRow {
                Text("Code")
                TextField("", text: $code, prompt: Text("XXXX-XXXX-XXXX"))
                    .textFieldStyle(.roundedBorder)
                    .font(.system(.body, design: .monospaced))
                    .focused($codeFocused)
                    .accessibilityLabel("Code")
            }
        }
        .onSubmit(add)
        .onAppear { codeFocused = model.adding == .codeNeeded }
        if model.adding == .codeNeeded {
            attention("This Mac does not know that machine yet, so it has to show a code first. Enter it above.")
        }
        if case .failed(let reason) = model.adding {
            attention(reason)
        }
        HStack {
            Spacer()
            Button("Cancel", action: done).keyboardShortcut(.cancelAction)
            Button("Control This Machine", action: add)
                .keyboardShortcut(.defaultAction)
                .disabled(address.trimmingCharacters(in: .whitespaces).isEmpty)
        }
    }

    @ViewBuilder private var nameTaken: some View {
        Text("Is this the same machine, set up again?").font(.title3.bold())
        plain("The machine at \(address) has the same name as one this Mac already controls, which does not answer.")
        plain("If it is the same one, the new entry can take the place of the old one. If not, give one of them another name first. The code is still good.")
        HStack {
            Spacer()
            Button("Replace the Old Entry") { model.replace() }
            Button("No") { model.stopAdding() }.keyboardShortcut(.defaultAction)
        }
    }

    private func attention(_ text: String) -> some View {
        Label(text, systemImage: "exclamationmark.triangle.fill")
            .foregroundStyle(Color.attention).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
    }

    private func add() { model.add(address: address, code: code) }

    @ViewBuilder private func waiting(_ title: String, _ message: String?, trouble: String? = nil) -> some View {
        HStack(spacing: 10) {
            ProgressView().controlSize(.small)
            Text(title).font(.title3.bold())
        }
        if let message { plain(message) }
        if let trouble { attention("No answer at the moment: \(trouble). Switchboard keeps asking.") }
        HStack {
            Spacer()
            Button("Cancel") {
                model.stopAdding()
                done()
            }
            .keyboardShortcut(.cancelAction)
        }
    }

    @ViewBuilder private func connected(_ machine: Machine, known: Bool) -> some View {
        Label(known ? "\(machine.name) was here already. Its address is \(machine.address ?? address) now." : "This Mac now controls \(machine.name)",
              systemImage: "checkmark.circle.fill")
            .font(.title3.bold()).foregroundStyle(.primary).fixedSize(horizontal: false, vertical: true)
        if !machine.reachable {
            attention("It does not answer yet" + (machine.reason.map { " (\($0))" } ?? "") + ". Switchboard keeps trying.")
        }
        if !machine.agents.isEmpty {
            plain("Its agents: \(machine.agents.joined(separator: ", "))")
        }
        if !machine.below.isEmpty {
            plain("Through it, this Mac also controls: \([machine].rows.dropFirst().map(\.machine.name).joined(separator: ", "))")
        }
        HStack {
            Spacer()
            Button("Done") {
                model.stopAdding()
                done()
            }
            .keyboardShortcut(.defaultAction)
        }
    }

    private func note(_ text: LocalizedStringKey) -> some View {
        Text(text).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
    }

    private func plain(_ text: String) -> some View {
        Text(verbatim: text).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
    }
}

/// The other side: show a code, say who is asking, or say who controls this Mac.
struct ControlMeView: View {
    let model: MachinesModel
    var now: Date?
    var done: () -> Void = {}
    @State private var clock = Date()

    static let warning = "Whoever controls this Mac can run agents on it as you, with everything your account can reach."

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if let request = model.upstream.request {
                asking(request)
            } else if let upstream = model.upstream.upstream {
                controlled(upstream)
            } else if let invitation = model.upstream.invitation {
                code(invitation, at: now ?? clock)
                    .task {
                        while !Task.isCancelled {
                            clock = Date()
                            try? await Task.sleep(for: .seconds(1))
                        }
                    }
            } else {
                idle
            }
            ForEach([model.problem, model.linkProblem].compactMap { $0 }, id: \.self) { problem in
                Label(problem, systemImage: "exclamationmark.triangle.fill")
                    .foregroundStyle(Color.attention).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(20)
        .frame(width: 440, alignment: .leading)
    }

    private var warningBox: some View { box(Self.warning) }

    private func box(_ text: String) -> some View {
        Label(text, systemImage: "exclamationmark.shield.fill")
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(11)
            .background(Color.orange.opacity(0.12), in: RoundedRectangle(cornerRadius: 10))
    }

    private func title(_ text: String) -> some View {
        Text(text).font(.title3.bold()).fixedSize(horizontal: false, vertical: true)
    }

    private func note(_ text: LocalizedStringKey) -> some View {
        Text(text).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
    }

    private func plain(_ text: String) -> some View {
        Text(verbatim: text).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
    }

    @ViewBuilder private var idle: some View {
        title("Let another switchboard control this Mac")
        if model.left {
            plain("This Mac is no longer controlled. It does not undo what was already done here.")
            if let warning = model.keyWarning { plain(warning) }
        }
        note("It can then delegate work to the agents here. This Mac gets no control over it.")
        warningBox
        HStack {
            Spacer()
            Button("Close", action: done).keyboardShortcut(.cancelAction)
            Button("Show a Code") { Task { await model.invite() } }.keyboardShortcut(.defaultAction).disabled(!model.loaded || model.busy)
        }
    }

    private func code(_ invitation: Invitation, at date: Date) -> some View {
        VStack(alignment: .leading, spacing: 12) { codeBody(invitation, at: date) }
    }

    @ViewBuilder private func codeBody(_ invitation: Invitation, at date: Date) -> some View {
        let left = Int(max(0, invitation.expires?.timeIntervalSince(date) ?? 0).rounded(.up))
        title("Let another switchboard control this Mac")
        note("On the machine that should control this Mac, choose “Control another machine” in the app, or run `switchboard add`. Then enter:")
        VStack(spacing: 10) {
            field("Address", invitation.address, size: 20)
            if let also = invitation.also { note("Or: \(also.joined(separator: ", "))") }
            field("Code", invitation.code, size: 28)
        }
        .frame(maxWidth: .infinity)
        .padding(14)
        .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 12))
        .opacity(left == 0 ? 0.35 : 1)
        HStack(spacing: 8) {
            if left > 0 {
                ProgressView().controlSize(.small)
                Text("Works once · \(left / 60):\(String(format: "%02d", left % 60)) left").monospacedDigit().foregroundStyle(.secondary)
            } else {
                Text("This code has expired.").foregroundStyle(Color.attention)
            }
        }
        warningBox
        HStack {
            Spacer()
            Button("Cancel") {
                Task { await model.withdraw() }
                done()
            }
            .keyboardShortcut(.cancelAction)
            if left == 0 {
                Button("New Code") { Task { await model.invite() } }.keyboardShortcut(.defaultAction)
            }
        }
    }

    private func field(_ label: String, _ value: String, size: CGFloat) -> some View {
        VStack(spacing: 1) {
            Text(label).font(.caption).foregroundStyle(.secondary)
            Text(value)
                .font(.system(size: size, weight: .semibold, design: .monospaced))
                .lineLimit(1)
                .minimumScaleFactor(0.5)
                .textSelection(.enabled)
        }
    }

    @ViewBuilder private func asking(_ request: ControlRequest) -> some View {
        title("Let \(request.name) control this Mac?")
        Grid(alignment: .leadingFirstTextBaseline, horizontalSpacing: 10, verticalSpacing: 4) {
            row("Who", request.owner ?? "not said")
            row("Account there", request.account)
            row("Calling from", request.from)
        }
        box(request.consent + "\n\nThey can run agents on this Mac as you, with everything your account can reach.")
        plain("Only allow it if you just typed this Mac’s code on \(request.name).")
        HStack {
            Spacer()
            Button("Don’t Allow") { Task { await model.answer(allow: false) } }.keyboardShortcut(.cancelAction)
            Button("Allow") { Task { await model.answer(allow: true) } }
        }
        .disabled(model.busy)
    }

    private func row(_ label: String, _ value: String) -> some View {
        GridRow {
            Text(label).foregroundStyle(.secondary).gridColumnAlignment(.trailing)
            Text(value).textSelection(.enabled)
        }
    }

    @ViewBuilder private func controlled(_ upstream: Upstream) -> some View {
        title("\(upstream.name) controls this Mac")
        plain((upstream.owner.map { "\($0) can" } ?? "Its owner can") + " run agents on this Mac from \(upstream.name)."
            + (upstream.above?.isEmpty == false ? " So can everyone above it." : "")
            + (upstream.connected ? "" : " It is not connected right now."))
        if let reason = upstream.reason {
            Label(reason, systemImage: "exclamationmark.triangle.fill")
                .foregroundStyle(Color.attention).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
        }
        ChainView(upstream: upstream)
        warningBox
        plain("Stopping ends this from now on, for everyone above this Mac. It does not undo what was already done here.")
        if let warning = model.keyWarning { plain(warning) }
        HStack {
            Button("Stop Being Controlled", role: .destructive) { Task { await model.leave() } }.disabled(model.busy)
            Spacer()
            Button("Done", action: done).keyboardShortcut(.defaultAction)
        }
    }
}

/// Who is above this Mac, from the top down: each controls the one under it.
struct ChainView: View {
    let upstream: Upstream

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            if let unknown = Chain.unknown(above: upstream.name, upstream.above) {
                Text(unknown).font(.caption).foregroundStyle(.secondary)
            }
            ForEach(Chain.links(name: upstream.name, owner: upstream.owner, above: upstream.above)) { link in
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Image(systemName: link.controls == nil ? "laptopcomputer" : "arrow.turn.right.down")
                        .frame(width: 16).foregroundStyle(.secondary).accessibilityHidden(true)
                    Text(link.name).fontWeight(link.controls == nil ? .semibold : .regular)
                    if let owner = link.owner { Text(owner).font(.caption).foregroundStyle(.secondary) }
                    Spacer(minLength: 8)
                    if let controls = link.controls {
                        Text("controls \(controls)").font(.caption).foregroundStyle(.secondary)
                    }
                }
                .lineLimit(1)
                .padding(.leading, CGFloat(min(link.depth, 8)) * 12)
                .help(link.name)
                .accessibilityElement(children: .combine)
            }
        }
        .textSelection(.enabled)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// One machine in the tree: its name under its controller, whether it answers, and Remove when this Mac controls it directly.
private struct MachineLine: View {
    let row: MachineRow
    var remove: () -> Void

    private var machine: Machine { row.machine }

    private var detail: String {
        let state = machine.reachable ? "online" : machine.reason ?? "not reachable"
        if let controller = row.controller { return "\(MachinePath.last(controller)) controls it · \(state)" }
        return (machine.address.map { "\($0) · " } ?? "") + state
    }

    var body: some View {
        HStack(spacing: 8) {
            Circle()
                .fill(machine.reachable ? Color.green : .clear)
                .overlay(Circle().strokeBorder(machine.reachable ? Color.green : Color.secondary, lineWidth: 1))
                .frame(width: 7, height: 7)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 1) {
                Text(MachinePath.last(machine.name))
                Text(detail).font(.caption).foregroundStyle(.secondary).lineLimit(2)
            }
            .help("\(machine.name): \(detail)")
            .accessibilityElement(children: .ignore)
            .accessibilityLabel("\(machine.name), \(detail)")
            Spacer(minLength: 8)
            if row.controller == nil {
                Button("Remove…", action: remove).accessibilityLabel("Remove \(machine.name)")
            }
        }
        .padding(.leading, CGFloat(min(row.depth, 8)) * 16)
    }
}

/// The machines part of Settings.
struct MachinesSettings: View {
    let model: MachinesModel
    var controlAnother: () -> Void = {}
    var beControlled: () -> Void = {}
    @State private var removing: String?

    @ViewBuilder private func others(of upstream: Upstream) -> some View {
        if let others = upstream.others {
            ForEach(others) { other in
                LabeledContent {
                    Text(other.online ? "online" : "offline")
                } label: {
                    Text(other.name)
                    Text("Also controlled by \(upstream.name)")
                }
            }
        } else {
            Text("Which other machines \(upstream.name) controls is not known right now.").foregroundStyle(.secondary)
        }
    }

    var body: some View {
        Form {
            ForEach([model.problem, model.linkProblem].compactMap { $0 }, id: \.self) { problem in
                Section { Text(problem).foregroundStyle(Color.attention).textSelection(.enabled) }
            }
            Section("This Mac controls") {
                if model.machines.isEmpty {
                    Text("No other machine.").foregroundStyle(.secondary)
                }
                ForEach(model.machines.rows) { row in
                    MachineLine(row: row) { removing = row.machine.name }
                }
                Button("Control Another Machine…", action: controlAnother).disabled(!model.loaded)
            }
            Section("Who controls this Mac") {
                if let upstream = model.upstream.upstream {
                    LabeledContent {
                        Button("Stop…", action: beControlled)
                    } label: {
                        Text("\(upstream.name) controls this Mac")
                        Text(upstream.reason ?? (upstream.connected ? "Connected" : "Not connected right now"))
                    }
                    ChainView(upstream: upstream)
                    others(of: upstream)
                } else {
                    if let request = model.upstream.request {
                        LabeledContent {
                            Button("Review…", action: beControlled)
                        } label: {
                            Text("\(request.name) asks to control this Mac")
                            Text(request.consent)
                        }
                    } else {
                        Text("No other switchboard does.").foregroundStyle(.secondary)
                        if model.left, let warning = model.keyWarning {
                            Text(warning).font(.callout).foregroundStyle(.secondary)
                        }
                        Button("Let Another Switchboard Control This Mac…", action: beControlled).disabled(!model.loaded)
                    }
                }
            }
        }
        .formStyle(.grouped)
        .confirmationDialog("Stop controlling \(removing ?? "")?", isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } })) {
            Button("Remove", role: .destructive) {
                if let name = removing { Task { await model.remove(name) } }
                removing = nil
            }
        } message: {
            Text("This Mac can no longer run agents there, or on the machines it controls. Sessions already running there carry on.")
        }
    }
}
