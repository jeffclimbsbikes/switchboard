import SwiftUI
import SwitchboardKit

struct ConversationView: View {
    @Bindable var model: DashboardModel
    var now: Date?
    @State private var closing = false

    private static let width: CGFloat = 720

    var body: some View {
        if let session = model.selectedSession {
            VStack(spacing: 0) {
                header(session)
                Divider()
                if model.detail != nil {
                    transcript(session)
                    footer(session)
                } else if let missing = model.missing {
                    Placeholder(symbol: "exclamationmark.bubble", title: "Couldn’t read this conversation", message: missing)
                } else {
                    Placeholder(symbol: nil, title: "Loading \(session.name)…")
                }
            }
            .confirmationDialog("Close \(session.name)?", isPresented: $closing) {
                Button("Close Session", role: .destructive) { Task { await model.stopSession(.close) } }
            } message: {
                Text("Its turn is stopped and it takes no more messages. The conversation stays in history.")
            }
        } else {
            Placeholder(symbol: "bubble.left.and.text.bubble.right", title: "No session selected",
                        message: model.needsYouCount > 0 ? "Pick one on the left. \(Format.needsYou(model.needsYouCount))." : "Pick one on the left to read it and reply.")
        }
    }

    private func header(_ session: DashboardSession) -> some View {
        let short = [session.name, word(session.state), session.agent]
        let about = (short + [session.workspace, session.model ?? ""]).filter { !$0.isEmpty }.joined(separator: " · ")
        return HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text(session.title.isEmpty ? "Untitled" : session.title).font(.headline).lineLimit(1).help(session.title)
                HStack(spacing: 5) {
                    StateMark(state: session.state)
                    ViewThatFits(in: .horizontal) {
                        Text(about).fixedSize()
                        Text(short.joined(separator: " · ")).lineLimit(1)
                    }
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .help("\(about)\n\(session.cwd ?? "")")
                }
            }
            Spacer(minLength: 8)
            ViewThatFits(in: .horizontal) {
                headerButtons(session).labelStyle(.titleAndIcon)
                headerButtons(session).labelStyle(.iconOnly)
            }
            .layoutPriority(-1)
        }
        .controlSize(.regular)
        .padding(.horizontal, 18)
        .padding(.vertical, 10)
    }

    private func headerButtons(_ session: DashboardSession) -> some View {
        HStack(spacing: 8) {
            if session.isBusy || session.state == "waiting" {
                Button { Task { await model.stopSession(.interrupt) } } label: { Label("Stop", systemImage: "stop.fill") }
                    .keyboardShortcut(".")
                    .help("Stop this turn (⌘.)")
            }
            Button { closing = true } label: { Label("Close", systemImage: "xmark.bin") }
                .disabled(session.state == "closed" || session.unreachable == true)
                .help("Close this session")
        }
        .fixedSize()
    }

    private func transcript(_ session: DashboardSession) -> some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 14) {
                if model.earlierNotShown {
                    Text("Earlier messages are not shown.").font(.caption).foregroundStyle(.secondary).frame(maxWidth: .infinity)
                }
                ForEach(shown(session)) { TranscriptRow(item: $0) }
                if let subagents = model.detail?.subagents, !subagents.isEmpty {
                    SubagentList(subagents: subagents, now: now)
                }
                if session.isBusy {
                    HStack(spacing: 8) {
                        Image(systemName: "ellipsis").foregroundStyle(.secondary).symbolEffect(.variableColor.iterative, isActive: now == nil)
                        Text(session.state == "starting" ? "Starting…" : "Working…").foregroundStyle(.secondary)
                    }
                    .accessibilityElement(children: .combine)
                }
            }
            .frame(maxWidth: Self.width)
            .frame(maxWidth: .infinity)
            .padding(18)
        }
        .modifier(FollowsTheEnd())
        .id(session.name)
    }

    /// The question that is open is in the card below, not twice.
    private func shown(_ session: DashboardSession) -> [Transcript.Item] {
        var items = model.transcript.items
        if let pending = session.pending, items.last?.kind == .asked(pending.oneLine) { items.removeLast() }
        return items
    }

    private func footer(_ session: DashboardSession) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            if let problem = model.problem {
                Label(problem, systemImage: "exclamationmark.triangle.fill")
                    .foregroundStyle(Color.attention)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if let pending = session.pending, session.state == "waiting" {
                RequestCard(request: pending, asker: session.name, busy: model.answering || session.unreachable == true) { answer in
                    Task { await model.respond(answer) }
                }
                .id(pending.id)
            }
            if let queue = model.detail?.queue, !queue.isEmpty { queued(queue) }
            if session.state == "closed" {
                note("This session is closed. Start a new one to carry on.", "lock")
            } else if session.unreachable == true || !model.reachable(session.machine) {
                note("\(session.machine ?? "That machine") is not answering. You can reply once it is back.", "wifi.slash")
            } else {
                Composer(model: model, session: session)
            }
        }
        .frame(maxWidth: Self.width)
        .frame(maxWidth: .infinity)
        .padding(.horizontal, 18)
        .padding(.top, 8)
        .padding(.bottom, 14)
    }

    private func note(_ text: String, _ symbol: String) -> some View {
        Label(text, systemImage: symbol)
            .foregroundStyle(.secondary)
            .frame(maxWidth: .infinity)
            .padding(10)
            .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 10))
    }

    private func queued(_ queue: [QueuedMessage]) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text("Queued for the next turn").font(.caption.weight(.semibold)).foregroundStyle(.secondary)
                Spacer()
                Button("Discard") { Task { await model.stopSession(.clearQueue) } }.buttonStyle(.link).font(.caption)
            }
            ForEach(queue) { message in
                Label(message.text, systemImage: "clock").font(.callout).lineLimit(1)
            }
        }
        .padding(.horizontal, 4)
    }
}

