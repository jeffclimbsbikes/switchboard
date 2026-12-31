import Foundation

public enum ControlError: Error, Equatable {
    case unreachable(String)
    case timeout
    case badResponse
    case refused(status: Int, code: String, message: String)
}

struct HTTPResponseParser {
    private enum Body { case head, length(Int), chunkSize, chunk(Int), chunkEnd, untilClose, done }

    private static let limit = 8 << 20
    private var buffer = Data()
    private var body = Body.head
    private(set) var status = 0

    var isComplete: Bool { if case .done = body { true } else { false } }

    mutating func feed(_ data: Data) throws -> Data {
        buffer.append(data)
        var output = Data()
        while try step(&output) {}
        guard buffer.count <= Self.limit else { throw ControlError.badResponse }
        return output
    }

    func finish() throws {
        switch body {
        case .done, .untilClose: return
        default: throw ControlError.badResponse
        }
    }

    private mutating func step(_ output: inout Data) throws -> Bool {
        switch body {
        case .head:
            guard let end = buffer.firstRange(of: Data("\r\n\r\n".utf8)) else { return false }
            try readHead(String(decoding: buffer[buffer.startIndex..<end.lowerBound], as: UTF8.self))
            buffer.removeSubrange(buffer.startIndex..<end.upperBound)
        case .length(let remaining):
            let piece = buffer.prefix(remaining)
            output.append(piece)
            buffer.removeFirst(piece.count)
            body = piece.count == remaining ? .done : .length(remaining - piece.count)
            return false
        case .chunkSize:
            guard let line = takeLine() else { return false }
            let hex = line.prefix { $0 != ";" }.trimmingCharacters(in: .whitespaces)
            guard let size = Int(hex, radix: 16), size >= 0, size <= Self.limit else { throw ControlError.badResponse }
            body = size == 0 ? .done : .chunk(size)
        case .chunk(let remaining):
            guard !buffer.isEmpty else { return false }
            let piece = buffer.prefix(remaining)
            output.append(piece)
            buffer.removeFirst(piece.count)
            body = piece.count == remaining ? .chunkEnd : .chunk(remaining - piece.count)
        case .chunkEnd:
            guard takeLine() != nil else { return false }
            body = .chunkSize
        case .untilClose:
            output.append(buffer)
            buffer.removeAll()
            return false
        case .done:
            return false
        }
        return true
    }

    private mutating func takeLine() -> String? {
        guard let end = buffer.firstRange(of: Data("\r\n".utf8)) else { return nil }
        let line = String(decoding: buffer[buffer.startIndex..<end.lowerBound], as: UTF8.self)
        buffer.removeSubrange(buffer.startIndex..<end.upperBound)
        return line
    }

    private mutating func readHead(_ head: String) throws {
        let lines = head.components(separatedBy: "\r\n")
        let first = lines[0].split(separator: " ")
        guard first.count >= 2, first[0].hasPrefix("HTTP/1."), let code = Int(first[1]) else { throw ControlError.badResponse }
        status = code
        var headers: [String: String] = [:]
        for line in lines.dropFirst() {
            let parts = line.split(separator: ":", maxSplits: 1)
            if parts.count == 2 { headers[parts[0].lowercased()] = parts[1].trimmingCharacters(in: .whitespaces) }
        }
        if headers["transfer-encoding"]?.lowercased().contains("chunked") == true {
            body = .chunkSize
        } else if let length = headers["content-length"].flatMap(Int.init), length >= 0 {
            body = length == 0 ? .done : .length(length)
        } else {
            body = .untilClose
        }
    }
}

struct ServerEvent: Equatable {
    var name: String
    var data: String
}

struct EventParser {
    private var buffer = Data()
    private var name = "message"
    private var lines: [String] = []

    mutating func feed(_ data: Data) throws -> [ServerEvent] {
        buffer.append(data)
        var events: [ServerEvent] = []
        while let newline = buffer.firstIndex(of: 0x0A) {
            var line = String(decoding: buffer[buffer.startIndex..<newline], as: UTF8.self)
            buffer.removeSubrange(buffer.startIndex...newline)
            if line.hasSuffix("\r") { line.removeLast() }
            if line.isEmpty {
                if !lines.isEmpty { events.append(ServerEvent(name: name, data: lines.joined(separator: "\n"))) }
                (name, lines) = ("message", [])
                continue
            }
            let parts = line.split(separator: ":", maxSplits: 1, omittingEmptySubsequences: false)
            var value = parts.count > 1 ? String(parts[1]) : ""
            if value.hasPrefix(" ") { value.removeFirst() }
            if parts[0] == "event" { name = value } else if parts[0] == "data" { lines.append(value) }
        }
        guard buffer.count <= 8 << 20 else { throw ControlError.badResponse }
        return events
    }
}
