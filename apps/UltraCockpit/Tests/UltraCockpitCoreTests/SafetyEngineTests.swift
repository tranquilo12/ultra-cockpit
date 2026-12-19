import XCTest
@testable import UltraCockpitCore

final class SafetyEngineTests: XCTestCase {
    private func makeAllPassingGates(wallS: Int64) -> [GateRecordView] {
        (1...12).map { idx in
            GateRecordView(
                gateId: "G\(idx)",
                gateSeq: Int64(idx),
                status: .pass,
                evidenceSummary: "verified",
                detail: "ok",
                verifiedWallS: wallS,
                ageLabel: "4s"
            )
        }
    }

    private func makeHealthySnapshot(
        seq: UInt64 = 10,
        capturedWallS: Int64 = 1_797_000_100,
        ledgerAgeS: UInt64 = 4,
        daemonConnected: Bool = true,
        balanceRecorded: Bool = true,
        availableMcu: Int64 = 750_000,
        activeLeases: [LeaseView] = [],
        combinedRate: Int64 = 0,
        cooldownRemainingS: UInt64? = nil,
        reconciliationPending: Bool = false,
        socketEvidence: SocketEvidenceState = .pass,
        macLoopbackOk: Bool = true,
        admissionState: AdmissionBannerState = .allow,
        gates: [GateRecordView]? = nil,
        agyWeeklyPct: UInt8? = 51,
        agyPct: UInt8? = 91
    ) -> CockpitSnapshot {
        var buckets: [AgyQuotaBucketView] = []
        if let weekly = agyWeeklyPct {
            buckets.append(AgyQuotaBucketView(id: "g-weekly", group: "Gemini Models", window: "weekly", remainingPct: weekly, resetIso: nil))
        }
        if let fiveH = agyPct {
            buckets.append(AgyQuotaBucketView(id: "g-5h", group: "Gemini Models", window: "5h", remainingPct: fiveH, resetIso: nil))
        }
        let agy: AgyQuotaView? = buckets.isEmpty
            ? nil
            : AgyQuotaView(
                observedWallS: capturedWallS,
                cliVersion: "1.5.31",
                ok: true,
                summaryLabel: "Gemini \(agyPct ?? 100)% 5h · \(agyWeeklyPct ?? 100)% 7d | 3P 100%",
                buckets: buckets,
                error: nil
            )
        return CockpitSnapshot(
            snapshotSeq: seq,
            capturedWallS: capturedWallS,
            ledgerAgeS: ledgerAgeS,
            daemonConnected: daemonConnected,
            reconciliationPending: reconciliationPending,
            admissionState: admissionState,
            admissionReason: "All 12 gates current; reserves healthy",
            macBindingStatus: "Loopback only",
            colabSocketEvidence: socketEvidence,
            colabSocketDetail: "ok",
            activeLeases: activeLeases,
            combinedRateMcuH: combinedRate,
            maxCombinedRateMcuH: 18_000,
            outboxPending: [],
            settlement: SettlementStatusView(
                label: cooldownRemainingS == nil ? "Clear" : "Settling",
                cooldownRemainingS: cooldownRemainingS,
                awaitingBalanceRefresh: false
            ),
            allowances: AllowanceSummaryView(
                colabBalanceRecorded: balanceRecorded,
                colabAvailableMcu: availableMcu,
                colabActiveCapMcu: 920_000,
                colabFloorMcu: 80_000,
                colabDay83Unlocked: false,
                oldestTrancheAgeDays: 10,
                gcpSpentUusd: 1_303_715,
                gcpActiveCapUusd: 36_000_000,
                gcpHourlyUusd: 0,
                gcpHourlyStopUusd: 500_000,
                flowVideoUsed: 0,
                flowVideoCap: 9_500,
                flowMusicUsed: 0,
                flowMusicCap: 29_000,
                codingWindowLabel: agyPct.map { "Gemini \($0)% 5h · 99% 7d | 3P 100%" } ?? "unavailable",
                julesDeadlineNote: nil
            ),
            owners: [],
            gates: gates ?? makeAllPassingGates(wallS: capturedWallS),
            benchReceipts: [],
            doctor: DoctorReport(checkedWallS: capturedWallS, allPassed: macLoopbackOk, macLoopbackOk: macLoopbackOk, checks: []),
            recentEvents: [],
            agyQuota: agy
        )
    }

