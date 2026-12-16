import Darwin
import Foundation

public enum UnixIpcError: Error, LocalizedError {
    case socketPathTooLong(String)
    case connectFailed(path: String, errno: Int32)
    case writeFailed(errno: Int32)
    case readFailed(errno: Int32)
    case closedByPeer
    case frameTooLarge
    case invalidUtf8
    case timeout

    public var errorDescription: String? {
        switch self {
        case .socketPathTooLong(let p):
            return "Socket path exceeds AF_UNIX limit: \(p)"
        case .connectFailed(let path, let code):
            return "Cannot connect to ultra-daemon at \(path): \(String(cString: strerror(code)))"
        case .writeFailed(let code):
            return "IPC write error: \(String(cString: strerror(code)))"
        case .readFailed(let code):
            return "IPC read error: \(String(cString: strerror(code)))"
        case .closedByPeer:
            return "Daemon closed IPC connection"
        case .frameTooLarge:
            return "IPC response exceeded 1 MiB frame limit"
        case .invalidUtf8:
            return "Daemon returned non-UTF-8 IPC frame"
        case .timeout:
            return "Daemon IPC request timed out"
        }
    }
}

public enum UnixIpcPaths {
    public static var defaultSocketPath: String {
        if let env = ProcessInfo.processInfo.environment["ULTRA_SOCKET_PATH"], !env.isEmpty {
            return env
        }
        return "\(NSHomeDirectory())/.local/share/ultra-cockpit/daemon.sock"
    }

    public static var defaultStateDir: String {
        "\(NSHomeDirectory())/.local/share/ultra-cockpit"
    }
}

public final class UnixIpcClient: Sendable {
    public static let maxFrameBytes = 1_048_576
    public let socketPath: String

    public init(socketPath: String = UnixIpcPaths.defaultSocketPath) {
        self.socketPath = socketPath
    }

    public func sendCommand(_ request: IpcRequest, timeoutSec: Double = 5.0) throws -> IpcResponse {
        let fd = try Self.connectSocket(path: socketPath, timeoutSec: timeoutSec)
        defer { Darwin.close(fd) }

        let envelope = IpcEnvelope(request: request)
        var lineData = try JSONEncoder().encode(envelope)
        lineData.append(0x0A) // '\n'

        try Self.writeAll(fd: fd, data: lineData)
        let responseLine = try Self.readJsonLine(fd: fd, maxBytes: Self.maxFrameBytes)
        return try JSONDecoder().decode(IpcResponse.self, from: responseLine)
    }

    public static func connectSocket(path: String, timeoutSec: Double?) throws -> Int32 {
        let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else {
            throw UnixIpcError.connectFailed(path: path, errno: errno)
        }

        var noSigPipe: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &noSigPipe, socklen_t(MemoryLayout<Int32>.size))

        if let timeoutSec, timeoutSec > 0 {
            let secs = Int(timeoutSec)
            let usecs = Int32((timeoutSec - Double(secs)) * 1_000_000.0)
            var tv = timeval(tv_sec: secs, tv_usec: usecs)
            setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
            setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
        }

        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let pathUtf8 = Array(path.utf8)
        let maxSunPath = MemoryLayout.size(ofValue: addr.sun_path)
        guard pathUtf8.count + 1 <= maxSunPath else {
            Darwin.close(fd)
            throw UnixIpcError.socketPathTooLong(path)
        }
        withUnsafeMutableBytes(of: &addr.sun_path) { (rawPtr: UnsafeMutableRawBufferPointer) in
            rawPtr.initializeMemory(as: UInt8.self, repeating: 0)
            for (idx, byte) in pathUtf8.enumerated() {
                rawPtr[idx] = byte
            }
        }
        addr.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)

        let res = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sockPtr in
                Darwin.connect(fd, sockPtr, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        if res != 0 {
            let code = errno
            Darwin.close(fd)
            throw UnixIpcError.connectFailed(path: path, errno: code)
        }
        return fd
    }

    public static func writeAll(fd: Int32, data: Data) throws {
        var sent = 0
        let total = data.count
        try data.withUnsafeBytes { raw in
            guard let base = raw.baseAddress else { return }
            while sent < total {
                let n = Darwin.write(fd, base.advanced(by: sent), total - sent)
                if n > 0 {
                    sent += n
                } else if n < 0 && errno == EINTR {
                    continue
                } else if n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK) {
                    throw UnixIpcError.timeout
                } else {
                    throw UnixIpcError.writeFailed(errno: errno)
                }
            }
        }
    }

    private static func readJsonLine(fd: Int32, maxBytes: Int) throws -> Data {
        var buffer = Data()
        buffer.reserveCapacity(1024)
        var chunk = [UInt8](repeating: 0, count: 4096)

        while true {
            let n = Darwin.read(fd, &chunk, chunk.count)
            if n == 0 {
                if buffer.isEmpty {
                    throw UnixIpcError.closedByPeer
                }
                return buffer
            }
            if n < 0 {
                let code = errno
                if code == EINTR { continue }
                if code == EAGAIN || code == EWOULDBLOCK {
                    throw UnixIpcError.timeout
                }
                throw UnixIpcError.readFailed(errno: code)
            }
            if let nlIdx = chunk[0..<n].firstIndex(of: 0x0A) {
                let appendCount = nlIdx
                if buffer.count + appendCount > maxBytes {
                    throw UnixIpcError.frameTooLarge
                }
                buffer.append(contentsOf: chunk[0..<appendCount])
                return buffer
            } else {
                if buffer.count + n > maxBytes {
                    throw UnixIpcError.frameTooLarge
                }
                buffer.append(contentsOf: chunk[0..<n])
            }
        }
    }
}

