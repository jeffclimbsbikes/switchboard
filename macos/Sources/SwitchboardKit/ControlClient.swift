import Foundation

public struct ControlClient: Sendable {
    public var socket: String
    var eventTimeout: TimeInterval = 45
    var requestTimeout: TimeInterval = 15

    public init(socket: String) { self.socket = socket }

    public func status() async throws -> EngineStatus { try await json("GET", "/v1/status") }

    public func checks() async throws -> EngineChecks { try await json("GET", "/v1/checks") }

    public func restart() async throws { _ = try await send("POST", "/v1/restart") }

    public func events() -> AsyncThrowingStream<EngineStatus, Error> {
        let chunks = UnixSocket.exchange(path: socket, request: request("GET", "/v1/events"), idleTimeout: eventTimeout)
        return AsyncThrowingStream { continuation in
            let task = Task {
                var response = HTTPResponseParser()
                var events = EventParser()
                do {
                    for try await chunk in chunks {
                        let body = try response.feed(chunk)
                        if response.status != 0 && response.status != 200 { throw ControlError.badResponse }
                        for event in try events.feed(body) where event.name == "status" {
                            continuation.yield(try JSONDecoder().decode(EngineStatus.self, from: Data(event.data.utf8)))
                        }
                        if response.isComplete { break }
                    }
                    continuation.finish()
                } catch {
                    continuation.finish(throwing: error)
                }
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }

    private func request(_ method: String, _ path: String) -> Data {
        var head = "\(method) \(path) HTTP/1.1\r\nHost: localhost\r\n"
        if method == "POST" { head += "Content-Length: 0\r\n" }
        if path != "/v1/events" { head += "Connection: close\r\n" }
        return Data((head + "\r\n").utf8)
    }

    private func send(_ method: String, _ path: String) async throws -> Data {
        var response = HTTPResponseParser()
        var body = Data()
        for try await chunk in UnixSocket.exchange(path: socket, request: request(method, path), idleTimeout: requestTimeout) {
            body.append(try response.feed(chunk))
            if response.isComplete { break }
        }
        try response.finish()
        guard (200..<300).contains(response.status) else {
            struct Refusal: Decodable { var error: String; var message: String }
            let refusal = try? JSONDecoder().decode(Refusal.self, from: body)
            throw ControlError.refused(status: response.status, code: refusal?.error ?? "unknown", message: refusal?.message ?? "The engine said no.")
        }
        return body
    }

    private func json<T: Decodable>(_ method: String, _ path: String) async throws -> T {
        try JSONDecoder().decode(T.self, from: try await send(method, path))
    }
}
