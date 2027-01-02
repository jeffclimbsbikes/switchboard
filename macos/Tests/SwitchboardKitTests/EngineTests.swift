import Foundation
import Testing
@testable import SwitchboardKit

final class Scratch: Sendable {
    let folder: URL

    init() throws {
        folder = FileManager.default.temporaryDirectory.appending(path: "sb-test-\(UUID().uuidString.prefix(8))")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
    }

    deinit { try? FileManager.default.removeItem(at: folder) }

    @discardableResult
    func write(_ path: String, _ text: String, executable: Bool = false) throws -> URL {
        let file = folder.appending(path: path)
        try FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        try text.write(to: file, atomically: true, encoding: .utf8)
        if executable { try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: file.path) }
        return file
    }

    /// A stand-in for the `switchboard` command: `init` writes the config once, `paths` reports it.
    func command(socket: String) throws -> EngineCLI {
        let config = folder.appending(path: "config.toml").path
        let script = try write("switchboard", """
        #!/bin/sh
        case "$1" in
        paths)
            exists=false; [ -f '\(config)' ] && exists=true
            printf '{"config":"\(config)","configExists":%s,"stateDir":"\(folder.path)","socket":"\(socket)"}' $exists ;;
        check)
            [ -f '\(folder.path)/bad-config' ] && { echo "[switchboard] invalid switchboard config:" >&2; echo "  listne: not known" >&2; exit 1; }
            exit 0 ;;
        init)
            [ -f '\(folder.path)/no-agents' ] && { echo "[switchboard] no agent found; nothing written" >&2; exit 1; }
            [ -f '\(config)' ] && { echo "there is a config already" >&2; exit 1; }
            printf '%s\\n' "$@" > '\(config)'
            echo '{"config":"\(config)","agents":[{"id":"claude","driver":"claude","executable":"/bin/claude"}],"workspaces":[{"id":"site","path":"/a b"}]}' ;;
        esac
        """, executable: true)
        return EngineCLI(executable: script, environment: ["PATH": "/usr/bin:/bin", "HOME": folder.path])
    }
}

struct EngineCLITests {
    @Test func initialisesOnceAndReportsWhereThingsAre() async throws {
        let scratch = try Scratch()
        let cli = try scratch.command(socket: "/s")
        #expect(try await !cli.paths().configExists)
        let result = try await cli.initialise(workspaces: ["/a b", "/c"])
        #expect(result.agents.map(\.id) == ["claude"])
        #expect(result.workspaces.map(\.path) == ["/a b"])
        #expect(try await cli.paths().configExists)
        let written = try String(contentsOf: scratch.folder.appending(path: "config.toml"), encoding: .utf8)
        #expect(written == "init\n--json\n--workspace\n/a b\n--workspace\n/c\n")
        await #expect(throws: EngineCLI.Failure(status: 1, message: "there is a config already", errors: "there is a config already\n")) {
            _ = try await cli.initialise(workspaces: ["/d"])
        }
    }
}