/// Zero-polling persistent UDS push subscriber (`Subscribe { since_seq }`).
/// Driven strictly by a kernel `kqueue` `DispatchSource` read source (zero idle threads, zero wakeups).
public final class UnixPushSubscriber: @unchecked Sendable {
    public let socketPath: String

    private let queue = DispatchQueue(label: "local.ultra-cockpit.ipc-push", qos: .utility)
    private let queueKey = DispatchSpecificKey<UInt8>()
    private let decoder = JSONDecoder()
    private let encoder = JSONEncoder()

    private var isRunning = false
    private var stopped = false
    private var readSource: DispatchSourceRead?
    private var reconnectTimer: DispatchSourceTimer?
    private var backoffMs = 250
    private var lastSeq: UInt64 = 0

    private var pending = Data()
    private var readOffset = 0
    private var readBuf = [UInt8](repeating: 0, count: 16_384)

    private let onSnapshot: @Sendable (CockpitSnapshot) -> Void
    private let onDisconnected: @Sendable (String?) -> Void

    public init(
        socketPath: String = UnixIpcPaths.defaultSocketPath,
        onSnapshot: @escaping @Sendable (CockpitSnapshot) -> Void,
        onDisconnected: @escaping @Sendable (String?) -> Void
    ) {
        self.socketPath = socketPath
        self.onSnapshot = onSnapshot
        self.onDisconnected = onDisconnected
        self.queue.setSpecific(key: queueKey, value: 1)
    }

    deinit {
        if readSource != nil || reconnectTimer != nil {
            stop()
        }
    }

    public func start() {
        queue.async { [weak self] in
            guard let self, !self.isRunning else { return }
            self.stopped = false
            self.isRunning = true
            self.backoffMs = 250
            self.connectNow()
        }
    }

    public func stop() {
        let tearDown = {
            self.stopped = true
            self.isRunning = false
            self.cancelSources()
            self.pending.removeAll(keepingCapacity: false)
            self.readOffset = 0
        }
        if DispatchQueue.getSpecific(key: queueKey) != nil {
            tearDown()
        } else {
            queue.sync(execute: tearDown)
        }
    }

    private func cancelSources() {
        if let timer = reconnectTimer {
            reconnectTimer = nil
            timer.cancel()
        }
        if let src = readSource {
            readSource = nil
            src.cancel()
        }
    }