    func testHonestAdmissionGuardsNeverShowAllowWhenUnsafe() {
        let now: Int64 = 1_797_000_100
        let healthy = makeHealthySnapshot(capturedWallS: now)
        XCTAssertEqual(
            SafetyEngine.evaluateAdmission(snapshot: healthy, daemonConnected: true, nowWallS: now).state,
            .allow
        )

        // Disconnected daemon -> Blocked
        XCTAssertEqual(
            SafetyEngine.evaluateAdmission(snapshot: healthy, daemonConnected: false, nowWallS: now).state,
            .blocked
        )

        // Unrecorded balance -> Blocked (never Allow on initial 1,000 CU grant)
        let unrecorded = makeHealthySnapshot(capturedWallS: now, balanceRecorded: false, availableMcu: 1_000_000)
        XCTAssertEqual(
            SafetyEngine.evaluateAdmission(snapshot: unrecorded, daemonConnected: true, nowWallS: now).state,
            .blocked
        )

        // Stale balance (> 900 s) -> Blocked
        XCTAssertEqual(
            SafetyEngine.evaluateAdmission(snapshot: healthy, daemonConnected: true, nowWallS: now + 901).state,
            .blocked
        )

        // The daemon decision remains authoritative for socket evidence
        let violation = makeHealthySnapshot(capturedWallS: now, socketEvidence: .violation)
        XCTAssertEqual(
            SafetyEngine.evaluateAdmission(snapshot: violation, daemonConnected: true, nowWallS: now).state,
            .allow
        )
    }

    func testDaemonAdmissionAndFreshnessGuards() {
        let now: Int64 = 1_797_000_100
        let authoritative = makeHealthySnapshot(capturedWallS: now, availableMcu: 1,
            combinedRate: 50_000, admissionState: .allow, gates: [])
        let result = SafetyEngine.evaluateAdmission(snapshot: authoritative, daemonConnected: true, nowWallS: now)
        XCTAssertEqual(result.state, .allow)
        XCTAssertEqual(result.reason, authoritative.admissionReason)
        let pending = makeHealthySnapshot(capturedWallS: now, reconciliationPending: true)
        XCTAssertEqual(SafetyEngine.evaluateAdmission(snapshot: pending, daemonConnected: true, nowWallS: now).state, .blocked)
        let cooling = makeHealthySnapshot(capturedWallS: now, cooldownRemainingS: 10)
        XCTAssertEqual(SafetyEngine.evaluateAdmission(snapshot: cooling, daemonConnected: true, nowWallS: now).state, .hold)
        XCTAssertEqual(SafetyEngine.evaluateAdmission(snapshot: cooling, daemonConnected: true, nowWallS: now + 10).state, .allow)
        let blocked = makeHealthySnapshot(capturedWallS: now, cooldownRemainingS: 10, admissionState: .blocked)
        XCTAssertEqual(SafetyEngine.evaluateAdmission(snapshot: blocked, daemonConnected: true, nowWallS: now).state, .blocked)
    }

    func testFrozenKillTargetInvalidatesOnLeaseChangeOrDisconnect() {
        let now: Int64 = 1_797_000_100
        let lease1 = LeaseView(
            leaseId: "lease-gpu-1",
            ownerId: "TPSExperiments",
            lane: .gpu,
            accelerator: .g4Blackwell,
            state: .active,
            rateMaxMcuH: 12_880,
            reservedMcu: 16_315,
            ttlS: 2_100,
            tailS: 960,
            createdWallS: now - 50,
            releaseConfirmedWallS: nil,
            jobLabel: "DSpark judge"
        )
        let snap1 = makeHealthySnapshot(capturedWallS: now, activeLeases: [lease1], combinedRate: 12_880)
        let armed = SafetyEngine.armStop(snapshot: snap1, targetLeaseId: "lease-gpu-1")
        guard case .confirmTarget(let frozen) = armed else {
            return XCTFail("Expected confirmTarget")
        }
        XCTAssertEqual(frozen.leaseIds, ["lease-gpu-1"])

        // Identical snapshot preserves confirmation
        XCTAssertEqual(
            SafetyEngine.reconcileKillFlow(current: armed, with: snap1, daemonConnected: true),
            armed
        )

        // Lease state change invalidates confirmation
        let lease2 = LeaseView(
            leaseId: "lease-gpu-1",
            ownerId: "TPSExperiments",
            lane: .gpu,
            accelerator: .g4Blackwell,
            state: .stopRequested,
            rateMaxMcuH: 12_880,
            reservedMcu: 16_315,
            ttlS: 2_100,
            tailS: 960,
            createdWallS: now - 50,
            releaseConfirmedWallS: nil,
            jobLabel: "DSpark judge"
        )
        let snap2 = makeHealthySnapshot(capturedWallS: now + 2, activeLeases: [lease2], combinedRate: 12_880)
        if case .invalidated = SafetyEngine.reconcileKillFlow(current: armed, with: snap2, daemonConnected: true) {
            // expected
        } else {
            XCTFail("Expected invalidation when active lease state changed")
        }

        // Disconnect invalidates confirmation
        if case .invalidated = SafetyEngine.reconcileKillFlow(current: armed, with: snap1, daemonConnected: false) {
            // expected
        } else {
            XCTFail("Expected invalidation on disconnect")
        }
    }

