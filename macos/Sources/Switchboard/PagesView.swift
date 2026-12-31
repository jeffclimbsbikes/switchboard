import SwiftUI
import SwitchboardKit

/// A readable column of cards, for the pages that are read rather than worked in.
private struct Page<Content: View>: View {
    let title: String
    var caption: String?
    @ViewBuilder var content: Content

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                VStack(alignment: .leading, spacing: 3) {
                    Text(title).font(.title2.bold())
                    if let caption { Text(caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true) }
                }
                content
            }
            .frame(maxWidth: 720, alignment: .leading)
            .frame(maxWidth: .infinity)
            .padding(24)
        }
    }
}

private struct Card<Content: View>: View {
    @ViewBuilder var content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 10) { content }
            .padding(14)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color.primary.opacity(0.045), in: RoundedRectangle(cornerRadius: 12))
    }
}

struct AgentsView: View {
    let snapshot: DashboardSnapshot

    var body: some View {
        if snapshot.agents.isEmpty {
            Placeholder(symbol: "cpu", title: "No agents", message: "Add one to the config file, then restart the engine.")
        } else {
            Page(title: "Agents & Models", caption: "Change what is here in the config file.") {
                ForEach(snapshot.agents) { card($0) }
            }
        }
    }

    private func card(_ agent: DashboardAgent) -> some View {
        let models = snapshot.catalog?[agent.id] ?? []
        return Card {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(agent.id).font(.headline)
                if agent.default == true { tag("default agent") }
                if agent.unreachable == true { tag("not reachable") }
                Spacer()
                Text((agent.live ?? 0) == 0 ? "nothing running" : "\(agent.live ?? 0) running").font(.callout).foregroundStyle(.secondary)
            }
            if let description = agent.description {
                Text(description).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            if models.isEmpty {
                Text("Uses \(agent.model ?? "its own default model").").font(.callout).foregroundStyle(.secondary)
            }
            ForEach(models) { model in
                Divider()
                HStack(alignment: .firstTextBaseline) {
                    VStack(alignment: .leading, spacing: 1) {
                        HStack(spacing: 7) {
                            Text(model.label ?? model.id).fontWeight(.medium)
                            if model.default == true || model.id == agent.model { tag("default") }
                        }
                        if let text = model.description ?? model.notes {
                            Text(text).font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                        }
                    }
                    Spacer(minLength: 12)
                    VStack(alignment: .trailing, spacing: 1) {
                        if let price = price(model) { Text(price).monospacedDigit() }
                        if let coding = model.ranks?.coding { Text("#\(coding) at coding").font(.caption).foregroundStyle(.secondary) }
                    }
                    .font(.callout)
                    .fixedSize()
                }
            }
        }
    }

    private func price(_ model: ModelInfo) -> String? {
        guard let input = model.inputPrice, let output = model.outputPrice else { return nil }
        return "\(money(input)) in · \(money(output)) out /M"
    }

    private func tag(_ text: String) -> some View {
        Text(text).font(.caption).foregroundStyle(.secondary)
            .padding(.horizontal, 6).padding(.vertical, 1)
            .background(Color.primary.opacity(0.08), in: Capsule())
    }
}

private func money(_ value: Double) -> String {
    value == value.rounded() ? "$\(Int(value))" : String(format: "$%.2f", value)
}

struct UsageView: View {
    let usage: Usage?
    var now: Date?

    var body: some View {
        let windows = usage?.claude?.windows ?? []
        let agents = usage?.agents ?? []
        if windows.isEmpty && agents.isEmpty && usage?.ollama == nil {
            Placeholder(symbol: "gauge.with.dots.needle.33percent", title: "No usage yet", message: "Plan limits and what your agents used show up after their first turn.")
        } else {
            Page(title: "Usage") {
                if !windows.isEmpty {
                    Card {
                        Text("Claude plan" + (usage?.claude?.subscriptionType.map { " · \($0)" } ?? "")).font(.headline)
                        ForEach(windows, id: \.window) { window($0) }
                    }
                }
                if let ollama = usage?.ollama {
                    Card {
                        Text("Ollama" + (ollama.plan.map { " · \($0)" } ?? "")).font(.headline)
                        if let error = ollama.error {
                            Text(error).foregroundStyle(Color.attention)
                        } else {
                            Text("\((ollama.days ?? []).suffix(7).reduce(0) { $0 + $1.requests }) requests in the last 7 days").foregroundStyle(.secondary)
                        }
                    }
                }
                if !agents.isEmpty {
                    Card {
                        Text("By agent").font(.headline)
                        Grid(alignment: .trailing, horizontalSpacing: 24, verticalSpacing: 8) {
                            GridRow {
                                Text("").gridColumnAlignment(.leading)
                                Text("Today")
                                Text("7 days")
                                Text("All time")
                            }
                            .font(.caption).foregroundStyle(.secondary)
                            ForEach(agents, id: \.agent) { agent in
                                Divider()
                                GridRow {
                                    Text(agent.agent).frame(maxWidth: .infinity, alignment: .leading)
                                    total(agent.today)
                                    total(agent.week)
                                    total(agent.total)
                                }
                            }
                        }
                    }
                }
                let busiest = (usage?.sessions ?? []).filter { $0.week.turns > 0 }.sorted { $0.week.costUsd > $1.week.costUsd }.prefix(5)
                if !busiest.isEmpty {
                    Card {
                        Text("Sessions this week").font(.headline)
                        ForEach(Array(busiest), id: \.name) { session in
                            HStack {
                                Text(session.title.isEmpty ? session.name : session.title).lineLimit(1)
                                Text(session.name).font(.callout).foregroundStyle(.secondary)
                                Spacer(minLength: 12)
                                Text(money(session.week.costUsd)).monospacedDigit()
                            }
                        }
                    }
                }
                Text("Costs are at list price; a subscription is not billed per turn.").font(.caption).foregroundStyle(.secondary)
            }
        }
    }

    private func total(_ totals: UsageTotals) -> some View {
        VStack(alignment: .trailing, spacing: 0) {
            Text(money(totals.costUsd))
            Text(Format.plural(totals.turns, "turn")).font(.caption).foregroundStyle(.secondary)
        }
        .monospacedDigit()
    }

    private func window(_ window: Usage.Window) -> some View {
        let used = min(max(window.utilization ?? 0, 0), 1)
        return VStack(alignment: .leading, spacing: 3) {
            HStack {
                Text(window.label)
                Spacer()
                Text(window.utilization == nil ? (window.status == "rejected" ? "used up" : "within limits") : "\(Int((used * 100).rounded()))% used").monospacedDigit()
            }
            ProgressView(value: used)
                .tint(window.status == "rejected" ? .red : used > 0.8 ? .orange : .accentColor)
                .accessibilityLabel(window.label)
            if let resets = window.resetsAt.flatMap(Timestamp.parse), resets > (now ?? Date()) {
                Text("Resets in \(Format.spokenElapsed(resets.timeIntervalSince(now ?? Date())))").font(.caption).foregroundStyle(.secondary)
            }
        }
    }
}