    private func connectNow() {
        guard !stopped, isRunning else { return }
        cancelSources()
        pending.removeAll(keepingCapacity: true)
        readOffset = 0

        let fd: Int32
        do {
            fd = try UnixIpcClient.connectSocket(path: socketPath, timeoutSec: 2.0)
        } catch {
            onDisconnected(error.localizedDescription)
            scheduleReconnect()
            return
        }

        // Send Subscribe while socket is still blocking so initial handshake writes completely.
        do {
            let env = IpcEnvelope(
                idempotencyKey: "sub-\(UUID().uuidString.lowercased())",
                request: .subscribe(sinceSeq: 0)
            )
            var reqData = try encoder.encode(env)
            reqData.append(0x0A)
            try UnixIpcClient.writeAll(fd: fd, data: reqData)
        } catch {
            Darwin.close(fd)
            onDisconnected(error.localizedDescription)
            scheduleReconnect()
            return
        }

        // Clear timeouts and switch to non-blocking mode; DispatchSource cancel handler owns Darwin.close(fd).
        var zeroTv = timeval(tv_sec: 0, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &zeroTv, socklen_t(MemoryLayout<timeval>.size))
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &zeroTv, socklen_t(MemoryLayout<timeval>.size))
        let flags = fcntl(fd, F_GETFL, 0)
        if flags < 0 || fcntl(fd, F_SETFL, flags | O_NONBLOCK) != 0 {
            let errStr = String(cString: strerror(errno))
            Darwin.close(fd)
            onDisconnected(errStr)
            scheduleReconnect()
            return
        }

        let source = DispatchSource.makeReadSource(fileDescriptor: fd, queue: queue)
        source.setCancelHandler {
            Darwin.close(fd)
        }
        source.setEventHandler { [weak self] in
            self?.handleReadable(fd: fd)
        }
        readSource = source
        source.resume()
    }

    private func handleReadable(fd: Int32) {
        while !stopped {
            let n = readBuf.withUnsafeMutableBytes { bufPtr -> Int in
                guard let base = bufPtr.baseAddress else { return -1 }
                return Darwin.read(fd, base, bufPtr.count)
            }
            if n > 0 {
                pending.append(contentsOf: readBuf[0..<n])
                if (pending.count - readOffset) > UnixIpcClient.maxFrameBytes * 2 {
                    failAndReconnect("IPC stream exceeded buffer limit")
                    return
                }
                continue
            }
            if n == 0 {
                if !drainPendingLines() { return }
                if !stopped {
                    failAndReconnect("Daemon closed IPC socket")
                }
                return
            }
            let code = errno
            if code == EINTR { continue }
            if code == EAGAIN || code == EWOULDBLOCK { break }
            failAndReconnect(String(cString: strerror(code)))
            return
        }
        _ = drainPendingLines()
    }

    private func drainPendingLines() -> Bool {
        while readOffset < pending.count {
            guard let nlIndex = pending[readOffset...].firstIndex(of: 0x0A) else {
                break
            }
            if nlIndex > readOffset {
                let lineSlice = pending[readOffset..<nlIndex]
                do {
                    let resp = try decoder.decode(IpcResponse.self, from: lineSlice)
                    if resp.ok, case .snapshot(let snap) = resp.payload {
                        lastSeq = snap.snapshotSeq
                        backoffMs = 250
                        onSnapshot(snap)
                        if stopped { return false }
                    } else if !resp.ok, case .error(_, let msg) = resp.payload {
                        readOffset = nlIndex + 1
                        failAndReconnect(msg)
                        return false
                    }
                } catch {
                    readOffset = nlIndex + 1
                    failAndReconnect("IPC decode error: \(error.localizedDescription)")
                    return false
                }
            }
            readOffset = nlIndex + 1
        }
        if readOffset == pending.count {
            pending.removeAll(keepingCapacity: true)
            readOffset = 0
        } else if readOffset > 16_384 {
            pending.removeSubrange(0..<readOffset)
            readOffset = 0
        }
        return true
    }

    private func failAndReconnect(_ reason: String?) {
        if let src = readSource {
            readSource = nil
            src.cancel()
        }
        guard !stopped else { return }
        onDisconnected(reason)
        scheduleReconnect()
    }

    private func scheduleReconnect() {
        guard !stopped, isRunning else { return }
        reconnectTimer?.cancel()
        let delayMs = backoffMs
        backoffMs = min(5_000, backoffMs * 2)

        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(
            deadline: .now() + .milliseconds(delayMs),
            leeway: .milliseconds(50)
        )
        timer.setEventHandler { [weak self] in
            guard let self else { return }
            self.reconnectTimer?.cancel()
            self.reconnectTimer = nil
            self.connectNow()
        }
        reconnectTimer = timer
        timer.resume()
    }
}