    func testMenuBarPresentationCoversAllFiveStatesWithoutShowingUnrecordedSeed() {
        let now: Int64 = 1_797_000_100

        // 1. Offline
        let offline = SafetyEngine.deriveMenuBar(snapshot: nil, shmFallback: nil, daemonConnected: false, nowWallS: now)
        XCTAssertEqual(offline.brandLabel, "ULTRA")
        XCTAssertEqual(offline.text, "ULTRA")
        XCTAssertTrue(offline.outlinedDot)

        // 2. Idle unrecorded with pending gates: must stay calm .neutral, NEVER show 1000 CU!
        let preflightGates: [GateRecordView] = (1...12).map { idx in
            GateRecordView(
                gateId: "G\(idx)",
                gateSeq: Int64(idx),
                status: (idx == 9 || idx == 12) ? .pass : .pending,
                evidenceSummary: "pending",
                detail: "",
                verifiedWallS: nil,
                ageLabel: "-"
            )
        }
        let idleUnrecorded = makeHealthySnapshot(
            capturedWallS: now,
            balanceRecorded: false,
            availableMcu: 1_000_000,
            admissionState: .blocked,
            gates: preflightGates
        )
        let barUnrec = SafetyEngine.deriveMenuBar(snapshot: idleUnrecorded, shmFallback: nil, daemonConnected: true, nowWallS: now)
        XCTAssertEqual(barUnrec.brandLabel, "ULTRA")
        XCTAssertEqual(barUnrec.text, "$1.30 · 51% 7d")
        XCTAssertEqual(barUnrec.tone, .neutral)
        XCTAssertFalse(barUnrec.text.contains("1000"))

        let headlineWeekly = SafetyEngine.primaryAgyHeadlineQuota(snapshot: idleUnrecorded)
        XCTAssertEqual(headlineWeekly, AgyHeadlineQuota(remainingPct: 51, windowBadge: "7d", isWeekly: true))

        // Option 1A binding fallback: when 5h burst drops lower than weekly, 5h becomes the headline.
        let burstConstrained = makeHealthySnapshot(
            capturedWallS: now,
            balanceRecorded: false,
            availableMcu: 1_000_000,
            admissionState: .blocked,
            gates: preflightGates,
            agyWeeklyPct: 51,
            agyPct: 18
        )
        let barBurst = SafetyEngine.deriveMenuBar(snapshot: burstConstrained, shmFallback: nil, daemonConnected: true, nowWallS: now)
        XCTAssertEqual(barBurst.text, "$1.30 · 18% 5h")
        XCTAssertEqual(
            SafetyEngine.primaryAgyHeadlineQuota(snapshot: burstConstrained),
            AgyHeadlineQuota(remainingPct: 18, windowBadge: "5h", isWeekly: false)
        )

        // Fallback coding_window_label parsing when agyQuota is absent
        let fallbackWeeklySnap = CockpitSnapshot(
            snapshotSeq: 2,
            capturedWallS: now,
            ledgerAgeS: 1,
            daemonConnected: true,
            reconciliationPending: false,
            admissionState: .hold,
            admissionReason: "hold",
            macBindingStatus: "Loopback only",
            colabSocketEvidence: .unknown,
            colabSocketDetail: "",
            activeLeases: [],
            combinedRateMcuH: 0,
            maxCombinedRateMcuH: 18_000,
            outboxPending: [],
            settlement: SettlementStatusView(label: "Clear", cooldownRemainingS: nil, awaitingBalanceRefresh: false),
            allowances: AllowanceSummaryView(
                colabBalanceRecorded: false,
                colabAvailableMcu: 1_000_000,
                colabActiveCapMcu: 920_000,
                colabFloorMcu: 80_000,
                colabDay83Unlocked: false,
                oldestTrancheAgeDays: 1,
                gcpSpentUusd: 0,
                gcpActiveCapUusd: 36_000_000,
                gcpHourlyUusd: 0,
                gcpHourlyStopUusd: 500_000,
                flowVideoUsed: 0,
                flowVideoCap: 9_500,
                flowMusicUsed: 0,
                flowMusicCap: 29_000,
                codingWindowLabel: "Gemini 91% 5h · 51% 7d | 3P 100%",
                julesDeadlineNote: nil
            ),
            owners: [],
            gates: [],
            benchReceipts: [],
            doctor: DoctorReport(checkedWallS: now, allPassed: true, macLoopbackOk: true, checks: []),
            recentEvents: [],
            agyQuota: nil
        )
        XCTAssertEqual(
            SafetyEngine.primaryAgyHeadlineQuota(snapshot: fallbackWeeklySnap),
            AgyHeadlineQuota(remainingPct: 51, windowBadge: "7d", isWeekly: true)
        )
        let fallbackBurstSnap = CockpitSnapshot(
            snapshotSeq: 3,
            capturedWallS: now,
            ledgerAgeS: 1,
            daemonConnected: true,
            reconciliationPending: false,
            admissionState: .hold,
            admissionReason: "hold",
            macBindingStatus: "Loopback only",
            colabSocketEvidence: .unknown,
            colabSocketDetail: "",
            activeLeases: [],
            combinedRateMcuH: 0,
            maxCombinedRateMcuH: 18_000,
            outboxPending: [],
            settlement: SettlementStatusView(label: "Clear", cooldownRemainingS: nil, awaitingBalanceRefresh: false),
            allowances: AllowanceSummaryView(
                colabBalanceRecorded: false,
                colabAvailableMcu: 1_000_000,
                colabActiveCapMcu: 920_000,
                colabFloorMcu: 80_000,
                colabDay83Unlocked: false,
                oldestTrancheAgeDays: 1,
                gcpSpentUusd: 0,
                gcpActiveCapUusd: 36_000_000,
                gcpHourlyUusd: 0,
                gcpHourlyStopUusd: 500_000,
                flowVideoUsed: 0,
                flowVideoCap: 9_500,
                flowMusicUsed: 0,
                flowMusicCap: 29_000,
                codingWindowLabel: "Gemini 14% 5h · 72% 7d",
                julesDeadlineNote: nil
            ),
            owners: [],
            gates: [],
            benchReceipts: [],
            doctor: DoctorReport(checkedWallS: now, allPassed: true, macLoopbackOk: true, checks: []),
            recentEvents: [],
            agyQuota: nil
        )
        XCTAssertEqual(
            SafetyEngine.primaryAgyHeadlineQuota(snapshot: fallbackBurstSnap),
            AgyHeadlineQuota(remainingPct: 14, windowBadge: "5h", isWeekly: false)
        )

        // 3. Idle recorded: shows 750 CU cleanly
        let idleRecorded = makeHealthySnapshot(capturedWallS: now, balanceRecorded: true, availableMcu: 750_000)
        let barRec = SafetyEngine.deriveMenuBar(snapshot: idleRecorded, shmFallback: nil, daemonConnected: true, nowWallS: now)
        XCTAssertEqual(barRec.brandLabel, "ULTRA")
        XCTAssertEqual(barRec.text, "750 CU")
        XCTAssertEqual(barRec.tone, .neutral)

        // 4. Settling cooldown: shows live decrementing mm:ss
        let settling = makeHealthySnapshot(capturedWallS: now, cooldownRemainingS: 862)
        let barSettle = SafetyEngine.deriveMenuBar(snapshot: settling, shmFallback: nil, daemonConnected: true, nowWallS: now)
        XCTAssertEqual(barSettle.brandLabel, "ULTRA")
        XCTAssertEqual(barSettle.text, "SET 14:22")
        let barSettleLater = SafetyEngine.deriveMenuBar(snapshot: settling, shmFallback: nil, daemonConnected: true, nowWallS: now + 10)
        XCTAssertEqual(barSettleLater.text, "SET 14:12")
        // With no visible surface no timer runs, so the label has no seconds to freeze.
        let barHidden = SafetyEngine.deriveMenuBar(
            snapshot: settling, shmFallback: nil, daemonConnected: true, nowWallS: now,
            showsCountdown: false)
        XCTAssertEqual(barHidden.text, "SET")
        XCTAssertEqual(barHidden.tone, .warning)

        // HUD rows carry three decimals, so that their sum equals the headline rate.
        XCTAssertEqual(CockpitFormatters.cuRateExact(2_977), "2.977 CU/h")
        XCTAssertEqual(CockpitFormatters.cuRateExact(3_554), "3.554 CU/h")
        XCTAssertEqual(CockpitFormatters.cuRateExact(2_977 + 3_554), "6.531 CU/h")
        XCTAssertEqual(CockpitFormatters.cuRateExact(18_000), "18.000 CU/h")
        XCTAssertEqual(CockpitFormatters.cuRateExact(-5), "-0.005 CU/h")

        // 5. Active burn
        let lease1 = LeaseView(
            leaseId: "l-1",
            ownerId: "TPSExperiments",
            lane: .gpu,
            accelerator: .g4Blackwell,
            state: .active,
            rateMaxMcuH: 12_880,
            reservedMcu: 16_315,
            ttlS: 2_100,
            tailS: 960,
            createdWallS: now,
            releaseConfirmedWallS: nil,
            jobLabel: "eval"
        )
        let burning = makeHealthySnapshot(capturedWallS: now, activeLeases: [lease1], combinedRate: 12_880)
        let barBurn = SafetyEngine.deriveMenuBar(snapshot: burning, shmFallback: nil, daemonConnected: true, nowWallS: now)
        XCTAssertEqual(barBurn.brandLabel, "ULTRA")
        XCTAssertEqual(barBurn.text, "12.9 CU/h")
        XCTAssertEqual(barBurn.tone, .active)

        // 6. Socket violation, Mac loopback failure & failed gate
        let blocked = makeHealthySnapshot(capturedWallS: now, socketEvidence: .violation)
        let barBlocked = SafetyEngine.deriveMenuBar(snapshot: blocked, shmFallback: nil, daemonConnected: true, nowWallS: now)
        XCTAssertEqual(barBlocked.brandLabel, "ULTRA")
        XCTAssertEqual(barBlocked.text, "BLOCK")
        XCTAssertEqual(barBlocked.tone, .critical)

        let loopbackFail = makeHealthySnapshot(capturedWallS: now, macLoopbackOk: false)
        let barLoopFail = SafetyEngine.deriveMenuBar(snapshot: loopbackFail, shmFallback: nil, daemonConnected: true, nowWallS: now)
        XCTAssertEqual(barLoopFail.brandLabel, "ULTRA")
        XCTAssertEqual(barLoopFail.text, "BLOCK")
        XCTAssertEqual(barLoopFail.tone, .critical)

        var gatesWithFail = preflightGates
        gatesWithFail[9] = GateRecordView(
            gateId: "G10",
            gateSeq: 10,
            status: .fail,
            evidenceSummary: "vec error",
            detail: "",
            verifiedWallS: now,
            ageLabel: "1m"
        )
        let failedGateSnap = makeHealthySnapshot(capturedWallS: now, gates: gatesWithFail)
        let barFailGate = SafetyEngine.deriveMenuBar(snapshot: failedGateSnap, shmFallback: nil, daemonConnected: true, nowWallS: now)
        XCTAssertEqual(barFailGate.brandLabel, "ULTRA")
        XCTAssertEqual(barFailGate.text, "FAIL")
        XCTAssertEqual(barFailGate.tone, .critical)
    }

