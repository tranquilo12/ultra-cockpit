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

// MARK: - IPC v4 responses

private struct VariantKey: CodingKey {
    let stringValue: String
    var intValue: Int? { nil }
    init(stringValue: String) { self.stringValue = stringValue }
    init?(intValue: Int) { nil }
}

/// One reason that the daemon gives to refuse a runtime.
public struct AdmissionReasonView: Decodable, Equatable, Sendable {
    /// The name of the reason, such as `CombinedRateExceeded`.
    public let code: String
    /// The values of the reason as text. Empty for a reason without values.
    public let details: [String: String]

    public init(from decoder: Decoder) throws {
        if let code = try? decoder.singleValueContainer().decode(String.self) {
            self.code = code
            details = [:]
            return
        }
        let container = try decoder.container(keyedBy: VariantKey.self)
        guard container.allKeys.count == 1, let key = container.allKeys.first else {
            throw DecodingError.dataCorrupted(
                .init(codingPath: decoder.codingPath, debugDescription: "Invalid admission reason"))
        }
        code = key.stringValue
        guard let fields = try? container.nestedContainer(keyedBy: VariantKey.self, forKey: key)
        else {
            details = ["message": Self.text(in: container, forKey: key)]
            return
        }
        var values: [String: String] = [:]
        for field in fields.allKeys {
            values[field.stringValue] = Self.text(in: fields, forKey: field)
        }
        details = values
    }

    /// `?` for a value of another kind: one detail must not hide the whole refusal.
    private static func text(
        in container: KeyedDecodingContainer<VariantKey>, forKey key: VariantKey
    ) -> String {
        if let value = try? container.decode(String.self, forKey: key) { return value }
        if let value = try? container.decode(Int64.self, forKey: key) { return String(value) }
        if let value = try? container.decode(UInt64.self, forKey: key) { return String(value) }
        if let value = try? container.decode(Bool.self, forKey: key) { return String(value) }
        return "?"
    }
}

public struct RuntimeAdmissionDecision: Decodable, Equatable, Sendable {
    public let allowed: Bool
    public let effective_tail_s: UInt64
    public let proposed_reserved_mcu: Int64
    public let combined_rate_mcu_h: Int64
    public let remaining_rate_capacity_mcu_h: Int64
    public let overrun_exposure_mcu: Int64
    public let required_floor_mcu: Int64
    public let projected_post_admission_mcu: Int64
    public let projected_worst_case_after_overrun_mcu: Int64
    public let reasons: [AdmissionReasonView]
}

public enum PublicIpcPayload: Decodable, Equatable, Sendable {
    case pong(daemonPid: UInt32, daemonInstanceId: UInt64, ledgerVersion: Int64, protocolVersion: UInt32)
    case snapshot(CockpitSnapshot)
    case publicSnapshot(PublicSnapshot)
    case approvalIssued(ApprovalSummaryView)
    case runtimeAdmitted(leaseId: String, decision: RuntimeAdmissionDecision)
    case runtimeRejected(decision: RuntimeAdmissionDecision)
    case stopAccepted(outcome: KillOutcome, affectedLeaseIds: [String], outboxIds: [Int64])
    case connectionReady(RuntimeConnectionView)
    case searchResults([SearchHitView])
    case ack(message: String)
    case error(code: String, message: String)
    case gceApprovalIssued(GceApprovalSummaryView)
    case gceBuildAdmitted(leaseId: String, decision: GceAdmissionDecision)
    case gceBuildRejected(decision: GceAdmissionDecision)
    case gceStatus(GceStatusView)

    private struct PongBody: Decodable {
        let daemon_pid: UInt32
        let daemon_instance_id: UInt64
        let ledger_version: Int64
        let protocol_version: UInt32
    }

    private struct AdmittedBody: Decodable {
        let lease_id: String
        let decision: RuntimeAdmissionDecision
    }

    private struct RejectedBody: Decodable {
        let decision: RuntimeAdmissionDecision
    }

    private struct StopBody: Decodable {
        let outcome: KillOutcome
        let affected_lease_ids: [String]
        let outbox_ids: [Int64]
    }

