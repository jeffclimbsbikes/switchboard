import Foundation

enum UnixSocket {
    static func exchange(path: String, request: Data, idleTimeout: TimeInterval) -> AsyncThrowingStream<Data, Error> {
        AsyncThrowingStream { continuation in
            let fd: Int32
            do {
                fd = try connect(path: path, request: request)
            } catch {
                continuation.finish(throwing: error)
                return
            }
            let queue = DispatchQueue(label: "switchboard.socket")
            let reader = DispatchSource.makeReadSource(fileDescriptor: fd, queue: queue)
            let timer = DispatchSource.makeTimerSource(queue: queue)
            timer.schedule(deadline: .now() + idleTimeout)
            timer.setEventHandler {
                continuation.finish(throwing: ControlError.timeout)
            }
            reader.setEventHandler {
                var chunk = [UInt8](repeating: 0, count: 16_384)
                let count = Darwin.read(fd, &chunk, chunk.count)
                if count > 0 {
                    timer.schedule(deadline: .now() + idleTimeout)
                    continuation.yield(Data(chunk[0..<count]))
                } else if count == 0 {
                    continuation.finish()
                } else if errno != EAGAIN && errno != EINTR {
                    continuation.finish(throwing: ControlError.unreachable(String(cString: strerror(errno))))
                }
            }
            reader.setCancelHandler { close(fd) }
            continuation.onTermination = { _ in
                timer.cancel()
                reader.cancel()
            }
            timer.resume()
            reader.resume()
        }
    }

    private static func connect(path: String, request: Data) throws -> Int32 {
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(path.utf8)
        guard bytes.count < MemoryLayout.size(ofValue: address.sun_path) else {
            throw ControlError.unreachable("socket path is too long")
        }
        withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: bytes) }

        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw ControlError.unreachable(String(cString: strerror(errno))) }
        var on: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &on, socklen_t(MemoryLayout<Int32>.size))
        _ = fcntl(fd, F_SETFD, FD_CLOEXEC)

        func fail() -> ControlError {
            let reason = String(cString: strerror(errno))
            close(fd)
            return .unreachable(reason)
        }
        let connected = withUnsafePointer(to: &address) { pointer in
            pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.connect(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard connected == 0 else { throw fail() }
        let sent = request.withUnsafeBytes { Darwin.write(fd, $0.baseAddress, $0.count) }
        guard sent == request.count else { throw fail() }
        _ = fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK)
        return fd
    }
}