    func testHudHeaderTwoTierStatusSeparatesIdlePreflightFromRealFaults() {
        let now: Int64 = 1_797_000_100

        // 1. Offline
        let offline = SafetyEngine.deriveHudHeader(snapshot: nil, daemonConnected: false, nowWallS: now)
        XCTAssertEqual(offline.badge, "OFFLINE")
        XCTAssertEqual(offline.tone, .muted)
        XCTAssertTrue(offline.outlinedDot)

        // 2. Idle with 2/12 passing gates, 10 pending gates, and 1d ledgerAgeS -> calm IDLE & "live" freshness
        let preflightGates: [GateRecordView] = (1...12).map { idx in
            GateRecordView(
                gateId: "G\(idx)",
                gateSeq: Int64(idx),
                status: (idx == 9 || idx == 12) ? .pass : .pending,
                evidenceSummary: "pending",
                detail: "",
                verifiedWallS: nil,
                ageLabel: "-"
            )
        }
        let idlePreflight = makeHealthySnapshot(
            capturedWallS: now - 3,
            ledgerAgeS: 111_539,
            balanceRecorded: false,
            availableMcu: 1_000_000,
            socketEvidence: .unknown,
            admissionState: .blocked,
            gates: preflightGates
        )
        let headerIdle = SafetyEngine.deriveHudHeader(snapshot: idlePreflight, daemonConnected: true, nowWallS: now)
        XCTAssertEqual(headerIdle.badge, "IDLE")
        XCTAssertEqual(headerIdle.tone, .neutral)
        XCTAssertEqual(headerIdle.headlineMeta, "No Colab GPUs active")
        XCTAssertEqual(headerIdle.syncFreshnessLabel, "Synced")

        // Stale capturedWallS shows elapsed age instead of "Synced"
        let headerStaleSync = SafetyEngine.deriveHudHeader(
            snapshot: idlePreflight,
            daemonConnected: true,
            nowWallS: (now - 3) + 120
        )
        XCTAssertEqual(headerStaleSync.syncFreshnessLabel, "2m ago")

        // 3. Real faults -> Red BLOCKED
        var gatesWithFail = preflightGates
        gatesWithFail[9] = GateRecordView(
            gateId: "G10",
            gateSeq: 10,
            status: .fail,
            evidenceSummary: "sqlite_vec missing",
            detail: "",
            verifiedWallS: now,
            ageLabel: "1m"
        )
        let headerFailGate = SafetyEngine.deriveHudHeader(
            snapshot: makeHealthySnapshot(capturedWallS: now, gates: gatesWithFail),
            daemonConnected: true,
            nowWallS: now
        )
        XCTAssertEqual(headerFailGate.badge, "BLOCKED")
        XCTAssertEqual(headerFailGate.tone, .critical)
        XCTAssertTrue(headerFailGate.subline.contains("Python vector ext"))

        let headerLoopbackFail = SafetyEngine.deriveHudHeader(
            snapshot: makeHealthySnapshot(capturedWallS: now, macLoopbackOk: false),
            daemonConnected: true,
            nowWallS: now
        )
        XCTAssertEqual(headerLoopbackFail.badge, "BLOCKED")
        XCTAssertEqual(headerLoopbackFail.tone, .critical)

        let headerSocketViolation = SafetyEngine.deriveHudHeader(
            snapshot: makeHealthySnapshot(capturedWallS: now, socketEvidence: .violation),
            daemonConnected: true,
            nowWallS: now
        )
        XCTAssertEqual(headerSocketViolation.badge, "BLOCKED")
        XCTAssertEqual(headerSocketViolation.tone, .critical)

        // 4. Reconciliation hold -> Amber HOLD
        let headerRecon = SafetyEngine.deriveHudHeader(
            snapshot: makeHealthySnapshot(capturedWallS: now, reconciliationPending: true),
            daemonConnected: true,
            nowWallS: now
        )
        XCTAssertEqual(headerRecon.badge, "HOLD")
        XCTAssertEqual(headerRecon.tone, .warning)

        // 5. Active burning lease -> Cobalt ACTIVE
        let lease1 = LeaseView(
            leaseId: "l-act",
            ownerId: "TPSExperiments",
            lane: .gpu,
            accelerator: .g4Blackwell,
            state: .active,
            rateMaxMcuH: 12_880,
            reservedMcu: 16_315,
            ttlS: 2_100,
            tailS: 960,
            createdWallS: now,
            releaseConfirmedWallS: nil,
            jobLabel: "DSpark judge"
        )
        let headerActive = SafetyEngine.deriveHudHeader(
            snapshot: makeHealthySnapshot(capturedWallS: now, activeLeases: [lease1], combinedRate: 12_880),
            daemonConnected: true,
            nowWallS: now
        )
        XCTAssertEqual(headerActive.badge, "ACTIVE")
        XCTAssertEqual(headerActive.tone, .active)

        // 6. All 12 gates pass + fresh recorded balance + 0 lanes -> READY
        let headerReady = SafetyEngine.deriveHudHeader(
            snapshot: makeHealthySnapshot(capturedWallS: now, balanceRecorded: true, availableMcu: 750_000),
            daemonConnected: true,
            nowWallS: now
        )
        XCTAssertEqual(headerReady.badge, "READY")
        XCTAssertEqual(headerReady.tone, .neutral)
        XCTAssertEqual(headerReady.headlineMeta, "Colab & Mac cleared")
    }