    private struct AckBody: Decodable {
        let message: String
    }

    private struct ErrorBody: Decodable {
        let code: String
        let message: String
    }

    private struct GceAdmittedBody: Decodable {
        let lease_id: String
        let decision: GceAdmissionDecision
    }

    private struct GceRejectedBody: Decodable {
        let decision: GceAdmissionDecision
    }

    public init(from decoder: Decoder) throws {
        func invalid(_ reason: String) -> DecodingError {
            .dataCorrupted(.init(codingPath: decoder.codingPath, debugDescription: reason))
        }
        let container = try decoder.container(keyedBy: VariantKey.self)
        guard container.allKeys.count == 1, let key = container.allKeys.first else {
            throw invalid("Invalid response payload")
        }
        func body<T: Decodable>(_ type: T.Type) throws -> T {
            try container.decode(type, forKey: key)
        }
        switch key.stringValue {
        case "Pong":
            let pong = try body(PongBody.self)
            self = .pong(
                daemonPid: pong.daemon_pid,
                daemonInstanceId: pong.daemon_instance_id,
                ledgerVersion: pong.ledger_version,
                protocolVersion: pong.protocol_version
            )
        case "Snapshot": self = .snapshot(try body(CockpitSnapshot.self))
        case "PublicSnapshot": self = .publicSnapshot(try body(PublicSnapshot.self))
        case "ApprovalIssued": self = .approvalIssued(try body(ApprovalSummaryView.self))
        case "RuntimeAdmitted":
            let admitted = try body(AdmittedBody.self)
            self = .runtimeAdmitted(leaseId: admitted.lease_id, decision: admitted.decision)
        case "RuntimeRejected":
            self = .runtimeRejected(decision: try body(RejectedBody.self).decision)
        case "StopAccepted":
            let stop = try body(StopBody.self)
            self = .stopAccepted(
                outcome: stop.outcome,
                affectedLeaseIds: stop.affected_lease_ids,
                outboxIds: stop.outbox_ids
            )
        case "ConnectionReady": self = .connectionReady(try body(RuntimeConnectionView.self))
        case "SearchResults": self = .searchResults(try body([SearchHitView].self))
        case "Ack": self = .ack(message: try body(AckBody.self).message)
        case "Error":
            let error = try body(ErrorBody.self)
            self = .error(code: error.code, message: error.message)
        case "GceApprovalIssued":
            self = .gceApprovalIssued(try body(GceApprovalSummaryView.self))
        case "GceBuildAdmitted":
            let admitted = try body(GceAdmittedBody.self)
            self = .gceBuildAdmitted(leaseId: admitted.lease_id, decision: admitted.decision)
        case "GceBuildRejected":
            self = .gceBuildRejected(decision: try body(GceRejectedBody.self).decision)
        case "GceStatus":
            self = .gceStatus(try body(GceStatusView.self))
        default: throw invalid("Unknown response payload \(key.stringValue)")
        }
    }
}

public struct PublicIpcResponse: Decodable, Equatable, Sendable {
    public let protocol_version: UInt32
    public let ok: Bool
    public let idempotency_key: String
    public let payload: PublicIpcPayload
}

public final class UnixIpcClient: Sendable {
    public static let maxFrameBytes = 1_048_576
    public static let protocolVersionV4: UInt32 = 4
    public static let menubarCaller = "local.ultra-cockpit.menubar"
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

    /// Send one IPC v4 request. A human-gated request needs `humanAuth` for exactly this request.
    public func sendCommandV4(
        _ request: PublicIpcRequest,
        idempotencyKey: String = UUID().uuidString.lowercased(),
        caller: String = UnixIpcClient.menubarCaller,
        humanAuth: HumanAuthProof? = nil,
        timeoutSec: Double = 5.0
    ) throws -> PublicIpcResponse {
        let fd = try Self.connectSocket(path: socketPath, timeoutSec: timeoutSec)
        defer { Darwin.close(fd) }

        let line = try Self.lineV4(
            request, idempotencyKey: idempotencyKey, caller: caller, humanAuth: humanAuth)
        try Self.writeAll(fd: fd, data: line)
        let responseLine = try Self.readJsonLine(fd: fd, maxBytes: Self.maxFrameBytes)
        return try JSONDecoder().decode(PublicIpcResponse.self, from: responseLine)
    }

