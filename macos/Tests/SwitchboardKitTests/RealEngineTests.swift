import Foundation
import Testing
@testable import SwitchboardKit

private let program = ProcessInfo.processInfo.environment["SWITCHBOARD_BIN"]

/// The app's client against a real engine, in a home of its own. Set SWITCHBOARD_BIN to the built `switchboard`
/// command, such as an absolute path to dist/cli.js, to run it.
@Suite(.enabled(if: program?.isEmpty == false))
struct RealEngineTests {
    private let scratch: Scratch
    private let cli: EngineCLI

    init() throws {
        scratch = try Scratch()
        // Found by `init`, never run: nothing here starts a session.
        for name in ["claude", "opencode"] {
            try scratch.write("bin/\(name)", "#!/bin/sh\nexit 1\n", executable: true)
        }
        try FileManager.default.createDirectory(at: scratch.folder.appending(path: "site"), withIntermediateDirectories: true)
        let inherited = ProcessInfo.processInfo.environment["PATH"] ?? "/usr/bin:/bin"
        let bin = program ?? "false"
        let command = try scratch.write("switchboard", "#!/bin/sh\nexec \(bin.hasSuffix(".js") ? "node " : "")\(bin) \"$@\"\n", executable: true)
        cli = EngineCLI(executable: command, environment: [
            "HOME": scratch.folder.path,
            "PATH": "\(scratch.folder.path)/bin:\(inherited)",
            "SHELL": "/bin/sh",
        ])
    }

    private func serve(service: Bool) throws -> Process {
        let process = Process()
        process.executableURL = cli.executable
        process.arguments = ["serve"]
        process.environment = service ? cli.environment.merging(["SWITCHBOARD_SERVICE": "1"]) { $1 } : cli.environment
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        try process.run()
        return process
    }

    private func status(of client: ControlClient) async throws -> EngineStatus {
        for _ in 0..<200 {
            if let status = try? await client.status() { return status }
            try await Task.sleep(for: .milliseconds(100))
        }
        return try await client.status()
    }

    @Test(.timeLimit(.minutes(1))) func pathsInitServeStatusEventsRestart() async throws {
        let before = try await cli.paths()
        #expect(!before.configExists)

        let written = try await cli.initialise(workspaces: [scratch.folder.appending(path: "site").path])
        #expect(written.agents.map(\.id) == ["claude", "opencode"])
        #expect(written.workspaces.count == 1)
        #expect(written.agents.allSatisfy { $0.executable?.contains(scratch.folder.lastPathComponent) == true })
        #expect(try await cli.paths().configExists)
        await #expect(throws: EngineCLI.Failure.self) { _ = try await cli.initialise(workspaces: [scratch.folder.path]) }

        // The default port may be in use on this machine.
        let config = URL(filePath: written.config)
        let text = try String(contentsOf: config, encoding: .utf8).replacingOccurrences(of: "127.0.0.1:8787", with: "127.0.0.1:0")
        try text.write(to: config, atomically: false, encoding: .utf8)

        let engine = try serve(service: true)
        defer { if engine.isRunning { kill(engine.processIdentifier, SIGKILL) } }
        let client = ControlClient(socket: before.socket)
        let running = try await status(of: client)
        #expect(running.api == 1)
        #expect(running.service)
        #expect(running.state == .running)

        let checks = try await client.checks()
        #expect(checks.agents.map(\.id) == ["claude", "opencode"])
        #expect(checks.workspaces.first?.state == "ok")

        let second = try serve(service: false)
        try await second.exited()
        #expect(second.terminationStatus == 4)

        var events = client.events().makeAsyncIterator()
        guard case .status(let first) = try await events.next() else {
            Issue.record("the stream does not start with the status")
            return
        }
        #expect(first.pid == running.pid)
        try await client.restart()
        while try await events.next() != nil {}
        try await engine.exited()
        #expect(engine.terminationStatus == 0)

        let byHand = try serve(service: false)
        defer { if byHand.isRunning { kill(byHand.processIdentifier, SIGKILL) } }
        #expect(try await !status(of: client).service)
        byHand.terminate()
        try await byHand.exited()
    }
}