struct Composer: View {
    @Bindable var model: DashboardModel
    let session: DashboardSession

    var body: some View {
        let text = Binding(get: { model.draft(for: session.name) }, set: { model.setDraft($0, for: session.name) })
        let empty = text.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        let busy = session.isBusy || session.state == "waiting"
        VStack(alignment: .leading, spacing: 8) {
            TextField("Message \(session.name)", text: text, axis: .vertical)
                .textFieldStyle(.plain)
                .lineLimit(1...8)
                .onSubmit { Task { await model.send() } }
            HStack(spacing: 8) {
                ViewThatFits(in: .horizontal) {
                    Text(busy ? "Return queues it for the next turn" : "Return sends").fixedSize()
                    Text(busy ? "Return queues" : "").fixedSize()
                }
                .font(.caption).foregroundStyle(.secondary)
                Spacer()
                if model.sending { ProgressView().controlSize(.small) }
                if busy {
                    Button("Interrupt and Send Now") { Task { await model.send(now: true) } }
                        .keyboardShortcut(.return, modifiers: .command)
                        .controlSize(.small)
                        .fixedSize()
                        .disabled(empty || model.sending)
                        .help("Stops the current turn and delivers this at once (⌘Return)")
                }
                Button { Task { await model.send() } } label: {
                    Image(systemName: "arrow.up.circle.fill").font(.system(size: 22))
                }
                .buttonStyle(.plain)
                .foregroundStyle(empty ? AnyShapeStyle(.tertiary) : AnyShapeStyle(Color.accentColor))
                .disabled(empty || model.sending)
                .accessibilityLabel(busy ? "Queue message" : "Send")
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(Color(nsColor: .textBackgroundColor), in: RoundedRectangle(cornerRadius: 14))
        .overlay(RoundedRectangle(cornerRadius: 14).strokeBorder(Color.primary.opacity(0.12)))
    }
}

struct TranscriptRow: View {
    let item: Transcript.Item

    var body: some View {
        switch item.kind {
        case .prompt(let text):
            mine(Text(text))
        case .reply(let text):
            MarkdownView(text)
        case .steps(let steps):
            Steps(steps: steps)
        case .plan(let entries):
            VStack(alignment: .leading, spacing: 4) {
                Text("Plan").font(.caption.weight(.semibold)).foregroundStyle(.secondary)
                ForEach(Array(entries.enumerated()), id: \.offset) { _, entry in
                    Label(entry.content, systemImage: entry.status == "completed" ? "checkmark.circle.fill" : entry.status == "in_progress" ? "circle.dotted" : "circle")
                        .foregroundStyle(entry.status == "completed" ? .secondary : .primary)
                }
            }
        case .asked(let text):
            small(text, "questionmark.bubble").help(text)
        case .answered(let text):
            mine(Text(text))
        case .note(let text):
            Text(text).font(.caption).foregroundStyle(.secondary).frame(maxWidth: .infinity)
        case .failure(let text):
            Label(text, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.red).textSelection(.enabled)
        }
    }

    private func mine(_ text: Text) -> some View {
        text.textSelection(.enabled)
            .lineSpacing(2.5)
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
            .background(Color.accentColor.opacity(0.14), in: RoundedRectangle(cornerRadius: 14))
            .frame(maxWidth: .infinity, alignment: .trailing)
            .padding(.leading, 60)
    }

    private func small(_ text: String, _ symbol: String) -> some View {
        Label(text, systemImage: symbol).font(.callout).foregroundStyle(.secondary).lineLimit(2)
    }
}

/// Tool lines, one each; a long run keeps the last two and folds the rest.
struct Steps: View {
    let steps: [Transcript.Step]
    @State private var open = false

    private static let shown = 3

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            if steps.count > Self.shown {
                Button { open.toggle() } label: {
                    Label(open ? "Hide \(steps.count - 2) earlier steps" : "\(steps.count - 2) earlier steps", systemImage: open ? "chevron.down" : "chevron.right")
                }
                .buttonStyle(.plain)
                .font(.callout)
                .foregroundStyle(.secondary)
            }
            ForEach(open || steps.count <= Self.shown ? steps : Array(steps.suffix(2))) { step in
                HStack(spacing: 7) {
                    Image(systemName: symbol(step.status))
                        .font(.system(size: 9, weight: .bold))
                        .foregroundStyle(step.status == "failed" ? .red : .secondary)
                        .frame(width: 12)
                        .accessibilityLabel(step.status)
                    Text(step.title).font(.system(.callout, design: .monospaced)).foregroundStyle(.secondary)
                        .lineLimit(1).truncationMode(.middle).help(step.title)
                }
            }
        }
        .padding(.leading, 2)
    }

