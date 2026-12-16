import CUltraShm
import Darwin
import XCTest
@testable import UltraCockpitCore

final class ShmAndIpcIntegrationTests: XCTestCase {
    func testStatusShmClientReadsConsistentAndRejectsOddSeqlock() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("ultra-shm-swift-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let shmPath = dir.appendingPathComponent("status.shm").path
        let fd = Darwin.open(shmPath, O_RDWR | O_CREAT | O_TRUNC, S_IRUSR | S_IWUSR)
        XCTAssertGreaterThanOrEqual(fd, 0)
        defer { Darwin.close(fd) }
        XCTAssertEqual(Darwin.ftruncate(fd, off_t(ULTRA_SHM_PAGE_BYTES)), 0)

        let mapped = mmap(nil, Int(ULTRA_SHM_PAGE_BYTES), PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0)
        XCTAssertNotEqual(mapped, MAP_FAILED)
        defer { munmap(mapped, Int(ULTRA_SHM_PAGE_BYTES)) }

        let now = Int64(Date().timeIntervalSince1970)
        let perSlot = UltraAccountShmCopy(
            colab_available_mcu: 1_400_000,
            live_rate_mcu_h: 0,
            observed_wall_s: now,
            short_code: (UInt8(ascii: "P"), UInt8(ascii: "E"), UInt8(ascii: "R"), 0),
            balance_recorded: 1,
            stale: 0,
            active_assignments: 0,
            flags: UInt8(ULTRA_SHM_ACCOUNT_FLAG_ENABLED)
        )
        let lscSlot = UltraAccountShmCopy(
            colab_available_mcu: 1_000_000,
            live_rate_mcu_h: 12_880,
            observed_wall_s: now,
            short_code: (UInt8(ascii: "L"), UInt8(ascii: "S"), UInt8(ascii: "C"), 0),
            balance_recorded: 1,
            stale: 0,
            active_assignments: 1,
            flags: UInt8(ULTRA_SHM_ACCOUNT_FLAG_ENABLED)
        )
        let emptySlot = UltraAccountShmCopy()
        // Above Int64.max: the identifier must stay unsigned through C and Swift.
        let instanceId: UInt64 = 0xF1E2_D3C4_B5A6_9788
        var copy = UltraShmCopy(
            daemon_pid: UInt32(getpid()),
            daemon_instance_id: instanceId,
            snapshot_seq: 99,
            captured_wall_s: now,
            ledger_age_s: 3,
            combined_rate_mcu_h: 12_880,
            max_combined_rate_mcu_h: 36_000,
            colab_available_mcu: 2_400_000,
            colab_floor_mcu: 160_000,
            gcp_spent_uusd: 1_303_715,
            gcp_hourly_uusd: 25_000,
            admission_state: 0,
            reconciliation_pending: 0,
            colab_balance_recorded: 1,
            colab_socket_evidence: 0,
            active_lease_count: 1,
            outbox_pending_count: 0,
            account_count: 2,
            ledger_age_known: 1,
            accounts: (perSlot, lscSlot, emptySlot, emptySlot)
        )

        // Odd seqlock simulates in-flight writer -> reader must reject
        ultra_shm_write_test_page(mapped, &copy, 13)
        let reader = StatusShmClient(path: shmPath)
        XCTAssertNil(reader.readConsistent())

        // Even seqlock -> exact match
        ultra_shm_write_test_page(mapped, &copy, 14)
        let got = reader.readConsistent()
        XCTAssertEqual(got?.snapshotSeq, 99)
        XCTAssertEqual(got?.combinedRateMcuH, 12_880)
        XCTAssertEqual(got?.colabAvailableMcu, 2_400_000)
        XCTAssertEqual(got?.gcpSpentUusd, 1_303_715)
        XCTAssertEqual(got?.admissionState, .allow)
        XCTAssertEqual(got?.colabBalanceRecorded, true)
        XCTAssertEqual(got?.isLive(nowWallS: now), true)
        XCTAssertEqual(got?.accounts.count, 2)
        XCTAssertEqual(got?.accounts[0].shortCode, "PER")
        XCTAssertEqual(got?.accounts[0].colabAvailableMcu, 1_400_000)
        XCTAssertEqual(got?.accounts[1].shortCode, "LSC")
        XCTAssertEqual(got?.accounts[1].colabAvailableMcu, 1_000_000)
        XCTAssertEqual(got?.accounts[1].liveRateMcuH, 12_880)
        XCTAssertEqual(got?.accounts[1].activeAssignments, 1)
        XCTAssertEqual(got?.daemonInstanceId, instanceId)
        XCTAssertEqual(got?.ledgerAgeS, 3)
        XCTAssertEqual(got?.ledgerAgeKnown, true)

        // An unknown age is a separate state from an age of 0 seconds.
        copy.ledger_age_known = 0
        copy.ledger_age_s = 0
        ultra_shm_write_test_page(mapped, &copy, 16)
        let unknownAge = reader.readConsistent()
        XCTAssertEqual(unknownAge?.ledgerAgeKnown, false)
        XCTAssertEqual(unknownAge?.ledgerAgeS, 0)
        XCTAssertEqual(unknownAge?.daemonInstanceId, instanceId)

        // A writer that starts again (odd) after a good page hides the page again.
        ultra_shm_write_test_page(mapped, &copy, 17)
        XCTAssertNil(reader.readConsistent())
    }

