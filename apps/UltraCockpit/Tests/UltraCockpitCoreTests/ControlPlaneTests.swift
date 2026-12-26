import CryptoKit
import XCTest
@testable import UltraCockpitCore

/// Release 2.0 snapshot fields, stop alerts, frozen stop targets and local launch arithmetic.
final class ControlPlaneTests: XCTestCase {
    private let now: Int64 = 1_797_000_100

    private var repoRoot: URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent() // UltraCockpitCoreTests
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // UltraCockpit
            .deletingLastPathComponent() // apps
            .deletingLastPathComponent() // ultra-cockpit
    }

    // MARK: - Builders

    private func lease(
        _ id: String,
        state: LeaseState = .active,
        profile: String = "per",
        rate: Int64 = 2_588,
        reserved: Int64 = 1_000,
        stopRequested: Int64? = nil
    ) -> RuntimeLeaseV4View {
        RuntimeLeaseV4View(
            lease_id: id, profile_id: profile, owner_id: "ultra-cockpit", lane: .gpu,
            hardware_key: CanonicalCalibrationDiagnostic.defaultHardwareKey,
            workload: .interactiveCompute, state: state, sleep_policy: .stopOnSleep,
            rate_max_mcu_h: rate, reserved_mcu: reserved, ttl_s: 600, tail_s: 960,
            created_wall_s: now, deadline_wall_s: now + 600, stop_requested_wall_s: stopRequested,
            release_confirmed_wall_s: nil, quarantined: false, verified_subject_id: "subject",
            runtime_id: "runtime", image_version: nil, job_label: "test")
    }

    private func timeline(_ id: String, manual: Bool) -> StopTimelineView {
        StopTimelineView(
            lease_id: id, events: [StopStageEventView(stage: .stopRequested, wall_s: now)],
            provider_acceptance_not_observed: true, attempts: 3, manual_action_required: manual,
            cooldown_remaining_s: nil)
    }

    private func snapshot(
        leases: [RuntimeLeaseV4View] = [],
        timelines: [StopTimelineView] = [],
        alert: String? = nil,
        ledgerAgeS: UInt64 = 0,
        gates: [GateRecordView] = [],
        accounts: [AccountSnapshotView] = []
    ) -> CockpitSnapshot {
        CockpitSnapshot(
            protocolVersion: 4, snapshotSeq: 1, capturedWallS: now, ledgerAgeS: ledgerAgeS,
            daemonConnected: true, reconciliationPending: false, admissionState: .allow,
            admissionReason: "ok", macBindingStatus: "Loopback only", colabSocketEvidence: .pass,
            colabSocketDetail: "ok", activeLeases: [], combinedRateMcuH: 0,
            maxCombinedRateMcuH: 18_000, outboxPending: [],
            settlement: SettlementStatusView(
                label: "Clear", cooldownRemainingS: nil, awaitingBalanceRefresh: false),
            allowances: AllowanceSummaryView(
                colabBalanceRecorded: true, colabAvailableMcu: 750_000, colabActiveCapMcu: 920_000,
                colabFloorMcu: 80_000, colabDay83Unlocked: false, oldestTrancheAgeDays: 10,
                gcpSpentUusd: 0, gcpActiveCapUusd: 36_000_000, gcpHourlyUusd: 0,
                gcpHourlyStopUusd: 500_000, flowVideoUsed: 0, flowVideoCap: 9_500,
                flowMusicUsed: 0, flowMusicCap: 29_000, codingWindowLabel: "unavailable",
                julesDeadlineNote: nil),
            owners: [], gates: gates, benchReceipts: [],
            doctor: DoctorReport(checkedWallS: now, allPassed: true, macLoopbackOk: true, checks: []),
            recentEvents: [], accounts: accounts, runtimeLeases: leases, stopTimelines: timelines,
            stopWorkerAlert: alert)
    }

    // MARK: - Calibration

    func testCalibrationDiagnosticHashMatchesTheProgramThatRuns() throws {
        let program = try Data(contentsOf: repoRoot.appendingPathComponent(
            "crates/ultra-provider/src/c1_diagnostic.py"))
        let digest = SHA256.hash(data: program).map { String(format: "%02x", $0) }.joined()

        XCTAssertEqual(CanonicalCalibrationDiagnostic.sha256, digest)
        XCTAssertEqual(CanonicalCalibrationDiagnostic.maxTtlS, 1_200)
        XCTAssertEqual(CanonicalCalibrationDiagnostic.maxReservationMcu, 33_000)
        XCTAssertEqual(
            CanonicalCalibrationDiagnostic.defaultHardwareKey, "VARIANT_GPU/L4/SHAPE_STANDARD")
    }

    func testG2SignalProbeHashMatchesTheProgramThatRuns() throws {
        let program = try Data(contentsOf: repoRoot.appendingPathComponent(
            "crates/ultra-provider/src/g2_signal_probe.py"))
        let digest = SHA256.hash(data: program).map { String(format: "%02x", $0) }.joined()

        XCTAssertEqual(CanonicalG2SignalProbe.sha256, digest)
        XCTAssertEqual(CanonicalG2SignalProbe.maxTtlS, 600)
        XCTAssertEqual(CanonicalG2SignalProbe.maxReservationMcu, 30_000)
        XCTAssertEqual(
            CanonicalG2SignalProbe.defaultHardwareKey, "VARIANT_GPU/L4/SHAPE_STANDARD")
        XCTAssertEqual(CanonicalG3IdleProbe.defaultTtlS, 7_200)
        XCTAssertEqual(CanonicalG3IdleProbe.jobLabel, "g3-idle-cutoff-probe")
    }

    func testApprovalSummaryDecodesWithAndWithoutDiagnosticHash() throws {
        let withoutHash =
            #"{"approval_id":"appr-1","kind":"Runtime","profile_id":"per","owner_id":"ultra-cockpit","hardware_key":"VARIANT_GPU/L4/SHAPE_STANDARD","max_ttl_s":7200,"max_reservation_mcu":10990,"expires_wall_s":1797003700,"consumed_by_lease_id":null}"#
        let decodedWithout = try JSONDecoder().decode(
            ApprovalSummaryView.self, from: Data(withoutHash.utf8))
        XCTAssertNil(decodedWithout.diagnostic_sha256)

        let withHash =
            #"{"approval_id":"appr-2","kind":"Calibration","profile_id":"per","owner_id":"ultra-cockpit","hardware_key":"VARIANT_GPU/L4/SHAPE_STANDARD","max_ttl_s":600,"max_reservation_mcu":30000,"expires_wall_s":1797003700,"consumed_by_lease_id":null,"diagnostic_sha256":"\#(CanonicalG2SignalProbe.sha256)"}"#
        let decodedWith = try JSONDecoder().decode(
            ApprovalSummaryView.self, from: Data(withHash.utf8))
        XCTAssertEqual(decodedWith.diagnostic_sha256, CanonicalG2SignalProbe.sha256)
    }

    // MARK: - Snapshot decoding

    private let v4Keys = [
        "runtime_leases", "stop_timelines", "settlements", "owner_monthly_usage",
        "hardware_catalog", "pending_approvals", "stop_worker_alert",
    ]

    private func jsonObject(_ value: some Encodable) throws -> [String: Any] {
        try XCTUnwrap(
            JSONSerialization.jsonObject(with: JSONEncoder().encode(value)) as? [String: Any])
    }

    private func decodeSnapshot(_ object: [String: Any]) throws -> CockpitSnapshot {
        try JSONDecoder().decode(
            CockpitSnapshot.self, from: JSONSerialization.data(withJSONObject: object))
    }

    func testSnapshotWithoutReleaseTwoFieldsStillDecodes() throws {
        var object = try jsonObject(snapshot())
        for key in v4Keys { object.removeValue(forKey: key) }
        object["protocol_version"] = 3

        let decoded = try decodeSnapshot(object)

        XCTAssertEqual(decoded.runtimeLeases, [])
        XCTAssertEqual(decoded.stopTimelines, [])
        XCTAssertEqual(decoded.settlements, [])
        XCTAssertEqual(decoded.ownerMonthlyUsage, [])
        XCTAssertEqual(decoded.hardwareCatalog, [])
        XCTAssertEqual(decoded.pendingApprovals, [])
        XCTAssertNil(decoded.stopWorkerAlert)
    }

    func testAllReleaseTwoFieldsDecodeFromDaemonJson() throws {
        func fixture(_ name: String) throws -> Any {
            try JSONSerialization.jsonObject(with: Data(contentsOf: repoRoot.appendingPathComponent(
                "crates/ultra-contract/fixtures/" + name)))
        }
        func literal(_ json: String) throws -> Any {
            try JSONSerialization.jsonObject(with: Data(json.utf8))
        }
        var object = try jsonObject(snapshot())
        object["runtime_leases"] = [try fixture("v4_runtime_lease_voided.json")]
        object["stop_timelines"] = [try fixture("v4_stop_timeline.json")]
        object["settlements"] = try literal(
            #"[{"settlement_id":"set-1","lease_id":"lease-1","profile_id":"per","owner_id":"ultra-cockpit","reserved_mcu":33000,"estimated_mcu":900,"observed_delta_mcu":null,"settled_mcu":0,"unresolved_mcu":900,"unattributed_mcu":0,"resolved_wall_s":null}]"#)
        object["owner_monthly_usage"] = try literal(
            #"[{"owner_id":"ultra-cockpit","month":"2026-12","colab_settled_mcu":1,"colab_reserved_mcu":2,"colab_unresolved_mcu":3,"colab_limit_mcu":100,"colab_remaining_mcu":94}]"#)
        object["hardware_catalog"] = try literal(
            #"[{"hardware_key":"VARIANT_GPU/L4/SHAPE_STANDARD","lane":"Gpu","eligible":true,"allocatable":false,"calibrated_rate_mcu_h":null,"observed_vram_mb":null,"rate_observed_wall_s":null}]"#)
        object["pending_approvals"] = try literal(
            #"[{"approval_id":"appr-1","kind":"Calibration","profile_id":"per","owner_id":"ultra-cockpit","hardware_key":"VARIANT_GPU/L4/SHAPE_STANDARD","max_ttl_s":1200,"max_reservation_mcu":33000,"expires_wall_s":1797003700,"consumed_by_lease_id":null}]"#)
        object["stop_worker_alert"] = "Stop not confirmed."

        let decoded = try decodeSnapshot(object)

        XCTAssertEqual(decoded.runtimeLeases.map(\.state), [.voided])
        XCTAssertEqual(decoded.stopTimelines.count, 1)
        XCTAssertEqual(decoded.settlements.first?.unresolved_mcu, 900)
        XCTAssertNil(decoded.settlements.first?.observed_delta_mcu)
        XCTAssertEqual(decoded.ownerMonthlyUsage.first?.colab_remaining_mcu, 94)
        XCTAssertEqual(decoded.hardwareCatalog.first?.allocatable, false)
        XCTAssertEqual(decoded.pendingApprovals.first?.kind, .calibration)
        XCTAssertEqual(decoded.stopWorkerAlert, "Stop not confirmed.")
    }

    // MARK: - Persistent stop alert

    func testConditionAlertStaysUntilItEndsOrTheOperatorDismissesIt() {
        var state = StopAlertState()
        let first = snapshot(
            timelines: [timeline("lease-a", manual: true)],
            alert: "No verified account reading for lease-a for 900 s.")
        state.ingest(first)
        // The worker alert names the lease, so no second text says the same.
        XCTAssertEqual(state.items.map(\.message), ["No verified account reading for lease-a for 900 s."])
        XCTAssertTrue(state.message?.contains("lease-a") == true)

        state.dismiss()
        XCTAssertNil(state.message)
        // The same condition with a new elapsed time is not a new alert.
        state.ingest(snapshot(
            timelines: [timeline("lease-a", manual: true)],
            alert: "No verified account reading for lease-a for 901 s."))
        XCTAssertNil(state.message)

        // Another lease is a new alert.
        state.ingest(snapshot(alert: "No verified account reading for lease-b for 901 s."))
        XCTAssertNotNil(state.message)

        state.ingest(snapshot())
        XCTAssertNil(state.message)
        // A condition that ended and returns shows again, also after a dismissal.
        state.ingest(first)
        XCTAssertNotNil(state.message)
    }

    func testManualActionTextShowsOnlyWhenTheWorkerAlertDoesNotNameTheLease() {
        let manual = [timeline("lease-a", manual: true), timeline("lease-b", manual: true)]
        XCTAssertEqual(
            SafetyEngine.stopAlertConditions(
                snapshot(timelines: manual, alert: "Stop not confirmed for lease-a.")
            ).map(\.id),
            ["worker:Stop not confirmed for lease-a.", "manual:lease-b"])
        XCTAssertEqual(
            SafetyEngine.stopAlertConditions(snapshot(timelines: manual)).map(\.id),
            ["manual:lease-a", "manual:lease-b"])
    }

    func testManualActionAlertNeedsTheFlag() {
        XCTAssertEqual(
            SafetyEngine.stopAlertConditions(snapshot(timelines: [timeline("lease-a", manual: false)])),
            [])
    }

    func testFailedStopStaysUntilTheStopIsRecordedOrTheLeaseIsGone() {
        var state = StopAlertState()
        state.recordFailure(leaseIds: ["lease-b", "lease-a"], message: "Stop failed: timeout")

        state.ingest(snapshot(leases: [lease("lease-a"), lease("lease-b")]))
        XCTAssertEqual(state.message, "Stop failed: timeout")

        state.ingest(snapshot(leases: [
            lease("lease-a", state: .stopRequested, stopRequested: now), lease("lease-b"),
        ]))
        XCTAssertNotNil(state.message, "one lease still has no recorded stop")

        state.ingest(snapshot(leases: [
            lease("lease-a", state: .stopRequested, stopRequested: now),
        ]))
        XCTAssertNil(state.message)

        state.recordFailure(leaseIds: ["lease-a"], message: "Stop failed")
        state.recordAccepted(leaseIds: ["lease-a", "lease-b"])
        XCTAssertNil(state.message)
    }

    func testFailedStopAllStaysWhileAnyRuntimeHasNoRecordedStop() {
        var state = StopAlertState()
        state.recordFailure(leaseIds: ["lease-a"], stopsAll: true, message: "Stop All refused")

        // The frozen lease is gone, but a runtime that the refused request missed still runs.
        state.ingest(snapshot(leases: [lease("lease-new")]))
        XCTAssertEqual(state.message, "Stop All refused")

        state.ingest(snapshot(leases: [
            lease("lease-new", state: .stopRequested, stopRequested: now),
        ]), gceLeases: [])
        XCTAssertNil(state.message)
    }

    // MARK: - Frozen Stop All

    func testStopAllFreezesEveryOpenLeaseAlsoTheOnesThatWaitForSettlement() throws {
        let before = snapshot(leases: [
            lease("lease-c", state: .settling), lease("lease-a"),
            lease("lease-b", state: .releaseConfirmed), lease("lease-d", state: .released),
        ])
        let frozen = try XCTUnwrap(SafetyEngine.freezeStopAll(before, id: "freeze-1"))

        XCTAssertEqual(frozen.id, "freeze-1")
        XCTAssertEqual(frozen.leaseIds, ["lease-a", "lease-b", "lease-c"])
        XCTAssertEqual(frozen.lines.count, 3)
        XCTAssertTrue(SafetyEngine.stopAllDrift(frozen, before).isEmpty)

        let after = snapshot(leases: [lease("lease-a"), lease("lease-e")])
        let drift = SafetyEngine.stopAllDrift(frozen, after)
        XCTAssertEqual(drift.added, ["lease-e"])
        XCTAssertEqual(drift.removed, ["lease-b", "lease-c"])
        // The frozen set never takes a lease that the operator did not see.
        XCTAssertEqual(frozen.leaseIds, ["lease-a", "lease-b", "lease-c"])
        XCTAssertNil(SafetyEngine.freezeStopAll(snapshot()))
    }

    func testStopAllFreezesAndDetectsDriftAcrossColabAndGceLeases() throws {
        func gce(_ id: String, state: GceLeaseState) -> GceLeaseView {
            GceLeaseView(
                lease_id: id, profile_id: "per", owner_id: "RedOrca", build_id: "b-\(id)",
                instance_name: "inst-\(id)", project_id: "my-ai-searcher-1681174227601",
                zone: "us-central1-a", machine_type: "e2-standard-8", disk_size_gb: 60,
                state: state, sleep_policy: .stopOnSleep, hourly_rate_uusd: 315_000,
                reserved_uusd: 341_250, ttl_s: 3_600, tail_s: 300, created_wall_s: now,
                output_manifest_uri: "gs://my-bucket/redorca/builds/b-\(id)/manifest.json"
            )
        }
        let snap = snapshot(leases: [lease("colab-a"), lease("colab-done", state: .released)])
        let gceInitial = [
            gce("gce-run", state: .running),
            gce("gce-unk", state: .unknown),
            gce("gce-settled", state: .settled),
            gce("gce-void", state: .voided),
        ]

        XCTAssertEqual(
            SafetyEngine.openLeaseIds(snap, gceLeases: gceInitial),
            ["colab-a", "gce-run", "gce-unk"]
        )
        let frozen = try XCTUnwrap(
            SafetyEngine.freezeStopAll(snap, gceLeases: gceInitial, id: "freeze-gce")
        )
        XCTAssertEqual(frozen.leaseIds, ["colab-a", "gce-run", "gce-unk"])
        XCTAssertTrue(frozen.lines.contains { $0.contains("gce-run · GCE · per · RedOrca") &&
            $0.contains("my-ai-searcher-1681174227601") })
        XCTAssertEqual(frozen.lines.count, 3)
        XCTAssertTrue(SafetyEngine.stopAllDrift(frozen, snap, gceLeases: gceInitial).isEmpty)

        let gceChanged = [gce("gce-run", state: .running), gce("gce-new", state: .reserved)]
        let drift = SafetyEngine.stopAllDrift(frozen, snap, gceLeases: gceChanged)
        XCTAssertEqual(drift.added, ["gce-new"])
        XCTAssertEqual(drift.removed, ["gce-unk"])
    }

    func testStopAlertStatePreservesFailedStopAllWhenGceUnavailableOrUncovered() {
        func gce(_ id: String, state: GceLeaseState, stopAt: Int64? = nil) -> GceLeaseView {
            GceLeaseView(
                lease_id: id, profile_id: "per", owner_id: "RedOrca", build_id: "b-\(id)",
                instance_name: "inst-\(id)", project_id: "my-ai-searcher-1681174227601",
                zone: "us-central1-a", machine_type: "e2-standard-8", disk_size_gb: 60,
                state: state, sleep_policy: .stopOnSleep, hourly_rate_uusd: 315_000,
                reserved_uusd: 341_250, ttl_s: 3_600, tail_s: 300, created_wall_s: now,
                stop_requested_wall_s: stopAt,
                output_manifest_uri: "gs://my-bucket/redorca/builds/b-\(id)/manifest.json"
            )
        }
        var state = StopAlertState()
        state.recordFailure(leaseIds: ["gce-1"], stopsAll: true, message: "Stop All refused")

        // Empty Colab snapshot with unavailable GCE status (nil) must KEEP alert alive.
        state.ingest(snapshot(), gceLeases: nil)
        XCTAssertEqual(state.message, "Stop All refused")

        // Uncovered GCE lease must KEEP alert alive.
        state.ingest(snapshot(), gceLeases: [gce("gce-1", state: .running)])
        XCTAssertEqual(state.message, "Stop All refused")

        // Covered GCE lease clears the alert.
        state.ingest(snapshot(), gceLeases: [gce("gce-1", state: .stopRequested, stopAt: now)])
        XCTAssertNil(state.message)
    }

    func testConnectionsEndWithTheirLease() {
        let view = RuntimeConnectionView(
            loopback_url: "http://127.0.0.1:1/s/sess-1", local_session_id: "sess-1")
        let connections = ["lease-a": view, "lease-b": view, "lease-c": view]

        let kept = SafetyEngine.liveConnections(connections, snapshot: snapshot(leases: [
            lease("lease-a"), lease("lease-b", state: .stopRequested, stopRequested: now),
        ]))

        XCTAssertEqual(Array(kept.keys), ["lease-a"])
    }

    func testRetryKeysStayOnlyWhileTheResultIsUnknown() {
        var keys = RetryKeys()
        let stop = PublicIpcRequest.stopSelected(
            StopSelectedRequest(lease_ids: ["lease-a"], reason: "test"))
        let other = PublicIpcRequest.stopSelected(
            StopSelectedRequest(lease_ids: ["lease-b"], reason: "test"))

        let first = keys.key(for: stop)
        XCTAssertEqual(keys.key(for: stop), first)
        XCTAssertNotEqual(keys.key(for: other), first)
        keys.settle(stop)
        XCTAssertNotEqual(keys.key(for: stop), first)
    }

    func testAbsenceCanBeConfirmedForEachStateThatAnUnclearCreateCanHave() {
        func candidate(_ state: LeaseState, runtime: String?, quarantined: Bool = false) -> RuntimeLeaseV4View {
            RuntimeLeaseV4View(
                lease_id: "lease-a", profile_id: "per", owner_id: "ultra-cockpit", lane: .gpu,
                hardware_key: CanonicalCalibrationDiagnostic.defaultHardwareKey,
                workload: .interactiveCompute, state: state, sleep_policy: .stopOnSleep,
                rate_max_mcu_h: 1, reserved_mcu: 1, ttl_s: 1, tail_s: 1, created_wall_s: now,
                deadline_wall_s: nil, stop_requested_wall_s: nil, release_confirmed_wall_s: nil,
                quarantined: quarantined, verified_subject_id: nil, runtime_id: runtime,
                image_version: nil, job_label: "test")
        }
        // The daemon leaves a lease in `Starting` after a create with no clear answer.
        for state in [LeaseState.starting, .unknown, .stopRequested] {
            XCTAssertTrue(SafetyEngine.mayConfirmAbsent(candidate(state, runtime: nil)), "\(state)")
            XCTAssertFalse(SafetyEngine.mayConfirmAbsent(candidate(state, runtime: "rt")), "\(state)")
        }
        for state in [LeaseState.reserved, .active, .releaseConfirmed, .settling, .released, .voided] {
            XCTAssertFalse(SafetyEngine.mayConfirmAbsent(candidate(state, runtime: nil)), "\(state)")
        }
        // Every non-terminal quarantined lease keeps the confirm-absent exit open.
        for state in [LeaseState.reserved, .starting, .active, .unknown, .stopRequested, .releaseConfirmed, .settling] {
            XCTAssertTrue(SafetyEngine.mayConfirmAbsent(candidate(state, runtime: nil, quarantined: true)), "\(state)")
            XCTAssertTrue(SafetyEngine.mayConfirmAbsent(candidate(state, runtime: "rt", quarantined: true)), "\(state)")
        }
        for state in [LeaseState.released, .voided] {
            XCTAssertFalse(SafetyEngine.mayConfirmAbsent(candidate(state, runtime: nil, quarantined: true)), "\(state)")
        }
    }

    // MARK: - Ledger age

    private func account(_ id: String, observed: Int64?) -> AccountSnapshotView {
        let history = observed.map {
            [AccountReading(observedWallS: $0, balanceMcu: 500_000, rateMcuH: 0, activeAssignments: 0)]
        } ?? []
        let monitor = ColabMonitor(
            check: nil, historyAccountId: "subject", history: history, manual: nil, stale: false,
            storageError: false, maxAgeS: 900, estimatedMinutes: nil, localReservedMcu: 0,
            pendingMcu: 0)
        return AccountSnapshotView(
            profile: AccountProfileView(
                profileId: id, alias: id, shortCode: id.uppercased(), displayOrder: 0),
            monitor: monitor)
    }

    func testLedgerAgeIsUnknownWithoutAReading() {
        XCTAssertNil(SafetyEngine.knownLedgerAgeS(snapshot: snapshot(), nowWallS: now))
        XCTAssertNil(SafetyEngine.knownLedgerAgeS(
            snapshot: snapshot(accounts: [account("per", observed: nil)]), nowWallS: now))
    }

    func testLedgerAgeGrowsWithoutANewSnapshotAndFollowsTheSelectedAccount() {
        let s = snapshot(
            ledgerAgeS: 40,
            accounts: [account("per", observed: now - 40), account("lsc", observed: now - 700)])

        XCTAssertEqual(SafetyEngine.knownLedgerAgeS(snapshot: s, nowWallS: now), 40)
        XCTAssertEqual(SafetyEngine.knownLedgerAgeS(snapshot: s, nowWallS: now + 100), 140)
        XCTAssertEqual(
            SafetyEngine.knownLedgerAgeS(snapshot: s, accountId: "lsc", nowWallS: now), 700)
    }

    // MARK: - Launch arithmetic

    func testReservationRoundsUpAsTheDaemonDoes() {
        XCTAssertEqual(SafetyEngine.reservationMcu(rateMcuH: 12_880, ttlS: 1, tailS: 5_400), 19_324)
        XCTAssertEqual(
            SafetyEngine.reservationMcu(
                rateMcuH: 18_000, ttlS: CanonicalCalibrationDiagnostic.maxTtlS,
                tailS: SafetyEngine.preGateTailS),
            CanonicalCalibrationDiagnostic.maxReservationMcu)
    }

    func testTailShortensOnlyAfterTheGatesPass() {
        let gates = (1...3).map {
            GateRecordView(
                gateId: "G\($0)", gateSeq: Int64($0), status: .pass, evidenceSummary: "",
                detail: "", verifiedWallS: now, ageLabel: "")
        }
        let passed = AccountSnapshotView(
            profile: AccountProfileView(
                profileId: "per", alias: "per", shortCode: "PER", displayOrder: 0),
            g1Passed: true)

        XCTAssertEqual(
            SafetyEngine.expectedTailS(snapshot(gates: gates, accounts: [passed]), profileId: "per"),
            960)
        XCTAssertEqual(
            SafetyEngine.expectedTailS(snapshot(gates: [], accounts: [passed]), profileId: "per"),
            5_400)
        XCTAssertEqual(
            SafetyEngine.expectedTailS(snapshot(gates: gates), profileId: "per"), 5_400)
    }

    func testAnyTypedTimeLimitStaysInRange() {
        XCTAssertEqual(SafetyEngine.boundedTtlMinutes(30.4), 30)
        XCTAssertEqual(SafetyEngine.boundedTtlMinutes(-5), 1)
        XCTAssertEqual(SafetyEngine.boundedTtlMinutes(0), 1)
        XCTAssertEqual(SafetyEngine.boundedTtlMinutes(1e300), 1_440)
        XCTAssertEqual(SafetyEngine.boundedTtlMinutes(.infinity), 1)
        XCTAssertEqual(SafetyEngine.boundedTtlMinutes(.nan), 1)
    }

    func testApprovalCeilingCoversTheLongTailAlsoWhenTheGatesSeemToPass() {
        let gates = (1...3).map {
            GateRecordView(
                gateId: "G\($0)", gateSeq: Int64($0), status: .pass, evidenceSummary: "",
                detail: "", verifiedWallS: now, ageLabel: "")
        }
        let passed = AccountSnapshotView(
            profile: AccountProfileView(
                profileId: "per", alias: "per", shortCode: "PER", displayOrder: 0),
            g1Passed: true)

        let estimate = SafetyEngine.estimateLaunch(
            snapshot: snapshot(gates: gates, accounts: [passed]), profileId: "per",
            ownerId: "ultra-cockpit", rateMcuH: 2_588, ttlS: 600, nowWallS: now)

        XCTAssertEqual(estimate.tailS, 960)
        XCTAssertEqual(estimate.reservedMcu, 1_122)
        // Admission checks each gate for the account and the hardware, so it can use 5,400 s.
        XCTAssertEqual(estimate.ceilingMcu, 4_314)
    }

    func testLaunchForecastCountsOpenLeases() {
        let estimate = SafetyEngine.estimateLaunch(
            snapshot: snapshot(leases: [lease("lease-a", rate: 17_000, reserved: 5_000)]),
            profileId: "per", ownerId: "ultra-cockpit", rateMcuH: 2_588, ttlS: 600, nowWallS: now)

        XCTAssertEqual(estimate.tailS, 5_400)
        XCTAssertEqual(estimate.combinedRateMcuH, 19_588)
        XCTAssertEqual(estimate.openReservedMcu, 5_000)
        XCTAssertNil(estimate.postAdmissionMcu)
        XCTAssertEqual(estimate.warnings.count, 2)
    }

    func testHardwareNames() {
        XCTAssertEqual(SafetyEngine.hardwareLabel("VARIANT_GPU/L4/SHAPE_STANDARD"), "L4")
        XCTAssertEqual(SafetyEngine.hardwareLabel("VARIANT_TPU/V6E1/SHAPE_STANDARD"), "TPU V6E1")
        XCTAssertEqual(SafetyEngine.hardwareLabel("VARIANT_GPU/A100/SHAPE_HIGHMEM"), "A100 HIGHMEM")
        XCTAssertEqual(SafetyEngine.hardwareLabel("something"), "something")
        XCTAssertNil(SafetyEngine.planningRateMcuH("VARIANT_GPU/A100/SHAPE_HIGHMEM"))
    }

    func testRefusalKeepsTheNamesAndValuesOfTheDaemon() throws {
        let json = """
            {"allowed":false,"effective_tail_s":5400,"proposed_reserved_mcu":1,
             "combined_rate_mcu_h":1,"remaining_rate_capacity_mcu_h":1,"overrun_exposure_mcu":0,
             "required_floor_mcu":80000,"projected_post_admission_mcu":0,
             "projected_worst_case_after_overrun_mcu":0,
             "reasons":["GatesNotCurrent",{"CombinedRateExceeded":{"combined_mcu_h":19884,"cap_mcu_h":18000}}]}
            """
        let decision = try JSONDecoder().decode(RuntimeAdmissionDecision.self, from: Data(json.utf8))

        XCTAssertEqual(
            SafetyEngine.refusalLines(decision),
            ["GatesNotCurrent", "CombinedRateExceeded · cap_mcu_h=18000, combined_mcu_h=19884"])
    }

    func testAccountFormUsesTheLimitsOfTheLedger() {
        func request(id: String = "per", short: String = "PER", auth: String = "oauth") -> AccountUpsertRequest {
            AccountUpsertRequest(
                profile_id: id, alias: "Personal", short_code: short, colab_auth: auth,
                keychain_service: "service", keychain_account: "account", gcp_project_id: nil,
                bq_billing_table: nil, gcloud_config: nil, adc_credentials_path: nil, enabled: true)
        }
        XCTAssertEqual(SafetyEngine.accountFormProblems(request()), [])
        XCTAssertEqual(SafetyEngine.accountFormProblems(request(id: "Per")).count, 1)
        XCTAssertEqual(SafetyEngine.accountFormProblems(request(short: "TOOLONG")).count, 1)
        XCTAssertEqual(SafetyEngine.accountFormProblems(request(auth: "token")).count, 1)
    }
}
