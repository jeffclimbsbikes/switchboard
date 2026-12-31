import Foundation

public struct EngineCLI: Sendable {
    public struct Failure: Error, Equatable, LocalizedError {
        public var status: Int32
        public var message: String
        public var errorDescription: String? { message }
    }

    public var executable: URL
    public var environment: [String: String]
    var timeout: TimeInterval = 30

    public init(executable: URL, environment: [String: String] = ProcessInfo.processInfo.environment) {
        self.executable = executable
        self.environment = environment
    }

    public func paths() async throws -> EnginePaths {
        let output = try await run(["paths", "--json"])
        return try JSONDecoder().decode(EnginePaths.self, from: output)
    }

    public func initialise(workspaces: [String]) async throws {
        _ = try await run(["init"] + workspaces.flatMap { ["--workspace", $0] })
    }

    /// An app opened from Finder gets a bare PATH, and `init` has to find the agents.
    static func searchPath(_ environment: [String: String]) -> String {
        let home = environment["HOME"] ?? NSHomeDirectory()
        var folders = (environment["PATH"] ?? "/usr/bin:/bin:/usr/sbin:/sbin").split(separator: ":").map(String.init)
        for folder in ["\(home)/.local/bin", "\(home)/.opencode/bin", "/opt/homebrew/bin", "/usr/local/bin"] where !folders.contains(folder) {
            folders.append(folder)
        }
        return folders.joined(separator: ":")
    }

    private func run(_ arguments: [String]) async throws -> Data {
        var environment = environment
        environment["PATH"] = Self.searchPath(environment)
        let (executable, timeout, childEnvironment) = (executable, timeout, environment)
        return try await withCheckedThrowingContinuation { continuation in
            DispatchQueue.global().async {
                continuation.resume(with: Result {
                    try Self.execute(executable, arguments, childEnvironment, timeout)
                })
            }
        }
    }

    private static func execute(_ executable: URL, _ arguments: [String], _ environment: [String: String], _ timeout: TimeInterval) throws -> Data {
        let scratch = FileManager.default.temporaryDirectory.appending(path: "switchboard-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: scratch, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: scratch) }
        let out = scratch.appending(path: "out"), err = scratch.appending(path: "err")
        FileManager.default.createFile(atPath: out.path, contents: nil)
        FileManager.default.createFile(atPath: err.path, contents: nil)

        let process = Process()
        process.executableURL = executable
        process.arguments = arguments
        process.environment = environment
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = try FileHandle(forWritingTo: out)
        process.standardError = try FileHandle(forWritingTo: err)
        let done = DispatchSemaphore(value: 0)
        process.terminationHandler = { _ in done.signal() }
        do { try process.run() } catch {
            throw Failure(status: -1, message: "The engine could not be started: \(error.localizedDescription)")
        }
        if done.wait(timeout: .now() + timeout) == .timedOut {
            process.terminate()
            throw Failure(status: -1, message: "The engine did not answer in time.")
        }
        let output = (try? Data(contentsOf: out)) ?? Data()
        guard process.terminationStatus == 0 else {
            let errors = (try? String(contentsOf: err, encoding: .utf8)) ?? ""
            let text = errors.isEmpty ? String(decoding: output, as: UTF8.self) : errors
            let lines = text.split(separator: "\n").suffix(4).map { $0.replacingOccurrences(of: "[switchboard] ", with: "") }
            throw Failure(status: process.terminationStatus, message: lines.joined(separator: "\n"))
        }
        return output
    }
}
