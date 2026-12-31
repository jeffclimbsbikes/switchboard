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
        init)
            [ -f '\(folder.path)/no-agents' ] && { echo "[switchboard] no agent found; nothing written" >&2; exit 1; }
            [ -f '\(config)' ] && { echo "there is a config already" >&2; exit 1; }
            printf '%s\\n' "$@" > '\(config)' ;;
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
        try await cli.initialise(workspaces: ["/a b", "/c"])
        #expect(try await cli.paths().configExists)
        let written = try String(contentsOf: scratch.folder.appending(path: "config.toml"), encoding: .utf8)
        #expect(written == "init\n--workspace\n/a b\n--workspace\n/c\n")
        await #expect(throws: EngineCLI.Failure(status: 1, message: "there is a config already")) {
            try await cli.initialise(workspaces: ["/d"])
        }
    }

    @Test func looksWhereAgentsAreUsuallyInstalled() {
        let path = EngineCLI.searchPath(["PATH": "/usr/bin:/opt/homebrew/bin", "HOME": "/Users/alice"])
        #expect(path == "/usr/bin:/opt/homebrew/bin:/Users/alice/.local/bin:/Users/alice/.opencode/bin:/usr/local/bin")
    }
}

struct EngineLogTests {
    private let gaveUp = "[switchboard] switchboard is already running on /state; stop it first\n"

    @Test func onlyTheLatestStartCounts() throws {
        let scratch = try Scratch()
        let log = EngineLog(home: scratch.folder.path)
        #expect(!log.saysAlreadyRunning())

        let start = "=== switchboard-engine start 2026-01-05T08:00:00Z\n"
        try scratch.write("Library/Logs/Switchboard/engine.log", start + gaveUp)
        #expect(log.saysAlreadyRunning())
        #expect(!log.saysAlreadyRunning(now: Date().addingTimeInterval(600)))

        try scratch.write("Library/Logs/Switchboard/engine.log", start + gaveUp + start + "[switchboard] listening\n")
        #expect(!log.saysAlreadyRunning())
    }
}

private final class Marker {}

struct LauncherTests {
    /// Lays out a bundle around the built launcher, with a "node" that only prints what it was given.
    private func bundle(_ scratch: Scratch) throws -> URL {
        let products = Bundle(for: Marker.self).bundleURL.deletingLastPathComponent()
        let launcher = scratch.folder.appending(path: "App.app/Contents/MacOS/switchboard-engine")
        try FileManager.default.createDirectory(at: launcher.deletingLastPathComponent(), withIntermediateDirectories: true)
        try FileManager.default.copyItem(at: products.appending(path: "switchboard-engine"), to: launcher)
        try scratch.write("App.app/Contents/Helpers/node", "#!/bin/sh\necho \"$@\"\n", executable: true)
        return launcher
    }

    private func run(_ launcher: URL, _ arguments: [String], home: URL, service: Bool) throws -> String {
        let process = Process()
        let pipe = Pipe()
        process.executableURL = launcher
        process.arguments = arguments
        process.environment = service ? ["HOME": home.path, "SWITCHBOARD_SERVICE": "1"] : ["HOME": home.path]
        process.standardOutput = pipe
        try process.run()
        let output = pipe.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        return String(decoding: output, as: UTF8.self)
    }

    @Test func runsTheBundledEngineEvenThroughASymlinkAndLogsOnlyAsTheService() throws {
        let scratch = try Scratch()
        let launcher = try bundle(scratch)
        let link = scratch.folder.appending(path: "switchboard")
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: launcher)

        let said = try run(link, ["status", "--json"], home: scratch.folder, service: true)
        #expect(said.hasSuffix("/App.app/Contents/Resources/engine/dist/cli.js status --json\n"))

        let log = scratch.folder.appending(path: "Library/Logs/Switchboard/engine.log")
        #expect(!FileManager.default.fileExists(atPath: log.path))
        #expect(try run(launcher, ["serve"], home: scratch.folder, service: true).isEmpty)
        let written = try String(contentsOf: log, encoding: .utf8)
        #expect(written.hasPrefix("=== switchboard-engine start "))
        #expect(written.hasSuffix("cli.js serve\n"))
    }

    @Test func rotatesABigLogOnStart() throws {
        let scratch = try Scratch()
        let launcher = try bundle(scratch)
        try scratch.write("Library/Logs/Switchboard/engine.log", String(repeating: "x", count: 10 << 20))
        _ = try run(launcher, ["serve"], home: scratch.folder, service: true)
        let folder = scratch.folder.appending(path: "Library/Logs/Switchboard")
        #expect(try Data(contentsOf: folder.appending(path: "engine.log.1")).count == 10 << 20)
        #expect(try Data(contentsOf: folder.appending(path: "engine.log")).count < 1000)
    }
}
