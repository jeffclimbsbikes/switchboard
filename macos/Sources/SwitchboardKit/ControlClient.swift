import Foundation

extension ControlError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .unreachable: "The engine is not running."
        case .timeout: "The engine did not answer in time."
        case .badResponse: "The engine’s answer could not be read."
        case .refused(_, _, let message): message
        }
    }
}

public enum EngineEvent: Sendable {
    case status(EngineStatus)
    case session(SessionChange)
}

public enum StopMode: String, Sendable { case interrupt, close, clearQueue = "clear_queue" }

private struct Refusal: Decodable {
    var error: String
    var message: String
}

public struct ControlClient: Sendable {
    public var socket: String
    var eventTimeout: TimeInterval = 45
    var requestTimeout: TimeInterval = 15

    public init(socket: String) { self.socket = socket }

    public func status() async throws -> EngineStatus { try await json("GET", "/v1/status") }

    public func checks() async throws -> EngineChecks { try await json("GET", "/v1/checks") }

    public func restart() async throws { _ = try await send("POST", "/v1/restart") }

    public func dashboard() async throws -> DashboardSnapshot { try await json("GET", "/v1/dashboard") }

    public func detail(_ session: String, since: Int? = nil) async throws -> SessionDetail {
        try await json("GET", "/v1/sessions/\(Self.segment(session))" + (since.map { "?since=\($0)" } ?? ""))
    }

    public func send(_ session: String, message: String, now: Bool) async throws -> SendResult {
        struct Body: Encodable { var message: String; var now: Bool }
        return try await json("POST", "/v1/sessions/\(Self.segment(session))/send", Body(message: message, now: now), timeout: 90)
    }

    public func respond(_ session: String, requestId: String, answer: String) async throws {
        struct Body: Encodable { var requestId: String; var answer: String }
        _ = try await send("POST", "/v1/sessions/\(Self.segment(session))/respond", Body(requestId: requestId, answer: answer), timeout: 60)
    }

    public func stop(_ session: String, mode: StopMode) async throws {
        struct Body: Encodable { var mode: String }
        _ = try await send("POST", "/v1/sessions/\(Self.segment(session))/stop", Body(mode: mode.rawValue), timeout: 60)
    }

    public func machines() async throws -> [Machine] { try await json("GET", "/v1/machines") }

    /// Without a code for a machine that only has a new address. `replace` removes one of the same name that does not answer.
    public func addMachine(address: String, code: String?, replace: Bool = false) async throws -> Added {
        struct Body: Encodable { var address: String; var code: String?; var replace: Bool }
        return try await json("POST", "/v1/machines", Body(address: address, code: code, replace: replace), timeout: 60)
    }

    /// The engine answers after a change or about 20 s.
    public func added(_ id: String) async throws -> Added {
        try await json("GET", "/v1/machines/added/\(Self.segment(id))", timeout: 40)
    }

    public func removeMachine(_ name: String) async throws {
        _ = try await send("DELETE", "/v1/machines/\(Self.segment(name))", timeout: 30)
    }

    public func upstream() async throws -> UpstreamState { try await json("GET", "/v1/upstream") }

    public func invite() async throws -> Invitation { try await json("POST", "/v1/upstream/invitation") }

    public func uninvite() async throws { _ = try await send("DELETE", "/v1/upstream/invitation") }

    public func answerControl(_ id: String, allow: Bool) async throws -> UpstreamState {
        struct Body: Encodable { var id: String; var allow: Bool }
        return try await json("POST", "/v1/upstream/answer", Body(id: id, allow: allow))
    }

    public func leaveUpstream() async throws { _ = try await send("DELETE", "/v1/upstream") }

    /// One path segment, so that a name such as `mini/heron` stays one.
    static func segment(_ text: String) -> String {
        let plain = CharacterSet(charactersIn: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_~")
        return text.addingPercentEncoding(withAllowedCharacters: plain) ?? ""
    }

    public func events() -> AsyncThrowingStream<EngineEvent, Error> {
        let chunks = UnixSocket.exchange(path: socket, request: request("GET", "/v1/events"), idleTimeout: eventTimeout)
        return AsyncThrowingStream { continuation in
            let task = Task {
                var response = HTTPResponseParser()
                var events = EventParser()
                do {
                    for try await chunk in chunks {
                        let body = try response.feed(chunk)
                        if response.status != 0 && response.status != 200 { throw ControlError.badResponse }
                        for event in try events.feed(body) {
                            let data = Data(event.data.utf8)
                            if event.name == "status" {
                                continuation.yield(.status(try JSONDecoder().decode(EngineStatus.self, from: data)))
                            } else if event.name == "session", let change = try? JSONDecoder().decode(SessionChange.self, from: data) {
                                continuation.yield(.session(change))
                            }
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

    private func request(_ method: String, _ path: String, body: Data? = nil) -> Data {
        var head = "\(method) \(path) HTTP/1.1\r\nHost: localhost\r\n"
        if body != nil { head += "Content-Type: application/json\r\n" }
        if method == "POST" { head += "Content-Length: \(body?.count ?? 0)\r\n" }
        if path != "/v1/events" { head += "Connection: close\r\n" }
        return Data((head + "\r\n").utf8) + (body ?? Data())
    }

    private static let largest = 32 << 20

    private func send(_ method: String, _ path: String, _ content: (some Encodable)? = String?.none, timeout: TimeInterval? = nil) async throws -> Data {
        var response = HTTPResponseParser()
        var body = Data()
        let message = request(method, path, body: try content.map { try JSONEncoder().encode($0) })
        for try await chunk in UnixSocket.exchange(path: socket, request: message, idleTimeout: timeout ?? requestTimeout) {
            body.append(try response.feed(chunk))
            guard body.count <= Self.largest else { throw ControlError.badResponse }
            if response.isComplete { break }
        }
        try Task.checkCancellation()
        try response.finish()
        guard (200..<300).contains(response.status) else {
            let refusal = try? JSONDecoder().decode(Refusal.self, from: body)
            throw ControlError.refused(status: response.status, code: refusal?.error ?? "unknown", message: refusal?.message ?? "The engine said no.")
        }
        return body
    }

    private func json<T: Decodable>(_ method: String, _ path: String, _ content: (some Encodable)? = String?.none, timeout: TimeInterval? = nil) async throws -> T {
        let data = try await send(method, path, content, timeout: timeout)
        do { return try JSONDecoder().decode(T.self, from: data) } catch { throw ControlError.badResponse }
    }
}