    private func symbol(_ status: String) -> String {
        switch status {
        case "done": "checkmark"
        case "failed": "xmark"
        default: "ellipsis"
        }
    }
}

struct SubagentList: View {
    let subagents: [SubagentInfo]
    var now: Date?

    var body: some View {
        let running = subagents.filter { $0.status == "running" }.count
        VStack(alignment: .leading, spacing: 7) {
            Text(running > 0 ? "Subagents · \(running) running" : "Subagents").font(.caption.weight(.semibold)).foregroundStyle(.secondary)
            ForEach(subagents) { agent in
                HStack(spacing: 8) {
                    StateMark(state: agent.status == "running" ? "working" : agent.status == "failed" ? "failed" : "idle")
                    Text(agent.description).lineLimit(1).help(agent.description).layoutPriority(1)
                    Spacer(minLength: 8)
                    Text(detail(agent)).font(.caption).monospacedDigit().foregroundStyle(.secondary).lineLimit(1)
                }
            }
        }
        .padding(10)
        .background(Color.primary.opacity(0.045), in: RoundedRectangle(cornerRadius: 10))
    }

    private func detail(_ agent: SubagentInfo) -> String {
        var parts = [agent.model ?? agent.agentType ?? ""]
        if let start = Timestamp.parse(agent.startedAt) {
            let end = agent.endedAt.flatMap(Timestamp.parse) ?? now ?? Date()
            parts.append((agent.status == "running" ? "" : agent.status == "completed" ? "done in " : "\(agent.status) after ") + Format.elapsed(end.timeIntervalSince(start)))
        }
        return parts.filter { !$0.isEmpty }.joined(separator: " · ")
    }
}