    func testMultiAccountSplitMenuBarAndIndependentFloorProtection() throws {
        let now: Int64 = 1_797_000_100

        func makeMonitor(subjectChar: String, balanceMcu: Int64?, rateMcuH: Int64 = 0, issue: String? = nil) throws -> ColabMonitor {
            let sub = String(repeating: subjectChar, count: 64)
            var check: [String: Any] = [
                "checked_wall_s": now,
                "auth": "oauth",
                "stage": "usage",
                "inventory": ["tier": "PRO_PLUS", "runtimes": [], "eligible": ["GPU A100 HIGHMEM"]]
            ]
            if let issue {
                check["issue"] = issue
            } else if let balanceMcu {
                check["account_id"] = sub
                check["reading"] = [
                    "observed_wall_s": now,
                    "balance_mcu": balanceMcu,
                    "rate_mcu_h": rateMcuH,
                    "active_assignments": rateMcuH > 0 ? 1 : 0
                ]
            }
            var data: [String: Any] = [
                "check": check,
                "history": [],
                "stale": false,
                "storage_error": false,
                "max_age_s": 900,
                "local_reserved_mcu": 0,
                "pending_mcu": 0
            ]
            if issue == nil, let balanceMcu {
                data["history_account_id"] = sub
                data["history"] = [[
                    "observed_wall_s": now,
                    "balance_mcu": balanceMcu,
                    "rate_mcu_h": rateMcuH,
                    "active_assignments": rateMcuH > 0 ? 1 : 0
                ]]
            }
            return try JSONDecoder().decode(ColabMonitor.self, from: JSONSerialization.data(withJSONObject: data))
        }

        let perProfile = AccountProfileView(profileId: "per", alias: "Personal", shortCode: "PER", displayOrder: 0)
        let lscProfile = AccountProfileView(profileId: "lsc", alias: "LSC", shortCode: "LSC", displayOrder: 1)

        func makeDualSnap(per: AccountSnapshotView, lsc: AccountSnapshotView) -> CockpitSnapshot {
            let base = makeHealthySnapshot(capturedWallS: now, admissionState: .blocked)
            return CockpitSnapshot(
                protocolVersion: 3,
                snapshotSeq: base.snapshotSeq,
                capturedWallS: now,
                ledgerAgeS: 2,
                daemonConnected: true,
                reconciliationPending: false,
                admissionState: .blocked,
                admissionReason: "Runtime launch is disabled",
                macBindingStatus: base.macBindingStatus,
                colabSocketEvidence: .pass,
                colabSocketDetail: "ok",
                activeLeases: [],
                combinedRateMcuH: 0,
                maxCombinedRateMcuH: 36_000,
                outboxPending: [],
                settlement: base.settlement,
                allowances: base.allowances,
                owners: [],
                gates: base.gates,
                benchReceipts: [],
                doctor: base.doctor,
                recentEvents: [],
                colabApi: per.colabApi,
                accounts: [per, lsc]
            )
        }

        // 1. Both accounts fresh -> "1.4k + 1.0k CU" (Decisions 1B + 6A)
        let perFresh = AccountSnapshotView(
            profile: perProfile,
            colabBalanceRecorded: true,
            colabAvailableMcu: 1_400_000,
            monitor: try makeMonitor(subjectChar: "a", balanceMcu: 1_400_000)
        )
        let lscFresh = AccountSnapshotView(
            profile: lscProfile,
            colabBalanceRecorded: true,
            colabAvailableMcu: 1_000_000,
            monitor: try makeMonitor(subjectChar: "b", balanceMcu: 1_000_000)
        )
        let dualBar = SafetyEngine.deriveMenuBar(
            snapshot: makeDualSnap(per: perFresh, lsc: lscFresh),
            shmFallback: nil,
            daemonConnected: true,
            nowWallS: now
        )
        XCTAssertEqual(dualBar.text, "1.4k + 1.0k CU")
        XCTAssertEqual(dualBar.tone, .neutral)
        XCTAssertFalse(dualBar.outlinedDot)

        // 2. One fresh + one sign-in required -> "1.4k + — CU"
        let lscMissing = AccountSnapshotView(
            profile: lscProfile,
            colabBalanceRecorded: false,
            colabAvailableMcu: 0,
            monitor: try makeMonitor(subjectChar: "b", balanceMcu: nil, issue: "credentials_missing")
        )
        let partialBar = SafetyEngine.deriveMenuBar(
            snapshot: makeDualSnap(per: perFresh, lsc: lscMissing),
            shmFallback: nil,
            daemonConnected: true,
            nowWallS: now
        )
        XCTAssertEqual(partialBar.text, "1.4k + — CU")
        XCTAssertEqual(partialBar.tone, .neutral)
        XCTAssertFalse(partialBar.outlinedDot)

        // 3. Duplicate Google subject guard -> "1.4k + DUP" (.warning)
        let lscDup = AccountSnapshotView(
            profile: lscProfile,
            duplicateOfProfileId: "per",
            colabBalanceRecorded: true,
            colabAvailableMcu: 1_400_000,
            monitor: try makeMonitor(subjectChar: "a", balanceMcu: 1_400_000)
        )
        let dupBar = SafetyEngine.deriveMenuBar(
            snapshot: makeDualSnap(per: perFresh, lsc: lscDup),
            shmFallback: nil,
            daemonConnected: true,
            nowWallS: now
        )
        XCTAssertEqual(dupBar.text, "1.4k + DUP")
        XCTAssertEqual(dupBar.tone, .warning)

        // 4. Live burning on LSC -> cobalt active rate
        let lscBurning = AccountSnapshotView(
            profile: lscProfile,
            colabBalanceRecorded: true,
            colabAvailableMcu: 950_000,
            monitor: try makeMonitor(subjectChar: "b", balanceMcu: 950_000, rateMcuH: 12_880)
        )
        let burnBar = SafetyEngine.deriveMenuBar(
            snapshot: makeDualSnap(per: perFresh, lsc: lscBurning),
            shmFallback: nil,
            daemonConnected: true,
            nowWallS: now
        )
        XCTAssertEqual(burnBar.text, "12.9 CU/h")
        XCTAssertEqual(burnBar.tone, .active)

        // 5. Independent per-account 80 CU hard floor breach (Decision 2A):
        // Personal still has 1,400 CU, but LSC hit 75 CU -> BLOCK!
        let lscFloorHit = AccountSnapshotView(
            profile: lscProfile,
            colabBalanceRecorded: true,
            colabAvailableMcu: 75_000,
            colabFloorMcu: 80_000,
            monitor: try makeMonitor(subjectChar: "b", balanceMcu: 75_000)
        )
        let floorSnap = makeDualSnap(per: perFresh, lsc: lscFloorHit)
        let floorBar = SafetyEngine.deriveMenuBar(
            snapshot: floorSnap,
            shmFallback: nil,
            daemonConnected: true,
            nowWallS: now
        )
        XCTAssertEqual(floorBar.text, "BLOCK")
        XCTAssertEqual(floorBar.tone, .critical)
        let floorHeader = SafetyEngine.deriveHudHeader(snapshot: floorSnap, daemonConnected: true, nowWallS: now)
        XCTAssertEqual(floorHeader.badge, "BLOCKED")
        XCTAssertTrue(floorHeader.subline.contains("LSC"))
    }

