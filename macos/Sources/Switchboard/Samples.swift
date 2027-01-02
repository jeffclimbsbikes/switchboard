#if DEBUG
import Foundation
import SwitchboardKit

/// Invented data for the snapshots, as the engine would send it.
@MainActor
enum Samples {
    static let now = Date(timeIntervalSince1970: 1_767_604_500)

    static func ago(_ minutes: Int) -> String {
        now.addingTimeInterval(Double(-minutes * 60)).formatted(.iso8601)
    }

    static func decode<T: Decodable>(_ type: T.Type, _ object: Any) -> T {
        // Sample data that does not decode is a mistake in this file.
        try! JSONDecoder().decode(T.self, from: JSONSerialization.data(withJSONObject: object))
    }

    static let questions: [String: Any] = [
        "kind": "question", "id": "q1",
        "questions": [[
            "question": "412 photos are sorted. 9 have no date. Where should they go?", "multiSelect": false,
            "options": [
                ["label": "A folder called “No date”", "description": "Easy to sort by hand later."],
                ["label": "Leave them where they are"],
            ],
        ]],
    ]

    static let several: [String: Any] = [
        "kind": "question", "id": "q2",
        "questions": [
            ["question": "Which parts should the export include?", "multiSelect": true,
             "options": [["label": "Photos"], ["label": "Videos"], ["label": "Notes and captions"]]],
            ["question": "Which format?", "multiSelect": false, "options": [["label": "Zip"], ["label": "Folder"]]],
        ],
    ]

    static let approval: [String: Any] = [
        "kind": "approval", "id": "a1", "tool": "Bash", "summary": "rm -rf build/ && npm run build -- --release",
        "options": [
            ["id": "allow", "label": "Allow", "kind": "allow_once"],
            ["id": "always", "label": "Always Allow", "kind": "allow_always"],
            ["id": "deny", "label": "Deny", "kind": "reject_once"],
        ],
    ]

    static func session(_ name: String, _ title: String, _ state: String, _ minutes: Int, agent: String = "claude", pending: [String: Any]? = nil, unreachable: Bool = false) -> [String: Any] {
        var object: [String: Any] = [
            "name": name, "title": title, "agent": agent, "workspace": MachinePath.parent(agent).map { "\($0)/code" } ?? "code",
            "state": state, "createdAt": ago(minutes + 20), "updatedAt": ago(minutes), "stateSince": ago(minutes),
            "cwd": "/Users/alex/code", "live": state != "closed", "activity": [],
        ]
        if agent.hasSuffix("claude") { object["model"] = "claude-opus-5-6" }
        if let pending { object["pending"] = pending }
        if unreachable { object["unreachable"] = true }
        return object
    }

    static func sessions(first: [String: Any]? = nil) -> [[String: Any]] {
        [
            first ?? session("heron", "Sort last month’s photos into folders by day", "waiting", 2, pending: questions),
            session("wren", "Release build", "waiting", 14, agent: "workstation/claude", pending: approval),
            session("vole", "Render the title sequence", "working", 3, agent: "workstation/studio/claude"),
            session("otter", "Fix the flaky login test", "working", 6, agent: "opencode"),
            session("finch", "Update the packing list app’s docs", "working", 1),
            session("lynx", "Weekly notes", "idle", 95),
            session("marten", "Compare backup tools for the home server", "parked", 60 * 26),
            session("stoat", "Rename the photo folders", "closed", 60 * 50),
            session("ibis", "Nightly export", "idle", 60 * 30, agent: "old-laptop/claude", unreachable: true),
        ]
    }

    private static func totals(_ cost: Double, _ turns: Int) -> [String: Any] {
        ["input": 120_000, "output": 18_000, "cacheRead": 0, "cacheWrite": 0, "costUsd": cost, "turns": turns]
    }

