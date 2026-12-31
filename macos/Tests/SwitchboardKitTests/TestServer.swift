import Foundation

/// A real HTTP server on a real Unix socket, scripted per request.
final class TestServer: @unchecked Sendable {
    struct Connection {
        let fd: Int32
        func write(_ text: String) { write(Data(text.utf8)) }
        func write(_ data: Data) {
            _ = data.withUnsafeBytes { Darwin.write(fd, $0.baseAddress, $0.count) }
        }
        /// Sends the bytes a few at a time, so the reader sees partial reads.
        func trickle(_ data: Data, by size: Int) {
            for start in stride(from: 0, to: data.count, by: size) {
                write(data.subdata(in: start..<min(start + size, data.count)))
                usleep(200)
            }
        }
        /// Returns when the client hangs up or the server stops.
        func waitForClose() {
            var byte: UInt8 = 0
            while Darwin.read(fd, &byte, 1) > 0 {}
        }
    }

    typealias Handler = @Sendable (_ requestLine: String, _ connection: Connection) -> Void

    let path: String
    private let listener: Int32
    private let lock = NSLock()
    private var open: Set<Int32> = []
    private var seen: [String] = []
    private var sent: [String: String] = [:]

    var requests: [String] { lock.withLock { seen } }
    /// The body of the last request with this first line.
    func body(of line: String) -> String? { lock.withLock { sent[line] } }

    init(path: String = TestServer.freshPath(), handler: @escaping Handler) {
        self.path = path
        unlink(path)
        listener = socket(AF_UNIX, SOCK_STREAM, 0)
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: Array(path.utf8)) }
        let bound = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(listener, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) }
        }
        precondition(bound == 0 && listen(listener, 16) == 0, "cannot listen on \(path)")
        Thread.detachNewThread { [self, listener] in
            while true {
                let fd = accept(listener, nil, nil)
                if fd < 0 { return }
                var on: Int32 = 1
                setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &on, socklen_t(MemoryLayout<Int32>.size))
                lock.withLock { _ = open.insert(fd) }
                Thread.detachNewThread { [self] in
                    if let (line, body) = Self.readRequest(fd) {
                        lock.withLock {
                            seen.append(line)
                            sent[line] = body
                        }
                        handler(line, Connection(fd: fd))
                    }
                    lock.withLock { if open.remove(fd) != nil { close(fd) } }
                }
            }
        }
    }

    private static func readRequest(_ fd: Int32) -> (line: String, body: String)? {
        var data = Data()
        var buffer = [UInt8](repeating: 0, count: 4096)
        while true {
            let count = Darwin.read(fd, &buffer, buffer.count)
            guard count > 0 else { return nil }
            data.append(contentsOf: buffer[0..<count])
            guard let end = data.firstRange(of: Data("\r\n\r\n".utf8)) else { continue }
            let head = String(decoding: data[data.startIndex..<end.lowerBound], as: UTF8.self).components(separatedBy: "\r\n")
            let length = head.compactMap { line in
                line.lowercased().hasPrefix("content-length:") ? Int(line.dropFirst(15).trimmingCharacters(in: .whitespaces)) : nil
            }.first ?? 0
            let body = data[end.upperBound...]
            if body.count >= length { return (head[0], String(decoding: body, as: UTF8.self)) }
        }
    }

    func stop() {
        close(listener)
        unlink(path)
        lock.withLock { for fd in open { shutdown(fd, SHUT_RDWR) } }
    }

    static func freshPath() -> String {
        NSTemporaryDirectory() + "sb-\(UUID().uuidString.prefix(8)).sock"
    }
}

extension Process {
    /// Unlike waitUntilExit(), which can miss the exit when it is called from another thread than run().
    func exited() async throws {
        while isRunning { try await Task.sleep(for: .milliseconds(20)) }
    }
}

enum Fixture {
    static func data(_ name: String) -> Data {
        let repository = URL(filePath: #filePath).appending(path: "../../../..").standardized
        return try! Data(contentsOf: repository.appending(path: "test/fixtures/control/\(name).json"))
    }

    static func line(_ name: String) -> String {
        var object = try! JSONSerialization.jsonObject(with: data(name)) as! [String: Any]
        if name == "status" { object["service"] = object["service"] ?? true }
        return String(decoding: try! JSONSerialization.data(withJSONObject: object), as: UTF8.self)
    }

    static func response(_ body: Data, status: String = "200 OK") -> Data {
        Data("HTTP/1.1 \(status)\r\nContent-Type: application/json\r\nContent-Length: \(body.count)\r\n\r\n".utf8) + body
    }

    static let streamHead = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n"

    static func chunk(_ text: String) -> String {
        "\(String(text.utf8.count, radix: 16))\r\n\(text)\r\n"
    }

    static func event(_ json: String) -> String { "event: status\ndata: \(json)\n\n" }

    /// An engine that answers every call of the contract with the fixtures and keeps the stream open.
    static let engine: TestServer.Handler = { request, connection in
        if request.hasPrefix("GET /v1/events") {
            connection.write(streamHead + chunk(event(line("status"))))
            connection.waitForClose()
        } else if request.hasPrefix("GET /v1/status") {
            connection.write(response(data("status")))
        } else if request.hasPrefix("GET /v1/checks") {
            connection.write(response(data("checks")))
        } else if request.hasPrefix("POST /v1/restart") {
            connection.write(response(Data(#"{"state":"finishing"}"#.utf8), status: "202 Accepted"))
        } else {
            connection.write(response(Data(#"{"error":"not_found","message":"No such thing."}"#.utf8), status: "404 Not Found"))
        }
    }
}