    func testLiveTempDaemonPushSubscribeAndStatusShmRoundtrip() throws {
        // Locate target/release/ultra-daemon relative to package root
        let fileUrl = URL(fileURLWithPath: #filePath)
        let repoRoot = fileUrl
            .deletingLastPathComponent() // UltraCockpitCoreTests
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // UltraCockpit
            .deletingLastPathComponent() // apps
            .deletingLastPathComponent() // ultra-cockpit
        let daemonBin = ProcessInfo.processInfo.environment["ULTRA_TEST_DAEMON"] ?? repoRoot.appendingPathComponent("target/release/ultra-daemon").path
        guard FileManager.default.isExecutableFile(atPath: daemonBin) else {
            XCTFail("ultra-daemon binary not built at \(daemonBin)")
            return
        }

        let tmpDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("uc-it-\(UUID().uuidString.prefix(8))")
        try FileManager.default.createDirectory(at: tmpDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmpDir) }

        let dbPath = tmpDir.appendingPathComponent("cockpit.db").path
        let sockPath = tmpDir.appendingPathComponent("daemon.sock").path
        let shmPath = tmpDir.appendingPathComponent("status.shm").path

        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: daemonBin)
        var env = ProcessInfo.processInfo.environment
        env["HOME"] = tmpDir.path
        env["ULTRA_DB_PATH"] = dbPath
        env["ULTRA_SOCKET_PATH"] = sockPath
        env["ULTRA_SHM_PATH"] = shmPath
        env["ULTRA_BIND_HTTP"] = "0"
        env["ULTRA_DISABLE_COLLECTORS"] = "1"
        env["RUST_LOG"] = "warn"
        proc.environment = env
        proc.standardOutput = FileHandle.nullDevice
        proc.standardError = FileHandle.nullDevice
        try proc.run()
        defer {
            if proc.isRunning {
                proc.terminate()
                proc.waitUntilExit()
            }
        }

        // Wait up to 3s for daemon.sock & status.shm to appear
        var ready = false
        for _ in 0..<60 {
            if FileManager.default.fileExists(atPath: sockPath)
                && FileManager.default.fileExists(atPath: shmPath)
            {
                ready = true
                break
            }
            usleep(50_000)
        }
        XCTAssertTrue(ready, "Timed out waiting for temp ultra-daemon socket")

        // 1. Verify status.shm reads Rust's StatusShmWriter v3 layout accurately (pre-seeded PER & LSC)
        let shmClient = StatusShmClient(path: shmPath)
        let shmCopy = shmClient.readConsistent()
        XCTAssertNotNil(shmCopy)
        XCTAssertEqual(shmCopy?.daemonPid, UInt32(proc.processIdentifier))
        XCTAssertEqual(shmCopy?.colabBalanceRecorded, false)
        XCTAssertTrue(shmCopy?.isLive() ?? false)
        XCTAssertEqual(shmCopy?.accounts.count, 2)
        XCTAssertEqual(shmCopy?.accounts.map(\.shortCode), ["PER", "LSC"])
        let liveInstanceId = try XCTUnwrap(shmCopy?.daemonInstanceId)
        XCTAssertNotEqual(liveInstanceId, 0)
        // A new ledger has seeded accounts but no reading, so its age is unknown, not 0 seconds.
        XCTAssertEqual(shmCopy?.ledgerAgeKnown, false)
        XCTAssertEqual(shmCopy?.ledgerAgeS, 0)

        // 2. Verify persistent Subscribe stream receives initial snapshot + pushed update on mutation
        let initialExp = expectation(description: "Initial Subscribe snapshot")
        let pushExp = expectation(description: "Pushed snapshot after IPC v4 RunDoctor")
        final class PushBox: @unchecked Sendable {
            private let lock = NSLock()
            var receivedSeqs: [UInt64] = []
            private var initialSeq: UInt64? = nil
            private var didFulfillInitial = false
            private var didFulfillPush = false

