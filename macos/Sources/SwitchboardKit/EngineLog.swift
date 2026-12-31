import Foundation

public struct EngineLog: Sendable {
    public var file: URL

    public init(home: String) {
        file = URL(filePath: home).appending(path: "Library/Logs/Switchboard/engine.log")
    }

    /// True when the latest start, just now, gave up because another engine holds the state directory.
    public func saysAlreadyRunning(within: TimeInterval = 45, now: Date = Date()) -> Bool {
        guard let changed = try? file.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate,
              now.timeIntervalSince(changed) <= within,
              let handle = try? FileHandle(forReadingFrom: file)
        else { return false }
        defer { try? handle.close() }
        let size = (try? handle.seekToEnd()) ?? 0
        try? handle.seek(toOffset: size > 8192 ? size - 8192 : 0)
        let tail = String(decoding: (try? handle.readToEnd()) ?? Data(), as: UTF8.self)
        let latest = tail.components(separatedBy: "=== switchboard-engine start ").last ?? ""
        return latest.contains("switchboard is already running on ")
    }
}
