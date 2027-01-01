import Foundation
import Testing
@testable import SwitchboardKit

@MainActor
struct DepthTests {
    let desk = Above(name: "desk", owner: "alex@example.com", account: "alex")
    let laptop = Above(name: "laptop", account: "alex")

    @Test func listsATreeOfDepthFourUnderEachController() throws {
        let json = #"[{"name":"a","address":"a.local","reachable":true,"below":[{"name":"a/b","reachable":true,"below":[{"name":"a/b/c","reachable":true,"below":[{"name":"a/b/c/d","reachable":false,"reason":"away"}]}]}]},{"name":"e","reachable":true}]"#
        let rows = try JSONDecoder().decode([Machine].self, from: Data(json.utf8)).rows
        #expect(rows.map(\.machine.name) == ["a", "a/b", "a/b/c", "a/b/c/d", "e"])
        #expect(rows.map(\.depth) == [0, 1, 2, 3, 0])
        #expect(rows.map(\.controller) == [nil, "a", "a/b", "a/b/c", nil])
        #expect(rows[3].machine.reason == "away")
        #expect(rows[3].machine.agents.isEmpty)
        #expect(MachinePath.last("a/b/c/d") == "d")
        #expect(MachinePath.parent("a/b/c/d") == "a/b/c")
        #expect(!MachinePath.contains("a/b", "a/bc"))
    }

    @Test func drawsTheChainFromTheTopDownToThisMac() {
        let links = Chain.links(name: "homeserver", owner: "alex@example.com", above: [desk, laptop])
        #expect(links.map(\.name) == ["laptop", "desk", "homeserver", "This Mac"])
        #expect(links.map(\.controls) == ["desk", "homeserver", "this Mac", nil])
        #expect(Chain.unknown(above: "homeserver", []) == nil)
        #expect(Chain.unknown(above: "homeserver", nil) == "Who controls homeserver is not known")
    }

    @Test func asksInTheEnginesWords() throws {
        func request(_ above: String) throws -> ControlRequest {
            try JSONDecoder().decode(ControlRequest.self, from: Data(#"{"id":"1","name":"office","account":"sam","from":"x"\#(above)}"#.utf8))
        }
        let alone = "office will control this machine, and so can whoever controls office, now or later."
        #expect(try request("").consent == alone)
        #expect(try request(#","above":[]"#).consent == alone)
        #expect(try request(#","above":[{"name":"desk","owner":"alex","account":"a"},{"name":"laptop","account":"a"}]"#).consent
            == "office will control this machine, and so will whoever controls office: desk (alex), laptop.")
        #expect(try request(#","above":[{"name":"desk","account":"a"}],"partial":true"#).consent
            == "office will control this machine, and so will whoever controls office: desk. There may be others further up: a link there is down.")
    }

    @Test func saysWhoIsHigherUpAndWhyThereIsALoop() {
        func menu(_ above: [Above]?, reason: String? = nil) -> MenuModel {
            let upstream = EngineStatus.Controller(name: "homeserver", reason: reason, above: above)
            return MenuModel(phase: .running(EngineStatus(upstream: upstream)), registration: .on)
        }
        #expect(menu([desk, laptop]).higher == ["desk (alex@example.com) controls homeserver", "laptop controls desk"])
        #expect(menu([]).higher.isEmpty)
        #expect(menu(nil).higher == ["Who controls homeserver is not known"])
        #expect(menu(nil, reason: "a loop").loop == "a loop")
    }

    @Test func putsDeeperMachinesUnderTheirControllerInTheDashboard() throws {
        let model = DashboardModel { nil }
        model.apply(status: EngineStatus(machines: [.init(name: "mini", reachable: true), .init(name: "mini/studio", reachable: true),
                                                    .init(name: "mini/studio/nas", reachable: false, reason: "connection refused")],
                                         upstream: .init(name: "homeserver", others: [], above: [desk])))
        let snapshot = #"{"agents":[{"id":"mini/studio/nas/claude","driver":"claude","host":"mini/studio/nas","unreachable":true}],"sessions":[{"name":"vole","agent":"mini/studio/claude","state":"working"}]}"#
        model.apply(snapshot: try JSONDecoder().decode(DashboardSnapshot.self, from: Data(snapshot.utf8)))
        #expect(model.tree.map(\.name) == ["desk", "homeserver", "This Mac", "mini", "mini/studio", "mini/studio/nas"])
        #expect(model.tree.map(\.shortName) == ["desk", "homeserver", "This Mac", "mini", "studio", "nas"])
        #expect(model.tree.map(\.depth) == [0, 1, 2, 3, 4, 5])
        #expect(model.tree.map(\.online) == [true, true, true, true, true, false])
        model.place = .machine("mini/studio")
        #expect(model.sections.flatMap(\.sessions).map(\.name) == ["vole"])
        model.place = .machine("mini")
        #expect(model.sections.isEmpty)
    }

    @Test func remindsOfTheKeyOnlyWhenThisMacControlsMachines() throws {
        let model = MachinesModel { nil }
        #expect(model.keyWarning == nil)
        let machines = try JSONDecoder().decode([Machine].self, from: Data(#"[{"name":"mini","reachable":true}]"#.utf8))
        model.apply(machines: machines, upstream: UpstreamState())
        #expect(model.keyWarning == keyStays)
    }
}