            func record(_ snap: CockpitSnapshot) -> (fireInitial: Bool, firePush: Bool) {
                lock.lock()
                defer { lock.unlock() }
                receivedSeqs.append(snap.snapshotSeq)
                let fireInitial = !didFulfillInitial
                if fireInitial {
                    didFulfillInitial = true
                    initialSeq = snap.snapshotSeq
                }
                let firePush = !didFulfillPush
                    && didFulfillInitial
                    && snap.snapshotSeq > (initialSeq ?? .max)
                if firePush {
                    didFulfillPush = true
                }
                return (fireInitial, firePush)
            }

            func count() -> Int {
                lock.lock()
                defer { lock.unlock() }
                return receivedSeqs.count
            }
        }

        let box = PushBox()
        let subscriber = UnixPushSubscriber(
            socketPath: sockPath,
            onSnapshot: { snap in
                let flags = box.record(snap)
                if flags.fireInitial {
                    initialExp.fulfill()
                }
                if flags.firePush {
                    pushExp.fulfill()
                }
            },
            onDisconnected: { _ in }
        )
        subscriber.start()
        defer { subscriber.stop() }

        wait(for: [initialExp], timeout: 3.0)

        // Trigger a read-only IPC v4 RunDoctor over a separate UDS command to push a new snapshot,
        // and confirm all legacy v3 mutating requests are refused on the socket.
        let client = UnixIpcClient(socketPath: sockPath)
        let doctorResp = try client.sendCommandV4(.runDoctor)
        XCTAssertTrue(doctorResp.ok)
        if case .snapshot(let docSnap) = doctorResp.payload {
            XCTAssertEqual(docSnap.accounts.count, 2)
            XCTAssertEqual(docSnap.accounts[0].profile.alias, "Personal")
            XCTAssertEqual(docSnap.accounts[1].profile.alias, "LSC")
        } else {
            XCTFail("Expected Snapshot response from v4 RunDoctor")
        }

        wait(for: [pushExp], timeout: 3.0)

