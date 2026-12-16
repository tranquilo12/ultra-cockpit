import CUltraShm
import Darwin
import Foundation

@testable import UltraCockpitCore

/// A stand-in daemon on a temporary Unix socket. It answers IPC v4 with fixed values, so the
/// real `CockpitStore` receives them over its real subscriber and client.
///
/// It never opens the socket, the status page or the ledger of the installed daemon.
final class StandInDaemon: @unchecked Sendable {
    let socketPath: String
    let shmPath: String
    private let directory: String
    private let lock = NSLock()
    private var listener: Int32 = -1
    private var clients: Set<Int32> = []
    /// Request name, such as `Subscribe`, to the JSON payload of its reply.
    private var replies: [String: String] = [:]

    init() throws {
        // `sun_path` holds 104 bytes, so the folder name stays short.
        directory = "/tmp/ucr-" + UUID().uuidString.prefix(8).lowercased()
        try FileManager.default.createDirectory(
            atPath: directory, withIntermediateDirectories: true,
            attributes: [.posixPermissions: 0o700])
        socketPath = directory + "/d.sock"
        shmPath = directory + "/status.shm"
    }

    func reply(_ request: String, payload: String) {
        lock.withLock { replies[request] = payload }
    }

    func snapshot(_ snapshot: CockpitSnapshot) throws {
        let json = String(decoding: try JSONEncoder().encode(snapshot), as: UTF8.self)
        reply("Subscribe", payload: "{\"Snapshot\":\(json)}")
    }

    /// The status page v3 that the store reads when the daemon does not answer.
    func writeStatusPage(snapshotSeq: UInt64, capturedWallS: Int64) throws {
        var copy = UltraShmCopy()
        copy.daemon_pid = UInt32(getpid())
        copy.daemon_instance_id = 0x5EED_0001
        copy.snapshot_seq = snapshotSeq
        copy.captured_wall_s = capturedWallS
        copy.ledger_age_s = 42
        copy.ledger_age_known = 1
        copy.max_combined_rate_mcu_h = 18_000
        copy.colab_available_mcu = 742_300
        copy.colab_floor_mcu = 80_000
        copy.colab_balance_recorded = 1
        var page = [UInt8](repeating: 0, count: Int(ULTRA_SHM_PAGE_BYTES))
        page.withUnsafeMutableBytes { raw in
            ultra_shm_write_test_page(raw.baseAddress, &copy, 2)
        }
        try Data(page).write(to: URL(fileURLWithPath: shmPath))
    }

    func start() throws {
        let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw UnixIpcError.connectFailed(path: socketPath, errno: errno) }
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(socketPath.utf8)
        withUnsafeMutableBytes(of: &address.sun_path) { raw in
            raw.initializeMemory(as: UInt8.self, repeating: 0)
            raw.copyBytes(from: bytes)
        }
        address.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        unlink(socketPath)
        let bound = withUnsafePointer(to: &address) { pointer in
            pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard bound == 0, Darwin.listen(fd, 8) == 0 else {
            Darwin.close(fd)
            throw UnixIpcError.connectFailed(path: socketPath, errno: errno)
        }
        lock.withLock { listener = fd }
        Thread.detachNewThread { [weak self] in self?.acceptLoop(fd) }
    }

    /// Close the socket, as a daemon that ends does.
    func stop() {
        let (fd, open) = lock.withLock { () -> (Int32, Set<Int32>) in
            let value = (listener, clients)
            listener = -1
            clients = []
            return value
        }
        if fd >= 0 {
            Darwin.shutdown(fd, SHUT_RDWR)
            Darwin.close(fd)
        }
        unlink(socketPath)
        for client in open { Darwin.shutdown(client, SHUT_RDWR) }
    }

    func remove() {
        stop()
        try? FileManager.default.removeItem(atPath: directory)
    }

    private func acceptLoop(_ fd: Int32) {
        while true {
            let client = Darwin.accept(fd, nil, nil)
            if client < 0 { return }
            var noSigPipe: Int32 = 1
            setsockopt(client, SOL_SOCKET, SO_NOSIGPIPE, &noSigPipe, socklen_t(MemoryLayout<Int32>.size))
            lock.withLock { _ = clients.insert(client) }
            Thread.detachNewThread { [weak self] in self?.serve(client) }
        }
    }

    private func serve(_ client: Int32) {
        defer {
            lock.withLock { _ = clients.remove(client) }
            Darwin.close(client)
        }
        var line = Data()
        var byte: UInt8 = 0
        while Darwin.read(client, &byte, 1) == 1 {
            if byte != 0x0A {
                line.append(byte)
                continue
            }
            let envelope = (try? JSONSerialization.jsonObject(with: line)) as? [String: Any]
            line.removeAll()
            let request = envelope?["request"]
            let name = (request as? String) ?? (request as? [String: Any])?.keys.first ?? ""
            let key = envelope?["idempotency_key"] as? String ?? ""
            let payload = lock.withLock { replies[name] } ?? "{\"Ack\":{\"message\":\"ok\"}}"
            let response = "{\"protocol_version\":4,\"ok\":true,\"idempotency_key\":\"\(key)\","
                + "\"payload\":\(payload)}\n"
            do {
                try UnixIpcClient.writeAll(fd: client, data: Data(response.utf8))
            } catch {
                return
            }
        }
    }
}