    static func snapshot(_ sessions: [[String: Any]]) -> DashboardSnapshot {
        decode(DashboardSnapshot.self, [
            "agents": [
                ["id": "claude", "driver": "claude", "model": "claude-opus-5-6", "description": "Claude Code, for most work.", "default": true, "live": 3],
                ["id": "opencode", "driver": "acp", "description": "OpenCode on an open model.", "live": 1],
                ["id": "workstation/claude", "driver": "claude", "host": "workstation", "live": 1],
                ["id": "workstation/studio/claude", "driver": "claude", "host": "workstation/studio", "live": 1],
            ],
            "catalog": ["claude": [
                ["id": "claude-opus-5-6", "label": "Claude Opus 5.6", "description": "Hard problems and long tasks.", "inputPrice": 5, "outputPrice": 25, "ranks": ["coding": 1], "default": true],
                ["id": "claude-sonnet-5-6", "label": "Claude Sonnet 5.6", "description": "Everyday work.", "inputPrice": 3, "outputPrice": 15, "ranks": ["coding": 4]],
                ["id": "claude-haiku-5-5", "label": "Claude Haiku 5.5", "description": "Quick lookups and small edits.", "inputPrice": 1, "outputPrice": 5, "ranks": ["coding": 11]],
            ]],
            "usage": [
                "claude": ["subscriptionType": "max", "windows": [
                    ["window": "five_hour", "label": "5-hour window", "utilization": 0.34, "resetsAt": now.addingTimeInterval(7600).formatted(.iso8601), "status": "allowed"],
                    ["window": "seven_day", "label": "Weekly, all models", "utilization": 0.86, "resetsAt": now.addingTimeInterval(200_000).formatted(.iso8601), "status": "warning"],
                ]],
                "agents": [
                    ["agent": "claude", "driver": "claude", "today": totals(4.2, 18), "week": totals(31.6, 140), "total": totals(212.4, 1102)],
                    ["agent": "opencode", "driver": "acp", "today": totals(0, 2), "week": totals(0.8, 21), "total": totals(3.1, 90)],
                ],
                "sessions": [
                    ["name": "heron", "agent": "claude", "title": "Sort last month’s photos into folders by day", "today": totals(1.2, 4), "week": totals(6.4, 22), "total": totals(6.4, 22)],
                    ["name": "finch", "agent": "claude", "title": "Update the packing list app’s docs", "today": totals(0.4, 2), "week": totals(2.1, 9), "total": totals(2.1, 9)],
                ],
            ],
            "workspaces": [], "sessions": sessions,
        ])
    }

    static func event(_ seq: Int, _ body: [String: Any]) -> [String: Any] { ["seq": seq, "at": ago(20 - min(seq, 20)), "event": body] }

    private static func tool(_ seq: Int, _ title: String, _ status: String = "done") -> [String: Any] {
        event(seq, ["type": "tool", "id": "t\(seq)", "title": title, "status": status])
    }

    static func conversation(_ session: [String: Any]) -> SessionDetail {
        var events = [
            event(1, ["type": "prompt", "text": "Sort last month’s photos into folders by day. Don’t delete anything."]),
            event(2, ["type": "text", "text": "I’ll look at what is there first, then move each photo by the date it was **taken**, not when the file was copied."]),
            tool(3, "ls ~/Pictures/Import"), tool(4, "Read sort.py"), tool(5, "Write sort.py"), tool(6, "python3 sort.py --dry-run"), tool(7, "python3 sort.py"),
            event(8, ["type": "text", "text": "### Done so far\n\n- 412 photos are in **28 folders**, one per day\n- Nothing was deleted or renamed\n- 9 photos have no date in them\n\nTo run it again:\n\n```sh\npython3 sort.py ~/Pictures/Import\n```\n\n| Day | Photos |\n|---|---|\n| 2026-12-24 | 61 |\n| 2026-12-31 | 38 |"]),
        ]
        if session["pending"] != nil {
            events.append(event(9, ["type": "request", "request": session["pending"]!]))
        }
        return decode(SessionDetail.self, [
            "session": session,
            "subagents": [
                ["id": "s1", "description": "Check the dates inside the photos", "model": "claude-haiku-5-5", "status": "completed", "startedAt": ago(9), "endedAt": ago(7)],
            ],
            "queue": [], "events": events, "lastSeq": events.count, "hasMore": false, "truncated": false,
        ])
    }

    static func working(_ session: [String: Any]) -> SessionDetail {
        let events = [
            event(1, ["type": "prompt", "text": "The login test fails about one run in five. Find out why and fix it."]),
            event(2, ["type": "text", "text": "I’ll run it in a loop to catch a failure, then look at what differs."]),
            tool(3, "npm test -- login --repeat 20"), tool(4, "Read test/login.test.ts"), tool(5, "npm test -- login --repeat 50", "running"),
        ]
        return decode(SessionDetail.self, [
            "session": session,
            "subagents": [
                ["id": "s1", "description": "Search the history for when it started failing", "model": "claude-haiku-5-5", "status": "running", "startedAt": ago(3)],
            ],
            "queue": [["id": 1, "at": ago(1), "text": "Also check the logout test while you are there."]],
            "events": events, "lastSeq": 5, "hasMore": false, "truncated": false,
        ])
    }