        XCTAssertGreaterThanOrEqual(box.count(), 2)
        let v3WriteReqs: [IpcRequest] = [
            .recordBalanceRefresh(
                balanceMcu: 750_000,
                observedWallS: Int64(Date().timeIntervalSince1970),
                oldestTrancheAgeDays: 12
            ),
            .setActiveAgyAccount(profileId: "lsc"),
            .refreshColab,
            .runLocalProbes,
            .requestStop(leaseId: nil, reason: "test"),
            .confirmRelease(leaseId: "external", confirmedWallS: 1),
            .finalizeSettlement(leaseId: "external"),
            .clearReconciliation(note: "test"),
        ]
        for req in v3WriteReqs {
            let resp = try client.sendCommand(req)
            XCTAssertFalse(resp.ok)
            guard case .error(let code, _) = resp.payload else {
                XCTFail("Expected v3_write_disabled error, got \(resp.payload)")
                continue
            }
            XCTAssertEqual(code, "v3_write_disabled")
        }
        let afterCommands = try XCTUnwrap(shmClient.readConsistent())
        XCTAssertFalse(afterCommands.colabBalanceRecorded)
        XCTAssertEqual(afterCommands.daemonInstanceId, liveInstanceId)
        // A manual balance is not an account reading.
        XCTAssertEqual(afterCommands.ledgerAgeKnown, false)
    }

    func testDispatchSourcePushSubscriberReconnectsCleanlyAfterDaemonRestartAndStopsDeterministic() throws {
        let fileUrl = URL(fileURLWithPath: #filePath)
        let repoRoot = fileUrl
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
        let daemonBin = ProcessInfo.processInfo.environment["ULTRA_TEST_DAEMON"] ?? repoRoot.appendingPathComponent("target/release/ultra-daemon").path
        guard FileManager.default.isExecutableFile(atPath: daemonBin) else {
            XCTFail("ultra-daemon binary not built at \(daemonBin)")
            return
        }

        let tmpDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("uc-reconn-\(UUID().uuidString.prefix(8))")
        try FileManager.default.createDirectory(at: tmpDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmpDir) }

        let dbPath = tmpDir.appendingPathComponent("cockpit.db").path
        let sockPath = tmpDir.appendingPathComponent("daemon.sock").path
        let shmPath = tmpDir.appendingPathComponent("status.shm").path

        func spawnDaemon() throws -> Process {
            let proc = Process()
            proc.executableURL = URL(fileURLWithPath: daemonBin)
            var env = ProcessInfo.processInfo.environment
            env["HOME"] = tmpDir.path
            env["ULTRA_DB_PATH"] = dbPath
            env["ULTRA_SOCKET_PATH"] = sockPath
            env["ULTRA_SHM_PATH"] = shmPath
            env["ULTRA_BIND_HTTP"] = "0"
            env["ULTRA_DISABLE_COLLECTORS"] = "1"
            env["RUST_LOG"] = "warn"
            proc.environment = env
            proc.standardOutput = FileHandle.nullDevice
            proc.standardError = FileHandle.nullDevice
            try proc.run()
            var ready = false
            for _ in 0..<60 {
                if FileManager.default.fileExists(atPath: sockPath)
                    && FileManager.default.fileExists(atPath: shmPath)
                {
                    ready = true
                    break
                }
                usleep(50_000)
            }
            XCTAssertTrue(ready, "Timed out waiting for daemon socket")
            return proc
        }

        final class ReconnState: @unchecked Sendable {
            private let lock = NSLock()
            var snapshotsAfterDisconnect = 0
            var disconnectedCount = 0
            private var sawDisconnect = false
            private var firedInitial = false
            private var firedDisconnect = false
            private var firedReconnect = false
            private var reconnectSeq: UInt64? = nil
            private var firedRecorded = false

            func onSnap(_ snap: CockpitSnapshot) -> (initial: Bool, reconn: Bool, recorded: Bool) {
                lock.lock()
                defer { lock.unlock() }
                let initial = !firedInitial
                if initial { firedInitial = true }

                var reconn = false
                if sawDisconnect {
                    snapshotsAfterDisconnect += 1
                    if !firedReconnect {
                        firedReconnect = true
                        reconnectSeq = snap.snapshotSeq
                        reconn = true
                    }
                }

                var recorded = false
                if sawDisconnect, let rSeq = reconnectSeq, snap.snapshotSeq > rSeq, !firedRecorded {
                    firedRecorded = true
                    recorded = true
                }
                return (initial, reconn, recorded)
            }

            func onDisc() -> Bool {
                lock.lock()
                defer { lock.unlock() }
                disconnectedCount += 1
                sawDisconnect = true
                let fire = !firedDisconnect
                if fire { firedDisconnect = true }
                return fire
            }
        }

        let proc1 = try spawnDaemon()
        var proc2: Process? = nil
        defer {
            if proc1.isRunning {
                proc1.terminate()
                proc1.waitUntilExit()
            }
            if let p2 = proc2, p2.isRunning {
                p2.terminate()
                p2.waitUntilExit()
            }
        }

        let initialExp = expectation(description: "Initial v4 snapshot before restart")
        let disconnectExp = expectation(description: "Disconnect callback on daemon exit")
        let reconnectExp = expectation(description: "Reconnect snapshot after daemon restart")
        let pushExp = expectation(description: "Push update after reconnect")

        let state = ReconnState()
        // The push stream of the app: IPC v4 `Subscribe`.
        let subscriber = UnixPushSubscriber.v4(
            socketPath: sockPath,
            onSnapshot: { snap in
                let f = state.onSnap(snap)
                if f.initial { initialExp.fulfill() }
                if f.reconn { reconnectExp.fulfill() }
                if f.recorded { pushExp.fulfill() }
            },
            onDisconnected: { _ in
                if state.onDisc() { disconnectExp.fulfill() }
            }
        )
        subscriber.start()
        defer { subscriber.stop() }

        wait(for: [initialExp], timeout: 3.0)

        // One mapping across the restart, as the menu bar holds it.
        let shmClient = StatusShmClient(path: shmPath)
        let firstStart = try XCTUnwrap(shmClient.readConsistent())
        XCTAssertEqual(firstStart.daemonPid, UInt32(proc1.processIdentifier))
        XCTAssertNotEqual(firstStart.daemonInstanceId, 0)
        XCTAssertEqual(firstStart.ledgerAgeKnown, false)

        proc1.terminate()
        proc1.waitUntilExit()
        try? FileManager.default.removeItem(atPath: sockPath)

        wait(for: [disconnectExp], timeout: 3.0)

        proc2 = try spawnDaemon()
        wait(for: [reconnectExp], timeout: 5.0)

        let secondStart = try XCTUnwrap(shmClient.readConsistent())
        XCTAssertEqual(secondStart.daemonPid, UInt32(try XCTUnwrap(proc2).processIdentifier))
        XCTAssertNotEqual(secondStart.daemonInstanceId, 0)
        XCTAssertNotEqual(secondStart.daemonInstanceId, firstStart.daemonInstanceId)
        XCTAssertEqual(secondStart.ledgerAgeKnown, false)

        let client = UnixIpcClient(socketPath: sockPath)
        let doctorResp = try client.sendCommandV4(.runDoctor)
        XCTAssertTrue(doctorResp.ok)
        wait(for: [pushExp], timeout: 3.0)

        subscriber.stop()
    }
}