    /// One v4 envelope as a JSON line, with the newline.
    fileprivate static func lineV4(
        _ request: PublicIpcRequest,
        idempotencyKey: String,
        caller: String,
        humanAuth: HumanAuthProof?
    ) throws -> Data {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        var line = try encoder.encode(
            PublicIpcEnvelope(
                protocol_version: protocolVersionV4,
                idempotency_key: idempotencyKey,
                caller: caller,
                human_auth: humanAuth,
                request: request
            ))
        line.append(0x0A) // '\n'
        return line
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

    private var pending = Data()
    private var readOffset = 0
    private var readBuf = [UInt8](repeating: 0, count: 16_384)

    private let onSnapshot: @Sendable (CockpitSnapshot) -> Void
    private let onDisconnected: @Sendable (String?) -> Void
    private let speaksV4: Bool

    public convenience init(
        socketPath: String = UnixIpcPaths.defaultSocketPath,
        onSnapshot: @escaping @Sendable (CockpitSnapshot) -> Void,
        onDisconnected: @escaping @Sendable (String?) -> Void
    ) {
        self.init(
            socketPath: socketPath, speaksV4: false,
            onSnapshot: onSnapshot, onDisconnected: onDisconnected)
    }

    /// The same push stream over IPC v4.
    public static func v4(
        socketPath: String = UnixIpcPaths.defaultSocketPath,
        onSnapshot: @escaping @Sendable (CockpitSnapshot) -> Void,
        onDisconnected: @escaping @Sendable (String?) -> Void
    ) -> UnixPushSubscriber {
        UnixPushSubscriber(
            socketPath: socketPath, speaksV4: true,
            onSnapshot: onSnapshot, onDisconnected: onDisconnected)
    }

    private init(
        socketPath: String,
        speaksV4: Bool,
        onSnapshot: @escaping @Sendable (CockpitSnapshot) -> Void,
        onDisconnected: @escaping @Sendable (String?) -> Void
    ) {
        self.socketPath = socketPath
        self.speaksV4 = speaksV4
        self.onSnapshot = onSnapshot
        self.onDisconnected = onDisconnected
        self.queue.setSpecific(key: queueKey, value: 1)
    }

    private func subscribeLine() throws -> Data {
        let key = "sub-\(UUID().uuidString.lowercased())"
        if speaksV4 {
            return try UnixIpcClient.lineV4(
                .subscribe(SubscribeRequest(since_seq: 0)),
                idempotencyKey: key,
                caller: UnixIpcClient.menubarCaller,
                humanAuth: nil
            )
        }
        var line = try encoder.encode(
            IpcEnvelope(idempotencyKey: key, request: .subscribe(sinceSeq: 0)))
        line.append(0x0A)
        return line
    }

    private enum LineEvent {
        case snapshot(CockpitSnapshot)
        case refusal(String)
        case other
    }

    private func event(from line: Data) throws -> LineEvent {
        if speaksV4 {
            let response = try decoder.decode(PublicIpcResponse.self, from: line)
            if response.ok, case .snapshot(let snapshot) = response.payload {
                return .snapshot(snapshot)
            }
            if !response.ok, case .error(_, let message) = response.payload {
                return .refusal(message)
            }
        } else {
            let response = try decoder.decode(IpcResponse.self, from: line)
            if response.ok, case .snapshot(let snapshot) = response.payload {
                return .snapshot(snapshot)
            }
            if !response.ok, case .error(_, let message) = response.payload {
                return .refusal(message)
            }
        }
        return .other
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
            try UnixIpcClient.writeAll(fd: fd, data: subscribeLine())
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
                    switch try event(from: lineSlice) {
                    case .snapshot(let snap):
                        backoffMs = 250
                        onSnapshot(snap)
                        if stopped { return false }
                    case .refusal(let msg):
                        readOffset = nlIndex + 1
                        failAndReconnect(msg)
                        return false
                    case .other:
                        break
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