    static let machines: [EngineStatus.MachineState] = [
        .init(name: "workstation", reachable: true),
        .init(name: "workstation/studio", reachable: true),
        .init(name: "workstation/studio/render-box", reachable: false, reason: "connection refused"),
        .init(name: "old-laptop", reachable: false, reason: "offline since Tuesday"),
    ]

    static func dashboard(select: String? = "heron", first: [String: Any]? = nil, machines: [EngineStatus.MachineState] = Samples.machines,
                          upstream: EngineStatus.Controller? = .init(name: "homeserver", owner: "alex@example.com", others: []),
                          sessions: [[String: Any]]? = nil, detail: Bool = true) -> DashboardModel {
        let model = DashboardModel { nil }
        let sessions = sessions ?? Samples.sessions(first: first)
        model.apply(status: EngineStatus(machines: machines, upstream: upstream))
        model.apply(snapshot: snapshot(sessions))
        if let select, let session = sessions.first(where: { $0["name"] as? String == select }) {
            model.select(select)
            if detail { model.apply(detail: session["state"] as? String == "working" ? working(session) : conversation(session)) }
        }
        return model
    }

    static let siblings: [Sibling] = [.init(name: "mini", online: true), .init(name: "studio", online: false)]

    static let machineList: [Machine] = decode([Machine].self, [
        ["name": "workstation", "address": "workstation.local", "reachable": true, "agents": ["workstation/claude"], "below": [
            ["name": "workstation/studio", "reachable": true, "agents": ["workstation/studio/claude"], "below": [
                ["name": "workstation/studio/render-box", "reachable": false, "reason": "connection refused", "agents": []],
            ]],
        ]],
        ["name": "old-laptop", "address": "old-laptop.local", "reachable": false, "reason": "offline since Tuesday", "agents": []],
    ])

    /// With `desk` above it and `laptop` above that, a chain of four down to this Mac.
    static let higher: [Above] = [.init(name: "desk", owner: "alex@example.com", account: "alex"), .init(name: "laptop", owner: "alex@example.com", account: "alex")]

    static let portTaken = "another program, or another person's switchboard, already uses port 8788 on this computer. Stop it, or set another port as listen under [link] in the config and restart switchboard"

    static let loop = "a loop: it also controls this switchboard, directly or through others; nothing is passed on until one of them lets go"

    static func pairing(invitation: Int? = nil, request: Bool = false, upstream: Bool = false, others: [[String: Any]]? = [],
                        above: [Above]? = [], reason: String? = nil, problem: String? = nil) -> UpstreamState {
        var object: [String: Any] = problem.map { ["problem": $0] } ?? [:]
        let chain = above.map { $0.map { ["name": $0.name, "owner": $0.owner ?? "", "account": $0.account] } }
        if let seconds = invitation {
            object["invitation"] = ["address": "mini.local", "code": "7F3K-92QM-XD4T", "expiresAt": now.addingTimeInterval(Double(seconds)).formatted(.iso8601)]
        }
        if request {
            object["request"] = ["id": "r1", "name": "homeserver", "owner": "alex@example.com", "account": "alex", "from": "192.0.2.10"]
                .merging(chain.map { ["above": $0] } ?? [:]) { $1 }
        }
        if upstream {
            object["upstream"] = ["name": "homeserver", "owner": "alex@example.com", "account": "alex", "since": ago(60 * 24), "connected": others != nil]
                .merging(others.map { ["others": $0] } ?? [:]) { $1 }
                .merging(chain.map { ["above": $0] } ?? [:]) { $1 }
                .merging(reason.map { ["reason": $0] } ?? [:]) { $1 }
        }
        return decode(UpstreamState.self, object)
    }

    static func machinesModel(_ upstream: UpstreamState = UpstreamState(), machines: [Machine] = [], adding: MachinesModel.Adding = .idle) -> MachinesModel {
        let model = MachinesModel { nil }
        model.apply(machines: machines, upstream: upstream)
        model.apply(adding: adding)
        return model
    }
}
#endif