/// A question or an approval, with a button for every choice and room to say something else.
struct RequestCard: View {
    let request: PendingRequest
    let asker: String
    var busy = false
    let answer: (String) -> Void
    @State private var picks: [Int: Set<Int>] = [:]
    @State private var text: [Int: String] = [:]

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            switch request {
            case .approval(_, let tool, let summary, let options): approval(tool, summary, options)
            case .question(_, let questions): questionnaire(questions)
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.orange.opacity(0.09), in: RoundedRectangle(cornerRadius: 14))
        .overlay(RoundedRectangle(cornerRadius: 14).strokeBorder(Color.orange.opacity(0.4)))
        .disabled(busy)
    }

    private func heading(_ title: String) -> some View {
        Label(title, systemImage: "exclamationmark.circle.fill").font(.headline).foregroundStyle(Color.attention)
    }

    @ViewBuilder private func approval(_ tool: String, _ summary: String, _ options: [ApprovalOption]) -> some View {
        heading("Allow \(tool)?")
        ViewThatFits(in: .vertical) {
            CodeBlock(text: summary)
            ScrollView { CodeBlock(text: summary) }
        }
        .frame(maxHeight: 130)
        .fixedSize(horizontal: false, vertical: true)
        .textSelection(.enabled)
        HStack(spacing: 8) {
            ForEach(options) { option in
                if option.kind == "allow_once" {
                    Button(option.label) { answer(option.id) }.buttonStyle(.borderedProminent)
                } else {
                    Button(option.label) { answer(option.id) }
                }
            }
        }
        if options.contains(where: { $0.kind == "reject_once" }) {
            freeText(0, "Or say what to do instead", button: "Deny and Tell") { answer("deny: \($0)") }
        }
    }

    @ViewBuilder private func questionnaire(_ questions: [Question]) -> some View {
        let immediate = questions.count == 1 && questions[0].multiSelect != true
        heading(questions.count == 1 ? "\(asker) asks" : "\(asker) has \(questions.count) questions")
        let list = VStack(alignment: .leading, spacing: 14) {
            ForEach(Array(questions.enumerated()), id: \.offset) { index, question in
                VStack(alignment: .leading, spacing: 6) {
                    Text(question.question).fontWeight(.medium).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                    ForEach(Array(question.options.enumerated()), id: \.offset) { choice, option in
                        optionButton(question, index, choice, option, immediate: immediate)
                    }
                    if !immediate {
                        TextField(question.options.isEmpty ? "Your answer" : "Something else…", text: binding(index))
                            .textFieldStyle(.roundedBorder)
                    }
                }
            }
        }
        ViewThatFits(in: .vertical) {
            list
            ScrollView { list }
        }
        .frame(maxHeight: 360)
        .fixedSize(horizontal: false, vertical: true)
        if immediate {
            freeText(0, questions[0].options.isEmpty ? "Your answer" : "Something else…", button: "Answer") { answer($0) }
        } else {
            let reply = QuestionReply.compose(questions, picks: picks, text: text)
            HStack {
                Spacer()
                Button("Answer") { if let reply { answer(reply) } }.buttonStyle(.borderedProminent).disabled(reply == nil)
            }
        }
    }

    private func optionButton(_ question: Question, _ index: Int, _ choice: Int, _ option: Question.Option, immediate: Bool) -> some View {
        let multi = question.multiSelect == true
        let picked = picks[index]?.contains(choice) == true
        return Button {
            if immediate {
                answer(option.label)
            } else if multi {
                picks[index, default: []].formSymmetricDifference([choice])
            } else {
                picks[index] = [choice]
            }
        } label: {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                if !immediate {
                    Image(systemName: multi ? (picked ? "checkmark.square.fill" : "square") : (picked ? "largecircle.fill.circle" : "circle"))
                        .foregroundStyle(picked ? Color.accentColor : .secondary)
                }
                VStack(alignment: .leading, spacing: 1) {
                    Text(option.label)
                    if let description = option.description {
                        Text(description).font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                    }
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 7)
            .background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 8))
            .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(picked ? Color.accentColor : Color.primary.opacity(0.14)))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(picked ? .isSelected : [])
    }

    private func binding(_ index: Int) -> Binding<String> {
        Binding(get: { text[index] ?? "" }, set: { text[index] = $0 })
    }

    private func freeText(_ index: Int, _ prompt: String, button: String, send: @escaping (String) -> Void) -> some View {
        let value = (text[index] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        return HStack {
            TextField(prompt, text: binding(index))
                .textFieldStyle(.roundedBorder)
                .onSubmit { if !value.isEmpty { send(value) } }
            Button(button) { send(value) }.disabled(value.isEmpty)
        }
    }
}

/// Opens at the newest message and stays there, while a short conversation still starts at the top.
private struct FollowsTheEnd: ViewModifier {
    func body(content: Content) -> some View {
        if #available(macOS 15, *) {
            content
                .defaultScrollAnchor(.bottom, for: .initialOffset)
                .defaultScrollAnchor(.bottom, for: .sizeChanges)
                .defaultScrollAnchor(.top, for: .alignment)
        } else {
            content.defaultScrollAnchor(.bottom)
        }
    }
}
