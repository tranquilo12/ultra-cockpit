import CUltraShm
import Darwin
import XCTest
@testable import UltraCockpitCore

/// IPC v4 round trips against a temporary `ultra-daemon` with a new production ledger. The XCTest
/// runner is not a signed Ultra Cockpit client, so the daemon must refuse its gated requests.
final class IpcV4ClientTests: XCTestCase {
    private var directory: URL!
    private var daemon: Process!
    private var client: UnixIpcClient!

    private var socketPath: String { directory.appendingPathComponent("daemon.sock").path }
    private var shmPath: String { directory.appendingPathComponent("status.shm").path }

    override func setUpWithError() throws {
        let repoRoot = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent() // UltraCockpitCoreTests
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // UltraCockpit
            .deletingLastPathComponent() // apps
            .deletingLastPathComponent() // ultra-cockpit
        let binary = ProcessInfo.processInfo.environment["ULTRA_TEST_DAEMON"]
            ?? repoRoot.appendingPathComponent("target/release/ultra-daemon").path
        guard FileManager.default.isExecutableFile(atPath: binary) else {
            XCTFail("ultra-daemon binary not built at \(binary)")
            return
        }

        // A short name: the socket path must fit in `sun_path`.
        directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("uc-v4-\(UUID().uuidString.prefix(8))")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)

        daemon = Process()
        daemon.executableURL = URL(fileURLWithPath: binary)
        var environment = ProcessInfo.processInfo.environment
        environment["HOME"] = directory.path
        environment["ULTRA_DB_PATH"] = directory.appendingPathComponent("cockpit.db").path
        environment["ULTRA_SOCKET_PATH"] = socketPath
        environment["ULTRA_SHM_PATH"] = shmPath
        environment["ULTRA_BIND_HTTP"] = "0"
        environment["ULTRA_DISABLE_COLLECTORS"] = "1"
        environment["RUST_LOG"] = "error"
        daemon.environment = environment
        daemon.standardOutput = FileHandle.nullDevice
        daemon.standardError = FileHandle.nullDevice
        try daemon.run()