    func testHudHeaderReflectsReadyAndActiveForCalibratedAccounts() throws {
        let now: Int64 = 1_797_000_100
        let readyReason = "Interactive launches ready on PER (L4 3.140 CU/h)."

        func makeMonitor(subjectChar: String, balanceMcu: Int64, rateMcuH: Int64 = 0) throws -> ColabMonitor {
            let sub = String(repeating: subjectChar, count: 64)
            let data: [String: Any] = [
                "check": [
                    "checked_wall_s": now,
                    "auth": "oauth",
                    "account_id": sub,
                    "stage": "usage",
                    "reading": [
                        "observed_wall_s": now,
                        "balance_mcu": balanceMcu,
                        "rate_mcu_h": rateMcuH,
                        "active_assignments": rateMcuH > 0 ? 1 : 0
                    ],
                    "inventory": ["tier": "PRO_PLUS", "runtimes": [], "eligible": ["GPU L4 STANDARD"]]
                ],
                "history_account_id": sub,
                "history": [[
                    "observed_wall_s": now,
                    "balance_mcu": balanceMcu,
                    "rate_mcu_h": rateMcuH,
                    "active_assignments": rateMcuH > 0 ? 1 : 0
                ]],
                "stale": false,
                "storage_error": false,
                "max_age_s": 900,
                "local_reserved_mcu": 0,
                "pending_mcu": 0
            ]
            return try JSONDecoder().decode(ColabMonitor.self, from: JSONSerialization.data(withJSONObject: data))
        }

        let perProfile = AccountProfileView(profileId: "per", alias: "Personal", shortCode: "PER", displayOrder: 0)
        let lscProfile = AccountProfileView(profileId: "lsc", alias: "LSC", shortCode: "LSC", displayOrder: 1)

        func makeSnap(per: AccountSnapshotView, lsc: AccountSnapshotView) -> CockpitSnapshot {
            let base = makeHealthySnapshot(capturedWallS: now, admissionState: .allow)
            return CockpitSnapshot(
                protocolVersion: 3,
                snapshotSeq: base.snapshotSeq,
                capturedWallS: now,
                ledgerAgeS: 2,
                daemonConnected: true,
                reconciliationPending: false,
                admissionState: .allow,
                admissionReason: readyReason,
                macBindingStatus: base.macBindingStatus,
                colabSocketEvidence: .pass,
                colabSocketDetail: "ok",
                activeLeases: [],
                combinedRateMcuH: 0,
                maxCombinedRateMcuH: 18_000,
                outboxPending: [],
                settlement: base.settlement,
                allowances: base.allowances,
                owners: [],
                gates: base.gates,
                benchReceipts: [],
                doctor: base.doctor,
                recentEvents: [],
                colabApi: per.colabApi,
                accounts: [per, lsc]
            )
        }

        let perReady = AccountSnapshotView(
            profile: perProfile,
            colabBalanceRecorded: true,
            colabAvailableMcu: 1_399_463,
            g1Passed: true,
            g11Passed: true,
            monitor: try makeMonitor(subjectChar: "a", balanceMcu: 1_399_463)
        )
        let lscPending = AccountSnapshotView(
            profile: lscProfile,
            colabBalanceRecorded: true,
            colabAvailableMcu: 2_500_000,
            g1Passed: false,
            g11Passed: false,
            monitor: try makeMonitor(subjectChar: "b", balanceMcu: 2_500_000)
        )
        let readySnap = makeSnap(per: perReady, lsc: lscPending)

        let fleetReady = SafetyEngine.deriveHudHeader(
            snapshot: readySnap,
            daemonConnected: true,
            selectedAccountId: nil,
            nowWallS: now
        )
        XCTAssertEqual(fleetReady.badge, "READY")
        XCTAssertEqual(fleetReady.subline, readyReason)

        let perHeader = SafetyEngine.deriveHudHeader(
            snapshot: readySnap,
            daemonConnected: true,
            selectedAccountId: "per",
            nowWallS: now
        )
        XCTAssertEqual(perHeader.badge, "READY")

        let lscHeader = SafetyEngine.deriveHudHeader(
            snapshot: readySnap,
            daemonConnected: true,
            selectedAccountId: "lsc",
            nowWallS: now
        )
        XCTAssertEqual(lscHeader.badge, "MONITOR")

        let perBurning = AccountSnapshotView(
            profile: perProfile,
            colabBalanceRecorded: true,
            colabAvailableMcu: 1_399_000,
            g1Passed: true,
            g11Passed: true,
            monitor: try makeMonitor(subjectChar: "a", balanceMcu: 1_399_000, rateMcuH: 3_140)
        )
        let activeHeader = SafetyEngine.deriveHudHeader(
            snapshot: makeSnap(per: perBurning, lsc: lscPending),
            daemonConnected: true,
            selectedAccountId: nil,
            nowWallS: now
        )
        XCTAssertEqual(activeHeader.badge, "ACTIVE")
        XCTAssertEqual(activeHeader.tone, .active)

        let staleHeader = SafetyEngine.deriveHudHeader(
            snapshot: readySnap,
            daemonConnected: true,
            selectedAccountId: nil,
            nowWallS: now + 901
        )
        XCTAssertEqual(staleHeader.badge, "MONITOR")
        XCTAssertEqual(staleHeader.subline, "Refresh the stale balance.")
    }
}