        client = UnixIpcClient(socketPath: socketPath)
        // The socket file exists a moment before the daemon accepts, so wait for an answer.
        for _ in 0..<100 {
            if (try? client.sendCommandV4(.ping, timeoutSec: 1.0)) != nil { return }
            usleep(50_000)
        }
        XCTFail("Timed out waiting for the temporary ultra-daemon")
    }

    override func tearDown() {
        if let daemon, daemon.isRunning {
            daemon.terminate()
            daemon.waitUntilExit()
        }
        if let directory {
            try? FileManager.default.removeItem(at: directory)
        }
    }

    func testPingNamesTheProtocolAndTheDaemonInstance() throws {
        let response = try client.sendCommandV4(.ping, idempotencyKey: "ping-1")

        XCTAssertTrue(response.ok)
        XCTAssertEqual(response.protocol_version, 4)
        XCTAssertEqual(response.idempotency_key, "ping-1")
        guard case .pong(let pid, let instanceId, _, let version) = response.payload else {
            return XCTFail("Expected Pong, got \(response.payload)")
        }
        XCTAssertEqual(pid, UInt32(daemon.processIdentifier))
        XCTAssertEqual(version, 4)
        let page = try XCTUnwrap(StatusShmClient(path: shmPath).readConsistent())
        XCTAssertEqual(instanceId, page.daemonInstanceId)
    }

    func testGetSnapshotDecodes() throws {
        let response = try client.sendCommandV4(.getSnapshot)

        XCTAssertTrue(response.ok)
        XCTAssertEqual(response.protocol_version, 4)
        guard case .snapshot(let snapshot) = response.payload else {
            return XCTFail("Expected Snapshot, got \(response.payload)")
        }
        XCTAssertEqual(snapshot.accounts.count, 2)
        // Migration 0008 adds RedOrca. The budget and usage lists must cover the same owners.
        let owners = Set(snapshot.owners.map(\.ownerId))
        XCTAssertEqual(owners.count, 14)
        XCTAssertEqual(snapshot.owners.count, owners.count)
        XCTAssertEqual(snapshot.owners.first { $0.ownerId == "RedOrca" }?.gcpLimitUusd, 3_000_000)
        XCTAssertEqual(snapshot.ownerMonthlyUsage.count, owners.count)
        XCTAssertEqual(Set(snapshot.ownerMonthlyUsage.map(\.owner_id)), owners)
        XCTAssertEqual(snapshot.runtimeLeases, [])
        XCTAssertEqual(snapshot.pendingApprovals, [])
        XCTAssertNil(snapshot.stopWorkerAlert)
    }

    func testReadOnlyProbesAnswerWithASnapshotAndSyncNeedsASignature() throws {
        let doctor = try client.sendCommandV4(.runDoctor, timeoutSec: 15.0)
        guard doctor.ok, case .snapshot = doctor.payload else {
            return XCTFail("Expected Snapshot, got \(doctor.payload)")
        }

        let sync = try client.sendCommandV4(.syncTelemetryWait)
        XCTAssertFalse(sync.ok)
        XCTAssertEqual(errorCode(sync), "peer_not_trusted")

        let probes = try client.sendCommandV4(.runLocalProbes)
        XCTAssertFalse(probes.ok)
        XCTAssertEqual(errorCode(probes), "peer_not_trusted")
    }

    func testStopAllRefusesASetThatDiffersFromTheLedger() throws {
        let stop = try client.sendCommandV4(
            .stopAllConfirmed(
                StopAllConfirmedRequest(expected_lease_ids: ["lease-unknown"], reason: "test")))

        XCTAssertFalse(stop.ok)
        XCTAssertEqual(errorCode(stop), "rejected")
    }

    func testUnsignedCallerIsRefusedForGatedRequestsButCanStop() throws {
        let approve = PublicIpcRequest.approveRuntime(
            RuntimeApprovalRequest(
                profile_id: "per", owner_id: "ultra-cockpit",
                hardware_key: "VARIANT_GPU/L4/SHAPE_STANDARD",
                workload: .interactiveCompute, sleep_policy: .stopOnSleep,
                max_ttl_s: 600, max_reservation_mcu: 10_000,
                expires_wall_s: Int64(Date().timeIntervalSince1970) + 600))
        let proof = HumanAuthProof(
            policy_nonce: UUID().uuidString,
            canonical_request_sha256: try approve.canonicalRequestHash(),
            authenticated_wall_s: Int64(Date().timeIntervalSince1970),
            biometry_or_passcode: "test")
        let runtime = PublicIpcRequest.requestRuntime(
            RuntimeLeaseRequest(
                profile_id: "per", owner_id: "ultra-cockpit",
                hardware_key: "VARIANT_GPU/L4/SHAPE_STANDARD",
                workload: .interactiveCompute, sleep_policy: .stopOnSleep,
                ttl_s: 600, tail_s: nil, job_label: "test",
                approval_id: nil, replacing_lease_id: nil))

        for response in [
            try client.sendCommandV4(approve, humanAuth: proof),
            try client.sendCommandV4(approve),
            try client.sendCommandV4(runtime),
        ] {
            XCTAssertFalse(response.ok)
            XCTAssertEqual(errorCode(response), "peer_not_trusted")
        }

        // A stop needs no signature: the ledger, not the socket server, refuses the unknown lease.
        let stop = try client.sendCommandV4(
            .stopSelected(StopSelectedRequest(lease_ids: ["lease-unknown"], reason: "test")))
        XCTAssertFalse(stop.ok)
        XCTAssertEqual(errorCode(stop), "rejected")
    }

    func testV4SubscriberReceivesASnapshot() {
        let received = expectation(description: "Initial v4 snapshot")
        received.assertForOverFulfill = false
        let subscriber = UnixPushSubscriber.v4(
            socketPath: socketPath,
            onSnapshot: { snapshot in
                if snapshot.accounts.count == 2 { received.fulfill() }
            },
            onDisconnected: { _ in }
        )
        subscriber.start()
        defer { subscriber.stop() }

        wait(for: [received], timeout: 3.0)
    }

    func testAdmissionReasonsDecodeInEachForm() throws {
        let json = """
            [ "GatesNotCurrent",
              { "ArithmeticError": "overflow" },
              { "UnresolvedLeaseState": { "lease_id": "lease-1", "state": "Unknown" } },
              { "CombinedRateExceeded": { "combined_mcu_h": 19884, "cap_mcu_h": 18000 } } ]
            """
        let reasons = try JSONDecoder().decode([AdmissionReasonView].self, from: Data(json.utf8))

        XCTAssertEqual(
            reasons.map(\.code),
            ["GatesNotCurrent", "ArithmeticError", "UnresolvedLeaseState", "CombinedRateExceeded"])
        XCTAssertEqual(reasons[0].details, [:])
        XCTAssertEqual(reasons[1].details, ["message": "overflow"])
        XCTAssertEqual(reasons[2].details, ["lease_id": "lease-1", "state": "Unknown"])
        XCTAssertEqual(reasons[3].details, ["combined_mcu_h": "19884", "cap_mcu_h": "18000"])
    }

    func testAdmissionReasonWithAnUnexpectedValueStillDecodes() throws {
        let json = #"[ { "LaterReason": { "flag": true, "big": 18446744073709551615, "list": [1] } } ]"#
        let reasons = try JSONDecoder().decode([AdmissionReasonView].self, from: Data(json.utf8))

        XCTAssertEqual(reasons.map(\.code), ["LaterReason"])
        XCTAssertEqual(
            reasons[0].details, ["flag": "true", "big": "18446744073709551615", "list": "?"])
    }

    private func errorCode(_ response: PublicIpcResponse) -> String? {
        guard case .error(let code, _) = response.payload else { return nil }
        return code
    }
}
